//! Processes by CPU and by memory, from /proc/<pid>/stat.
//!
//! Every process is read at each update: with the stat file of each process
//! kept open this costs about 1.4 µs per process. A process that is no longer
//! there answers the read with an error: it is forgotten and its descriptor
//! closed. New processes are looked for (by listing /proc) only when the
//! kernel's count of created tasks has moved since the last update.
//!
//! Percentages are of one core, as in top: a process with several busy
//! threads goes above 100%.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::time::Instant;

use crate::config::{CMDLINE_MAX, KEEP_OPEN_MAX, PROC_HIST};
use crate::io::{read_file, read_once, Root};
use crate::parse;

/// Kernel thread flag in the flags field of stat.
const PF_KTHREAD: u64 = 0x0020_0000;
/// A full listing of /proc is done at least once every this many updates.
const LIST_EVERY: u64 = 15;
/// User and command line are read again after this many updates.
const INFO_TTL: u64 = 30;

pub struct Proc {
    /// the stat file, kept open; `None` when over the descriptor budget
    file: Option<File>,
    comm: [u8; 64],
    comm_len: u8,
    ticks: u64,
    start: u64,
    /// set once the process has been read at an earlier update
    seen: bool,
    alive: bool,
    /// tenths of a per cent of one core; `None` until it can be measured
    pub pct10: Option<u32>,
    pub rss_kb: u64,
    pub threads: u32,
    pub kthread: bool,
    /// last PROC_HIST values, per cent capped at 100, oldest first
    pub hist: [u8; PROC_HIST],
    pub hist_len: u8,
    uid: Option<u32>,
    uid_at: u64,
    cmd: Option<String>,
    cmd_at: u64,
    /// /proc/<pid>/fd is not readable (another user's process)
    pub fd_denied: bool,
    /// how many times its descriptors were searched for the GPU while young
    pub gpu_scans: u8,
}

impl Proc {
    pub fn name(&self, max: usize) -> String {
        parse::pname(&self.comm[..self.comm_len as usize], max)
    }

    /// Seconds since the process started.
    pub fn age_s(&self, uptime_cs: u64, tck: u64) -> u64 {
        (uptime_cs / 100).saturating_sub(self.start / tck.max(1))
    }
}

pub struct Procs {
    pub map: HashMap<u32, Proc>,
    /// pids by CPU (from 0.1%), highest first, and by memory
    pub by_cpu: Vec<u32>,
    pub by_ram: Vec<u32>,
    /// false until percentages have been measured between two reads
    pub measured: bool,
    /// counts the updates; rows built for the screen are valid for one value
    pub stamp: u64,
    kept: u64,
    budget: u64,
    forks: Option<u64>,
    last: Option<Instant>,
    baseline: bool,
    tck: u64,
    page_kb: u64,
    buf: Vec<u8>,
    path: String,
}

impl Procs {
    /// `budget`: how many stat files may stay open. The processes beyond it
    /// are opened, read and closed at each update.
    pub fn new(budget: u64, tck: u64, page_kb: u64) -> Procs {
        Procs {
            map: HashMap::new(),
            by_cpu: Vec::new(),
            by_ram: Vec::new(),
            measured: false,
            stamp: 0,
            kept: 0,
            budget: budget.min(KEEP_OPEN_MAX),
            forks: None,
            last: None,
            baseline: true,
            tck: tck.max(1),
            page_kb,
            buf: vec![0; 4096],
            path: String::new(),
        }
    }

    pub fn tck(&self) -> u64 {
        self.tck
    }

    /// Descriptors kept open right now.
    #[cfg(test)]
    pub fn kept_open(&self) -> u64 {
        self.kept
    }

    /// The next update only sets the starting values: used at startup and
    /// after a pause, when the time since the last read means nothing.
    pub fn restart(&mut self) {
        self.baseline = true;
        self.measured = false;
        self.by_cpu.clear();
        for p in self.map.values_mut() {
            p.pct10 = None;
            p.seen = false;
        }
    }

    fn list_new(&mut self, root: &Root) {
        let Ok(rd) = fs::read_dir(&root.proc) else {
            return;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().filter(|s| s.as_bytes()[0].is_ascii_digit()).and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if self.map.contains_key(&pid) {
                continue;
            }
            // Over the budget, or when the open fails for lack of
            // descriptors, the file is opened at each read instead.
            let mut file = None;
            if self.kept < self.budget {
                self.path.clear();
                let _ = write!(self.path, "{}/{pid}/stat", root.proc);
                match File::open(&self.path) {
                    Ok(f) => {
                        file = Some(f);
                        self.kept += 1;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => {}
                }
            }
            self.map.insert(
                pid,
                Proc {
                    file,
                    comm: [0; 64],
                    comm_len: 0,
                    ticks: 0,
                    start: 0,
                    seen: false,
                    alive: true,
                    pct10: None,
                    rss_kb: 0,
                    threads: 0,
                    kthread: false,
                    hist: [0; PROC_HIST],
                    hist_len: 0,
                    uid: None,
                    uid_at: 0,
                    cmd: None,
                    cmd_at: 0,
                    fd_denied: false,
                    gpu_scans: 0,
                },
            );
        }
    }

    /// Reads every process. `forks` is the kernel's count of created tasks,
    /// `uptime_cs` the uptime in hundredths of a second.
    pub fn update(&mut self, root: &Root, forks: Option<u64>, uptime_cs: Option<u64>) {
        let now = Instant::now();
        let dt_ms = self.last.map_or(0, |t| now.duration_since(t).as_millis() as u64);
        self.last = Some(now);
        self.stamp += 1;
        if forks.is_none() || forks != self.forks || self.stamp % LIST_EVERY == 1 {
            self.list_new(root);
        }
        self.forks = forks;

        let measuring = !self.baseline && dt_ms > 0;
        let ms_per_tick = 1000 / self.tck;
        let (buf, path, tck, page_kb) = (&mut self.buf, &mut self.path, self.tck, self.page_kb);
        for (&pid, p) in self.map.iter_mut() {
            let text = match &p.file {
                Some(f) => read_file(f, buf),
                None => {
                    path.clear();
                    let _ = write!(path, "{}/{pid}/stat", root.proc);
                    read_once(path, buf)
                }
            };
            let Some(st) = text.and_then(parse::pid_stat) else {
                p.alive = false;
                continue;
            };
            if p.seen && st.start != p.start {
                // the pid now belongs to another process (possible only
                // without a kept-open file): start again
                p.seen = false;
                p.hist_len = 0;
                (p.uid, p.cmd, p.fd_denied, p.gpu_scans) = (None, None, false, 0);
            }
            let n = st.comm.len().min(p.comm.len());
            p.comm[..n].copy_from_slice(&st.comm[..n]);
            p.comm_len = n as u8;
            p.rss_kb = st.rss_pages.saturating_mul(page_kb);
            p.threads = st.threads.min(u64::from(u32::MAX)) as u32;
            p.kthread = st.flags & PF_KTHREAD != 0;

            p.pct10 = if !measuring {
                None
            } else if p.seen {
                let cpu_ms = st.ticks.saturating_sub(p.ticks) * ms_per_tick;
                Some((cpu_ms * 1000 / dt_ms).min(u64::from(u32::MAX)) as u32)
            } else {
                // First sight. A process born since the last update is
                // measured over its own life, which lies inside this
                // interval. An older one (only at startup or after a pause)
                // waits for its second read: the average over its whole life
                // is not its current use.
                uptime_cs.and_then(|up| {
                    let age_ms = up.saturating_sub(st.start * 100 / tck) * 10;
                    (age_ms >= 200 && age_ms <= dt_ms + dt_ms / 2)
                        .then(|| (st.ticks * ms_per_tick * 1000 / age_ms).min(u64::from(u32::MAX)) as u32)
                })
            };
            if let Some(v) = p.pct10 {
                let len = p.hist_len as usize;
                if len == PROC_HIST {
                    p.hist.copy_within(1.., 0);
                    p.hist[PROC_HIST - 1] = (v / 10).min(100) as u8;
                } else {
                    p.hist[len] = (v / 10).min(100) as u8;
                    p.hist_len += 1;
                }
            }
            p.ticks = st.ticks;
            p.start = st.start;
            p.seen = true;
        }
        // gone: forget them; dropping the entry closes the kept-open file
        let kept = &mut self.kept;
        self.map.retain(|_, p| {
            if !p.alive && p.file.is_some() {
                *kept -= 1;
            }
            p.alive
        });

        if measuring {
            self.measured = true;
        }
        self.baseline = false;
        self.rank();
    }

    fn rank(&mut self) {
        let map = &self.map;
        self.by_cpu.clear();
        self.by_cpu.extend(map.iter().filter(|(_, p)| p.pct10.is_some_and(|v| v >= 1)).map(|(&pid, _)| pid));
        self.by_cpu.sort_unstable_by_key(|pid| (std::cmp::Reverse(map[pid].pct10), *pid));
        self.by_cpu.truncate(64);
        self.by_ram.clear();
        self.by_ram.extend(map.iter().filter(|(_, p)| p.rss_kb > 0).map(|(&pid, _)| pid));
        self.by_ram.sort_unstable_by_key(|pid| (std::cmp::Reverse(map[pid].rss_kb), *pid));
        self.by_ram.truncate(64);
    }

    /// Effective user of a process, read from its status file and remembered.
    pub fn uid(&mut self, root: &Root, pid: u32) -> Option<u32> {
        let stamp = self.stamp;
        let p = self.map.get_mut(&pid)?;
        if p.uid.is_none() || stamp.saturating_sub(p.uid_at) >= INFO_TTL {
            self.path.clear();
            let _ = write!(self.path, "{}/{pid}/status", root.proc);
            p.uid = read_once(&self.path, &mut self.buf).and_then(parse::status_uid);
            p.uid_at = stamp;
        }
        p.uid
    }

    /// Command line of a process: only its first CMDLINE_MAX bytes are read,
    /// and they are made harmless like the names. Empty for kernel threads.
    pub fn cmdline(&mut self, root: &Root, pid: u32) -> &str {
        let stamp = self.stamp;
        let Some(p) = self.map.get_mut(&pid) else {
            return "";
        };
        if p.cmd.is_none() || stamp.saturating_sub(p.cmd_at) >= INFO_TTL {
            self.path.clear();
            let _ = write!(self.path, "{}/{pid}/cmdline", root.proc);
            let mut raw = [0u8; CMDLINE_MAX];
            let text = read_once(&self.path, &mut raw).map(|b| parse::cmdline(b, CMDLINE_MAX)).unwrap_or_default();
            p.cmd = Some(text);
            p.cmd_at = stamp;
        }
        p.cmd.as_deref().unwrap_or("")
    }
}
