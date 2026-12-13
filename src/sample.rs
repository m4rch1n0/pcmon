//! Reads the sensors and keeps the current values. The fast read runs every
//! cycle, the slow ones every few cycles (see config).

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::config::{AVG_SAMPLES, THR_WINDOW_S};
use crate::io::{read_once, Root, Src};
use crate::parse::{self, CpuTimes, Mem};
use crate::sensors::Hw;

#[derive(Default, Clone)]
pub struct GpuData {
    /// values come from the gpu_metrics table (otherwise from single files,
    /// without the cause of the throttling)
    pub from_table: bool,
    /// millidegrees
    pub edge: Option<i64>,
    pub hot: Option<i64>,
    pub mem: Option<i64>,
    pub use_pct: u32,
    pub mem_activity: u32,
    pub power_w: u64,
    pub cap_w: u64,
    /// MHz; zero while the core clock idles
    pub clk: u64,
    pub mem_clk: u64,
    pub fan_rpm: Option<u64>,
    pub fan_pct: Option<u32>,
    /// (lanes, tenths of GT/s)
    pub pcie: Option<(u16, u16)>,
    pub thr_power: u8,
    pub thr_current: u8,
    pub thr_temp: u16,
    pub thr_other: u8,
    pub vram_used_kb: Option<u64>,
}

#[derive(Default)]
pub struct Data {
    /// seconds since the epoch, for the age of the watts measurement
    pub now_s: u64,
    pub dt_ms: u64,
    /// usage per thread, per cent; `cpu_total` is the whole machine
    pub cpu: Vec<u32>,
    pub cpu_total: Option<u32>,
    /// processes and threads created since boot
    pub forks: Option<u64>,
    /// kHz, mean of the last samples, per core and overall
    pub core_khz: Vec<u64>,
    pub khz_avg: Option<u64>,
    /// millidegrees
    pub core_temp: Vec<Option<i64>>,
    pub pkg_temp: Option<i64>,
    /// tenths of a watt, mean of the last measurements
    pub cpu_watts: Option<u64>,
    pub mem: Option<Mem>,
    /// hundredths of a per cent
    pub psi_mem: Option<u64>,
    pub psi_io: Option<u64>,
    /// bytes per second read and written, per disk
    pub disk_rate: Vec<Option<(u64, u64)>>,
    pub disk_temp: Vec<Option<i64>>,
    pub net_rate: Option<(u64, u64)>,
    pub gpu: GpuData,
    pub liquid_temp: Option<i64>,
    pub pump_rpm: Option<i64>,
    pub fans: Vec<Option<i64>>,
    pub load: Option<[u64; 3]>,
    /// hundredths of a second
    pub uptime_cs: Option<u64>,
    /// CPU thermal throttling in the last minute, ms; `None` = not offered
    pub throttle_ms: Option<u64>,
    pub ram_temp: Option<(i64, i64)>,
    pub chipset_temp: Option<i64>,
    /// IPv4 addresses of the interfaces shown; `None` = the tables could not be read
    pub ipv4: Option<Vec<[u8; 4]>>,
}

/// The driver's single files, used when the gpu_metrics table is not usable.
struct GpuFiles {
    temp: [Src; 3],
    busy: Src,
    mem_busy: Src,
    power: Src,
    freq: [Src; 2],
    fan: Src,
}

pub struct Sampler {
    buf: Vec<u8>,
    stat: Src,
    meminfo: Src,
    psi_mem: Src,
    psi_io: Src,
    loadavg: Src,
    uptime: Src,
    watts: Src,
    netdev: Src,
    /// read once in a while: opened each time, not kept
    fib_trie: String,
    route: String,
    prev_cpu: Vec<Option<CpuTimes>>,
    prev_t: Option<Instant>,
    khz_hist: Vec<[u64; AVG_SAMPLES]>,
    khz_n: usize,
    watts_hist: [u64; AVG_SAMPLES],
    watts_n: usize,
    watts_ts: u64,
    disk_prev: Vec<Option<(u64, u64)>>,
    net_prev: Option<(u64, u64)>,
    /// throttling counters, package first: THR_WINDOW_S slots each
    thr_hist: Vec<u64>,
    thr_last: Vec<u64>,
    thr_n: usize,
    gpu_files: Option<GpuFiles>,
}

/// Size of the read buffer: the largest file read whole.
const MAX_TABLE: usize = 65536;

fn epoch_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Sampler {
    pub fn new(root: &Root, hw: &Hw) -> Sampler {
        let p = |name: &str| Src::new(format!("{}/{name}", root.proc));
        let gpu_files = hw.gpu.as_ref().map(|g| {
            let h = |name: &str| Src::new(format!("{}/{name}", g.hwmon));
            GpuFiles {
                temp: [h("temp1_input"), h("temp2_input"), h("temp3_input")],
                busy: Src::new(format!("{}/gpu_busy_percent", g.dir)),
                mem_busy: Src::new(format!("{}/mem_busy_percent", g.dir)),
                power: h("power1_average"),
                freq: [h("freq1_input"), h("freq2_input")],
                fan: h("fan1_input"),
            }
        });
        Sampler {
            buf: vec![0; MAX_TABLE],
            stat: p("stat"),
            meminfo: p("meminfo"),
            psi_mem: p("pressure/memory"),
            psi_io: p("pressure/io"),
            loadavg: p("loadavg"),
            uptime: p("uptime"),
            watts: Src::new(root.watts.clone()),
            netdev: p("net/dev"),
            fib_trie: format!("{}/net/fib_trie", root.proc),
            route: format!("{}/net/route", root.proc),
            prev_cpu: vec![None; hw.ncpu + 1],
            prev_t: None,
            khz_hist: vec![[0; AVG_SAMPLES]; hw.cores.len()],
            khz_n: 0,
            watts_hist: [0; AVG_SAMPLES],
            watts_n: 0,
            watts_ts: 0,
            disk_prev: vec![None; hw.disks.len()],
            net_prev: None,
            thr_hist: vec![0; THR_WINDOW_S * (hw.cores.len() + 1)],
            thr_last: vec![0; hw.cores.len() + 1],
            thr_n: 0,
            gpu_files,
        }
    }

    pub fn new_data(hw: &Hw) -> Data {
        Data {
            cpu: vec![0; hw.ncpu],
            core_khz: vec![0; hw.cores.len()],
            core_temp: vec![None; hw.cores.len()],
            disk_rate: vec![None; hw.disks.len()],
            disk_temp: vec![None; hw.disks.len()],
            fans: vec![None; hw.fans.len()],
            dt_ms: 1000,
            ..Data::default()
        }
    }

    /// Forgets the samples kept for the moving averages (after a pause).
    pub fn reset_averages(&mut self) {
        self.khz_n = 0;
        self.khz_hist.iter_mut().for_each(|h| *h = [0; AVG_SAMPLES]);
        self.watts_n = 0;
        self.watts_hist = [0; AVG_SAMPLES];
    }

    /// The reads of every cycle. `detail` adds what only the details screen shows.
    pub fn fast(&mut self, hw: &mut Hw, d: &mut Data, detail: bool) {
        let now = Instant::now();
        d.now_s = epoch_s();
        d.dt_ms = self.prev_t.map_or(1000, |t| now.duration_since(t).as_millis().max(1) as u64);
        self.prev_t = Some(now);
        let dt = d.dt_ms;

        // CPU: usage per thread, from the difference between two reads of /proc/stat
        d.cpu_total = None;
        if let Some(text) = self.stat.read(&mut self.buf) {
            let (prev, cpu, total) = (&mut self.prev_cpu, &mut d.cpu, &mut d.cpu_total);
            let ncpu = cpu.len();
            d.forks = parse::proc_stat(text, |n, t| {
                let slot = n.unwrap_or(ncpu);
                if slot > ncpu {
                    return;
                }
                let pct = prev[slot].map_or(0, |p| {
                    let dt = t.total.saturating_sub(p.total);
                    let di = t.idle.saturating_sub(p.idle);
                    (dt.saturating_sub(di) * 100).checked_div(dt).map_or(0, |v| v.min(100) as u32)
                });
                prev[slot] = Some(t);
                match n {
                    Some(i) => cpu[i] = pct,
                    None => *total = Some(pct),
                }
            });
        } else {
            d.forks = None;
        }

        // Core frequency: the higher of its two threads (the idle one reports
        // an old value), then the mean of the last AVG_SAMPLES samples: the
        // instant value jumps between the minimum and the maximum.
        let k = self.khz_n % AVG_SAMPLES;
        self.khz_n += 1;
        let n = self.khz_n.min(AVG_SAMPLES) as u64;
        let mut sum = 0;
        for (i, core) in hw.cores.iter_mut().enumerate() {
            let a = core.freq_a.int().unwrap_or(0).max(0) as u64;
            let b = core.freq_b.as_mut().and_then(Src::int).unwrap_or(0).max(0) as u64;
            self.khz_hist[i][k] = a.max(b);
            d.core_khz[i] = self.khz_hist[i].iter().sum::<u64>() / n;
            sum += d.core_khz[i];
        }
        d.khz_avg = (!hw.cores.is_empty() && sum > 0).then(|| sum / hw.cores.len() as u64);
        if detail {
            self.core_temps(hw, d);
        }
        d.pkg_temp = hw.pkg_temp.as_mut().and_then(Src::int);

        // CPU power: each new measurement of the pcmon-rapl service enters the
        // mean of the last AVG_SAMPLES ones; after a gap the mean starts again.
        if let Some((w, ts)) = self.watts.read(&mut self.buf).and_then(parse::cpu_watts) {
            if ts != self.watts_ts {
                if ts.saturating_sub(self.watts_ts) > 3 {
                    self.watts_hist = [0; AVG_SAMPLES];
                    self.watts_n = 0;
                }
                self.watts_hist[self.watts_n % AVG_SAMPLES] = w;
                self.watts_n += 1;
                self.watts_ts = ts;
            }
        }
        let fresh = self.watts_n > 0 && d.now_s.saturating_sub(self.watts_ts) <= 3;
        d.cpu_watts = fresh.then(|| self.watts_hist.iter().sum::<u64>() / self.watts_n.min(AVG_SAMPLES) as u64);
        if !fresh {
            self.watts.reopen(); // the service may have started again with a new file
        }

        d.mem = self.meminfo.read(&mut self.buf).and_then(parse::meminfo);
        d.psi_mem = self.psi_mem.read(&mut self.buf).and_then(parse::pressure);
        d.psi_io = self.psi_io.read(&mut self.buf).and_then(parse::pressure);

        // disks: 512-byte sectors read and written
        for (i, disk) in hw.disks.iter_mut().enumerate() {
            let cur = disk.stat.read(&mut self.buf).and_then(parse::disk_stat);
            d.disk_rate[i] = match (cur, self.disk_prev[i]) {
                (Some((r, w)), Some((pr, pw))) => Some((r.saturating_sub(pr) * 512_000 / dt, w.saturating_sub(pw) * 512_000 / dt)),
                (Some(_), None) => Some((0, 0)),
                _ => None,
            };
            self.disk_prev[i] = cur;
        }

        // network: bytes received and sent, summed over the chosen interfaces
        let cur = self.netdev.read(&mut self.buf).and_then(|t| parse::net_dev(t, &hw.net_ifaces));
        d.net_rate = match (cur, self.net_prev) {
            (Some((rx, tx)), Some((prx, ptx))) => Some((rx.saturating_sub(prx) * 1000 / dt, tx.saturating_sub(ptx) * 1000 / dt)),
            (Some(_), None) => Some((0, 0)),
            _ => None,
        };
        self.net_prev = cur;

        self.gpu(hw, d, detail);

        d.liquid_temp = hw.liquid_temp.as_mut().and_then(Src::int);
        d.pump_rpm = hw.pump.as_mut().and_then(Src::int);
        d.load = self.loadavg.read(&mut self.buf).and_then(parse::loadavg);
        d.uptime_cs = self.uptime.read(&mut self.buf).and_then(parse::uptime);

        // CPU thermal throttling: accumulated milliseconds, over a one-minute
        // window. The highest increase among the package and the cores.
        if let Some(pkg) = hw.pkg_throttle.as_mut() {
            let width = hw.cores.len() + 1;
            let slot = self.thr_n % THR_WINDOW_S;
            let base_slot = if self.thr_n >= THR_WINDOW_S { slot } else { 0 };
            let mut max = 0;
            for c in 0..width {
                let read = if c == 0 { pkg.int() } else { hw.cores[c - 1].throttle.int() };
                // a failed read counts as "no change"
                let v = read.map_or(self.thr_last[c], |v| v.max(0) as u64);
                self.thr_last[c] = v;
                let base = if self.thr_n == 0 { v } else { self.thr_hist[base_slot * width + c] };
                max = max.max(v.saturating_sub(base));
                self.thr_hist[slot * width + c] = v;
            }
            self.thr_n += 1;
            d.throttle_ms = Some(max);
        } else {
            d.throttle_ms = None;
        }
    }

    /// Temperature of each core. Every read wakes that core up, so they are
    /// read only while the details screen is shown.
    pub fn core_temps(&mut self, hw: &mut Hw, d: &mut Data) {
        for (i, core) in hw.cores.iter_mut().enumerate() {
            d.core_temp[i] = core.temp.as_mut().and_then(Src::int);
        }
    }

    fn gpu(&mut self, hw: &mut Hw, d: &mut Data, detail: bool) {
        let (Some(gpu), Some(files)) = (hw.gpu.as_mut(), self.gpu_files.as_mut()) else {
            return;
        };
        let g = &mut d.gpu;
        match gpu.metrics.read(&mut self.buf).and_then(parse::gpu_metrics) {
            Some(m) => {
                let milli = |t: Option<u16>| t.map(|v| i64::from(v) * 1000);
                g.from_table = true;
                (g.edge, g.hot, g.mem) = (milli(m.edge), milli(m.hot), milli(m.mem));
                g.use_pct = u32::from(m.activity);
                g.mem_activity = u32::from(m.mem_activity);
                g.power_w = u64::from(m.power);
                g.clk = u64::from(m.core_clk);
                g.mem_clk = u64::from(m.mem_clk);
                g.fan_rpm = Some(u64::from(m.fan));
                g.pcie = Some((m.pcie_width, m.pcie_speed));
                (g.thr_power, g.thr_current, g.thr_temp, g.thr_other) = (m.thr_power, m.thr_current, m.thr_temp, m.thr_other);
            }
            None => {
                let pos = |s: &mut Src| s.int().map(|v| v.max(0) as u64);
                g.from_table = false;
                g.edge = files.temp[0].int();
                g.hot = files.temp[1].int();
                g.mem = files.temp[2].int();
                g.use_pct = pos(&mut files.busy).unwrap_or(0).min(100) as u32;
                g.mem_activity = pos(&mut files.mem_busy).unwrap_or(0).min(100) as u32;
                g.power_w = pos(&mut files.power).unwrap_or(0) / 1_000_000;
                g.clk = pos(&mut files.freq[0]).unwrap_or(0) / 1_000_000;
                g.mem_clk = pos(&mut files.freq[1]).unwrap_or(0) / 1_000_000;
                g.fan_rpm = pos(&mut files.fan);
                g.pcie = None;
                (g.thr_power, g.thr_current, g.thr_temp, g.thr_other) = (0, 0, 0, 0);
            }
        }
        g.vram_used_kb = gpu.vram_used.int().map(|v| v.max(0) as u64 / 1024);
        if detail {
            g.fan_pct = gpu.pwm.int().map(|v| (v.clamp(0, 255) * 100 / 255) as u32);
        }
    }

    /// Slow sensors. The case fans cost about 2 ms per read of the chip, the
    /// NVMe read queries the disk, the RAM modules answer over a slow bus.
    pub fn slow(&mut self, hw: &mut Hw, d: &mut Data, detail: bool) {
        for (i, fan) in hw.fans.iter_mut().enumerate() {
            d.fans[i] = fan.int();
        }
        for (i, disk) in hw.disks.iter_mut().enumerate() {
            d.disk_temp[i] = disk.temp.as_mut().and_then(Src::int);
        }
        if detail {
            self.slow_detail(hw, d);
        }
    }

    /// Slow sensors that only the details screen shows.
    pub fn slow_detail(&mut self, hw: &mut Hw, d: &mut Data) {
        d.ram_temp = None;
        for src in hw.ram_temps.iter_mut() {
            if let Some(t) = src.int() {
                d.ram_temp = Some(d.ram_temp.map_or((t, t), |(lo, hi)| (lo.min(t), hi.max(t))));
            }
        }
        d.chipset_temp = hw.chipset.as_mut().and_then(Src::int);
        if let Some(gpu) = hw.gpu.as_mut() {
            d.gpu.fan_pct = gpu.pwm.int().map(|v| (v.clamp(0, 255) * 100 / 255) as u32);
        }
    }

    /// The power cap of the GPU changes only when the user changes it, the
    /// addresses (shown only on the details screen) when the network does.
    pub fn very_slow(&mut self, hw: &mut Hw, d: &mut Data, detail: bool) {
        if let Some(gpu) = hw.gpu.as_mut() {
            if let Some(cap) = gpu.power_cap.int() {
                d.gpu.cap_w = cap.max(0) as u64 / 1_000_000;
            }
        }
        if detail {
            self.addresses(hw, d);
        }
    }

    /// IPv4 addresses of the interfaces shown, at most two. They come from
    /// two tables the kernel offers as files: the local addresses and, to
    /// tell which interface has each, the directly connected networks.
    pub fn addresses(&mut self, hw: &Hw, d: &mut Data) {
        d.ipv4 = None;
        // a table that fills the buffer may be cut short: better n/a than a wrong answer
        let Some(local) = read_once(&self.fib_trie, &mut self.buf).filter(|t| t.len() < MAX_TABLE).map(parse::local_ipv4) else {
            return;
        };
        let Some(route) = read_once(&self.route, &mut self.buf).filter(|t| t.len() < MAX_TABLE) else {
            return;
        };
        let shown = |a: &[u8; 4]| parse::route_iface(route, *a).is_some_and(|i| hw.net_shown.iter().any(|s| s.as_bytes() == i));
        d.ipv4 = Some(local.into_iter().filter(shown).take(2).collect());
    }
}
