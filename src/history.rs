//! Samples kept for the graphs: one ring of numbers per quantity.

use crate::config::HIST_CAP;

#[derive(Clone)]
pub struct Ring {
    buf: Vec<u32>,
    head: usize,
    len: usize,
}

impl Ring {
    pub fn new() -> Ring {
        Ring { buf: vec![0; HIST_CAP], head: 0, len: 0 }
    }

    pub fn push(&mut self, v: u32) {
        self.buf[self.head] = v;
        self.head = (self.head + 1) % self.buf.len();
        self.len = (self.len + 1).min(self.buf.len());
    }

    /// The sample taken `back` samples ago (0 = the newest).
    pub fn ago(&self, back: usize) -> Option<u32> {
        (back < self.len).then(|| self.buf[(self.head + self.buf.len() - 1 - back) % self.buf.len()])
    }

    /// Highest of the newest `n` samples.
    pub fn max_of(&self, n: usize) -> u32 {
        (0..n.min(self.len)).filter_map(|i| self.ago(i)).max().unwrap_or(0)
    }
}

/// Every history the screens draw. One sample is pushed per fast cycle.
pub struct History {
    pub cpu: Ring,
    pub ram: Ring,
    pub gpu: Ring,
    pub vram: Ring,
    pub cores: Vec<Ring>,
    /// degrees
    pub pkg_temp: Ring,
    pub gpu_temp: Ring,
    /// tenths of a watt
    pub cpu_watts: Ring,
    /// watts
    pub gpu_watts: Ring,
    /// bytes per second
    pub net_rx: Ring,
    pub net_tx: Ring,
    pub disk_r: Ring,
    pub disk_w: Ring,
}

impl History {
    pub fn new(ncores: usize) -> History {
        let r = Ring::new;
        History {
            cpu: r(),
            ram: r(),
            gpu: r(),
            vram: r(),
            cores: vec![Ring::new(); ncores],
            pkg_temp: r(),
            gpu_temp: r(),
            cpu_watts: r(),
            gpu_watts: r(),
            net_rx: r(),
            net_tx: r(),
            disk_r: r(),
            disk_w: r(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_wraps() {
        let mut r = Ring::new();
        assert_eq!(r.ago(0), None);
        for v in 0..(HIST_CAP as u32 + 10) {
            r.push(v);
        }
        assert_eq!(r.ago(0), Some(HIST_CAP as u32 + 9));
        assert_eq!(r.ago(HIST_CAP - 1), Some(10));
        assert_eq!(r.ago(HIST_CAP), None);
        assert_eq!(r.max_of(3), HIST_CAP as u32 + 9);
    }
}
