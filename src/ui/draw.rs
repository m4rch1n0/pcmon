//! Bars, graphs and the formatting of values. Labels and units are grey,
//! values keep the terminal's own colour so that the numbers stand out.

use super::{Canvas, Glyphs, GraphStyle, Style, Text};
use crate::config::*;
use crate::history::Ring;

/// Colour for the percentage `p`: the three ramps cover the percentages
/// below USE_WARN, from USE_WARN and from USE_CRIT.
pub fn grad(p: u32) -> Style {
    let p = p.min(100);
    let pick = |ramp: &[u8], pos: u32, span: u32| ramp[((pos * ramp.len() as u32 / span.max(1)) as usize).min(ramp.len() - 1)];
    Style::fg(if p >= USE_CRIT {
        pick(RAMP_CRIT, p - USE_CRIT, 101 - USE_CRIT)
    } else if p >= USE_WARN {
        pick(RAMP_WARN, p - USE_WARN, USE_CRIT - USE_WARN)
    } else {
        pick(RAMP_OK, p, USE_WARN)
    })
}

/// Colour of a one-row graph whose latest value is `p`: never the darkest
/// shades of the ramp, so that the line of dots stands out.
pub fn line_colour(p: u32) -> Style {
    grad(p.max(35))
}

/// A bar `w` characters wide. Every character of the full part takes the
/// colour of its own position, so a bar shades from green to red as it
/// grows; the empty part is dark grey.
pub fn bar(c: &mut Canvas, x: usize, y: usize, pct: u32, w: usize, g: &Glyphs) {
    let full = ((pct.min(100) as usize * w) + 50) / 100;
    for i in 0..w {
        if i < full {
            c.set(x + i, y, g.bar_on, grad(((i + 1) * 100 / w) as u32));
        } else {
            c.set(x + i, y, g.bar_off, Style::EMPTY);
        }
    }
}

/// "100% ▬▬▬▬▬▬▬▬▬▬": percentage on four columns, a space, a bar of ten.
pub fn pct_bar(c: &mut Canvas, x: usize, y: usize, pct: Option<u32>, g: &Glyphs) {
    match pct {
        Some(p) => {
            c.text(x, y, &Text::new().v(format_args!("{:>3}", p.min(100))).d("%"));
            bar(c, x + 5, y, p, 10, g);
        }
        None => {
            c.text(x, y, &Text::new().d(" n/a"));
            bar(c, x + 5, y, 0, 10, g);
        }
    }
}

const LEFT_DOTS: [u32; 5] = [0x00, 0x40, 0x44, 0x46, 0x47];
const RIGHT_DOTS: [u32; 5] = [0x00, 0x80, 0xa0, 0xb0, 0xb8];
const BLOCKS: [char; 5] = [' ', '▂', '▄', '▆', '█'];
const ASCII: [char; 5] = [' ', '.', ':', '|', '#'];

/// Height of a sample in dots (four per row): `lo` maps to the bottom and
/// `hi` to the top. Never less than one dot, so the line never breaks.
pub fn dots(v: u32, lo: u32, hi: u32, rows: usize) -> u32 {
    let span = u64::from(hi.saturating_sub(lo).max(1));
    let pos = u64::from(v.clamp(lo, hi.max(lo)) - lo);
    let top = rows as u64 * 4;
    (((pos * top * 2 + span) / (span * 2)).min(top) as u32).max(1)
}

/// Where a graph goes: top-left corner, width in characters, height in rows.
#[derive(Clone, Copy)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub rows: usize,
}

/// Draws a history `w` characters wide and `rows` high, newest sample at the
/// right. `level(back)` gives the height in dots of the sample taken `back`
/// samples ago, or `None` where there is no sample yet. Each character shows
/// two samples side by side. Only the stroke is drawn: no background.
pub fn plot(c: &mut Canvas, at: Area, g: &Glyphs, level: impl Fn(usize) -> Option<u32>, style: impl Fn(usize) -> Style) {
    let Area { x, y, w, rows } = at;
    if g.graph == GraphStyle::None {
        return;
    }
    for col in 0..w {
        let back = (w - 1 - col) * 2;
        let (left, right) = (level(back + 1).unwrap_or(0), level(back).unwrap_or(0));
        for r in 0..rows {
            let part = |lv: u32| lv.saturating_sub(r as u32 * 4).min(4) as usize;
            let (l, rt) = (part(left), part(right));
            let ch = match g.graph {
                GraphStyle::Braille => char::from_u32(0x2800 + (LEFT_DOTS[l] | RIGHT_DOTS[rt])).unwrap_or(' '),
                GraphStyle::Blocks => BLOCKS[l.max(rt)],
                _ => ASCII[l.max(rt)],
            };
            c.set(x + col, y + rows - 1 - r, ch, style(r));
        }
    }
}

/// One-row history of a percentage.
pub fn spark(c: &mut Canvas, x: usize, y: usize, w: usize, ring: &Ring, g: &Glyphs) {
    let st = line_colour(ring.ago(0).unwrap_or(0));
    plot(c, Area { x, y, w, rows: 1 }, g, |back| ring.ago(back).map(|v| dots(v, 0, 100, 1)), |_| st);
}

/// Seconds covered by a graph `w` characters wide.
pub fn seconds(w: usize, sample_s: u64) -> u64 {
    w as u64 * 2 * sample_s
}

/// Smallest value of `steps` that is not below `v` (the last one otherwise).
pub fn nice_ceil(v: u64, steps: &[u64]) -> u64 {
    steps.iter().copied().find(|&s| s >= v).unwrap_or(steps[steps.len() - 1])
}

/// Scale steps for data rates, in bytes per second: 100 kB/s to 5 GB/s.
pub const RATE_STEPS: &[u64] = &[
    100 << 10,
    200 << 10,
    500 << 10,
    1 << 20,
    2 << 20,
    5 << 20,
    10 << 20,
    20 << 20,
    50 << 20,
    100 << 20,
    200 << 20,
    500 << 20,
    1 << 30,
    2 << 30,
    5 << 30,
];

/// A scale end from RATE_STEPS as text: "100 kB/s", "2 MB/s".
pub fn rate_scale(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{} GB/s", bytes >> 30)
    } else if bytes >= 1 << 20 {
        format!("{} MB/s", bytes >> 20)
    } else {
        format!("{} kB/s", bytes >> 10)
    }
}

// ─────────────────────────────── values as text ──────────────────────────────

pub fn na() -> Text {
    Text::new().d("n/a")
}

/// "69°C" from millidegrees: the unit in grey, everything yellow or red from
/// the given thresholds. `n/a` when the sensor cannot be read.
pub fn temp(t: Option<i64>, warn: Option<i64>, crit: Option<i64>, g: &Glyphs) -> Text {
    let Some(t) = t else { return na() };
    let unit = format_args!("{}C", g.deg).to_string();
    if crit.is_some_and(|c| t >= c) {
        Text::new().c(Style::CRIT, t / 1000).c(Style::CRIT, unit)
    } else if warn.is_some_and(|w| t >= w) {
        Text::new().c(Style::WARN, t / 1000).c(Style::WARN, unit)
    } else {
        Text::new().v(t / 1000).d(unit)
    }
}

/// Like `temp` but without the unit, right-aligned on three columns: for
/// columns that carry the unit in their header.
pub fn temp_num(t: Option<i64>, warn: Option<i64>, crit: Option<i64>) -> Text {
    let Some(t) = t else { return na() };
    let st = if crit.is_some_and(|c| t >= c) {
        Style::CRIT
    } else if warn.is_some_and(|w| t >= w) {
        Style::WARN
    } else {
        Style::PLAIN
    };
    Text::new().c(st, format_args!("{:>3}", t / 1000))
}

/// kB as GB with one decimal: "5.5".
pub fn gb(kb: u64) -> String {
    let tenths = (kb * 10 + 524_288) / 1_048_576;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// Number and unit of an amount of memory: ("3.1", "GB") or ("62", "MB").
pub fn mem_parts(kb: u64) -> (String, &'static str) {
    if kb >= 1_048_576 {
        (gb(kb), "GB")
    } else {
        (((kb + 512) / 1024).to_string(), "MB")
    }
}

/// "3.1 GB", or "62 MB" below 1 GB.
pub fn mem(kb: u64) -> Text {
    let (n, unit) = mem_parts(kb);
    Text::new().v(n).d(format_args!(" {unit}"))
}

/// The same on seven columns, right-aligned, for tables.
pub fn mem_col(kb: u64) -> Text {
    let (n, unit) = mem_parts(kb);
    Text::new().v(format_args!("{n:>4}")).d(format_args!(" {unit}"))
}

/// Bytes per second: "120 MB/s", "1.4 MB/s", "292 kB/s".
pub fn rate(bps: u64) -> Text {
    if bps >= 10 << 20 {
        Text::new().v(bps >> 20).d(" MB/s")
    } else if bps >= 1 << 20 {
        let t = (bps * 10) >> 20;
        Text::new().v(format_args!("{}.{}", t / 10, t % 10)).d(" MB/s")
    } else {
        Text::new().v(bps >> 10).d(" kB/s")
    }
}

pub fn rate_opt(bps: Option<u64>) -> Text {
    bps.map_or_else(na, rate)
}

/// kHz as GHz with one decimal: "4.5".
pub fn ghz(khz: u64) -> String {
    format!("{}.{}", khz / 1_000_000, khz / 100_000 % 10)
}

/// Tenths of a per cent: "98%", or "0.7%" below ten.
pub fn pct10(v: u32) -> Text {
    if v >= 100 {
        Text::new().v(v / 10).d("%")
    } else {
        Text::new().v(format_args!("{}.{}", v / 10, v % 10)).d("%")
    }
}

/// The same on five columns, right-aligned.
pub fn pct10_col(v: u32) -> Text {
    let num = if v >= 100 { format!("{}", v / 10) } else { format!("{}.{}", v / 10, v % 10) };
    Text::new().v(format_args!("{num:>4}")).d("%")
}

/// Hundredths as "12.34".
pub fn hundredths(v: u64) -> String {
    format!("{}.{:02}", v / 100, v % 100)
}

pub fn uptime(cs: u64) -> String {
    let s = cs / 100;
    if s >= 86400 {
        format!("{}d {}h", s / 86400, s % 86400 / 3600)
    } else {
        format!("{}h {}m", s / 3600, s % 3600 / 60)
    }
}

/// Cuts text to `w` columns; a cut is marked with an ellipsis, never silent.
pub fn fit(s: &str, w: usize, g: &Glyphs) -> String {
    if s.chars().count() <= w {
        return s.to_string();
    }
    let ell = g.ellipsis.chars().count();
    if w <= ell {
        return String::new();
    }
    let mut out: String = s.chars().take(w - ell).collect();
    out.truncate(out.trim_end().len());
    out.push_str(g.ellipsis);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_formats() {
        assert_eq!(gb(5_767_168), "5.5");
        assert_eq!(gb(65_756_284), "62.7");
        assert_eq!(mem_parts(1_048_576), ("1.0".to_string(), "GB"));
        assert_eq!(mem_parts(63_000), ("62".to_string(), "MB"));
        assert_eq!(ghz(4_512_345), "4.5");
        assert_eq!(hundredths(1204), "12.04");
        assert_eq!(uptime(43_200_057), "5d 0h");
        assert_eq!(uptime(372_000), "1h 2m");
        assert_eq!(rate(299_008).width(), "292 kB/s".len());
        assert_eq!(pct10(7).width(), 4);
        assert_eq!(pct10_col(1874).width(), 5);
        assert_eq!(rate_scale(100 << 10), "100 kB/s");
        assert_eq!(rate_scale(2 << 20), "2 MB/s");
        assert_eq!(nice_ceil(150_000, RATE_STEPS), 200 << 10);
        assert_eq!(nice_ceil(0, RATE_STEPS), 100 << 10);
        assert_eq!(nice_ceil(u64::MAX, RATE_STEPS), 5 << 30);
    }

    #[test]
    fn graph_levels() {
        assert_eq!(dots(0, 0, 100, 1), 1);
        assert_eq!(dots(100, 0, 100, 1), 4);
        assert_eq!(dots(50, 0, 100, 5), 10);
        assert_eq!(dots(500, 0, 100, 5), 20);
        assert_eq!(dots(10, 20, 110, 5), 1);
        assert_eq!(dots(5, 7, 7, 2), 1); // empty scale: no division by zero
    }

    #[test]
    fn gradient_ends() {
        assert_eq!(grad(0), Style::fg(RAMP_OK[0]));
        assert_eq!(grad(69), Style::fg(RAMP_OK[RAMP_OK.len() - 1]));
        assert_eq!(grad(70), Style::fg(RAMP_WARN[0]));
        assert_eq!(grad(100), Style::fg(RAMP_CRIT[RAMP_CRIT.len() - 1]));
        assert_eq!(grad(1000), grad(100));
    }

    #[test]
    fn cut_text_is_marked() {
        let g = Glyphs::new(true, true, None, None);
        assert_eq!(fit("short", 10, &g), "short");
        assert_eq!(fit("python3 train.py --epochs 90", 12, &g), "python3 tra…");
        assert_eq!(fit("python3 train.py", 8, &g), "python3…");
        assert_eq!(fit("abc", 1, &g), "");
    }
}
