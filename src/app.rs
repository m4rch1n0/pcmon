//! The state of the monitor and what happens at each cycle.

use crate::alerts::{Alerts, GpuIn, Input};
use crate::config::*;
use crate::gpuprocs::GpuProcs;
use crate::history::History;
use crate::io::Root;
use crate::parse;
use crate::procs::Procs;
use crate::sample::{Data, Sampler};
use crate::sensors::{self, Hw};
use crate::sys;

/// One row of a process table, ready to be drawn.
pub struct ProcRow {
    pub pid: u32,
    pub user: String,
    pub name: String,
    pub pct10: Option<u32>,
    pub hist: [u8; PROC_HIST],
    pub hist_len: usize,
    pub threads: u32,
    pub rss_kb: u64,
    pub cmd: String,
}

/// The process named on the summary.
pub struct MainProc {
    pub name: String,
    pub pct10: u32,
    pub rss_kb: u64,
    pub vram_kb: u64,
}

pub struct App {
    pub root: Root,
    pub hw: Hw,
    pub d: Data,
    pub hist: History,
    pub procs: Procs,
    pub gprocs: GpuProcs,
    pub alerts: Alerts,
    sampler: Sampler,
    /// 1 = summary, 2 = details
    pub screen: u8,
    pub paused: bool,
    /// printing one screen and exiting: no key hint on the frame
    pub once: bool,
    pub main_proc: Option<MainProc>,
    pub cpu_rows: Vec<ProcRow>,
    pub ram_rows: Vec<ProcRow>,
    rows_key: (u64, usize, usize, bool),
    tick: u64,
    proc_due: u64,
    own_uid: u32,
    own_name: String,
    deg: &'static str,
}

impl App {
    pub fn new(root: Root, screen: u8, once: bool, deg: &'static str) -> App {
        let hw = sensors::discover(&root);
        // Room for one open stat file per process, if the hard limit allows.
        // Whatever the limit ends up being, the table keeps open only what
        // fits beside the sensor files; the rest is opened at each read.
        let reserve = hw.open_files() + FD_RESERVE;
        let nofile = sys::raise_nofile(KEEP_OPEN_MAX + reserve);
        App::build(root, hw, nofile.saturating_sub(reserve), screen, once, deg)
    }

    /// `keep_open`: how many process stat files may stay open.
    pub fn build(root: Root, hw: Hw, keep_open: u64, screen: u8, once: bool, deg: &'static str) -> App {
        // the user's own name comes from the environment: /etc/passwd is not read
        let own_name = std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).map(|n| parse::clean(&n, 8)).unwrap_or_default();
        App {
            d: Sampler::new_data(&hw),
            hist: History::new(hw.cores.len()),
            procs: Procs::new(keep_open, sys::clock_ticks(), sys::page_kb()),
            gprocs: GpuProcs::new(),
            alerts: Alerts::new(),
            sampler: Sampler::new(&root, &hw),
            screen,
            paused: false,
            once,
            main_proc: None,
            cpu_rows: Vec::new(),
            ram_rows: Vec::new(),
            rows_key: (0, 0, 0, false),
            tick: 0,
            proc_due: 1,
            own_uid: sys::uid(),
            own_name,
            deg,
            root,
            hw,
        }
    }

    fn detail(&self) -> bool {
        self.screen == 2
    }

    /// First read: sets the starting values of every counter.
    pub fn prime(&mut self) {
        let detail = self.detail();
        self.sampler.fast(&mut self.hw, &mut self.d, detail);
        self.sampler.very_slow(&mut self.hw, &mut self.d, detail);
        self.procs.restart();
        self.procs.update(&self.root, self.d.forks, self.d.uptime_cs);
    }

    /// One cycle: read, record, judge.
    pub fn tick(&mut self) {
        let detail = self.detail();
        self.sampler.fast(&mut self.hw, &mut self.d, detail);
        self.push_history();
        if self.tick.is_multiple_of(SLOW_EVERY) {
            self.sampler.slow(&mut self.hw, &mut self.d, detail);
        }
        if self.tick.is_multiple_of(VSLOW_EVERY) && self.tick > 0 {
            self.sampler.very_slow(&mut self.hw, &mut self.d, detail);
        }
        if self.tick >= self.proc_due {
            self.proc_due = self.tick + PROC_EVERY;
            self.update_procs(self.tick % VSLOW_EVERY < PROC_EVERY);
        }
        self.evaluate();
        self.tick += 1;
    }

    /// The process update, forced now (used when printing one screen).
    pub fn force_procs(&mut self) {
        self.update_procs(true);
    }

    fn update_procs(&mut self, full_gpu_scan: bool) {
        self.procs.update(&self.root, self.d.forks, self.d.uptime_cs);
        if self.hw.gpu.is_some() {
            self.gprocs.read_compute(&self.root);
        }
        if self.detail() {
            self.update_gpu_procs(full_gpu_scan);
        }
        self.pick_main_proc();
    }

    fn update_gpu_procs(&mut self, full: bool) {
        let Some(gpu) = self.hw.gpu.as_ref() else {
            return;
        };
        self.gprocs.scan(&self.root, gpu, &mut self.procs, self.d.uptime_cs, full);
        self.gprocs.update(&self.root, &self.procs);
    }

    /// The process named on the summary: the busiest one when it uses at
    /// least TOP_MIN_CPU % of one core, otherwise the compute process holding
    /// most VRAM, otherwise none.
    fn pick_main_proc(&mut self) {
        let vram_of = |pid: u32| self.gprocs.compute.iter().find(|c| c.0 == pid).map_or(0, |c| c.1);
        let busiest = self.procs.by_cpu.first().copied().filter(|pid| self.procs.map[pid].pct10.unwrap_or(0) >= TOP_MIN_CPU * 10);
        let holder = || self.gprocs.compute.iter().filter(|c| c.1 > 0).max_by_key(|c| (c.1, std::cmp::Reverse(c.0))).map(|c| c.0);
        self.main_proc = busiest.or_else(holder).and_then(|pid| {
            let p = self.procs.map.get(&pid)?;
            Some(MainProc { name: p.name(15), pct10: p.pct10.unwrap_or(0), rss_kb: p.rss_kb, vram_kb: vram_of(pid) })
        });
    }

    fn push_history(&mut self) {
        let (ram, vram) = (self.ram_pct().unwrap_or(0), self.vram_pct().unwrap_or(0));
        let d = &self.d;
        let h = &mut self.hist;
        h.cpu.push(d.cpu_total.unwrap_or(0));
        h.ram.push(ram);
        h.gpu.push(d.gpu.use_pct);
        h.vram.push(vram);
        for (i, core) in self.hw.cores.iter().enumerate() {
            let a = d.cpu.get(core.a).copied().unwrap_or(0);
            let b = core.b.and_then(|b| d.cpu.get(b).copied()).unwrap_or(0);
            h.cores[i].push(a.max(b));
        }
        let deg = |t: Option<i64>| (t.unwrap_or(0) / 1000).clamp(0, 1000) as u32;
        h.pkg_temp.push(deg(d.pkg_temp));
        h.gpu_temp.push(deg(d.gpu.hot));
        h.cpu_watts.push(d.cpu_watts.unwrap_or(0).min(100_000) as u32);
        h.gpu_watts.push(d.gpu.power_w.min(100_000) as u32);
        let cap = |v: u64| v.min(u64::from(u32::MAX)) as u32;
        let (rx, tx) = d.net_rate.unwrap_or((0, 0));
        h.net_rx.push(cap(rx));
        h.net_tx.push(cap(tx));
        let (r, w) = d.disk_rate.iter().flatten().fold((0u64, 0u64), |a, &(r, w)| (a.0 + r, a.1 + w));
        h.disk_r.push(cap(r));
        h.disk_w.push(cap(w));
    }

    pub fn ram_pct(&self) -> Option<u32> {
        self.d.mem.map(|m| ((m.total - m.avail) * 100 / m.total) as u32)
    }

    pub fn vram_pct(&self) -> Option<u32> {
        let total = self.hw.gpu.as_ref()?.vram_total_kb;
        let used = self.d.gpu.vram_used_kb?;
        (total > 0).then(|| (used * 100 / total).min(100) as u32)
    }

    fn evaluate(&mut self) {
        let d = &self.d;
        let gpu = self.hw.gpu.as_ref().map(|g| GpuIn {
            from_table: d.gpu.from_table,
            use_pct: d.gpu.use_pct,
            clk: d.gpu.clk,
            power_w: d.gpu.power_w,
            cap_w: d.gpu.cap_w,
            sclk_max: g.sclk_max,
            thr_power: d.gpu.thr_power,
            thr_current: d.gpu.thr_current,
            thr_temp: d.gpu.thr_temp,
            thr_other: d.gpu.thr_other,
            hot: d.gpu.hot,
            mem: d.gpu.mem,
            edge: d.gpu.edge,
            crit_hot: g.crit_hot,
            crit_mem: g.crit_mem,
            crit_edge: g.crit_edge,
        });
        let disks = self.hw.disks.iter().zip(&d.disk_temp).map(|(disk, &t)| (disk.name.as_str(), t, disk.temp_crit)).collect();
        let input = Input {
            now_s: d.now_s,
            pkg_temp: d.pkg_temp,
            pkg_max: self.hw.pkg_max,
            pkg_crit: self.hw.pkg_crit,
            throttle_ms: d.throttle_ms.unwrap_or(0),
            gpu,
            disks,
            deg: self.deg,
        };
        self.alerts.evaluate(&input);
    }

    /// Shows the other screen. What only the details screen reads is read at
    /// once, so that it does not open with empty fields.
    pub fn set_screen(&mut self, screen: u8) -> bool {
        if screen == self.screen {
            return false;
        }
        self.screen = screen;
        if screen == 2 && !self.paused {
            self.read_detail_now();
        }
        true
    }

    fn read_detail_now(&mut self) {
        self.sampler.core_temps(&mut self.hw, &mut self.d);
        self.sampler.slow_detail(&mut self.hw, &mut self.d);
        self.sampler.addresses(&self.hw, &mut self.d);
        self.update_gpu_procs(true);
    }

    pub fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if self.paused {
            // paused on the summary: the detail-only values are read once,
            // so the frozen details screen has them
            if !self.detail() {
                self.read_detail_now();
            }
        } else {
            // the time spent paused must not enter averages and percentages
            self.sampler.reset_averages();
            self.procs.restart();
            self.procs.update(&self.root, self.d.forks, self.d.uptime_cs);
            self.proc_due = self.tick + 1;
        }
    }

    fn user_name(&self, uid: Option<u32>) -> String {
        match uid {
            Some(0) => "root".into(),
            Some(u) if u == self.own_uid && !self.own_name.is_empty() => self.own_name.clone(),
            Some(u) => u.to_string(),
            None => "?".into(),
        }
    }

    fn row(&mut self, pid: u32, with_cmd: bool) -> Option<ProcRow> {
        let uid = self.procs.uid(&self.root, pid);
        let cmd = if with_cmd { self.procs.cmdline(&self.root, pid).to_string() } else { String::new() };
        let p = self.procs.map.get(&pid)?;
        Some(ProcRow {
            pid,
            user: self.user_name(uid),
            name: p.name(15),
            pct10: p.pct10,
            hist: p.hist,
            hist_len: p.hist_len as usize,
            threads: p.threads,
            rss_kb: p.rss_kb,
            cmd,
        })
    }

    /// Builds the rows of the process tables. User and command line are read
    /// only for the processes shown; the rows are built again only after a
    /// process update or when the layout asks for something different.
    pub fn prepare_rows(&mut self, n_cpu: usize, n_ram: usize, with_cmd: bool) {
        let key = (self.procs.stamp, n_cpu, n_ram, with_cmd);
        if key == self.rows_key {
            return;
        }
        self.rows_key = key;
        let cpu: Vec<u32> = self.procs.by_cpu.iter().copied().take(n_cpu).collect();
        let ram: Vec<u32> = self.procs.by_ram.iter().copied().take(n_ram).collect();
        self.cpu_rows = cpu.into_iter().filter_map(|pid| self.row(pid, with_cmd)).collect();
        self.ram_rows = ram.into_iter().filter_map(|pid| self.row(pid, false)).collect();
    }
}
