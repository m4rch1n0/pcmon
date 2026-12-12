//! Drawing. A screen is drawn on a `Canvas`, a grid of characters with a
//! style each; the terminal then receives only the cells that changed since
//! the previous frame. Every character used is one column wide.

pub mod draw;
pub mod screens;

use std::fmt::{Display, Write as _};

use crate::config::*;

/// Foreground colour of the 256-colour palette, optionally bold; `ALERT` is
/// the only style with a background (critical messages).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Style(u16);

impl Style {
    const HAS_FG: u16 = 0x100;
    const BOLD: u16 = 0x200;
    const ALERT_BIT: u16 = 0x400;

    pub const PLAIN: Style = Style(0);
    pub const DIM: Style = Style::fg(LABEL_GREY);
    pub const FRAME: Style = Style::fg(FRAME_COLOUR);
    pub const TITLE: Style = Style::fg(TITLE_COLOUR).bold();
    pub const LABEL: Style = Style::fg(LABEL_COLOUR);
    pub const EMPTY: Style = Style::fg(EMPTY_GREY);
    pub const OK: Style = Style::fg(2);
    pub const WARN: Style = Style::fg(3);
    pub const ORANGE: Style = Style::fg(208);
    pub const CRIT: Style = Style::fg(1);
    pub const ALERT: Style = Style(Style::ALERT_BIT);

    pub const fn fg(colour: u8) -> Style {
        Style(Style::HAS_FG | colour as u16)
    }

    pub const fn bold(self) -> Style {
        Style(self.0 | Style::BOLD)
    }

    /// The escape sequence that selects this style, starting from a reset.
    pub fn sgr(self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        if self.0 & Style::ALERT_BIT != 0 {
            out.extend_from_slice(b";1;97;41");
        } else {
            if self.0 & Style::BOLD != 0 {
                out.extend_from_slice(b";1");
            }
            if self.0 & Style::HAS_FG != 0 {
                let _ = std::io::Write::write_fmt(out, format_args!(";38;5;{}", self.0 & 0xff));
            }
        }
        out.push(b'm');
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub st: Style,
}

const BLANK: Cell = Cell { ch: ' ', st: Style::PLAIN };

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    /// rows taken by the frame drawn last
    pub used: usize,
    /// content is drawn only left of this column: in a window narrower than
    /// a screen needs, text stops inside the frame instead of running over it
    pub clip: usize,
    cells: Vec<Cell>,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, used: 0, clip: w, cells: vec![BLANK; w * h] }
    }

    pub fn clear(&mut self) {
        self.cells.fill(BLANK);
        self.used = 0;
    }

    /// Makes this canvas equal to `other` without a new allocation when the
    /// size is the same.
    pub fn copy_from(&mut self, other: &Canvas) {
        self.w = other.w;
        self.h = other.h;
        self.used = other.used;
        self.clip = other.clip;
        self.cells.clone_from(&other.cells);
    }

    pub fn row(&self, y: usize) -> &[Cell] {
        &self.cells[y * self.w..(y + 1) * self.w]
    }

    pub fn set(&mut self, x: usize, y: usize, ch: char, st: Style) {
        if x < self.clip && y < self.h {
            self.cells[y * self.w + x] = Cell { ch, st };
        }
    }

    /// Like `set`, for the lines of the frame: not subject to the clip.
    pub fn set_frame(&mut self, x: usize, y: usize, ch: char) {
        if x < self.w && y < self.h {
            self.cells[y * self.w + x] = Cell { ch, st: Style::FRAME };
        }
    }

    /// Writes text from column `x` (clipped at the right edge) and returns
    /// the column after it.
    pub fn put(&mut self, x: usize, y: usize, st: Style, s: &str) -> usize {
        let mut x = x;
        for ch in s.chars() {
            self.set(x, y, ch, st);
            x += 1;
        }
        x
    }

    pub fn text(&mut self, x: usize, y: usize, t: &Text) -> usize {
        let mut x = x;
        let mut start = 0;
        for &(st, end) in &t.runs {
            x = self.put(x, y, st, &t.s[start..end]);
            start = end;
        }
        x
    }

    /// Text ending at column `x_end` (exclusive).
    pub fn text_right(&mut self, x_end: usize, y: usize, t: &Text) {
        self.text(x_end.saturating_sub(t.width()), y, t);
    }
}

/// A short piece of text made of runs, each with its own style.
#[derive(Default, Clone)]
pub struct Text {
    s: String,
    runs: Vec<(Style, usize)>,
}

impl Text {
    pub fn new() -> Text {
        Text::default()
    }

    /// Adds a run in the given style.
    pub fn c(mut self, st: Style, x: impl Display) -> Text {
        let _ = write!(self.s, "{x}");
        match self.runs.last_mut() {
            Some(last) if last.0 == st => last.1 = self.s.len(),
            _ => self.runs.push((st, self.s.len())),
        }
        self
    }

    /// A value, in the terminal's own colour.
    pub fn v(self, x: impl Display) -> Text {
        self.c(Style::PLAIN, x)
    }

    /// A label or a unit, in grey.
    pub fn d(self, x: impl Display) -> Text {
        self.c(Style::DIM, x)
    }

    pub fn add(mut self, other: &Text) -> Text {
        let mut start = 0;
        for &(st, end) in &other.runs {
            self = self.c(st, &other.s[start..end]);
            start = end;
        }
        self
    }

    pub fn width(&self) -> usize {
        self.s.chars().count()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GraphStyle {
    /// two samples per character, Braille dots
    Braille,
    /// block characters: coarser, but present in almost every font
    Blocks,
    /// plain ASCII, for terminals without UTF-8
    Ascii,
    None,
}

/// The characters to draw with, chosen once from the environment.
pub struct Glyphs {
    pub colour: bool,
    pub tl: char,
    pub tr: char,
    pub bl: char,
    pub br: char,
    pub ml: char,
    pub mr: char,
    pub hl: char,
    pub vl: char,
    pub bar_on: char,
    pub bar_off: char,
    pub deg: &'static str,
    pub down: &'static str,
    pub up: &'static str,
    pub dot: &'static str,
    pub arrow: &'static str,
    pub ellipsis: &'static str,
    pub graph: GraphStyle,
}

impl Glyphs {
    /// `utf8`: the terminal shows UTF-8; `colour`: NO_COLOR is not set;
    /// `graph`: value of PCMON_GRAPH; `bar`: value of PCMON_BAR_CHAR.
    pub fn new(utf8: bool, colour: bool, graph: Option<&str>, bar: Option<&str>) -> Glyphs {
        let graph = match (graph, utf8) {
            (Some("none"), _) => GraphStyle::None,
            (_, false) => GraphStyle::Ascii,
            (Some("blocks"), true) => GraphStyle::Blocks,
            _ => GraphStyle::Braille,
        };
        if !utf8 {
            return Glyphs {
                colour,
                tl: '+',
                tr: '+',
                bl: '+',
                br: '+',
                ml: '+',
                mr: '+',
                hl: '-',
                vl: '|',
                bar_on: '#',
                bar_off: '.',
                deg: "",
                down: "rx",
                up: "tx",
                dot: "-",
                arrow: "->",
                ellipsis: "...",
                graph,
            };
        }
        // the bar character comes from the user: one printable character or the default
        let bar_on = bar.and_then(|b| {
            let mut it = b.chars();
            let ch = it.next()?;
            (it.next().is_none() && !ch.is_control() && ch != ' ').then_some(ch)
        });
        let bar_on = bar_on.unwrap_or(BAR_CHAR);
        Glyphs {
            colour,
            tl: '╭',
            tr: '╮',
            bl: '╰',
            br: '╯',
            ml: '├',
            mr: '┤',
            hl: '─',
            vl: '│',
            bar_on,
            // without colours the two parts of a bar must differ in shape
            bar_off: if colour { bar_on } else { BAR_CHAR_PLAIN },
            deg: "°",
            down: "↓",
            up: "↑",
            dot: "·",
            arrow: "→",
            ellipsis: "…",
            graph,
        }
    }
}

/// Encodes the cells of `cur` that differ from `prev` (all of them when there
/// is no previous frame) as cursor moves, styles and text.
pub fn encode_diff(cur: &Canvas, prev: Option<&Canvas>, colour: bool, out: &mut Vec<u8>) {
    let prev = prev.filter(|p| p.w == cur.w && p.h == cur.h);
    let mut style: Option<Style> = None;
    let mut utf8 = [0u8; 4];
    for y in 0..cur.h {
        let row = cur.row(y);
        let old = prev.map(|p| p.row(y));
        let same = |x: usize| old.is_some_and(|o| o[x] == row[x]);
        let mut x = 0;
        while x < cur.w {
            if same(x) {
                x += 1;
                continue;
            }
            // a run of changed cells; short unchanged gaps are written again
            // rather than jumped over, which would cost more bytes
            let mut end = x + 1;
            let mut gap = 0;
            let mut probe = end;
            while probe < cur.w && gap <= 3 {
                if same(probe) {
                    gap += 1;
                } else {
                    gap = 0;
                    end = probe + 1;
                }
                probe += 1;
            }
            let _ = std::io::Write::write_fmt(out, format_args!("\x1b[{};{}H", y + 1, x + 1));
            for cell in &row[x..end] {
                if colour && style != Some(cell.st) {
                    cell.st.sgr(out);
                    style = Some(cell.st);
                }
                out.extend_from_slice(cell.ch.encode_utf8(&mut utf8).as_bytes());
            }
            x = end;
        }
    }
    if style.is_some_and(|s| s != Style::PLAIN) {
        out.extend_from_slice(b"\x1b[0m");
    }
}

/// One row as a line of text with its styles, without trailing blanks.
pub fn encode_row(canvas: &Canvas, y: usize, colour: bool, out: &mut Vec<u8>) {
    let row = canvas.row(y);
    let len = row.iter().rposition(|c| *c != BLANK).map_or(0, |p| p + 1);
    let mut style = Style::PLAIN;
    let mut utf8 = [0u8; 4];
    for cell in &row[..len] {
        if colour && cell.st != style {
            cell.st.sgr(out);
            style = cell.st;
        }
        out.extend_from_slice(cell.ch.encode_utf8(&mut utf8).as_bytes());
    }
    if style != Style::PLAIN {
        out.extend_from_slice(b"\x1b[0m");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_writes_only_what_changed() {
        let mut a = Canvas::new(20, 3);
        a.put(0, 0, Style::PLAIN, "hello world");
        let mut out = Vec::new();
        encode_diff(&a, None, true, &mut out);
        assert!(String::from_utf8_lossy(&out).contains("hello world"));
        let mut b = Canvas::new(20, 3);
        b.put(0, 0, Style::PLAIN, "hello wOrld");
        let mut out = Vec::new();
        encode_diff(&b, Some(&a), true, &mut out);
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[1;8H\x1b[0mO");
        let mut out = Vec::new();
        encode_diff(&b, Some(&b), true, &mut out);
        assert!(out.is_empty());
        // without colours no style sequence is written
        let mut c = Canvas::new(20, 3);
        c.put(2, 1, Style::CRIT, "x");
        let mut out = Vec::new();
        encode_diff(&c, Some(&Canvas::new(20, 3)), false, &mut out);
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[2;3Hx");
    }

    #[test]
    fn text_clips_at_the_edge() {
        let mut c = Canvas::new(5, 1);
        assert_eq!(c.put(3, 0, Style::PLAIN, "abcdef"), 9);
        assert_eq!(c.row(0).iter().map(|c| c.ch).collect::<String>(), "   ab");
        c.clip = 2;
        c.put(0, 0, Style::PLAIN, "xyz");
        c.set_frame(4, 0, '|');
        assert_eq!(c.row(0).iter().map(|c| c.ch).collect::<String>(), "xy a|");
        c.put(0, 7, Style::PLAIN, "outside"); // no panic
    }

    #[test]
    fn styles() {
        let mut out = Vec::new();
        Style::TITLE.sgr(&mut out);
        Style::ALERT.sgr(&mut out);
        Style::PLAIN.sgr(&mut out);
        assert_eq!(String::from_utf8_lossy(&out), "\x1b[0;1;38;5;152m\x1b[0;1;97;41m\x1b[0m");
    }
}
