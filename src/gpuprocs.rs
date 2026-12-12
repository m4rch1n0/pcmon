//! Processes using the GPU.
//!  - graphics and compute of the user's own processes: the DRM descriptors
//!    found in /proc/<pid>/fd, read through /proc/<pid>/fdinfo (VRAM and
//!    engine time). Other users' processes do not let us look.
//!  - compute (ROCm) of any user: /sys/class/kfd/kfd/proc/<pid>/vram_*.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::time::Instant;

use crate::io::{read_int, read_once, Root};
use crate::parse;
use crate::procs::Procs;
use crate::sensors::Gpu;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Graphics,
    Compute,
}

pub struct GpuProc {
    pub pid: u32,
    pub name: String,
    pub kind: Kind,
    pub vram_kb: u64,
    /// engine use in per cent; known for graphics only
    pub pct: Option<u32>,
}

/// A process usually opens the GPU in its first seconds. Between two full
/// searches the descriptors of a young process are searched again when it
/// reaches each of these ages (seconds), so that a new job shows up soon
/// without reading thousands of links at every update.
const YOUNG_AGES: [u64; 8] = [1, 3, 6, 10, 15, 22, 32, 45];
const YOUNG_MAX: usize = 24;

#[derive(Default)]
pub struct GpuProcs {
    /// (pid, descriptor): one per DRM client of each process
    fds: Vec<(u32, u32)>,
    prev_engine: HashMap<u32, u64>,
    last: Option<Instant>,
    /// compute processes of every user: (pid, VRAM in kB)
    pub compute: Vec<(u32, u64)>,
    /// by VRAM, highest first
    pub rows: Vec<GpuProc>,
    /// counts the updates of `rows`
    pub stamp: u64,
    buf: Vec<u8>,
    path: String,
}

impl GpuProcs {
    pub fn new() -> GpuProcs {
        GpuProcs { buf: vec![0; 8192], ..GpuProcs::default() }
    }

    /// Compute processes, from the kfd driver. Cheap: read at every update.
    pub fn read_compute(&mut self, root: &Root) {
        self.compute.clear();
        let dir = format!("{}/class/kfd/kfd/proc", root.sys);
        let Ok(rd) = fs::read_dir(&dir) else { return };
        for entry in rd.flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(files) = fs::read_dir(entry.path()) else {
                continue;
            };
            let mut kb = 0u64;
            for f in files.flatten() {
                let name = f.file_name();
                let Some(name) = name.to_str().filter(|n| n.starts_with("vram_")) else {
                    continue;
                };
                if let Some(bytes) = read_int(&format!("{dir}/{pid}/{name}")) {
                    kb = kb.saturating_add(bytes.max(0) as u64 / 1024);
                }
            }
            self.compute.push((pid, kb));
        }
    }

    /// Looks through the descriptors of one process for the device nodes of
    /// the card. The same DRM client can be open several times: one is kept.
    fn scan_pid(&mut self, root: &Root, gpu: &Gpu, pid: u32, found: &mut Vec<(u32, u32)>) -> bool {
        let dir = format!("{}/{pid}/fd", root.proc);
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => return e.kind() != std::io::ErrorKind::PermissionDenied,
        };
        let mut clients: Vec<u64> = Vec::new();
        for entry in rd.flatten() {
            let Ok(target) = fs::read_link(entry.path()) else {
                continue;
            };
            let Some(target) = target.to_str() else {
                continue;
            };
            if target != gpu.render_node && target != gpu.card_node {
                continue;
            }
            let Some(fd) = entry.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            self.path.clear();
            let _ = write!(self.path, "{}/{pid}/fdinfo/{fd}", root.proc);
            let Some(info) = read_once(&self.path, &mut self.buf).and_then(parse::fdinfo) else {
                continue;
            };
            if !clients.contains(&info.client) {
                clients.push(info.client);
                found.push((pid, fd));
            }
        }
        true
    }

    /// Searches for GPU descriptors. `full` looks at every process that lets
    /// us; otherwise only at the young ones that have reached their next age
    /// of YOUNG_AGES.
    pub fn scan(&mut self, root: &Root, gpu: &Gpu, procs: &mut Procs, uptime_cs: Option<u64>, full: bool) {
        let tck = procs.tck();
        let mut pids: Vec<u32> = if full {
            procs.map.iter().filter(|(_, p)| !p.fd_denied && !p.kthread).map(|(&pid, _)| pid).collect()
        } else {
            let Some(up) = uptime_cs else { return };
            let mut due = Vec::new();
            for (&pid, p) in procs.map.iter_mut() {
                let Some(&age) = YOUNG_AGES.get(p.gpu_scans as usize) else {
                    continue;
                };
                if !p.fd_denied && !p.kthread && p.age_s(up, tck) >= age && due.len() < YOUNG_MAX {
                    // ages already passed are skipped: one search covers them
                    p.gpu_scans = YOUNG_AGES.iter().take_while(|&&a| a <= p.age_s(up, tck)).count() as u8;
                    due.push(pid);
                }
            }
            due
        };
        pids.sort_unstable();
        let mut found = Vec::new();
        for &pid in &pids {
            if !self.scan_pid(root, gpu, pid, &mut found) {
                if let Some(p) = procs.map.get_mut(&pid) {
                    p.fd_denied = true;
                }
            }
        }
        if full {
            self.fds = found;
        } else {
            self.fds.retain(|(pid, _)| pids.binary_search(pid).is_err());
            self.fds.extend(found);
        }
    }

    /// Builds the table from the known descriptors and the compute list.
    pub fn update(&mut self, root: &Root, procs: &Procs) {
        let now = Instant::now();
        let dt_us = self.last.map_or(0, |t| now.duration_since(t).as_micros() as u64);
        self.last = Some(now);
        self.stamp += 1;

        let mut vram: HashMap<u32, (u64, Kind)> = HashMap::new();
        let mut engine: HashMap<u32, u64> = HashMap::new();
        let (buf, path) = (&mut self.buf, &mut self.path);
        self.fds.retain(|&(pid, fd)| {
            path.clear();
            let _ = write!(path, "{}/{pid}/fdinfo/{fd}", root.proc);
            // not a DRM descriptor any more, or the process is gone
            let Some(info) = read_once(path, buf).and_then(parse::fdinfo) else {
                return false;
            };
            vram.entry(pid).or_insert((0, Kind::Graphics)).0 += info.vram_kb;
            *engine.entry(pid).or_insert(0) += info.engine_ns;
            true
        });
        for &(pid, kb) in &self.compute {
            let e = vram.entry(pid).or_insert((0, Kind::Compute));
            *e = (e.0.max(kb), Kind::Compute);
        }

        self.rows.clear();
        for (&pid, &(kb, kind)) in vram.iter().filter(|(_, v)| v.0 > 0) {
            let pct = match (kind, self.prev_engine.get(&pid), engine.get(&pid)) {
                (Kind::Graphics, Some(&prev), Some(&cur)) if dt_us > 0 => Some((cur.saturating_sub(prev) / (dt_us * 10)).min(100) as u32),
                _ => None,
            };
            let name = procs.map.get(&pid).map(|p| p.name(15)).filter(|n| !n.is_empty()).unwrap_or_else(|| "?".into());
            self.rows.push(GpuProc { pid, name, kind, vram_kb: kb, pct });
        }
        self.rows.sort_unstable_by_key(|r| (std::cmp::Reverse(r.vram_kb), r.pid));
        self.prev_engine = engine;
    }
}
