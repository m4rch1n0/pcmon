//! Alerts and peaks: the rules of the `evaluate` function of the Bash pcmon,
//! with the same thresholds. A pure function of the values it is given, so
//! the tests can heat the machine up on paper.
//!
//! Severity levels: 0 OK (green), 1 information (neutral colour), 2 notice
//! (yellow), 3 warning (orange), 4 critical (white on red).

use crate::config::*;

/// Names of the 16 temperature bits of the driver's throttling mask.
const THERMAL_BITS: [&str; 16] = [
    "GPU", "core", "memory", "edge", "junction", "SoC", "VR core", "VR SoC", "VR mem", "VR mem", "liquid", "liquid", "VRHOT", "VRHOT",
    "PROCHOT", "PROCHOT",
];

#[derive(Default, Clone)]
pub struct GpuIn {
    pub from_table: bool,
    pub use_pct: u32,
    pub clk: u64,
    pub power_w: u64,
    pub cap_w: u64,
    pub sclk_max: u64,
    pub thr_power: u8,
    pub thr_current: u8,
    pub thr_temp: u16,
    pub thr_other: u8,
    /// millidegrees, with the driver's critical limits
    pub hot: Option<i64>,
    pub mem: Option<i64>,
    pub edge: Option<i64>,
    pub crit_hot: Option<i64>,
    pub crit_mem: Option<i64>,
    pub crit_edge: Option<i64>,
}

#[derive(Default, Clone)]
pub struct Input<'a> {
    pub now_s: u64,
    pub pkg_temp: Option<i64>,
    pub pkg_max: Option<i64>,
    pub pkg_crit: Option<i64>,
    /// CPU thermal throttling in the last minute, ms
    pub throttle_ms: u64,
    pub gpu: Option<GpuIn>,
    /// (name, temperature, critical limit)
    pub disks: Vec<(&'a str, Option<i64>, Option<i64>)>,
    /// degree sign, empty on terminals without UTF-8
    pub deg: &'a str,
}

/// An alert that stays visible for HOLD_S seconds after its cause is gone,
/// so that it does not flicker.
#[derive(Clone)]
pub struct Held {
    pub level: u8,
    pub msg: String,
    until: u64,
}

impl Held {
    fn new() -> Held {
        Held { level: 0, msg: "OK".into(), until: 0 }
    }

    fn hold(&mut self, now_s: u64, level: u8, msg: String) {
        if level >= self.level || now_s >= self.until {
            self.level = level;
            self.msg = msg;
            if level > 0 {
                self.until = now_s + HOLD_S;
            }
        }
    }
}

pub struct Alerts {
    /// peaks of the session: millidegrees, and the lowest GPU core clock under load
    pub peak_gpu_hot: i64,
    pub peak_pkg: i64,
    pub min_gpu_clk: u64,
    /// samples with the thermal bit set that did not make an alert
    pub brief_throttles: u64,
    thr_hist: [bool; GPU_THR_WINDOW],
    evals: usize,
    thr_last: u16,
    drop_n: u32,
    pub gpu: Held,
    pub all: Held,
}

impl Alerts {
    pub fn new() -> Alerts {
        Alerts {
            peak_gpu_hot: 0,
            peak_pkg: 0,
            min_gpu_clk: 0,
            brief_throttles: 0,
            thr_hist: [false; GPU_THR_WINDOW],
            evals: 0,
            thr_last: 0,
            drop_n: 0,
            gpu: Held::new(),
            all: Held::new(),
        }
    }

    pub fn evaluate(&mut self, i: &Input) {
        let deg = i.deg;
        let c = |milli: i64| milli / 1000;
        let (mut glvl, mut gmsg) = (0u8, String::from("OK"));
        if let Some(t) = i.pkg_temp {
            self.peak_pkg = self.peak_pkg.max(t);
        }

        if let Some(g) = &i.gpu {
            if let Some(t) = g.hot {
                self.peak_gpu_hot = self.peak_gpu_hot.max(t);
            }
            if g.use_pct >= 90 && g.clk > 0 && (self.min_gpu_clk == 0 || g.clk < self.min_gpu_clk) {
                self.min_gpu_clk = g.clk;
            }
            // At the power limit the clock always sits below its nominal
            // maximum: under full load that is the normal condition, reported
            // as information. The driver's power bit counts only while the
            // power really is near the cap (the bit can stay set for a moment
            // after the load has ended).
            let ppt = if g.from_table { g.thr_power != 0 } else { g.cap_w > 0 && g.power_w * 100 >= g.cap_w * GPU_POWER_NEAR };
            let at_limit = ppt && g.power_w * 100 >= g.cap_w * GPU_DROP_POWER;
            // Clock held down while the power is below the limit: the driver
            // gives the reason (current limit, firmware) or, failing that,
            // the load is full and both clock and power are well below their
            // maximum.
            let why = if ppt {
                None
            } else if g.thr_current != 0 {
                Some(" (current limit)")
            } else if g.thr_other != 0 {
                Some(" (firmware limit)")
            } else if g.use_pct >= 90
                && g.clk > 0
                && g.cap_w > 0
                && g.clk * 100 < g.sclk_max * GPU_DROP_CLK
                && g.power_w * 100 < g.cap_w * GPU_DROP_POWER
            {
                Some("")
            } else {
                None
            };
            self.drop_n = if why.is_some() { self.drop_n + 1 } else { 0 };

            // Thermal bit of the driver. The firmware also sets it for
            // interventions of a few milliseconds, when the junction heats up
            // suddenly: the isolated ones are only counted. The alert fires
            // when the bit is set in at least GPU_THR_SAMPLES of the last
            // GPU_THR_WINDOW samples.
            self.thr_hist[self.evals % GPU_THR_WINDOW] = g.thr_temp != 0;
            self.evals += 1;
            let set = self.thr_hist.iter().filter(|&&b| b).count() as u32;
            if g.thr_temp != 0 {
                self.thr_last = g.thr_temp;
            }
            if set >= GPU_THR_SAMPLES {
                let mut cause = String::new();
                for (bit, name) in THERMAL_BITS.iter().enumerate() {
                    if self.thr_last >> bit & 1 == 1 && !cause.contains(name) {
                        if !cause.is_empty() {
                            cause.push_str(", ");
                        }
                        cause.push_str(name);
                    }
                }
                glvl = 4;
                gmsg = format!("GPU THERMAL THROTTLE ({cause}): {} MHz at {}{deg}C", g.clk, c(g.hot.unwrap_or(0)));
            } else {
                if g.thr_temp != 0 {
                    self.brief_throttles += 1;
                }
                for (name, t, crit) in [("junction", g.hot, g.crit_hot), ("memory", g.mem, g.crit_mem), ("edge", g.edge, g.crit_edge)] {
                    let (Some(t), Some(crit)) = (t, crit) else {
                        continue;
                    };
                    if t >= crit - GPU_T_CRIT * 1000 && glvl < 4 {
                        glvl = 4;
                        gmsg = format!("GPU {name} {}{deg}C: close to critical ({}{deg}C)", c(t), c(crit));
                    } else if t >= crit - GPU_T_WARN * 1000 && glvl < 3 {
                        glvl = 3;
                        gmsg = format!("GPU {name} {}{deg}C (critical {}{deg}C)", c(t), c(crit));
                    }
                }
                if glvl == 0 {
                    if self.drop_n >= GPU_DROP_SAMPLES {
                        glvl = 2;
                        gmsg = format!("GPU core clock held down at {}/{} W{}: {} MHz", g.power_w, g.cap_w, why.unwrap_or(""), g.clk);
                    } else if at_limit {
                        glvl = 1;
                        gmsg = format!("GPU at power limit {}/{} W", g.power_w, g.cap_w);
                    }
                }
            }
        }
        self.gpu.hold(i.now_s, glvl, gmsg.clone());

        let (mut lvl, mut msg) = (glvl, gmsg);
        if i.throttle_ms > 0 && lvl < 3 {
            lvl = 3;
            msg = format!("CPU thermal throttle: +{} ms in the last minute, pkg {}{deg}C", i.throttle_ms, c(i.pkg_temp.unwrap_or(0)));
        }
        match (i.pkg_temp, i.pkg_crit, i.pkg_max) {
            (Some(t), Some(crit), _) if t >= crit - CPU_T_CRIT * 1000 && lvl < 4 => {
                lvl = 4;
                msg = format!("CPU pkg {}{deg}C: close to critical ({}{deg}C)", c(t), c(crit));
            }
            (Some(t), _, Some(max)) if t >= max && lvl < 3 => {
                lvl = 3;
                msg = format!("CPU pkg {}{deg}C above the limit ({}{deg}C)", c(t), c(max));
            }
            _ => {}
        }
        for &(name, t, crit) in &i.disks {
            let (Some(t), Some(crit)) = (t, crit) else {
                continue;
            };
            if t >= crit - NVME_T_CRIT * 1000 && lvl < 4 {
                lvl = 4;
                msg = format!("{name} {}{deg}C: close to critical ({}{deg}C)", c(t), c(crit));
            } else if t >= crit - NVME_T_WARN * 1000 && lvl < 3 {
                lvl = 3;
                msg = format!("{name} {}{deg}C (critical {}{deg}C)", c(t), c(crit));
            }
        }
        self.all.hold(i.now_s, lvl, msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GPU at rest: 5 W of 281, clock idle, cool.
    fn gpu_idle() -> GpuIn {
        GpuIn {
            from_table: true,
            cap_w: 281,
            power_w: 5,
            sclk_max: 2660,
            hot: Some(30_000),
            mem: Some(28_000),
            edge: Some(26_000),
            crit_hot: Some(110_000),
            crit_mem: Some(100_000),
            crit_edge: Some(100_000),
            ..GpuIn::default()
        }
    }

    fn gpu_full() -> GpuIn {
        GpuIn { use_pct: 99, clk: 2280, power_w: 281, thr_power: 1, hot: Some(84_000), ..gpu_idle() }
    }

    fn input(gpu: GpuIn, now_s: u64) -> Input<'static> {
        Input {
            now_s,
            pkg_temp: Some(40_000),
            pkg_max: Some(82_000),
            pkg_crit: Some(100_000),
            gpu: Some(gpu),
            deg: "°",
            ..Input::default()
        }
    }

    fn run(a: &mut Alerts, i: &Input) -> (u8, u8) {
        a.evaluate(i);
        (a.gpu.level, a.all.level)
    }

    #[test]
    fn rest_is_ok() {
        let mut a = Alerts::new();
        assert_eq!(run(&mut a, &input(gpu_idle(), 100)), (0, 0));
        assert_eq!(a.all.msg, "OK");
        assert_eq!((a.peak_gpu_hot, a.peak_pkg, a.min_gpu_clk, a.brief_throttles), (30_000, 40_000, 0, 0));
    }

    #[test]
    fn power_limit_is_information() {
        let mut a = Alerts::new();
        assert_eq!(run(&mut a, &input(gpu_full(), 100)), (1, 1));
        assert_eq!(a.all.msg, "GPU at power limit 281/281 W");
        assert_eq!(a.min_gpu_clk, 2280);
        // the power bit left set after the load has ended does not count
        let mut a = Alerts::new();
        let g = GpuIn { power_w: 60, use_pct: 3, clk: 0, ..gpu_full() };
        assert_eq!(run(&mut a, &input(g, 100)), (0, 0));
        // threshold: 90% of the cap (252.9 W)
        let mut a = Alerts::new();
        assert_eq!(run(&mut a, &input(GpuIn { power_w: 252, ..gpu_full() }, 100)).0, 0);
        assert_eq!(run(&mut a, &input(GpuIn { power_w: 253, ..gpu_full() }, 300)).0, 1);
    }

    #[test]
    fn power_limit_without_the_table() {
        // from the single files: at the limit from 98% of the cap
        let mut a = Alerts::new();
        let g = GpuIn { from_table: false, thr_power: 0, power_w: 275, ..gpu_full() };
        assert_eq!(run(&mut a, &input(g.clone(), 100)).0, 0);
        assert_eq!(run(&mut a, &input(GpuIn { power_w: 276, ..g }, 300)).0, 1);
    }

    #[test]
    fn thermal_bit_needs_three_of_five() {
        let mut a = Alerts::new();
        let hot = GpuIn { thr_temp: 0b1_0000, hot: Some(88_000), ..gpu_full() }; // bit 4: junction
        let cool = gpu_full();
        // isolated samples are only counted
        assert_eq!(run(&mut a, &input(hot.clone(), 1)).0, 1);
        assert_eq!(run(&mut a, &input(cool.clone(), 2)).0, 1);
        assert_eq!(run(&mut a, &input(hot.clone(), 3)).0, 1);
        assert_eq!(a.brief_throttles, 2);
        // third sample of the last five: alert
        assert_eq!(run(&mut a, &input(hot.clone(), 4)), (4, 4));
        assert_eq!(a.gpu.msg, "GPU THERMAL THROTTLE (junction): 2280 MHz at 88°C");
        assert_eq!(a.brief_throttles, 2);
        // the alert is held for HOLD_S seconds after the cause is gone
        for t in 5..=9 {
            run(&mut a, &input(cool.clone(), t));
        }
        assert_eq!(a.gpu.level, 4);
        assert_eq!(run(&mut a, &input(cool.clone(), 15)), (1, 1));
    }

    #[test]
    fn thermal_causes_are_named_once() {
        let mut a = Alerts::new();
        // bits 4 junction, 8 and 9 both "VR mem", 2 memory
        let g = GpuIn { thr_temp: 0b11_0001_0100, ..gpu_full() };
        for t in 1..=3 {
            run(&mut a, &input(g.clone(), t));
        }
        assert_eq!(a.gpu.msg, "GPU THERMAL THROTTLE (memory, junction, VR mem): 2280 MHz at 84°C");
    }

    #[test]
    fn gpu_temperatures() {
        // junction critical limit 110: warning from 90, critical from 100
        for (t, want) in [(89_999, 1), (90_000, 3), (99_999, 3), (100_000, 4)] {
            let mut a = Alerts::new();
            assert_eq!(run(&mut a, &input(GpuIn { hot: Some(t), ..gpu_full() }, 100)).0, want, "junction {t}");
        }
        // memory critical limit 100: warning from 80, critical from 90
        for (t, want) in [(79_999, 0), (80_000, 3), (90_000, 4)] {
            let mut a = Alerts::new();
            assert_eq!(run(&mut a, &input(GpuIn { mem: Some(t), ..gpu_idle() }, 100)).0, want, "memory {t}");
        }
        let mut a = Alerts::new();
        run(&mut a, &input(GpuIn { edge: Some(95_000), ..gpu_idle() }, 100));
        assert_eq!(a.gpu.msg, "GPU edge 95°C: close to critical (100°C)");
        // a sensor that cannot be read raises nothing
        let mut a = Alerts::new();
        assert_eq!(run(&mut a, &input(GpuIn { hot: None, mem: None, edge: None, ..gpu_idle() }, 100)), (0, 0));
        let mut a = Alerts::new();
        assert_eq!(run(&mut a, &input(GpuIn { hot: Some(120_000), crit_hot: None, ..gpu_idle() }, 100)), (0, 0));
    }

    #[test]
    fn clock_held_down() {
        // full load, clock under 75% of 2660 (1995), power under 90% of the cap, no power bit
        let g = GpuIn { use_pct: 97, clk: 1500, power_w: 180, thr_power: 0, ..gpu_full() };
        let mut a = Alerts::new();
        for t in 1..=3 {
            assert_eq!(run(&mut a, &input(g.clone(), t)).0, 0, "sample {t}");
        }
        assert_eq!(run(&mut a, &input(g.clone(), 4)), (2, 2));
        assert_eq!(a.gpu.msg, "GPU core clock held down at 180/281 W: 1500 MHz");
        // the driver's reason is reported
        let mut a = Alerts::new();
        let g2 = GpuIn { thr_current: 1, clk: 2500, ..g.clone() };
        for t in 1..=4 {
            run(&mut a, &input(g2.clone(), t));
        }
        assert_eq!(a.gpu.msg, "GPU core clock held down at 180/281 W (current limit): 2500 MHz");
        // a run that is interrupted starts again
        let mut a = Alerts::new();
        for t in 1..=3 {
            run(&mut a, &input(g.clone(), t));
        }
        run(&mut a, &input(GpuIn { clk: 2400, ..g.clone() }, 4));
        assert_eq!(run(&mut a, &input(g.clone(), 5)).0, 0);
        // clock at exactly 75% is not "held down"
        let mut a = Alerts::new();
        for t in 1..=6 {
            run(&mut a, &input(GpuIn { clk: 1995, ..g.clone() }, t));
        }
        assert_eq!(a.gpu.level, 0);
    }

    #[test]
    fn cpu_rules() {
        // throttling in the last minute: warning
        let mut a = Alerts::new();
        let mut i = input(gpu_idle(), 100);
        i.throttle_ms = 120;
        assert_eq!(run(&mut a, &i), (0, 3));
        assert_eq!(a.all.msg, "CPU thermal throttle: +120 ms in the last minute, pkg 40°C");
        // package: warning from the "high" limit (82), critical 5 degrees below the critical limit (100)
        for (t, want) in [(81_999, 0), (82_000, 3), (94_999, 3), (95_000, 4)] {
            let mut a = Alerts::new();
            let mut i = input(gpu_idle(), 100);
            i.pkg_temp = Some(t);
            assert_eq!(run(&mut a, &i).1, want, "pkg {t}");
        }
        // unreadable sensor, or no limits: nothing
        let mut a = Alerts::new();
        let mut i = input(gpu_idle(), 100);
        (i.pkg_temp, i.pkg_max, i.pkg_crit) = (None, None, None);
        assert_eq!(run(&mut a, &i), (0, 0));
        // without a GPU the CPU rules still work
        let mut a = Alerts::new();
        let i = Input { now_s: 1, pkg_temp: Some(99_000), pkg_crit: Some(100_000), deg: "", ..Input::default() };
        assert_eq!(run(&mut a, &i), (0, 4));
        assert_eq!(a.all.msg, "CPU pkg 99C: close to critical (100C)");
    }

    #[test]
    fn nvme_rules() {
        // critical limit 85: warning from 70, critical from 80
        for (t, want) in [(69_999, 0), (70_000, 3), (80_000, 4)] {
            let mut a = Alerts::new();
            let mut i = input(gpu_idle(), 100);
            i.disks = vec![("nvme0n1", Some(t), Some(85_000)), ("sdb", None, None)];
            assert_eq!(run(&mut a, &i).1, want, "nvme {t}");
        }
    }

    #[test]
    fn the_most_severe_wins_and_is_held() {
        let mut a = Alerts::new();
        let mut i = input(gpu_full(), 100);
        i.pkg_temp = Some(96_000);
        assert_eq!(run(&mut a, &i), (1, 4));
        // back to normal: the critical message stays for HOLD_S seconds
        assert_eq!(run(&mut a, &input(gpu_full(), 105)).1, 4);
        assert_eq!(run(&mut a, &input(gpu_full(), 110)).1, 1);
        // a less severe alert does not replace a held one, a more severe does
        let mut a = Alerts::new();
        let mut warn = input(gpu_idle(), 200);
        warn.throttle_ms = 5;
        assert_eq!(run(&mut a, &warn).1, 3);
        assert_eq!(run(&mut a, &input(gpu_full(), 201)).1, 3);
        let mut crit = input(gpu_idle(), 202);
        crit.pkg_temp = Some(97_000);
        assert_eq!(run(&mut a, &crit).1, 4);
    }
}
