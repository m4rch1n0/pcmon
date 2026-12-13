//! Tests that read a fake tree of files instead of /proc and /sys: the alert
//! rules can be exercised end to end without heating the machine, and
//! hostile or missing files can be put in front of the readers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::app::App;
use crate::io::Root;
use crate::parse;
use crate::procs::Procs;
use crate::sensors::discover;
use crate::ui::screens::render;
use crate::ui::{Canvas, Glyphs};

/// A fake machine in a temporary directory, removed when dropped.
struct Tree {
    dir: PathBuf,
}

static NEXT: AtomicU32 = AtomicU32::new(0);

impl Tree {
    fn put(&self, path: &str, content: impl AsRef<[u8]>) {
        let p = self.dir.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    fn remove(&self, path: &str) {
        let p = self.dir.join(path);
        if p.is_dir() {
            fs::remove_dir_all(p).unwrap();
        } else {
            fs::remove_file(p).unwrap();
        }
    }

    fn root(&self) -> Root {
        Root::fake(&self.dir)
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn stat_line(pid: u32, comm: &str, ticks: u64, start: u64) -> String {
        format!("{pid} ({comm}) S 1 {pid} {pid} 0 -1 4194560 1500 0 0 0 {ticks} 0 0 0 20 0 3 0 {start} 1000000 2048 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n")
    }

    fn proc(&self, pid: u32, comm: &str, ticks: u64, start: u64) {
        self.put(&format!("proc/{pid}/stat"), Self::stat_line(pid, comm, ticks, start));
        self.put(&format!("proc/{pid}/status"), "Name:\tx\nUid:\t0\t0\t0\t0\n");
        self.put(&format!("proc/{pid}/cmdline"), b"/usr/bin/thing\0--flag\0\x1b[2Jevil\0");
    }

    fn cpu_stat(&self, busy: u64, idle: u64) {
        let line = |name: &str, b: u64, i: u64| format!("{name} {b} 0 0 {i} 0 0 0 0 0 0\n");
        let mut s = line("cpu ", busy * 4, idle * 4);
        for n in 0..4 {
            s += &line(&format!("cpu{n}"), busy, idle);
        }
        s += "intr 1 2 3\nctxt 5\nbtime 1\nprocesses 1000\n";
        self.put("proc/stat", s);
    }

    /// The kernel's tables of local addresses and of connected networks:
    /// (interface, address, length of the network prefix).
    fn addresses(&self, list: &[(&str, [u8; 4], u32)]) {
        let mut trie = String::from("Main:\n  +-- 0.0.0.0/0 3 0 5\n     |-- 0.0.0.0\n        /0 universe UNICAST\n");
        let hex = |a: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(a));
        let mut route = String::from("Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n");
        route += &format!("enp7s0\t00000000\t{}\t0003\t0\t0\t100\t00000000\t0\t0\t0\n", hex([192, 168, 1, 1]));
        for &(iface, a, prefix) in list {
            trie += &format!("     |-- {}.{}.{}.{}\n        /32 host LOCAL\n", a[0], a[1], a[2], a[3]);
            let mask = (u32::MAX << (32 - prefix)).to_be_bytes();
            let net = [a[0] & mask[0], a[1] & mask[1], a[2] & mask[2], a[3] & mask[3]];
            route += &format!("{iface}\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n", hex(net), hex(mask));
        }
        self.put("proc/net/fib_trie", trie);
        self.put("proc/net/route", route);
    }

    fn metrics(&self, edit: impl FnOnce(&mut Vec<u8>)) {
        let mut b = vec![0u8; 120];
        let mut put = |o: usize, v: u16| b[o..o + 2].copy_from_slice(&v.to_le_bytes());
        put(0, 120);
        put(4, 40); // edge
        put(6, 45); // junction
        put(8, 42); // memory
        put(16, 3); // activity
        put(22, 20); // watts
        put(72, 800); // fan
        put(74, 16);
        put(76, 80);
        b[2] = 1;
        b[3] = 3;
        edit(&mut b);
        self.put("sys/class/drm/card1/device/gpu_metrics", b);
    }

    /// A machine like the real one, at rest: 2 cores with 2 threads each.
    fn new() -> Tree {
        let dir = std::env::temp_dir().join(format!("pcmon-rs-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        let t = Tree { dir };
        t.put("etc/os-release", "NAME=\"Test\"\nPRETTY_NAME=\"Test OS 1.0\"\n");
        t.put("run/cpu_watts", "123 4102444800\n");
        t.put("proc/sys/kernel/hostname", "testhost\n");
        t.put("proc/sys/kernel/osrelease", "7.0.0-test\n");
        t.put("proc/cpuinfo", "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel name\t: Intel(R) Core(TM) i9-10900K CPU @ 3.70GHz\n");
        t.addresses(&[("lo", [127, 0, 0, 1], 8), ("docker0", [172, 17, 0, 1], 16), ("enp7s0", [192, 168, 1, 10], 24)]);
        t.cpu_stat(100, 900);
        t.put(
            "proc/meminfo",
            "MemTotal: 64000000 kB\nMemFree: 1 kB\nMemAvailable: 48000000 kB\nSwapTotal: 8000000 kB\nSwapFree: 8000000 kB\n",
        );
        t.put("proc/pressure/memory", "some avg10=0.00 avg60=0.00 avg300=0.00 total=1\n");
        t.put("proc/pressure/io", "some avg10=1.50 avg60=0.00 avg300=0.00 total=1\n");
        t.put("proc/loadavg", "0.10 0.20 0.30 1/500 1234\n");
        t.put("proc/uptime", "5000.00 9000.00\n");
        t.put("proc/net/dev", "h1\nh2\n    lo: 1 1 0 0 0 0 0 0 1 1 0 0 0 0 0 0\nenp7s0: 1000 1 0 0 0 0 0 0 2000 1 0 0 0 0 0 0\n");
        t.proc(100, "bash", 50, 100);
        t.proc(200, "evil\x1b[31m) R (", 70, 200);
        let cpu = "sys/devices/system/cpu";
        for n in 0..4 {
            t.put(&format!("{cpu}/cpu{n}/topology/core_id"), format!("{}\n", n % 2));
            t.put(&format!("{cpu}/cpu{n}/cpufreq/scaling_cur_freq"), "3600000\n");
            t.put(&format!("{cpu}/cpu{n}/thermal_throttle/core_throttle_total_time_ms"), "0\n");
        }
        t.put(&format!("{cpu}/cpu0/thermal_throttle/package_throttle_total_time_ms"), "0\n");
        let hw = "sys/class/hwmon";
        t.put(&format!("{hw}/hwmon0/name"), "coretemp\n");
        for (n, label, temp) in [(1, "Package id 0", 40000), (2, "Core 0", 38000), (3, "Core 1", 39000)] {
            t.put(&format!("{hw}/hwmon0/temp{n}_label"), format!("{label}\n"));
            t.put(&format!("{hw}/hwmon0/temp{n}_input"), format!("{temp}\n"));
        }
        t.put(&format!("{hw}/hwmon0/temp1_max"), "82000\n");
        t.put(&format!("{hw}/hwmon0/temp1_crit"), "100000\n");
        for (n, temp) in [(1, 33000), (2, 35000)] {
            t.put(&format!("{hw}/hwmon{n}/name"), "jc42\n");
            t.put(&format!("{hw}/hwmon{n}/temp1_input"), format!("{temp}\n"));
        }
        t.put(&format!("{hw}/hwmon3/name"), "it8792\n");
        for n in 1..=3 {
            t.put(&format!("{hw}/hwmon3/fan{n}_input"), format!("{}\n", 800 + n));
        }
        t.put(&format!("{hw}/hwmon4/name"), "x53\n");
        t.put(&format!("{hw}/hwmon4/temp1_input"), "24700\n");
        t.put(&format!("{hw}/hwmon4/fan1_input"), "900\n");
        t.put(&format!("{hw}/hwmon5/name"), "pch_cometlake\n");
        t.put(&format!("{hw}/hwmon5/temp1_input"), "33000\n");
        t.put("sys/block/nvme0n1/stat", "1 1 1000 1 1 1 2000 1 0 1\n");
        t.put("sys/block/sdb/stat", "1 1 0 1 1 1 0 1 0 1\n");
        t.put("sys/class/nvme/nvme0/hwmon9/temp1_input", "34000\n");
        t.put("sys/class/nvme/nvme0/hwmon9/temp1_crit", "85000\n");
        t.put("sys/class/net/enp7s0/device/x", "");
        t.put("sys/class/net/enp7s0/operstate", "up\n");
        t.put("sys/class/net/lo/operstate", "unknown\n");
        let gpu = "sys/class/drm/card1/device";
        t.put(&format!("{gpu}/vendor"), "0x1002\n");
        t.put(&format!("{gpu}/device"), "0x73bf\n");
        t.put(&format!("{gpu}/revision"), "0xc0\n");
        t.put("sys/class/drm/card1-DP-1/status", "connected\n");
        t.put(&format!("{gpu}/mem_info_vram_total"), "17163091968\n");
        t.put(&format!("{gpu}/mem_info_vram_used"), "1073741824\n");
        t.put(&format!("{gpu}/pp_dpm_sclk"), "S: 0Mhz *\n1: 500Mhz \n2: 2660Mhz \n");
        t.put(&format!("{gpu}/drm/card1/x"), "");
        t.put(&format!("{gpu}/drm/renderD128/x"), "");
        t.metrics(|_| {});
        let gh = format!("{gpu}/hwmon/hwmon7");
        for (n, label, crit, temp) in [(1, "edge", 100000, 41000), (2, "junction", 110000, 46000), (3, "mem", 100000, 43000)] {
            t.put(&format!("{gh}/temp{n}_label"), format!("{label}\n"));
            t.put(&format!("{gh}/temp{n}_crit"), format!("{crit}\n"));
            t.put(&format!("{gh}/temp{n}_input"), format!("{temp}\n"));
        }
        t.put(&format!("{gh}/pwm1"), "128\n");
        t.put(&format!("{gh}/power1_cap"), "281000000\n");
        t.put(&format!("{gh}/power1_average"), "21000000\n");
        t.put(&format!("{gh}/freq1_input"), "500000000\n");
        t.put(&format!("{gh}/freq2_input"), "96000000\n");
        t.put(&format!("{gh}/fan1_input"), "810\n");
        t.put(&format!("{gpu}/gpu_busy_percent"), "4\n");
        t.put(&format!("{gpu}/mem_busy_percent"), "1\n");
        t
    }

    fn app(&self, screen: u8) -> App {
        let root = self.root();
        let hw = discover(&root);
        let mut app = App::build(root, hw, 1024, screen, true, "°");
        app.prime();
        app
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn glyphs() -> Glyphs {
    Glyphs::new(true, true, None, None)
}

fn screen_text(app: &mut App, w: usize, h: usize, g: &Glyphs) -> Vec<String> {
    let mut c = Canvas::new(w, h);
    render(app, &mut c, g);
    (0..c.used).map(|y| c.row(y).iter().map(|cell| cell.ch).collect::<String>()).collect()
}

#[test]
fn discovery_finds_the_machine() {
    let t = Tree::new();
    let hw = discover(&t.root());
    assert_eq!((hw.host.as_str(), hw.os_name.as_str(), hw.kernel.as_str()), ("testhost", "Test OS 1.0", "7.0.0-test"));
    assert_eq!(hw.cpu_model, "Intel Core i9-10900K");
    assert_eq!((hw.ncpu, hw.cores.len()), (4, 2));
    assert_eq!((hw.cores[0].a, hw.cores[0].b, hw.cores[1].a, hw.cores[1].b), (0, Some(2), 1, Some(3)));
    assert!(hw.cores.iter().all(|c| c.temp.is_some()));
    assert_eq!((hw.pkg_max, hw.pkg_crit), (Some(82000), Some(100000)));
    assert!(hw.pkg_temp.is_some() && hw.pkg_throttle.is_some() && hw.liquid_temp.is_some() && hw.chipset.is_some());
    assert_eq!((hw.ram_temps.len(), hw.fans.len(), hw.disks.len()), (2, 3, 2));
    assert_eq!(hw.disks[0].temp_crit, Some(85000));
    assert!(hw.disks[1].temp.is_none());
    assert_eq!((hw.net_ifaces.clone(), hw.net_label.as_str()), (vec!["enp7s0".to_string()], "enp7s0"));
    assert_eq!(hw.net_shown, vec!["enp7s0".to_string()]);
    let gpu = hw.gpu.expect("the AMD card");
    assert_eq!(gpu.model, Some("AMD Radeon RX 6900 XT"));
    assert_eq!((gpu.name.as_str(), gpu.id.as_str(), gpu.sclk_max, gpu.vram_total_kb), ("Navi 21", "0x73bf", 2660, 16760832));
    assert_eq!((gpu.crit_edge, gpu.crit_hot, gpu.crit_mem), (Some(100000), Some(110000), Some(100000)));
    assert_eq!((gpu.render_node.as_str(), gpu.card_node.as_str()), ("/dev/dri/renderD128", "/dev/dri/card1"));
}

#[test]
fn an_empty_machine_does_not_panic() {
    let t = Tree { dir: std::env::temp_dir().join(format!("pcmon-rs-test-{}-empty", std::process::id())) };
    fs::create_dir_all(t.path()).unwrap();
    let mut app = t.app(2);
    app.tick();
    app.force_procs();
    assert!(app.hw.gpu.is_none() && app.hw.cores.is_empty());
    for (w, h) in [(100, 26), (80, 12), (20, 4), (1, 1), (240, 200)] {
        for screen in [1, 2] {
            app.screen = screen;
            let rows = screen_text(&mut app, w, h, &glyphs());
            assert!(rows.len() <= h);
        }
    }
    app.screen = 1;
    let text = screen_text(&mut app, 100, 30, &glyphs()).join("\n");
    assert!(
        text.contains("no AMD card found") && text.contains("pkg n/a") && text.contains("liquid n/a") && text.contains("fans n/a"),
        "{text}"
    );
}

#[test]
fn rest_reads_and_shows_values() {
    let t = Tree::new();
    let mut app = t.app(2);
    t.cpu_stat(150, 950); // 50 busy of 100 more ticks
    app.tick();
    let d = &app.d;
    assert_eq!(d.cpu_total, Some(50));
    assert_eq!(d.cpu, vec![50; 4]);
    assert_eq!((d.pkg_temp, d.khz_avg, d.liquid_temp, d.pump_rpm), (Some(40000), Some(3600000), Some(24700), Some(900)));
    assert_eq!(d.core_temp, vec![Some(38000), Some(39000)]);
    assert_eq!((d.psi_mem, d.psi_io, d.load, d.uptime_cs), (Some(0), Some(150), Some([10, 20, 30]), Some(500000)));
    assert_eq!(d.fans, vec![Some(801), Some(802), Some(803)]);
    assert_eq!((d.disk_temp.clone(), d.ram_temp, d.chipset_temp), (vec![Some(34000), None], Some((33000, 35000)), Some(33000)));
    assert_eq!(d.throttle_ms, Some(0));
    let g = &d.gpu;
    assert!(g.from_table);
    assert_eq!((g.edge, g.hot, g.mem, g.use_pct, g.power_w, g.cap_w), (Some(40000), Some(45000), Some(42000), 3, 20, 281));
    assert_eq!((g.fan_rpm, g.fan_pct, g.pcie, g.vram_used_kb), (Some(800), Some(50), Some((16, 80)), Some(1048576)));
    assert_eq!((app.alerts.all.level, app.alerts.gpu.level), (0, 0));
    assert_eq!(app.ram_pct(), Some(25));

    let text = screen_text(&mut app, 100, 26, &glyphs()).join("\n");
    for want in [
        "testhost",
        "pkg 40°C (limit 82)",
        "thermal throttle +0 ms/min",
        "fans 801/802/803 rpm",
        "chipset 33°C",
        "Intel Core i9-10900K ─ Test OS 1.0 ─ kernel 7.0.0-test",
        "IPv4 192.168.1.10 ",
        "AMD Radeon RX 6900 XT ─ Navi 21 (0x73bf)",
        "RAM 33-35°C (2 modules)",
        "I/O wait 1.50%",
        "junction 45°C",
        "fan 800 rpm (50%)",
        "PCIe 8 GT/s x16",
        "core clock idle",
        "20/281 W",
    ] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    app.screen = 1;
    let text = screen_text(&mut app, 80, 12, &glyphs()).join("\n");
    for want in
        ["pkg 40°C", "3.6 GHz", "15.3/61.0 GB", "1.0/16.0 GB", "NVMe 34°C", "liquid 24.7°C", "fans 801/802/803 · GPU 800 rpm", "STATUS  OK"]
    {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    assert!(!text.contains("swap"), "unused swap takes no room on the summary");
}

#[test]
fn model_names_and_addresses_on_the_details_only() {
    let t = Tree::new();
    let g = glyphs();
    let mut app = t.app(1);
    app.tick();
    // the summary neither shows nor reads them
    assert_eq!(app.d.ipv4, None);
    let text = screen_text(&mut app, 80, 12, &g).join("\n");
    assert!(!text.contains("IPv4") && !text.contains("i9-10900K") && !text.contains("Radeon"), "{text}");
    // the details read the addresses when they are shown, then with the very slow sensors
    app.set_screen(2);
    assert_eq!(app.d.ipv4, Some(vec![[192, 168, 1, 10]]), "only the interface on screen, not docker0 or lo");
    let net_row = |app: &mut App, w: usize| screen_text(app, w, 26, &g).into_iter().find(|r| r.contains(" NET ")).unwrap();
    assert!(net_row(&mut app, 100).contains("IPv4 192.168.1.10 "));
    t.addresses(&[("enp7s0", [10, 20, 30, 40], 8), ("docker0", [172, 17, 0, 1], 16)]);
    for _ in 0..crate::config::VSLOW_EVERY {
        app.tick();
    }
    assert!(net_row(&mut app, 100).contains("IPv4 10.20.30.40 "));
    // an interface without address, then tables that cannot be read or are rubbish
    t.addresses(&[("docker0", [172, 17, 0, 1], 16)]);
    app.set_screen(1);
    app.set_screen(2);
    assert!(net_row(&mut app, 100).contains("IPv4 none "));
    t.put("proc/net/route", b"\x1b[2J\xff\0\n\x1b[31m\tzz\t\x07\n".repeat(50));
    app.set_screen(1);
    app.set_screen(2);
    assert!(net_row(&mut app, 100).contains("IPv4 none "));
    t.remove("proc/net/fib_trie");
    app.set_screen(1);
    app.set_screen(2);
    assert!(net_row(&mut app, 100).contains("IPv4 n/a "));
    // a window too narrow for the address leaves it out whole
    t.addresses(&[("enp7s0", [192, 168, 100, 200], 24)]);
    app.set_screen(1);
    app.set_screen(2);
    assert!(net_row(&mut app, 100).contains("IPv4 192.168.100.200 "));
    let narrow = net_row(&mut app, 70);
    assert!(!narrow.contains("IPv4") && !narrow.contains("192"), "{narrow}");

    // two interfaces up, each with its address
    t.put("sys/class/net/wlan0/device/x", "");
    t.put("sys/class/net/wlan0/operstate", "up\n");
    t.addresses(&[("enp7s0", [192, 168, 1, 10], 24), ("wlan0", [192, 168, 2, 20], 24), ("docker0", [172, 17, 0, 1], 16)]);
    let mut app = t.app(2);
    let row = net_row(&mut app, 100);
    assert!(row.contains("enp7s0+wlan0") && row.contains("IPv4 192.168.1.10 · 192.168.2.20 "), "{row}");

    // a card that is not in the list keeps the name of its chip; a processor without name takes no room
    t.put("sys/class/drm/card1/device/revision", "0xff\n");
    t.put("proc/cpuinfo", "processor\t: 0\nBogoMIPS\t: 50.00\n");
    let mut app = t.app(2);
    let text = screen_text(&mut app, 100, 26, &g).join("\n");
    assert!(text.contains("─ gpu ─ Navi 21 (0x73bf) ─") && text.contains("─ system ─ Test OS 1.0 ─"), "{text}");
    assert!(!text.contains("Radeon"));
}

#[test]
fn frames_have_the_promised_sizes() {
    let t = Tree::new();
    let mut app = t.app(1);
    app.tick();
    app.force_procs();
    let g = glyphs();
    let rows = screen_text(&mut app, 80, 12, &g);
    assert_eq!(rows.len(), 12);
    assert!(rows.iter().all(|r| r.chars().count() == 80 && r.ends_with(['│', '╮', '┤', '╯'])), "{rows:#?}");
    app.screen = 2;
    // the fake machine has 2 cores on one row: 22 rows of fixed content and 4 process rows less 4 core rows
    let rows = screen_text(&mut app, 100, 26, &g);
    assert!(rows.iter().all(|r| r.chars().count() == 100 && r.ends_with(['│', '╮', '┤', '╯'])), "{rows:#?}");
    assert!(rows.len() <= 26);
    assert!(rows.last().unwrap().starts_with('╰'));
    // large windows: more rows are used, never more than the window has
    let tall = screen_text(&mut app, 159, 80, &g);
    assert!(tall.len() > rows.len() + 20 && tall.len() <= 80, "{}", tall.len());
    assert!(
        tall.iter().any(|r| r.contains("cpu load"))
            && tall.iter().any(|r| r.contains("disk write"))
            && tall.iter().any(|r| r.contains("COMMAND"))
    );
    // a window too short: the bottom line of the frame takes the last row
    let short = screen_text(&mut app, 100, 10, &g);
    assert_eq!(short.len(), 10);
    assert!(short[9].starts_with('╰'));
}

#[test]
fn fallbacks_for_plain_terminals() {
    let t = Tree::new();
    let mut app = t.app(2);
    app.tick();
    app.force_procs();
    // without UTF-8 everything on screen is ASCII
    let ascii = Glyphs::new(false, true, None, None);
    for screen in [1, 2] {
        app.screen = screen;
        let text = screen_text(&mut app, 159, 80, &ascii).join("\n");
        assert!(text.is_ascii(), "{text}");
        assert!(text.contains("+-") && text.contains('#'));
    }
    // block characters instead of Braille, and no graphs at all
    let blocks = Glyphs::new(true, true, Some("blocks"), None);
    let text = screen_text(&mut app, 159, 80, &blocks).join("\n");
    assert!(text.contains('▂') && !text.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)));
    let none = Glyphs::new(true, true, Some("none"), None);
    let text = screen_text(&mut app, 159, 80, &none).join("\n");
    assert!(!text.contains('▂') && !text.chars().any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)) && !text.contains("cpu load"));
    // NO_COLOR: the empty part of a bar differs in shape
    let plain = Glyphs::new(true, false, None, None);
    assert!(screen_text(&mut app, 100, 26, &plain).join("").contains('▭'));
}

#[test]
fn cpu_temperature_alerts() {
    let t = Tree::new();
    let mut app = t.app(1);
    app.tick();
    assert_eq!(app.alerts.all.level, 0);
    t.put("sys/class/hwmon/hwmon0/temp1_input", "83000\n");
    app.tick();
    assert_eq!(app.alerts.all.level, 3);
    assert_eq!(app.alerts.all.msg, "CPU pkg 83°C above the limit (82°C)");
    t.put("sys/class/hwmon/hwmon0/temp1_input", "96000\n");
    app.tick();
    assert_eq!(app.alerts.all.level, 4);
    assert!(screen_text(&mut app, 80, 12, &glyphs()).join("\n").contains("CPU pkg 96°C: close to critical (100°C)"));
    assert_eq!(app.alerts.peak_pkg, 96000);
}

#[test]
fn cpu_throttling_shows_at_the_next_read() {
    let t = Tree::new();
    let mut app = t.app(2);
    app.tick();
    assert_eq!(app.d.throttle_ms, Some(0));
    // core 1 was throttled for 250 ms
    t.put("sys/devices/system/cpu/cpu1/thermal_throttle/core_throttle_total_time_ms", "250\n");
    app.tick();
    assert_eq!(app.d.throttle_ms, Some(250));
    assert_eq!(app.alerts.all.level, 3);
    assert!(app.alerts.all.msg.starts_with("CPU thermal throttle: +250 ms in the last minute"));
    assert!(screen_text(&mut app, 100, 26, &glyphs()).join("\n").contains("thermal throttle +250 ms/min"));
    // a counter that cannot be read is "no change", not a jump
    t.put("sys/devices/system/cpu/cpu1/thermal_throttle/core_throttle_total_time_ms", "garbage\n");
    app.tick();
    assert_eq!(app.d.throttle_ms, Some(250));
    // without the kernel's counters the value is n/a, and no alert
    let t = Tree::new();
    t.remove("sys/devices/system/cpu/cpu0/thermal_throttle");
    let mut app = t.app(2);
    app.tick();
    assert_eq!(app.d.throttle_ms, None);
    assert!(screen_text(&mut app, 100, 26, &glyphs()).join("\n").contains("thermal throttle n/a"));
}

#[test]
fn gpu_alerts_from_the_metrics_table() {
    let t = Tree::new();
    let mut app = t.app(2);
    app.tick();
    // full load at the power limit: information
    let full = |b: &mut Vec<u8>| {
        b[16] = 99;
        b[22..24].copy_from_slice(&281u16.to_le_bytes());
        b[54..56].copy_from_slice(&2280u16.to_le_bytes());
        b[6] = 84;
        b[112] = 1;
    };
    t.metrics(full);
    app.tick();
    assert_eq!((app.alerts.gpu.level, app.alerts.gpu.msg.as_str()), (1, "GPU at power limit 281/281 W"));
    // thermal bit (junction) set: two samples are only counted, the third fires
    let throttled = |b: &mut Vec<u8>| {
        full(b);
        b[116] = 0x10;
    };
    t.metrics(throttled);
    app.tick();
    app.tick();
    assert_eq!((app.alerts.gpu.level, app.alerts.brief_throttles), (1, 2));
    app.tick();
    assert_eq!(app.alerts.gpu.level, 4);
    assert_eq!(app.alerts.gpu.msg, "GPU THERMAL THROTTLE (junction): 2280 MHz at 84°C");
    let text = screen_text(&mut app, 100, 26, &glyphs()).join("\n");
    assert!(
        text.contains("GPU THERMAL THROTTLE (junction)")
            && text.contains("brief throttles 2")
            && text.contains("GPU core min under load 2280 MHz"),
        "{text}"
    );
    // junction close to its critical limit
    let t = Tree::new();
    let mut app = t.app(1);
    t.metrics(|b| b[6] = 101);
    app.tick();
    assert_eq!((app.alerts.all.level, app.alerts.all.msg.as_str()), (4, "GPU junction 101°C: close to critical (110°C)"));
}

#[test]
fn a_wrong_metrics_table_falls_back_to_the_single_files() {
    let t = Tree::new();
    let mut app = t.app(2);
    for bad in [vec![0u8; 0], vec![1u8; 60], vec![0xffu8; 120], b"not a table at all, just text\n".to_vec()] {
        t.put("sys/class/drm/card1/device/gpu_metrics", bad);
        app.tick();
        let g = &app.d.gpu;
        assert!(!g.from_table);
        assert_eq!(
            (g.edge, g.hot, g.mem, g.use_pct, g.power_w, g.clk, g.mem_clk, g.fan_rpm),
            (Some(41000), Some(46000), Some(43000), 4, 21, 500, 96, Some(810))
        );
        assert_eq!(g.pcie, None);
    }
    assert!(screen_text(&mut app, 100, 26, &glyphs()).join("\n").contains("PCIe n/a"));
    // near the cap without the table: "at power limit" from 98%
    t.put("sys/class/drm/card1/device/hwmon/hwmon7/power1_average", "278000000\n");
    app.tick();
    assert_eq!(app.alerts.gpu.level, 1);
}

#[test]
fn nvme_alert_and_missing_sensors() {
    let t = Tree::new();
    let mut app = t.app(2);
    t.put("sys/class/nvme/nvme0/hwmon9/temp1_input", "81000\n");
    app.tick();
    assert_eq!((app.alerts.all.level, app.alerts.all.msg.as_str()), (4, "nvme0n1 81°C: close to critical (85°C)"));
    // sensors that vanish or hold rubbish become n/a; nothing panics
    // (emptied, not removed: an open file of a real disk outlives its name,
    // unlike the generated files of /proc and /sys)
    for f in [
        "sys/class/hwmon/hwmon0/temp1_input",
        "sys/class/hwmon/hwmon4/temp1_input",
        "sys/class/nvme/nvme0/hwmon9/temp1_input",
        "proc/meminfo",
        "proc/loadavg",
        "run/cpu_watts",
    ] {
        t.put(f, "");
    }
    t.put("sys/class/hwmon/hwmon3/fan2_input", "\x1b[31mfast\n");
    t.put("sys/class/hwmon/hwmon5/temp1_input", "");
    t.put("proc/pressure/io", "some avg10=\n");
    t.put("proc/uptime", "\n");
    t.put("sys/block/nvme0n1/stat", "1 2\n");
    t.put("proc/net/dev", "");
    t.put("proc/stat", "cpu  1 2\n");
    for _ in 0..6 {
        app.tick();
    }
    let d = &app.d;
    assert_eq!((d.pkg_temp, d.liquid_temp, d.mem, d.load, d.uptime_cs, d.psi_io), (None, None, None, None, None, None));
    assert_eq!(
        (d.fans.clone(), d.chipset_temp, d.disk_temp[0], d.disk_rate[0], d.net_rate, d.cpu_total),
        (vec![Some(801), None, Some(803)], None, None, None, None, None)
    );
    let text = screen_text(&mut app, 100, 26, &glyphs()).join("\n");
    for want in ["pkg n/a", "liquid n/a", "fans 801/n/a/803 rpm", "chipset n/a", "load n/a", "up n/a", "I/O wait n/a", "R n/a"] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
}

#[test]
fn processes_are_measured_between_two_reads() {
    let t = Tree::new();
    let root = t.root();
    let mut p = Procs::new(1024, 100, 4);
    p.update(&root, Some(1000), Some(500000));
    // first read: nothing is known yet about the use of processes that were already there
    assert!(!p.measured && p.by_cpu.is_empty());
    assert_eq!((p.map.len(), p.kept_open()), (2, 2));
    assert!(p.map.values().all(|x| x.pct10.is_none()));
    std::thread::sleep(std::time::Duration::from_millis(120));
    t.put("proc/100/stat", Tree::stat_line(100, "bash", 53, 100));
    // a process born 0.5 s ago with 20 ticks of CPU time, and one seen now for the first time but old
    t.proc(300, "young", 20, 500000 - 50);
    t.proc(400, "old", 9999, 7);
    p.update(&root, Some(1002), Some(500000));
    assert!(p.measured);
    let pct = |pid: u32| p.map[&pid].pct10;
    assert!(pct(100).is_some_and(|v| v > 0), "{:?}", pct(100));
    assert_eq!(pct(200), Some(0));
    assert_eq!(pct(400), None, "an old process seen for the first time waits for its second read");
    assert_eq!(pct(300), None, "older than the interval: its life average is not shown as current use");
    assert_eq!(p.by_cpu, vec![100]);
    assert_eq!(p.map[&200].name(15), "evil) R (");
    // the next read measures them all
    std::thread::sleep(std::time::Duration::from_millis(50));
    t.put("proc/400/stat", Tree::stat_line(400, "old", 10001, 7));
    p.update(&root, Some(1002), Some(500005));
    assert!(pct_of(&p, 400) > 0 && pct_of(&p, 300) == 0);
}

fn pct_of(p: &Procs, pid: u32) -> u32 {
    p.map[&pid].pct10.expect("measured")
}

#[test]
fn a_newborn_process_is_measured_over_its_own_life() {
    let t = Tree::new();
    let root = t.root();
    let mut p = Procs::new(1024, 100, 4);
    p.update(&root, Some(1000), Some(500000));
    std::thread::sleep(std::time::Duration::from_millis(400));
    // born 0.3 s ago (inside the interval) with 15 ticks: 150 ms of CPU in 300 ms of life
    t.proc(300, "young", 15, 500000 + 10);
    p.update(&root, Some(1001), Some(500040));
    assert_eq!(p.map[&300].pct10, Some(500));
}

#[test]
fn processes_that_end_are_forgotten_and_closed() {
    let t = Tree::new();
    let root = t.root();
    // with kept-open files: a read that fails drops the process and its descriptor
    let mut p = Procs::new(1024, 100, 4);
    p.update(&root, Some(1), Some(500000));
    assert_eq!((p.map.len(), p.kept_open()), (2, 2));
    t.put("proc/200/stat", "");
    p.update(&root, Some(1), Some(500000));
    assert_eq!((p.map.len(), p.kept_open()), (1, 1));
    assert!(p.map.contains_key(&100));

    // without room for descriptors every file is opened at each read, with the same results
    let t = Tree::new();
    let root = t.root();
    let mut p = Procs::new(0, 100, 4);
    p.update(&root, Some(1), Some(500000));
    assert_eq!((p.map.len(), p.kept_open()), (2, 0));
    std::thread::sleep(std::time::Duration::from_millis(60));
    t.put("proc/100/stat", Tree::stat_line(100, "bash", 60, 100));
    t.remove("proc/200");
    p.update(&root, Some(1), Some(500000));
    assert_eq!((p.map.len(), p.kept_open()), (1, 0));
    assert!(pct_of(&p, 100) > 0);
    // the pid is used again by another process: it starts from scratch
    t.put("proc/100/stat", Tree::stat_line(100, "other", 5000, 499000));
    p.update(&root, Some(2), Some(500000));
    assert_eq!(p.map[&100].pct10, None);
    assert_eq!(p.map[&100].name(15), "other");

    // a budget smaller than the number of processes: some kept, the others opened each time
    let t = Tree::new();
    for pid in 300..320 {
        t.proc(pid, "many", 1, 1);
    }
    let root = t.root();
    let mut p = Procs::new(5, 100, 4);
    p.update(&root, Some(1), Some(500000));
    assert_eq!((p.map.len(), p.kept_open()), (22, 5));
}

#[test]
fn hostile_process_text_never_reaches_the_screen() {
    let t = Tree::new();
    t.proc(300, "\x1b]0;pwned\x07\x1b[2J\x1b[999;999H", 1, 1);
    t.proc(301, "\u{9b}31m\u{feff}\u{202e}rtl", 1, 1);
    t.put("proc/301/cmdline", b"\x1b[41m\x1b[2J\x07\x08\x7f\xff\xfe\0\x9b0m\0".repeat(40));
    t.put("proc/sys/kernel/hostname", "host\x1b[2J\nsecond line\n");
    t.put("etc/os-release", "PRETTY_NAME=\"\x1b[5mBlink\x07 OS\"\n");
    t.put("proc/cpuinfo", b"model name\t: \x1b[2J\x1b]0;cpu\x07Fake\x9b31m(R) \xff\xfeChip CPU @ \x1b[999;999H\n");
    t.put("sys/class/drm/card1/device/revision", "\x1b[2J\n");
    let mut app = t.app(2);
    std::thread::sleep(std::time::Duration::from_millis(30));
    for pid in [100, 200, 300, 301] {
        let old = fs::read(t.path().join(format!("proc/{pid}/stat"))).unwrap();
        let st = parse::pid_stat(&old).unwrap();
        t.put(&format!("proc/{pid}/stat"), Tree::stat_line(pid, &String::from_utf8_lossy(st.comm), 500, st.start));
    }
    app.tick();
    app.force_procs();
    assert_eq!(app.procs.by_cpu.len(), 4);
    for screen in [1, 2] {
        app.screen = screen;
        let rows = screen_text(&mut app, 200, 60, &glyphs());
        let text = rows.join("\n");
        assert!(text.contains("0;pwned"), "the harmless part of the name is shown\n{text}");
        for ch in text.chars().filter(|&c| c != '\n') {
            assert!(!ch.is_control() && ch != '\u{9b}' && ch != '\u{202e}' && ch != '\u{feff}', "{ch:?} on screen");
        }
        assert!(rows.iter().all(|r| r.chars().count() == 200));
    }
    assert!(app.hw.host.starts_with("host") && !app.hw.host.contains('\x1b'));
    assert_eq!(app.hw.os_name, "5mBlink OS");
    assert_eq!(app.hw.cpu_model, "2J0cpuFake31m Chip");
    assert_eq!(app.hw.gpu.as_ref().unwrap().model, None);
    // the command line is cut at the fixed limit and cleaned
    let cmd = app.procs.cmdline(&app.root, 301).to_string();
    assert!(cmd.len() <= crate::config::CMDLINE_MAX && cmd.bytes().all(|b| (0x20..0x7f).contains(&b)), "{cmd:?}");
}

#[test]
fn stale_cpu_watts_are_not_shown() {
    // the service stopped writing long ago: the last value must not stay on screen
    let t = Tree::new();
    t.put("run/cpu_watts", "123 1000\n");
    let mut app = t.app(1);
    app.tick();
    assert_eq!(app.d.cpu_watts, None);
    assert!(screen_text(&mut app, 80, 12, &glyphs()).join("\n").contains("n/a W"));
    // a fresh measurement is averaged with the ones before it
    let t = Tree::new();
    let mut app = t.app(1);
    app.tick();
    assert_eq!(app.d.cpu_watts, Some(123));
    t.put("run/cpu_watts", "223 4102444801\n");
    app.tick();
    assert_eq!(app.d.cpu_watts, Some(173));
    t.put("run/cpu_watts", "not a number\n");
    app.tick();
    assert_eq!(app.d.cpu_watts, Some(173));
}

#[test]
fn gpu_processes_from_descriptors_and_from_kfd() {
    let t = Tree::new();
    // process 100 holds the card open twice with the same DRM client, and a file that is not the card
    let fd = t.path().join("proc/100/fd");
    fs::create_dir_all(&fd).unwrap();
    std::os::unix::fs::symlink("/dev/dri/renderD128", fd.join("5")).unwrap();
    std::os::unix::fs::symlink("/dev/dri/renderD128", fd.join("6")).unwrap();
    std::os::unix::fs::symlink("/dev/null", fd.join("7")).unwrap();
    let info =
        |ns: u64| format!("pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t13\ndrm-memory-vram:\t204800 KiB\ndrm-engine-gfx:\t{ns} ns\n");
    t.put("proc/100/fdinfo/5", info(1_000_000));
    t.put("proc/100/fdinfo/6", info(1_000_000));
    t.put("proc/100/fdinfo/7", "pos:\t0\nflags:\t02\n");
    // process 200 is a compute job seen through the kfd driver
    t.put("sys/class/kfd/kfd/proc/200/vram_4321", "8589934592\n");
    t.put("sys/class/kfd/kfd/proc/200/pasid", "32770\n");
    let mut app = t.app(2);
    app.tick();
    app.force_procs();
    let rows = &app.gprocs.rows;
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].pid, rows[0].kind, rows[0].vram_kb, rows[0].pct), (200, crate::gpuprocs::Kind::Compute, 8388608, None));
    assert_eq!((rows[1].pid, rows[1].kind, rows[1].vram_kb), (100, crate::gpuprocs::Kind::Graphics, 204800), "one client counted once");
    // the summary names the compute job holding most VRAM when nothing is busy
    let main = app.main_proc.as_ref().expect("the compute job");
    assert_eq!((main.name.as_str(), main.vram_kb), ("evil) R (", 8388608));
    // engine time between two reads becomes a percentage for graphics clients
    std::thread::sleep(std::time::Duration::from_millis(100));
    for fd in [5, 6] {
        t.put(&format!("proc/100/fdinfo/{fd}"), info(51_000_000));
    }
    app.force_procs();
    let pct = app.gprocs.rows[1].pct.expect("measured");
    assert!((20..=60).contains(&pct), "{pct}");
    let text = screen_text(&mut app, 100, 26, &glyphs()).join("\n");
    assert!(text.contains("compute") && text.contains("8.0 GB") && text.contains("graphics") && text.contains("200 MB"), "{text}");
    // the descriptor is closed: the process leaves the table
    for fd in [5, 6] {
        t.put(&format!("proc/100/fdinfo/{fd}"), "pos:\t0\n");
    }
    app.force_procs();
    assert_eq!(app.gprocs.rows.len(), 1);
}
