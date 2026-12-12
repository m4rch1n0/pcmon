//! The terminal: setting it up, sending frames, giving it back.

use std::io::Write;

use crate::sys::{self, SavedTermios};
use crate::ui::{encode_diff, encode_row, Canvas};

pub struct Term {
    saved: Option<SavedTermios>,
    active: bool,
    /// what the terminal shows now; `None` forces a full redraw
    shown: Option<Canvas>,
    colour: bool,
    out: Vec<u8>,
    /// keys can be read (standard input is a terminal)
    pub keys: bool,
}

impl Term {
    pub fn new(colour: bool) -> Term {
        Term { saved: None, active: false, shown: None, colour, out: Vec::with_capacity(32 * 1024), keys: false }
    }

    /// Alternate screen, hidden cursor, no automatic line wrap. The screen is
    /// also cleared explicitly: not every terminal switches to an empty
    /// alternate screen (mosh has none at all).
    pub fn enter(&mut self) -> std::io::Result<()> {
        if sys::isatty(0) {
            // the modes saved the first time are the ones to give back
            let before = sys::enter_key_mode();
            self.saved = self.saved.or(before);
            self.keys = before.is_some();
        }
        self.active = true;
        self.shown = None;
        write_all(b"\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[2J\x1b[H")
    }

    /// The next frame is drawn whole (after a resize).
    pub fn invalidate(&mut self) {
        self.shown = None;
    }

    /// Sends what changed since the previous frame, as one write. Nothing
    /// changed: nothing is written.
    pub fn draw(&mut self, canvas: &Canvas) -> std::io::Result<()> {
        self.out.clear();
        self.out.extend_from_slice(b"\x1b[?2026h");
        let head = self.out.len();
        if self.shown.as_ref().is_none_or(|s| s.w != canvas.w || s.h != canvas.h) {
            self.out.extend_from_slice(b"\x1b[0m\x1b[2J");
            self.shown = None;
        }
        encode_diff(canvas, self.shown.as_ref(), self.colour, &mut self.out);
        if self.out.len() > head {
            self.out.extend_from_slice(b"\x1b[?2026l");
            write_all(&self.out)?;
        }
        self.shown.get_or_insert_with(|| Canvas::new(canvas.w, canvas.h)).copy_from(canvas);
        Ok(())
    }

    /// Gives the terminal back as it was. With `keep_frame` the frame shown
    /// last is printed once as ordinary output, so that it stays visible.
    /// The drawing is erased first because a terminal without an alternate
    /// screen still shows it: without that the frame would be there twice.
    pub fn leave(&mut self, keep_frame: bool) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut out = Vec::with_capacity(16 * 1024);
        out.extend_from_slice(b"\x1b[?2026l\x1b[0m\x1b[2J\x1b[H\x1b[?1049l");
        if let Some(canvas) = self.shown.as_ref().filter(|_| keep_frame) {
            for y in 0..canvas.used.min(canvas.h) {
                out.extend_from_slice(b"\r\x1b[2K");
                encode_row(canvas, y, self.colour, &mut out);
                out.extend_from_slice(b"\x1b[0m\n");
            }
        }
        out.extend_from_slice(b"\x1b[0m\x1b[?7h\x1b[?25h");
        let _ = write_all(&out);
        if let Some(saved) = &self.saved {
            sys::restore_termios(saved);
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.leave(false);
    }
}

pub fn write_all(bytes: &[u8]) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(bytes)?;
    out.flush()
}

/// Prints a frame as plain lines (for --once).
pub fn print_frame(canvas: &Canvas, colour: bool) -> std::io::Result<()> {
    let mut out = Vec::with_capacity(16 * 1024);
    for y in 0..canvas.used.min(canvas.h) {
        encode_row(canvas, y, colour, &mut out);
        out.push(b'\n');
    }
    write_all(&out)
}
