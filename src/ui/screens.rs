//! The two screens. Columns are given as on screen, counted from 1: label at
//! column 3, first value at 11. Sub-labels and units are grey, values keep
//! the full colour. A sensor that cannot be read shows "n/a".

use super::draw::{self, *};
use super::{Canvas, Glyphs, GraphStyle, Style, Text};
use crate::alerts::Held;
use crate::app::{App, ProcRow};
use crate::config::*;
use crate::gpuprocs::Kind;
use crate::history::Ring;

const MAX_W: usize = 240;
/// Widest graph: HIST_CAP samples, two per character.
const MAX_GRAPH: usize = HIST_CAP / 2;
/// Seconds between two samples of the graphs.
const SAMPLE_S: u64 = INTERVAL_MS / 1000;

/// Column counted from 1 to position counted from 0.
const fn x(col: usize) -> usize {
    col - 1
}

/// Draws the screen chosen in `app` and records how many rows it takes.
pub fn render(app: &mut App, c: &mut Canvas, g: &Glyphs) {
    c.clear();
    // content stays inside the frame: the last two columns are the frame's
    c.clip = c.w.min(MAX_W).saturating_sub(2);
    let rows = if app.screen == 2 { details(app, c, g) } else { summary(app, c, g) };
    c.used = rows.min(c.h);
}

// ────────────────────────────────── frame ────────────────────────────────────

/// A horizontal line of the frame with titles written over it. A title that
/// does not fit whole is left out: nothing is ever cut in the middle.
struct Rule<'a> {
    c: &'a mut Canvas,
    y: usize,
    next: usize,
    limit: usize,
}

fn rule<'a>(c: &'a mut Canvas, g: &Glyphs, y: usize, left: char, right: char) -> Rule<'a> {
    let w = c.w.min(MAX_W);
    for i in 1..w.saturating_sub(1) {
        c.set_frame(i, y, g.hl);
    }
    c.set_frame(0, y, left);
    c.set_frame(w.saturating_sub(1), y, right);
    Rule { c, y, next: 2, limit: w.saturating_sub(2) }
}

impl Rule<'_> {
    fn place(&mut self, at: usize, t: &Text) {
        self.c.set(at, self.y, ' ', Style::PLAIN);
        let end = self.c.text(at + 1, self.y, t);
        self.c.set(end, self.y, ' ', Style::PLAIN);
    }

    /// A title at the right end of the line.
    fn right(mut self, t: &Text) -> Self {
        let len = t.width();
        if len > 0 && self.limit >= len + 2 + self.next {
            let at = self.limit - len - 2;
            self.place(at, t);
            self.limit = at.saturating_sub(1);
        }
        self
    }

    /// A title from the given column, or right after the previous one when
    /// that column is taken.
    fn at(mut self, col: usize, t: &Text) -> Self {
        let at = x(col).max(self.next);
        let len = t.width();
        if len > 0 && at + len + 2 <= self.limit {
            self.place(at, t);
            self.next = at + len + 3;
        }
        self
    }

    fn fits(&self, col: usize, t: &Text) -> bool {
        x(col).max(self.next) + t.width() + 2 <= self.limit
    }
}

/// The two sides of the frame on a content row.
fn sides(c: &mut Canvas, g: &Glyphs, y: usize) {
    let w = c.w.min(MAX_W);
    c.set_frame(0, y, g.vl);
    c.set_frame(w.saturating_sub(1), y, g.vl);
}

fn label(c: &mut Canvas, g: &Glyphs, y: usize, name: &str) {
    sides(c, g, y);
    c.put(x(3), y, Style::LABEL, name);
}

fn title(s: &str) -> Text {
    Text::new().c(Style::TITLE, s)
}

/// Top line: host name and screen-specific texts on the left, clock and the
/// key that switches screen (with the screen it leads to) on the right.
fn top_line(app: &App, c: &mut Canvas, g: &Glyphs, extra: &[Text], target: &str) {
    let w = c.w.min(MAX_W);
    let (h, m, s) = crate::sys::local_hms();
    let mut right = Text::new().v(format_args!("{h:02}:{m:02}:{s:02}"));
    if !app.once && w >= 60 {
        right = right.c(Style::FRAME, format_args!(" {} ", g.hl)).v("[Tab] ").d(format_args!("{} {target}", g.arrow));
    }
    let mut host = title(&app.hw.host);
    if app.paused {
        host = host.c(Style::WARN, " [PAUSED]");
    }
    let mut r = rule(c, g, 0, g.tl, g.tr).right(&right).at(3, &host);
    for t in extra {
        r = r.at(3, t);
    }
}

fn status_text(h: &Held) -> Text {
    match h.level {
        0 => Text::new().c(Style::OK, "OK"),
        1 => Text::new().v(&h.msg),
        2 => Text::new().c(Style::WARN, &h.msg),
        3 => Text::new().c(Style::ORANGE, &h.msg),
        _ => Text::new().c(Style::ALERT, format_args!(" {} ", h.msg)),
    }
}

/// Bottom line: the peaks of the session. A peak that has not happened yet
/// takes no room; when the line is too short for everything, the lowest GPU
/// clock under load gets a shorter label, then is left out.
fn peaks_line(app: &App, c: &mut Canvas, g: &Glyphs, y: usize, detail: bool) {
    let a = &app.alerts;
    let deg = |milli: i64| Text::new().v(milli / 1000).d(format_args!("{}C", g.deg));
    let pkg = Text::new().d("CPU pkg ").add(&deg(a.peak_pkg));
    let mut r = rule(c, g, y, g.bl, g.br);
    if app.hw.gpu.is_some() {
        r = r.at(3, &title("peaks").d("  GPU junction ").add(&deg(a.peak_gpu_hot))).at(3, &pkg);
    } else {
        r = r.at(3, &title("peaks").v("  ").add(&pkg));
    }
    if a.brief_throttles > 0 {
        r = r.at(3, &Text::new().d("brief throttles ").v(a.brief_throttles));
    }
    if detail && a.min_gpu_clk > 0 {
        let long = Text::new().d("GPU core min under load ").v(a.min_gpu_clk).d(" MHz");
        let short = Text::new().d("GPU core min ").v(a.min_gpu_clk).d(" MHz");
        let pick = if r.fits(3, &long) { &long } else { &short };
        r.at(3, pick);
    }
}

fn watts(tenths: Option<u64>) -> Text {
    match tenths {
        Some(w) => Text::new().v(format_args!("{}.{}", w / 10, w % 10)).d(" W"),
        None => na().d(" W"),
    }
}

fn used_total_gb(used: Option<u64>, total: u64) -> Text {
    match used {
        Some(u) => Text::new().v(format_args!("{}/{}", gb(u), gb(total))).d(" GB"),
        None => na(),
    }
}

fn rpm(v: Option<i64>) -> Text {
    v.map_or_else(na, |v| Text::new().v(v).d(" rpm"))
}

/// Case fans: "883/789/865"; `None` when the machine has none.
fn fan_list(fans: &[Option<i64>]) -> Option<Text> {
    if fans.is_empty() {
        return None;
    }
    let mut t = Text::new();
    for (i, f) in fans.iter().enumerate() {
        if i > 0 {
            t = t.v("/");
        }
        t = match f {
            Some(v) => t.v(v),
            None => t.d("n/a"),
        };
    }
    Some(t)
}

fn liquid(t: Option<i64>, g: &Glyphs) -> Text {
    let l = Text::new().d("liquid ");
    match t {
        Some(t) => l.v(format_args!("{}.{}", t / 1000, t / 100 % 10)).d(format_args!("{}C", g.deg)),
        None => l.add(&na()),
    }
}

/// Thresholds (warning, critical) below a critical limit, in millidegrees.
fn below(crit: Option<i64>, warn: i64, critical: i64) -> (Option<i64>, Option<i64>) {
    (crit.map(|c| c - warn * 1000), crit.map(|c| c - critical * 1000))
}

// ───────────────────────────────── summary ───────────────────────────────────

/// Summary: 12 rows by 80 columns. Four rows with bar and history, the line
/// naming the main process, three rows, status, and the peaks on the bottom
/// line. A wider window makes the histories longer; from 19 rows the five
/// busiest processes are listed too.
fn summary(app: &mut App, c: &mut Canvas, g: &Glyphs) -> usize {
    let w = c.w.min(MAX_W);
    let h = c.h;
    let proc_rows = if h >= 19 { 5 } else { 0 };
    if proc_rows > 0 {
        let plan = cpu_table_plan(3, w);
        app.prepare_rows(proc_rows, 0, plan.cmd_w > 0);
    }
    let app = &*app;
    let d = &app.d;
    // histories: from column 66 to the right edge
    let gw = if g.graph == GraphStyle::None || w < 72 { 0 } else { (w - 67).min(MAX_GRAPH) };
    let gx = x(66);
    top_line(app, c, g, &[], "details");
    let mut y = 1;

    label(c, g, y, "CPU");
    pct_bar(c, x(11), y, d.cpu_total, g);
    let crit = app.hw.pkg_crit.map(|t| t - CPU_T_CRIT * 1000);
    c.text(x(28), y, &Text::new().d("pkg ").add(&temp(d.pkg_temp, app.hw.pkg_max, crit, g)));
    c.text(x(43), y, &d.khz_avg.map_or_else(na, |k| Text::new().v(ghz(k))).d(" GHz"));
    c.text(x(55), y, &watts(d.cpu_watts));
    spark(c, gx, y, gw, &app.hist.cpu, g);
    y += 1;

    label(c, g, y, "RAM");
    pct_bar(c, x(11), y, app.ram_pct(), g);
    match d.mem {
        Some(m) => {
            c.text(x(28), y, &used_total_gb(Some(m.total - m.avail), m.total));
            // swap in use takes room only when there is some to show
            let swap = m.swap_total - m.swap_free;
            if gb(swap) != "0.0" {
                c.text(x(43), y, &Text::new().d("swap ").v(gb(swap)).d(" GB"));
            }
        }
        None => {
            c.text(x(28), y, &na());
        }
    }
    spark(c, gx, y, gw, &app.hist.ram, g);
    y += 1;

    if let Some(gpu) = &app.hw.gpu {
        label(c, g, y, "GPU");
        pct_bar(c, x(11), y, Some(d.gpu.use_pct), g);
        let (warn, crit) = below(gpu.crit_hot, GPU_T_WARN, GPU_T_CRIT);
        c.text(x(28), y, &Text::new().d("junction ").add(&temp(d.gpu.hot, warn, crit, g)));
        // at rest the driver reports no core clock: say that it is the clock that idles
        c.text(x(43), y, &if d.gpu.clk > 0 { Text::new().v(d.gpu.clk).d(" MHz") } else { Text::new().d("clock").v(" idle") });
        c.text(x(55), y, &Text::new().v(format_args!("{}/{}", d.gpu.power_w, d.gpu.cap_w)).d(" W"));
        spark(c, gx, y, gw, &app.hist.gpu, g);
        y += 1;
        label(c, g, y, "VRAM");
        pct_bar(c, x(11), y, app.vram_pct(), g);
        c.text(x(28), y, &used_total_gb(d.gpu.vram_used_kb, gpu.vram_total_kb));
        spark(c, gx, y, gw, &app.hist.vram, g);
        y += 1;
    } else {
        label(c, g, y, "GPU");
        c.put(x(11), y, Style::PLAIN, "no AMD card found");
        y += 1;
    }

    // the line under the histories states their scale and the time they
    // cover, and names the main process when there is one worth naming
    let mut r = rule(c, g, y, g.ml, g.mr);
    if gw > 0 {
        r = r.right(&Text::new().d(format_args!("0-100% {} {} s", g.dot, seconds(gw, SAMPLE_S))));
    }
    if let Some(m) = &app.main_proc {
        let head = title("top").v(format_args!("    {:<15}  ", m.name)).add(&pct10(m.pct10)).d(" cpu");
        let ram = head.clone().v("  ").add(&mem(m.rss_kb)).d(" ram");
        let vram = ram.clone().v("  ").add(&mem(m.vram_kb)).d(" vram");
        let pick = if m.vram_kb > 0 && r.fits(3, &vram) {
            &vram
        } else if r.fits(3, &ram) {
            &ram
        } else {
            &head
        };
        r.at(3, pick);
    }
    y += 1;

    label(c, g, y, "DISK");
    let total = d.disk_rate.iter().flatten().fold(None, |a: Option<(u64, u64)>, &(r, w)| Some(a.map_or((r, w), |t| (t.0 + r, t.1 + w))));
    c.text(x(11), y, &Text::new().d("R ").add(&rate_opt(total.map(|t| t.0))));
    c.text(x(28), y, &Text::new().d("W ").add(&rate_opt(total.map(|t| t.1))));
    if app.hw.disks.iter().any(|k| k.temp.is_some()) {
        // the hottest NVMe, judged against its own limit
        let hottest = app.hw.disks.iter().zip(&d.disk_temp).filter_map(|(k, t)| t.map(|t| (t, k.temp_crit))).max_by_key(|v| v.0);
        let (warn, crit) = below(hottest.and_then(|v| v.1), NVME_T_WARN, NVME_T_CRIT);
        c.text(x(43), y, &Text::new().d("NVMe ").add(&temp(hottest.map(|v| v.0), warn, crit, g)));
    }
    y += 1;

    label(c, g, y, "NET");
    c.text(x(11), y, &Text::new().d(format_args!("{} ", g.down)).add(&rate_opt(d.net_rate.map(|r| r.0))));
    c.text(x(28), y, &Text::new().d(format_args!("{} ", g.up)).add(&rate_opt(d.net_rate.map(|r| r.1))));
    y += 1;

    label(c, g, y, "COOLING");
    c.text(x(11), y, &liquid(d.liquid_temp, g));
    c.text(x(28), y, &Text::new().d("pump ").add(&rpm(d.pump_rpm)));
    let mut fans = Text::new().d("fans ").add(&fan_list(&d.fans).unwrap_or_else(na));
    if app.hw.gpu.is_some() {
        fans = fans.d(format_args!(" {} GPU ", g.dot)).add(&d.gpu.fan_rpm.map_or_else(na, |v| Text::new().v(v))).d(" rpm");
    } else {
        fans = fans.d(" rpm");
    }
    c.text(x(43), y, &fans);
    y += 1;

    if proc_rows > 0 {
        rule(c, g, y, g.ml, g.mr).at(3, &title("cpu processes").d(format_args!(" {0} all users {0} % of one core", g.dot)));
        y += 1;
        let plan = cpu_table_plan(3, w);
        sides(c, g, y);
        cpu_table_header(c, g, y, &plan);
        y += 1;
        for i in 0..proc_rows {
            sides(c, g, y);
            cpu_table_row(app, c, g, y, &plan, i);
            y += 1;
        }
    }

    rule(c, g, y, g.ml, g.mr);
    y += 1;
    label(c, g, y, "STATUS");
    c.text(x(11), y, &status_text(&app.alerts.all));
    y += 1;
    let bottom = y.min(h.saturating_sub(1));
    peaks_line(app, c, g, bottom, false);
    bottom + 1
}

// ───────────────────────────── process tables ────────────────────────────────

/// Columns of the table of the processes by CPU, from what the width allows:
/// the basic columns always, the history of each process from 64 columns,
/// threads and command line from 91.
struct CpuPlan {
    base: usize,
    /// history: first column and width (0 = not shown)
    hist_col: usize,
    hist_w: usize,
    /// threads: column where the number ends (0 = not shown)
    thr_end: usize,
    ram_col: usize,
    cmd_col: usize,
    cmd_w: usize,
}

fn cpu_table_plan(base: usize, w: usize) -> CpuPlan {
    let width = (w.saturating_sub(1)).saturating_sub(base); // columns base ..= w - 2
    let mut p = CpuPlan { base, hist_col: 0, hist_w: 0, thr_end: 0, ram_col: 0, cmd_col: 0, cmd_w: 0 };
    let mut col = base + 38; // after PID, USER, PROCESS and CPU
    if width >= 64 {
        p.hist_col = col + 2;
        p.hist_w = PROC_HIST / 2;
        col = p.hist_col + p.hist_w;
    }
    if width >= 91 {
        p.thr_end = col + 2 + 7;
        col = p.thr_end;
    }
    p.ram_col = col + 2;
    col = p.ram_col + 7;
    if width >= 91 {
        p.cmd_col = col + 2;
        p.cmd_w = (base + width).saturating_sub(p.cmd_col);
    }
    p
}

fn cpu_table_header(c: &mut Canvas, g: &Glyphs, y: usize, p: &CpuPlan) {
    let dim = Style::DIM;
    c.put(x(p.base), y, dim, "PID");
    c.put(x(p.base + 8), y, dim, "USER");
    c.put(x(p.base + 17), y, dim, "PROCESS");
    c.put(x(p.base + 35), y, dim, "CPU");
    if p.hist_w > 0 {
        let secs = PROC_HIST as u64 * PROC_EVERY * SAMPLE_S;
        c.text(x(p.hist_col), y, &Text::new().d(format_args!("0-100% {} {secs} s", g.dot)));
    }
    if p.thr_end > 0 {
        c.put(x(p.thr_end - 7), y, dim, "THREADS");
    }
    c.put(x(p.ram_col + 4), y, dim, "RAM");
    if p.cmd_w >= 7 {
        c.put(x(p.cmd_col), y, dim, "COMMAND");
    }
}

/// History of one process: per cent of one core, capped at 100.
fn proc_spark(c: &mut Canvas, g: &Glyphs, col: usize, y: usize, w: usize, row: &ProcRow) {
    let n = row.hist_len;
    let st = line_colour(row.hist[..n].last().map_or(0, |&v| u32::from(v)));
    let at = Area { x: x(col), y, w, rows: 1 };
    plot(c, at, g, |back| (back < n).then(|| dots(u32::from(row.hist[n - 1 - back]), 0, 100, 1)), |_| st);
}

fn cpu_table_row(app: &App, c: &mut Canvas, g: &Glyphs, y: usize, p: &CpuPlan, i: usize) {
    let Some(row) = app.cpu_rows.get(i) else {
        if i == 0 {
            // until two reads have been compared there is nothing to show:
            // the average over the whole life of a process is not its use now
            let msg = if app.procs.measured { "no process above 0.1%".to_string() } else { format!("measuring{}", g.ellipsis) };
            c.put(x(p.base), y, Style::DIM, &msg);
        }
        return;
    };
    c.text(x(p.base), y, &Text::new().v(row.pid));
    c.put(x(p.base + 8), y, Style::PLAIN, &row.user);
    c.put(x(p.base + 17), y, Style::PLAIN, &row.name);
    c.text(x(p.base + 33), y, &row.pct10.map_or_else(|| Text::new().d("  n/a"), pct10_col));
    if p.hist_w > 0 {
        proc_spark(c, g, p.hist_col, y, p.hist_w, row);
    }
    if p.thr_end > 0 {
        c.text_right(x(p.thr_end), y, &Text::new().v(row.threads));
    }
    c.text(x(p.ram_col), y, &mem_col(row.rss_kb));
    if p.cmd_w >= 7 {
        c.put(x(p.cmd_col), y, Style::PLAIN, &draw::fit(&row.cmd, p.cmd_w, g));
    }
}

// ───────────────────────────────── details ───────────────────────────────────

/// How the rows of the details screen are handed out for a given window.
struct DetailPlan {
    core_rows: usize,
    /// column of the second core cell
    cell2: usize,
    core_graph_w: usize,
    header: bool,
    proc_rows: usize,
    bands: usize,
    /// rows of the GPU table and of the table by memory in the left column
    gpu_rows: usize,
    ram_rows: usize,
    /// first column of the table of the processes by CPU
    cpu_col: usize,
}

fn detail_plan(app: &App, w: usize, h: usize, graphs: bool) -> DetailPlan {
    let hw = &app.hw;
    let has_gpu = hw.gpu.is_some();
    // two columns of cores when both fit, otherwise one
    let cell_w = w.saturating_sub(7) / 2;
    let two = cell_w >= 46 && hw.cores.len() > 1;
    let core_rows = if two { hw.cores.len().div_ceil(2) } else { hw.cores.len() };
    let fixed = 4 + core_rows + 2 + hw.disks.len().max(1) + 2 + if has_gpu { 4 } else { 1 } + 2;
    let left = h.saturating_sub(fixed);
    let header = left >= 2;
    let avail = left.saturating_sub(1).max(1);
    // rows left after the fixed ones: process rows up to 8, then the bands
    // of large graphs, then more process rows
    let mut proc_rows = avail.min(8);
    let mut spare = avail - proc_rows;
    let max_bands = if !graphs || w < 100 {
        0
    } else if w < 140 {
        3
    } else {
        4
    };
    let bands = (spare / (GRAPH_ROWS + 1)).min(max_bands);
    spare -= bands * (GRAPH_ROWS + 1);
    proc_rows += spare.min(PROC_ROWS_MAX - proc_rows);
    // left column: the GPU table, and below it the processes by memory
    // when there are rows enough for both
    let total = app.gprocs.rows.len();
    let (gpu_rows, ram_rows) = if !has_gpu {
        (0, 0)
    } else if proc_rows < 7 {
        (proc_rows, 0)
    } else {
        let gpu_rows = total.clamp(1, if proc_rows < 12 { 3 } else { 5 });
        (gpu_rows, proc_rows - gpu_rows - 2)
    };
    DetailPlan {
        core_rows,
        cell2: if two { 3 + cell_w + 3 } else { 0 },
        core_graph_w: if !graphs {
            0
        } else if two && cell_w >= 56 {
            (cell_w - 48).min(60)
        } else if !two && w >= 62 {
            (w - 52).min(60)
        } else {
            0
        },
        header,
        proc_rows,
        bands,
        gpu_rows,
        ram_rows,
        cpu_col: if has_gpu { 52 } else { 3 },
    }
}

/// One core: label, the two threads with percentage and bar, clock,
/// temperature and (in wide windows) the history of the busier thread.
fn core_cell(app: &App, c: &mut Canvas, g: &Glyphs, y: usize, base: usize, i: usize, plan: &DetailPlan) {
    let d = &app.d;
    let core = &app.hw.cores[i];
    c.text(x(base), y, &Text::new().c(Style::LABEL, format_args!("C{}", core.id)));
    pct_bar(c, x(base + 4), y, d.cpu.get(core.a).copied(), g);
    if let Some(b) = core.b {
        pct_bar(c, x(base + 21), y, d.cpu.get(b).copied(), g);
    }
    // the two threads of a core share the same clock
    c.put(x(base + 38), y, Style::PLAIN, &ghz(d.core_khz[i]));
    let crit = app.hw.pkg_crit.map(|t| t - CPU_T_CRIT * 1000);
    c.text(x(base + 43), y, &temp_num(d.core_temp[i], app.hw.pkg_max, crit));
    if plan.core_graph_w > 0 {
        spark(c, x(base + 48), y, plan.core_graph_w, &app.hist.cores[i], g);
    }
}

/// Colours of the rows of a temperature graph: green shades below the
/// warning threshold, then the colours of the alerts (a row is "warning"
/// when its top is above the threshold, "critical" when its middle is).
fn temp_row_style(row: usize, lo: i64, hi: i64, warn: i64, crit: i64) -> Style {
    let rows = GRAPH_ROWS as i64;
    let span = (hi - lo).max(1);
    let r = row as i64;
    if lo * 2 + (2 * r + 1) * span / rows >= crit * 2 {
        grad(100)
    } else if lo + (r + 1) * span / rows > warn {
        grad(USE_WARN)
    } else {
        grad(((r + 1) * (i64::from(USE_WARN) - 1) / rows) as u32)
    }
}

/// A large graph with its title: what it shows, its scale, the time it covers.
struct Big<'a> {
    name: &'a str,
    ring: &'a Ring,
    lo: u32,
    hi: u32,
    scale: String,
    /// (warning, critical) in the unit of the graph, for temperatures
    limits: Option<(i64, i64)>,
}

fn big_title(b: &Big, w: usize, g: &Glyphs) -> Text {
    title(b.name).c(Style::FRAME, format_args!(" {} ", g.hl)).d(format_args!("{} {} last {} s", b.scale, g.dot, seconds(w, SAMPLE_S)))
}

fn big_graph(c: &mut Canvas, g: &Glyphs, col: usize, y: usize, w: usize, b: &Big) {
    let style = |row: usize| match b.limits {
        Some((warn, crit)) => temp_row_style(row, i64::from(b.lo), i64::from(b.hi), warn, crit),
        // a rate or a power is not a problem when it is high: green shades only
        None if b.scale.ends_with('%') => grad(((row + 1) * 100 / GRAPH_ROWS) as u32),
        None => grad(((row + 1) * (USE_WARN as usize - 1) / GRAPH_ROWS) as u32),
    };
    let at = Area { x: x(col), y, w, rows: GRAPH_ROWS };
    plot(c, at, g, |back| b.ring.ago(back).map(|v| dots(v, b.lo, b.hi, GRAPH_ROWS)), style);
}

/// One band of large graphs side by side: title line, then GRAPH_ROWS rows.
fn band(c: &mut Canvas, g: &Glyphs, y: usize, graphs: &[Option<Big>]) {
    let w = c.w.min(MAX_W);
    let n = graphs.len();
    let gw = ((w - 4 - 2 * (n - 1)) / n).min(MAX_GRAPH);
    let mut r = rule(c, g, y, g.ml, g.mr);
    for (i, b) in graphs.iter().enumerate() {
        if let Some(b) = b {
            r = r.at(3 + i * (gw + 2) - usize::from(i > 0), &big_title(b, gw, g));
        }
    }
    for row in 1..=GRAPH_ROWS {
        sides(c, g, y + row);
    }
    for (i, b) in graphs.iter().enumerate() {
        if let Some(b) = b {
            big_graph(c, g, 3 + i * (gw + 2), y + 1, gw, b);
        }
    }
}

/// The bands of large graphs, in order of importance.
fn bands(app: &App, c: &mut Canvas, g: &Glyphs, y: usize, count: usize) {
    let w = c.w.min(MAX_W);
    let h = &app.hist;
    let has_gpu = app.hw.gpu.is_some();
    let half = ((w - 6) / 2).min(MAX_GRAPH);
    let pct = |name: &'static str, ring| Big { name, ring, lo: 0, hi: 100, scale: "0-100%".into(), limits: None };
    let mut y = y;
    if count >= 1 {
        band(c, g, y, &[Some(pct("cpu load", &h.cpu)), has_gpu.then(|| pct("gpu load", &h.gpu))]);
        y += GRAPH_ROWS + 1;
    }
    if count >= 2 {
        let lo = GRAPH_TMIN;
        let temp = |name: &'static str, ring, hi: i64, warn: i64, crit: i64| Big {
            name,
            ring,
            lo: lo as u32,
            hi: hi.max(lo + 1) as u32,
            scale: format!("{lo}-{hi}{}C", g.deg),
            limits: Some((warn, crit)),
        };
        let cpu_hi = app.hw.pkg_crit.map_or(100, |t| t / 1000);
        let cpu_warn = app.hw.pkg_max.map_or(cpu_hi - 18, |t| t / 1000);
        let gpu_hi = app.hw.gpu.as_ref().and_then(|g| g.crit_hot).map_or(110, |t| t / 1000);
        band(
            c,
            g,
            y,
            &[
                Some(temp("cpu pkg", &h.pkg_temp, cpu_hi, cpu_warn, cpu_hi - CPU_T_CRIT)),
                has_gpu.then(|| temp("gpu junction", &h.gpu_temp, gpu_hi, gpu_hi - GPU_T_WARN, gpu_hi - GPU_T_CRIT)),
            ],
        );
        y += GRAPH_ROWS + 1;
    }
    if count >= 3 {
        // CPU power has no fixed maximum: the scale follows what is on
        // screen, in round steps, and is stated in the title
        let top = nice_ceil(u64::from(h.cpu_watts.max_of(half * 2)).div_ceil(10), &[50, 100, 150, 200, 250, 300, 400, 500]);
        let cpu = Big { name: "cpu power", ring: &h.cpu_watts, lo: 0, hi: (top * 10) as u32, scale: format!("0-{top} W"), limits: None };
        let cap = if app.d.gpu.cap_w > 0 {
            app.d.gpu.cap_w
        } else {
            nice_ceil(u64::from(h.gpu_watts.max_of(half * 2)), &[50, 100, 150, 200, 300, 400, 500])
        };
        let gpu = Big { name: "gpu power", ring: &h.gpu_watts, lo: 0, hi: cap as u32, scale: format!("0-{cap} W"), limits: None };
        band(c, g, y, &[Some(cpu), has_gpu.then_some(gpu)]);
        y += GRAPH_ROWS + 1;
    }
    if count >= 4 {
        let quarter = ((w - 4 - 6) / 4).min(MAX_GRAPH);
        let names = [format!("net {}", g.down), format!("net {}", g.up), "disk read".to_string(), "disk write".to_string()];
        let rings = [&h.net_rx, &h.net_tx, &h.disk_r, &h.disk_w];
        let list: Vec<Option<Big>> = names
            .iter()
            .zip(rings)
            .map(|(name, ring)| {
                let top = nice_ceil(u64::from(ring.max_of(quarter * 2)), RATE_STEPS);
                Some(Big {
                    name,
                    ring,
                    lo: 0,
                    hi: top.min(u64::from(u32::MAX)) as u32,
                    scale: format!("0-{}", rate_scale(top)),
                    limits: None,
                })
            })
            .collect();
        band(c, g, y, &list);
    }
}

/// Details: 26 rows by 100 columns at least. CPU and cooling, the cores on
/// two columns, memory, disks and network, the GPU, then the process tables.
/// A taller window gets more process rows and the bands of large graphs; a
/// wider one longer histories and more columns in the tables.
fn details(app: &mut App, c: &mut Canvas, g: &Glyphs) -> usize {
    let w = c.w.min(MAX_W);
    let h = c.h;
    let graphs = g.graph != GraphStyle::None;
    let plan = detail_plan(app, w, h, graphs);
    let cpu_plan = cpu_table_plan(plan.cpu_col, w);
    app.prepare_rows(plan.proc_rows, plan.ram_rows, cpu_plan.cmd_w > 0);
    let app = &*app;
    let d = &app.d;
    let hw = &app.hw;
    let deg_c = format!("{}C", g.deg);

    let mut extra = Vec::new();
    extra.push(d.uptime_cs.map_or_else(|| Text::new().d("up ").add(&na()), |u| Text::new().d("up ").v(uptime(u))));
    extra.push(match d.load {
        Some(l) => Text::new().d("load ").v(format_args!("{} {} {}", hundredths(l[0]), hundredths(l[1]), hundredths(l[2]))),
        None => Text::new().d("load ").add(&na()),
    });
    top_line(app, c, g, &extra, "summary");
    let mut y = 1;

    // CPU: overview and cooling, then the cores
    label(c, g, y, "CPU");
    pct_bar(c, x(11), y, d.cpu_total, g);
    let crit = hw.pkg_crit.map(|t| t - CPU_T_CRIT * 1000);
    let mut pkg = Text::new().d("pkg ").add(&temp(d.pkg_temp, hw.pkg_max, crit, g));
    if let Some(max) = hw.pkg_max {
        pkg = pkg.d(format_args!(" (limit {})", max / 1000));
    }
    c.text(x(28), y, &pkg);
    c.text(x(50), y, &d.khz_avg.map_or_else(na, |k| Text::new().v(ghz(k))).d(" GHz"));
    c.text(x(59), y, &watts(d.cpu_watts));
    c.text(
        x(68),
        y,
        &match d.throttle_ms {
            None => Text::new().d("thermal throttle ").add(&na()),
            Some(0) => Text::new().d("thermal throttle ").v("+0").d(" ms/min"),
            Some(ms) => Text::new().c(Style::ORANGE, format_args!("thermal throttle +{ms} ms/min")),
        },
    );
    y += 1;
    label(c, g, y, "COOLING");
    c.text(x(11), y, &liquid(d.liquid_temp, g));
    c.text(x(28), y, &Text::new().d("pump ").add(&rpm(d.pump_rpm)));
    c.text(x(50), y, &fan_list(&d.fans).map_or_else(|| Text::new().d("fans ").add(&na()), |f| Text::new().d("fans ").add(&f).d(" rpm")));
    c.text(x(74), y, &Text::new().d("chipset ").add(&temp(d.chipset_temp, None, None, g)));
    y += 1;

    let mut r = rule(c, g, y, g.ml, g.mr).at(3, &title("cores"));
    for (i, base) in [3, plan.cell2].into_iter().enumerate() {
        if i == 1 && plan.cell2 == 0 {
            break;
        }
        let dim = |s: &str| Text::new().d(s);
        r = r.at(base + 8, &dim("thread A")).at(base + 25, &dim("thread B")).at(base + 37, &dim("GHz")).at(base + 43, &dim(&deg_c));
        if plan.core_graph_w > 0 {
            r = r.at(base + 47, &Text::new().d(format_args!("load 0-100% {} last {} s", g.dot, seconds(plan.core_graph_w, SAMPLE_S))));
        }
    }
    y += 1;
    for row in 0..plan.core_rows {
        sides(c, g, y);
        core_cell(app, c, g, y, 3, row, &plan);
        if plan.cell2 > 0 && row + plan.core_rows < hw.cores.len() {
            core_cell(app, c, g, y, plan.cell2, row + plan.core_rows, &plan);
        }
        y += 1;
    }

    // system: memory, disks, network
    let mut r = rule(c, g, y, g.ml, g.mr).at(3, &title("system"));
    if !hw.cpu_model.is_empty() {
        r = r.at(3, &Text::new().v(&hw.cpu_model));
    }
    if !hw.os_name.is_empty() {
        r = r.at(3, &Text::new().v(&hw.os_name));
    }
    if !hw.kernel.is_empty() {
        r.at(3, &Text::new().d("kernel ").v(&hw.kernel));
    }
    y += 1;
    label(c, g, y, "MEM");
    pct_bar(c, x(11), y, app.ram_pct(), g);
    match d.mem {
        Some(m) => {
            c.text(x(28), y, &used_total_gb(Some(m.total - m.avail), m.total));
            c.text(x(43), y, &Text::new().d("swap ").v(gb(m.swap_total - m.swap_free)).d(" GB"));
        }
        None => {
            c.text(x(28), y, &na());
        }
    }
    let modules = Text::new().d("RAM ");
    c.text(
        x(58),
        y,
        &match d.ram_temp {
            Some((lo, hi)) if lo / 1000 == hi / 1000 => modules.v(lo / 1000).d(format_args!("{deg_c} ({} modules)", hw.ram_temps.len())),
            Some((lo, hi)) => {
                modules.v(format_args!("{}-{}", lo / 1000, hi / 1000)).d(format_args!("{deg_c} ({} modules)", hw.ram_temps.len()))
            }
            None => modules.add(&na()),
        },
    );
    let psi = |name: &str, v: Option<u64>| match v {
        Some(v) => Text::new().d(format_args!("{name} ")).v(hundredths(v)).d("%"),
        None => Text::new().d(format_args!("{name} ")).add(&na()),
    };
    c.text(x(83), y, &psi("pressure", d.psi_mem));
    y += 1;
    if hw.disks.is_empty() {
        label(c, g, y, "DISK");
        c.text(x(11), y, &na());
        c.text(x(83), y, &psi("I/O wait", d.psi_io));
        y += 1;
    }
    for (i, disk) in hw.disks.iter().enumerate() {
        label(c, g, y, if i == 0 { "DISK" } else { "" });
        c.put(x(11), y, Style::PLAIN, &disk.name);
        c.text(x(28), y, &Text::new().d("R ").add(&rate_opt(d.disk_rate[i].map(|r| r.0))));
        c.text(x(43), y, &Text::new().d("W ").add(&rate_opt(d.disk_rate[i].map(|r| r.1))));
        if disk.temp.is_some() {
            let (warn, crit) = below(disk.temp_crit, NVME_T_WARN, NVME_T_CRIT);
            c.text(x(58), y, &temp(d.disk_temp[i], warn, crit, g));
        }
        if i == 0 {
            c.text(x(83), y, &psi("I/O wait", d.psi_io));
        }
        y += 1;
    }
    label(c, g, y, "NET");
    let net = if hw.net_label.is_empty() { "n/a" } else { &hw.net_label };
    c.put(x(11), y, Style::PLAIN, net);
    let col = if net.len() > 15 { 13 + net.len() } else { 28 };
    c.text(x(col), y, &Text::new().d(format_args!("{} ", g.down)).add(&rate_opt(d.net_rate.map(|r| r.0))));
    c.text(x(col + 15), y, &Text::new().d(format_args!("{} ", g.up)).add(&rate_opt(d.net_rate.map(|r| r.1))));
    let ip = Text::new().d("IPv4 ");
    let ip = match d.ipv4.as_deref() {
        None => ip.add(&na()),
        Some([]) => ip.v("none"),
        Some(list) => list.iter().enumerate().fold(ip, |t, (i, a)| {
            let t = if i > 0 { t.d(format_args!(" {} ", g.dot)) } else { t };
            t.v(format_args!("{}.{}.{}.{}", a[0], a[1], a[2], a[3]))
        }),
    };
    // shown whole or not at all
    let ip_col = (col + 30).max(58);
    if x(ip_col) + ip.width() + 2 <= w {
        c.text(x(ip_col), y, &ip);
    }
    y += 1;

    // GPU
    let gpu_graph_w = if graphs && w >= 100 { (w - 80).min(MAX_GRAPH) } else { 0 };
    let mut r = rule(c, g, y, g.ml, g.mr);
    if gpu_graph_w > 0 && hw.gpu.is_some() {
        r = r.right(&Text::new().d(format_args!("load 0-100% {} last {} s", g.dot, seconds(gpu_graph_w, SAMPLE_S))));
    }
    r = r.at(3, &title("gpu"));
    if let Some(gpu) = &hw.gpu {
        if let Some(model) = gpu.model {
            r = r.at(3, &Text::new().v(model));
        }
        r.at(3, &Text::new().v(format_args!("{} ({})", gpu.name, gpu.id)));
    }
    y += 1;
    if let Some(gpu) = &hw.gpu {
        let gd = &d.gpu;
        label(c, g, y, "GPU");
        pct_bar(c, x(11), y, Some(gd.use_pct), g);
        c.text(x(28), y, &Text::new().d("VRAM ").add(&used_total_gb(gd.vram_used_kb, gpu.vram_total_kb)));
        bar(c, x(46), y, app.vram_pct().unwrap_or(0), 10, g);
        c.text(x(58), y, &Text::new().d("mem. bandwidth ").v(gd.mem_activity).d("%"));
        spark(c, x(79), y, gpu_graph_w, &app.hist.gpu, g);
        y += 1;

        sides(c, g, y);
        c.put(x(11), y, Style::DIM, "temp");
        let t = |name: &str, v: Option<i64>, crit: Option<i64>| {
            let (warn, crit) = below(crit, GPU_T_WARN, GPU_T_CRIT);
            Text::new().d(format_args!("{name} ")).add(&temp(v, warn, crit, g))
        };
        c.text(x(19), y, &t("edge", gd.edge, gpu.crit_edge));
        c.text(x(37), y, &t("junction", gd.hot, gpu.crit_hot));
        c.text(x(55), y, &t("memory", gd.mem, gpu.crit_mem));
        let mut fan = Text::new().d("fan ").add(&gd.fan_rpm.map_or_else(na, |v| Text::new().v(v).d(" rpm")));
        if let Some(p) = gd.fan_pct {
            fan = fan.v(format_args!(" ({p}")).d("%").v(")");
        }
        c.text(x(73), y, &fan);
        y += 1;

        sides(c, g, y);
        c.put(x(11), y, Style::DIM, "power");
        c.text(x(19), y, &Text::new().v(format_args!("{}/{}", gd.power_w, gd.cap_w)).d(" W"));
        c.text(x(37), y, &if gd.clk > 0 { Text::new().d("core ").v(gd.clk).d(" MHz") } else { Text::new().d("core clock").v(" idle") });
        c.text(x(55), y, &Text::new().d("memory ").v(gd.mem_clk).d(" MHz"));
        c.text(
            x(73),
            y,
            &match gd.pcie {
                Some((width, speed)) => Text::new().d("PCIe ").v(speed / 10).d(" GT/s").v(format_args!(" x{width}")),
                None => Text::new().d("PCIe ").add(&na()),
            },
        );
        y += 1;

        sides(c, g, y);
        c.put(x(11), y, Style::DIM, "status");
        c.text(x(19), y, &status_text(&app.alerts.gpu));
        y += 1;
    } else {
        label(c, g, y, "GPU");
        c.put(x(11), y, Style::PLAIN, "no AMD card found");
        y += 1;
    }

    if plan.bands > 0 {
        bands(app, c, g, y, plan.bands);
        y += plan.bands * (GRAPH_ROWS + 1);
    }

    // processes: GPU clients (and the biggest by memory) on the left, the
    // busiest by CPU on the right
    let total = app.gprocs.rows.len();
    let mut r = rule(c, g, y, g.ml, g.mr);
    if hw.gpu.is_some() {
        let mut t = title("gpu processes").d(format_args!(" {} ", g.dot));
        if total > plan.gpu_rows {
            t = t.d(format_args!("{} of {total} {} ", plan.gpu_rows, g.dot));
        }
        r = r.at(3, &t.d("own user, compute: all users"));
    }
    r.at(plan.cpu_col - usize::from(hw.gpu.is_some()), &title("cpu processes").d(format_args!(" {0} all users {0} % of one core", g.dot)));
    y += 1;
    let dim = Style::DIM;
    if plan.header {
        sides(c, g, y);
        if hw.gpu.is_some() {
            c.put(x(3), y, dim, "PID");
            c.put(x(11), y, dim, "PROCESS");
            c.put(x(27), y, dim, "TYPE");
            c.put(x(39), y, dim, "VRAM");
            c.put(x(46), y, dim, "USE");
        }
        cpu_table_header(c, g, y, &cpu_plan);
        y += 1;
    }
    for i in 0..plan.proc_rows {
        sides(c, g, y);
        if hw.gpu.is_some() {
            if i < plan.gpu_rows {
                match app.gprocs.rows.get(i) {
                    Some(p) => {
                        c.text(x(3), y, &Text::new().v(p.pid));
                        c.put(x(11), y, Style::PLAIN, &p.name);
                        c.put(x(27), y, Style::PLAIN, if p.kind == Kind::Compute { "compute" } else { "graphics" });
                        c.text(x(36), y, &mem_col(p.vram_kb));
                        c.text(x(45), y, &p.pct.map_or_else(|| Text::new().d(" n/a"), |v| Text::new().v(format_args!("{v:>3}")).d("%")));
                    }
                    None if i == 0 => {
                        c.put(x(3), y, dim, "no process using VRAM");
                    }
                    None => {}
                }
            } else if plan.ram_rows > 0 && i == plan.gpu_rows {
                // a line of the frame across the left column only
                c.set_frame(0, y, g.ml);
                for col in 2..=49 {
                    c.set(x(col), y, g.hl, Style::FRAME);
                }
                let t = title("memory").d(format_args!(" {} all users {} top by RAM", g.dot, g.dot));
                c.set(x(3), y, ' ', Style::PLAIN);
                let end = c.text(x(4), y, &t);
                c.set(end, y, ' ', Style::PLAIN);
            } else if plan.ram_rows > 0 && i == plan.gpu_rows + 1 {
                c.put(x(3), y, dim, "PID");
                c.put(x(11), y, dim, "USER");
                c.put(x(20), y, dim, "PROCESS");
                c.put(x(40), y, dim, "RAM");
                c.put(x(45), y, dim, "% RAM");
            } else if plan.ram_rows > 0 {
                if let Some(p) = app.ram_rows.get(i - plan.gpu_rows - 2) {
                    c.text(x(3), y, &Text::new().v(p.pid));
                    c.put(x(11), y, Style::PLAIN, &p.user);
                    c.put(x(20), y, Style::PLAIN, &p.name);
                    c.text(x(36), y, &mem_col(p.rss_kb));
                    if let Some(m) = d.mem {
                        c.text(x(45), y, &pct10_col((p.rss_kb * 1000 / m.total).min(1000) as u32));
                    }
                }
            }
        }
        cpu_table_row(app, c, g, y, &cpu_plan, i);
        y += 1;
    }

    let bottom = y.min(h.saturating_sub(1));
    peaks_line(app, c, g, bottom, true);
    bottom + 1
}
