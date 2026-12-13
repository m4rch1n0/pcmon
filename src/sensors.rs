//! Finds, once at startup, the files this machine offers: CPU threads and
//! cores, temperature sensors, fans, disks, network interfaces, the AMD card.

use std::collections::BTreeMap;
use std::fs;

use crate::config::{DISKS, FAN_HWMON, LIQUID_HWMON, NET_IFACES};
use crate::io::{read_int, read_line, read_once, Root, Src};
use crate::parse;

pub struct Core {
    /// core_id of the kernel, shown as "C<id>"
    pub id: u32,
    /// thread numbers as in /proc/stat; a core without SMT has only `a`
    pub a: usize,
    pub b: Option<usize>,
    pub freq_a: Src,
    pub freq_b: Option<Src>,
    pub throttle: Src,
    pub temp: Option<Src>,
}

pub struct Disk {
    pub name: String,
    pub stat: Src,
    pub temp: Option<Src>,
    pub temp_crit: Option<i64>,
}

pub struct Gpu {
    pub dir: String,
    pub hwmon: String,
    /// device nodes of the card, as the links in /proc/<pid>/fd name them
    pub render_node: String,
    pub card_node: String,
    /// name of the chip
    pub name: String,
    pub id: String,
    /// commercial name of the card, when the list in config has it
    pub model: Option<&'static str>,
    pub vram_total_kb: u64,
    pub sclk_max: u64,
    /// critical limits in millidegrees
    pub crit_edge: Option<i64>,
    pub crit_hot: Option<i64>,
    pub crit_mem: Option<i64>,
    pub metrics: Src,
    pub vram_used: Src,
    pub pwm: Src,
    pub power_cap: Src,
}

pub struct Hw {
    pub host: String,
    pub os_name: String,
    pub kernel: String,
    /// empty when /proc/cpuinfo does not name the processor
    pub cpu_model: String,
    pub ncpu: usize,
    pub cores: Vec<Core>,
    pub pkg_temp: Option<Src>,
    pub pkg_max: Option<i64>,
    pub pkg_crit: Option<i64>,
    pub pkg_throttle: Option<Src>,
    pub liquid_temp: Option<Src>,
    pub pump: Option<Src>,
    pub chipset: Option<Src>,
    pub ram_temps: Vec<Src>,
    pub fans: Vec<Src>,
    pub disks: Vec<Disk>,
    pub net_ifaces: Vec<String>,
    /// the interfaces named on screen: the ones that are up, or all of them
    pub net_shown: Vec<String>,
    pub net_label: String,
    pub gpu: Option<Gpu>,
}

impl Hw {
    /// How many sensor files can stay open at the same time (see `io::Src`):
    /// the descriptors the process table must leave free.
    pub fn open_files(&self) -> u64 {
        let per_core = 4; // two clocks, throttling counter, temperature
        let gpu = if self.gpu.is_some() { 13 } else { 0 };
        (self.cores.len() * per_core + self.ram_temps.len() + self.fans.len() + self.disks.len() * 2 + gpu + 16) as u64
    }
}

/// Names in a directory, sorted (so that the order of fans and sensors does
/// not change from one start to the next).
fn list(dir: &str) -> Vec<String> {
    let mut v: Vec<String> =
        fs::read_dir(dir).map(|rd| rd.flatten().filter_map(|e| e.file_name().into_string().ok()).collect()).unwrap_or_default();
    v.sort_by(|a, b| (a.len(), a.as_str()).cmp(&(b.len(), b.as_str())));
    v
}

fn exists(path: &str) -> bool {
    fs::metadata(path).is_ok()
}

fn src_if(path: String) -> Option<Src> {
    exists(&path).then(|| Src::new(path))
}

pub fn discover(root: &Root) -> Hw {
    let sys = &root.sys;
    let mut hw = Hw {
        host: read_line(&format!("{}/sys/kernel/hostname", root.proc)).map_or_else(|| "host".into(), |h| parse::clean(&h, 32)),
        os_name: {
            let mut buf = [0u8; 4096];
            read_once(&root.os_release, &mut buf).and_then(parse::os_release).unwrap_or_default()
        },
        kernel: read_line(&format!("{}/sys/kernel/osrelease", root.proc)).map(|k| parse::clean(&k, 40)).unwrap_or_default(),
        cpu_model: {
            // the name is in the first lines; the file goes on for every thread
            let mut buf = [0u8; 2048];
            read_once(&format!("{}/cpuinfo", root.proc), &mut buf).and_then(parse::cpu_model).unwrap_or_default()
        },
        ncpu: 0,
        cores: Vec::new(),
        pkg_temp: None,
        pkg_max: None,
        pkg_crit: None,
        pkg_throttle: None,
        liquid_temp: None,
        pump: None,
        chipset: None,
        ram_temps: Vec::new(),
        fans: Vec::new(),
        disks: Vec::new(),
        net_ifaces: Vec::new(),
        net_shown: Vec::new(),
        net_label: String::new(),
        gpu: None,
    };

    // hwmon devices, by name
    let mut coretemp = None;
    for h in list(&format!("{sys}/class/hwmon")) {
        let dir = format!("{sys}/class/hwmon/{h}");
        let Some(name) = read_line(&format!("{dir}/name")) else {
            continue;
        };
        if name == "coretemp" {
            coretemp = Some(dir);
        } else if name == "jc42" {
            hw.ram_temps.push(Src::new(format!("{dir}/temp1_input")));
        } else if name.starts_with("pch_") {
            hw.chipset = Some(Src::new(format!("{dir}/temp1_input")));
        } else if name.starts_with(FAN_HWMON) {
            for f in list(&dir) {
                if f.starts_with("fan") && f.ends_with("_input") {
                    hw.fans.push(Src::new(format!("{dir}/{f}")));
                }
            }
        } else if LIQUID_HWMON.contains(&name.as_str()) {
            hw.liquid_temp = Some(Src::new(format!("{dir}/temp1_input")));
            hw.pump = Some(Src::new(format!("{dir}/fan1_input")));
        }
    }

    // CPU threads, grouped by core
    let cpu_dir = format!("{sys}/devices/system/cpu");
    let mut index_of: BTreeMap<u32, usize> = BTreeMap::new();
    let mut n = 0;
    while exists(&format!("{cpu_dir}/cpu{n}")) {
        let d = format!("{cpu_dir}/cpu{n}");
        if let Some(id) = read_int(&format!("{d}/topology/core_id")).and_then(|v| u32::try_from(v).ok()) {
            let freq = Src::new(format!("{d}/cpufreq/scaling_cur_freq"));
            match index_of.get(&id) {
                Some(&i) => {
                    if hw.cores[i].b.is_none() {
                        hw.cores[i].b = Some(n);
                        hw.cores[i].freq_b = Some(freq);
                    }
                }
                None => {
                    index_of.insert(id, hw.cores.len());
                    hw.cores.push(Core {
                        id,
                        a: n,
                        b: None,
                        freq_a: freq,
                        freq_b: None,
                        throttle: Src::new(format!("{d}/thermal_throttle/core_throttle_total_time_ms")),
                        temp: None,
                    });
                }
            }
        }
        n += 1;
    }
    hw.ncpu = n;
    hw.pkg_throttle = src_if(format!("{cpu_dir}/cpu0/thermal_throttle/package_throttle_total_time_ms"));

    // temperatures: the coretemp label "Core N" matches the core_id
    if let Some(dir) = coretemp {
        for f in list(&dir) {
            let Some(base) = f.strip_suffix("_label") else {
                continue;
            };
            let Some(label) = read_line(&format!("{dir}/{f}")) else {
                continue;
            };
            let input = format!("{dir}/{base}_input");
            if label.starts_with("Package") {
                hw.pkg_temp = Some(Src::new(input));
                hw.pkg_max = read_int(&format!("{dir}/{base}_max"));
                hw.pkg_crit = read_int(&format!("{dir}/{base}_crit"));
            } else if let Some(id) = label.strip_prefix("Core ").and_then(|s| s.parse::<u32>().ok()) {
                if let Some(&i) = index_of.get(&id) {
                    hw.cores[i].temp = Some(Src::new(input));
                }
            }
        }
    }

    // disks: only the ones that exist are kept
    for &d in DISKS {
        if !exists(&format!("{sys}/block/{d}")) {
            continue;
        }
        let mut disk = Disk { name: d.to_string(), stat: Src::new(format!("{sys}/block/{d}/stat")), temp: None, temp_crit: None };
        if d.starts_with("nvme") {
            // controller of "nvme0n1" is "nvme0"
            let ctrl = d.rfind('n').filter(|&p| p > 4).map_or(d, |p| &d[..p]);
            let cdir = format!("{sys}/class/nvme/{ctrl}");
            for h in list(&cdir).into_iter().filter(|h| h.starts_with("hwmon")) {
                disk.temp = Some(Src::new(format!("{cdir}/{h}/temp1_input")));
                disk.temp_crit = read_int(&format!("{cdir}/{h}/temp1_crit"));
            }
        }
        hw.disks.push(disk);
    }

    // network: unless configured, the interfaces backed by a real device
    hw.net_ifaces = if NET_IFACES.is_empty() {
        list(&format!("{sys}/class/net")).into_iter().filter(|i| exists(&format!("{sys}/class/net/{i}/device"))).collect()
    } else {
        NET_IFACES.iter().map(|s| s.to_string()).collect()
    };
    hw.net_ifaces.sort();
    let up: Vec<&String> =
        hw.net_ifaces.iter().filter(|i| read_line(&format!("{sys}/class/net/{i}/operstate")).as_deref() == Some("up")).collect();
    hw.net_shown = if up.is_empty() { hw.net_ifaces.clone() } else { up.into_iter().cloned().collect() };
    hw.net_label = parse::clean(&hw.net_shown.join("+"), 40);

    hw.gpu = find_gpu(root);
    hw
}

fn find_gpu(root: &Root) -> Option<Gpu> {
    let drm = format!("{}/class/drm", root.sys);
    // entries with a dash are the video outputs
    let card = list(&drm)
        .into_iter()
        .filter(|c| c.starts_with("card") && !c.contains('-') && c[4..].bytes().all(|b| b.is_ascii_digit()) && c.len() > 4)
        .find(|c| read_line(&format!("{drm}/{c}/device/vendor")).as_deref() == Some("0x1002"))?;
    let dir = format!("{drm}/{card}/device");
    let hwmon =
        list(&format!("{dir}/hwmon")).into_iter().rfind(|h| h.starts_with("hwmon")).map(|h| format!("{dir}/hwmon/{h}")).unwrap_or_default();
    let nodes = list(&format!("{dir}/drm"));
    let node = |prefix: &str| {
        nodes.iter().rev().find(|n| n.starts_with(prefix)).map(|n| format!("/dev/dri/{}", parse::clean(n, 24))).unwrap_or_default()
    };
    let id = read_line(&format!("{dir}/device")).map(|s| parse::clean(&s, 12)).unwrap_or_default();
    let name = if id.starts_with("0x73a") || id.starts_with("0x73b") { "Navi 21" } else { "AMD" };
    let model = read_line(&format!("{dir}/revision")).and_then(|rev| parse::gpu_model(&id, &rev));
    let mut gpu = Gpu {
        render_node: node("renderD"),
        card_node: node("card"),
        name: name.to_string(),
        model,
        id,
        vram_total_kb: read_int(&format!("{dir}/mem_info_vram_total")).map_or(0, |v| v.max(0) as u64 / 1024),
        sclk_max: {
            let mut buf = [0u8; 1024];
            read_once(&format!("{dir}/pp_dpm_sclk"), &mut buf).map_or(0, parse::sclk_max)
        },
        crit_edge: None,
        crit_hot: None,
        crit_mem: None,
        metrics: Src::new(format!("{dir}/gpu_metrics")),
        vram_used: Src::new(format!("{dir}/mem_info_vram_used")),
        pwm: Src::new(format!("{hwmon}/pwm1")),
        power_cap: Src::new(format!("{hwmon}/power1_cap")),
        dir,
        hwmon,
    };
    for f in list(&gpu.hwmon) {
        let Some(base) = f.strip_suffix("_label") else {
            continue;
        };
        if !base.starts_with("temp") {
            continue;
        }
        let crit = read_int(&format!("{}/{base}_crit", gpu.hwmon));
        match read_line(&format!("{}/{f}", gpu.hwmon)).as_deref() {
            Some("edge") => gpu.crit_edge = crit,
            Some("junction") => gpu.crit_hot = crit,
            Some("mem") => gpu.crit_mem = crit,
            _ => {}
        }
    }
    Some(gpu)
}
