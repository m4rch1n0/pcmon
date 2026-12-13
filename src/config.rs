//! Settings. There is no configuration file: what can change lives here, in
//! command line options or in environment variables.

/// Fast loop: how often the screen is refreshed.
pub const INTERVAL_MS: u64 = 1000;
/// Slow sensors (case fans, NVMe, RAM modules, chipset): once every N fast cycles.
pub const SLOW_EVERY: u64 = 5;
/// Very slow reads (GPU power cap, full search for GPU descriptors): once every N fast cycles.
pub const VSLOW_EVERY: u64 = 30;
/// Process tables: every process is read once every N fast cycles.
pub const PROC_EVERY: u64 = 2;

/// Disks shown, named as in /sys/block.
pub const DISKS: &[&str] = &["nvme0n1", "sdb"];
/// Network interfaces; empty = every interface backed by a real device.
pub const NET_IFACES: &[&str] = &[];
pub const CPU_WATTS_FILE: &str = "/run/pcmon-rapl/cpu_watts";
/// hwmon names of the liquid cooler.
pub const LIQUID_HWMON: &[&str] = &["x53", "z53", "kraken2023"];
/// Prefix of the hwmon name of the case fans.
pub const FAN_HWMON: &str = "it87";
/// Commercial names of the "Navi 21" cards by PCI device id and revision
/// (the same pairs as libdrm's amdgpu.ids). The kernel offers only the two
/// numbers; a card that is not listed is shown by chip name and id alone.
pub const GPU_MODELS: &[(u16, u8, &str)] = &[
    (0x73a1, 0x00, "AMD Radeon Pro V620"),
    (0x73a3, 0x00, "AMD Radeon Pro W6800"),
    (0x73a5, 0xc0, "AMD Radeon RX 6950 XT"),
    (0x73ae, 0x00, "AMD Radeon Pro V620 MxGPU"),
    (0x73af, 0xc0, "AMD Radeon RX 6900 XT"),
    (0x73bf, 0xc0, "AMD Radeon RX 6900 XT"),
    (0x73bf, 0xc1, "AMD Radeon RX 6800 XT"),
    (0x73bf, 0xc3, "AMD Radeon RX 6800"),
];

/// Seconds an alert stays visible after its cause is gone.
pub const HOLD_S: u64 = 10;
/// CPU frequency and watts: mean of the last N samples.
pub const AVG_SAMPLES: usize = 5;
/// Bars turn yellow and red from these percentages.
pub const USE_WARN: u32 = 70;
pub const USE_CRIT: u32 = 90;
/// GPU: warning and critical this many degrees below the driver's critical limit.
pub const GPU_T_WARN: i64 = 20;
pub const GPU_T_CRIT: i64 = 10;
/// CPU: critical this many degrees below the critical limit (warning from the "high" limit).
pub const CPU_T_CRIT: i64 = 5;
/// NVMe: warning and critical this many degrees below the critical limit.
pub const NVME_T_WARN: i64 = 15;
pub const NVME_T_CRIT: i64 = 5;
/// Without the gpu_metrics table: "at power limit" from this % of the power cap.
pub const GPU_POWER_NEAR: u64 = 98;
/// GPU thermal throttling: alert when the driver reports it in at least
/// GPU_THR_SAMPLES of the last GPU_THR_WINDOW samples.
pub const GPU_THR_SAMPLES: u32 = 3;
pub const GPU_THR_WINDOW: usize = 5;
/// GPU clock held down for a reason other than the power limit: reported when
/// it lasts GPU_DROP_SAMPLES samples in a row. Without a reason from the
/// driver it means: full load, clock under GPU_DROP_CLK % of the nominal
/// maximum, power under GPU_DROP_POWER % of the cap.
pub const GPU_DROP_SAMPLES: u32 = 4;
pub const GPU_DROP_CLK: u64 = 75;
pub const GPU_DROP_POWER: u64 = 90;
/// The summary names a process from this percentage of one core.
pub const TOP_MIN_CPU: u32 = 10;
/// Window of the CPU thermal throttling counter, in seconds.
pub const THR_WINDOW_S: usize = 60;

/// Command line of a process: only this many bytes are read.
pub const CMDLINE_MAX: usize = 256;
/// Processes whose /proc/<pid>/stat stays open: never more than this, and
/// never more than the descriptor limit allows.
pub const KEEP_OPEN_MAX: u64 = 16384;
/// Descriptors left free beyond the sensor files that stay open.
pub const FD_RESERVE: u64 = 32;
/// Rows of the process tables: at most this many.
pub const PROC_ROWS_MAX: usize = 20;

/// Samples kept per graph (two per character).
pub const HIST_CAP: usize = 240;
/// Height of the large graphs of the details screen.
pub const GRAPH_ROWS: usize = 5;
/// Large temperature graphs: temperature at their bottom.
pub const GRAPH_TMIN: i64 = 20;
/// Samples kept per process for its small graph (one per process update).
pub const PROC_HIST: usize = 30;

// Colours: numbers of the 256-colour palette.
pub const FRAME_COLOUR: u8 = 66;
pub const TITLE_COLOUR: u8 = 152;
pub const LABEL_COLOUR: u8 = 110;
pub const LABEL_GREY: u8 = 245;
pub const EMPTY_GREY: u8 = 238;
/// Bars and graphs shade through these colours: the first list below
/// USE_WARN, the second from USE_WARN, the third from USE_CRIT.
pub const RAMP_OK: &[u8] = &[37, 43, 78, 114, 150, 186];
pub const RAMP_WARN: &[u8] = &[221, 215, 209];
pub const RAMP_CRIT: &[u8] = &[203, 196];
/// Bars: one character for both the full part (in colour) and the empty part
/// (dark grey). Without colours the empty part uses BAR_CHAR_PLAIN.
pub const BAR_CHAR: char = '▬';
pub const BAR_CHAR_PLAIN: char = '▭';
