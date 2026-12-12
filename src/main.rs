//! pcmon-rs - terminal monitor for CPU, memory, disks, network and AMD GPU.
//!
//! Security: runs as a normal user. While running it opens for reading only
//! files under /proc and /sys and the CPU watts file written by the
//! pcmon-rapl service; once at startup it reads the name of the operating
//! system from /etc/os-release, and the C library reads the time zone from
//! /etc/localtime. It writes nothing to disk, opens no socket and starts no
//! other process. Everything it reads is treated as untrusted: numbers are
//! validated, and process names are made harmless before they are printed.
//! `unsafe` is confined to the `sys` module: the compiler refuses it anywhere else.

#![deny(unsafe_code)]

mod alerts;
mod app;
mod config;
mod gpuprocs;
mod history;
mod io;
mod parse;
mod procs;
mod sample;
mod sensors;
mod sys;
mod term;
#[cfg(test)]
mod tests;
mod ui;

use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use app::App;
use config::INTERVAL_MS;
use term::Term;
use ui::{Canvas, Glyphs};

const USAGE: &str = "\
pcmon-rs - terminal monitor for CPU, memory, disks, network and AMD GPU

  pcmon-rs                 start the monitor (summary screen)
  pcmon-rs --once [1|2]    print one screen and exit (1 summary, 2 details)
           --size COLSxROWS  with --once: size to draw for (default: the
                             terminal's, or 100x30 when not on a terminal)
  pcmon-rs --help | --version

Keys: Tab switches screen, 1 and 2 select one, p pauses, q quits.
The summary needs 80x12 characters, the details 100x26; larger windows get
longer histories, more process rows and, on the details screen, large graphs.

Environment:
  NO_COLOR=1           no colours
  PCMON_GRAPH=blocks   graphs with block characters instead of Braille dots
  PCMON_GRAPH=none     no graphs
  PCMON_BAR_CHAR=X     draw the bars with the character X
Without a UTF-8 locale the frame, the bars and the graphs fall back to ASCII.";

struct Options {
    once: bool,
    screen: u8,
    size: Option<(usize, usize)>,
}

fn parse_size(s: &str) -> Option<(usize, usize)> {
    let (w, h) = s.split_once(['x', 'X'])?;
    let (w, h) = (w.parse::<usize>().ok()?, h.parse::<usize>().ok()?);
    ((20..=240).contains(&w) && (4..=500).contains(&h)).then_some((w, h))
}

fn parse_args() -> Result<Options, ExitCode> {
    let mut o = Options { once: false, screen: 1, size: None };
    let mut args = std::env::args().skip(1).peekable();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--once" => {
                o.once = true;
                if let Some(n) = args.next_if(|n| n == "1" || n == "2") {
                    o.screen = if n == "2" { 2 } else { 1 };
                }
            }
            "--size" => match args.next().as_deref().and_then(parse_size) {
                Some(size) => o.size = Some(size),
                None => {
                    eprintln!("pcmon-rs: --size needs COLSxROWS, from 20x4 to 240x500");
                    return Err(ExitCode::from(2));
                }
            },
            "-h" | "--help" => {
                println!("{USAGE}");
                return Err(ExitCode::SUCCESS);
            }
            "-V" | "--version" => {
                println!("pcmon-rs {}", env!("CARGO_PKG_VERSION"));
                return Err(ExitCode::SUCCESS);
            }
            other => {
                eprintln!("pcmon-rs: unknown option: {other}");
                return Err(ExitCode::from(2));
            }
        }
    }
    if o.size.is_some() && !o.once {
        eprintln!("pcmon-rs: --size is only for --once");
        return Err(ExitCode::from(2));
    }
    Ok(o)
}

fn glyphs_from_env() -> Glyphs {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let locale = var("LC_ALL").or_else(|| var("LC_CTYPE")).or_else(|| var("LANG")).unwrap_or_default();
    let utf8 = locale.to_ascii_lowercase().contains("utf");
    Glyphs::new(utf8, var("NO_COLOR").is_none(), var("PCMON_GRAPH").as_deref(), var("PCMON_BAR_CHAR").as_deref())
}

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(o) => o,
        Err(code) => return code,
    };
    let glyphs = glyphs_from_env();
    if opts.once {
        run_once(&opts, &glyphs)
    } else {
        run(&glyphs)
    }
}

/// Two reads one second apart, one frame printed as plain lines.
fn run_once(opts: &Options, glyphs: &Glyphs) -> ExitCode {
    let mut app = App::new(io::Root::real(), opts.screen, true, glyphs.deg);
    app.prime();
    std::thread::sleep(Duration::from_millis(INTERVAL_MS));
    app.tick();
    app.force_procs();
    let (w, h) = opts.size.or_else(|| sys::isatty(1).then(sys::term_size).flatten()).unwrap_or((100, 30));
    let mut canvas = Canvas::new(w, h);
    ui::screens::render(&mut app, &mut canvas, glyphs);
    match term::print_frame(&canvas, glyphs.colour) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// How the monitor ended.
enum Exit {
    Quit,
    Signal(i32),
    /// the terminal is gone (end of input, or a write that failed)
    Hangup,
}

static PANIC_MESSAGE: Mutex<Option<String>> = Mutex::new(None);

fn run(glyphs: &Glyphs) -> ExitCode {
    if !sys::isatty(1) {
        eprintln!("pcmon-rs: output is not a terminal; use --once for a single printout");
        return ExitCode::FAILURE;
    }
    // A panic must not leave the terminal in the monitor's modes: the message
    // is kept aside, the stack unwinds to here, the terminal is given back
    // and only then the message is printed.
    panic::set_hook(Box::new(|info| {
        if let Ok(mut slot) = PANIC_MESSAGE.lock() {
            *slot = Some(info.to_string());
        }
    }));
    let signals = sys::SignalFd::new(&[sys::SIGINT, sys::SIGTERM, sys::SIGHUP, sys::SIGQUIT, sys::SIGWINCH, sys::SIGTSTP, sys::SIGCONT]);
    let mut term = Term::new(glyphs.colour);
    let result = panic::catch_unwind(AssertUnwindSafe(|| monitor(&mut term, signals.as_ref(), glyphs)));
    // However it ended, the terminal is given back and the last frame is
    // printed once. If the terminal is gone these writes fail and are ignored.
    term.leave(true);
    match result {
        Ok(Exit::Quit) => ExitCode::SUCCESS,
        Ok(Exit::Signal(n)) => ExitCode::from(128 + n as u8),
        Ok(Exit::Hangup) => ExitCode::from(128 + sys::SIGHUP as u8),
        Err(_) => {
            let msg = PANIC_MESSAGE.lock().ok().and_then(|mut m| m.take()).unwrap_or_default();
            eprintln!("pcmon-rs: internal error: {msg}");
            ExitCode::from(101)
        }
    }
}

fn window_size() -> (usize, usize) {
    sys::term_size().unwrap_or((100, 30))
}

fn monitor(term: &mut Term, signals: Option<&sys::SignalFd>, glyphs: &Glyphs) -> Exit {
    if term.enter().is_err() {
        return Exit::Hangup;
    }
    let mut app = App::new(io::Root::real(), 1, false, glyphs.deg);
    let (w, h) = window_size();
    let mut canvas = Canvas::new(w, h);
    app.prime();
    let interval = Duration::from_millis(INTERVAL_MS);
    let mut next = Instant::now() + Duration::from_millis(200);
    let mut keys = [0u8; 64];
    loop {
        // wait for the next cycle while serving keys and signals
        loop {
            let now = Instant::now();
            if now >= next {
                break;
            }
            // rounded up: waking a moment early would mean spinning until the deadline
            let ms = (next - now).as_micros().div_ceil(1000).min(1000) as i32;
            let ready = sys::wait(term.keys, signals, ms);
            let mut redraw = false;
            let mut resized = false;
            if ready.signal {
                while let Some(sig) = signals.and_then(sys::SignalFd::next) {
                    match sig {
                        sys::SIGWINCH => resized = true,
                        sys::SIGTSTP => {
                            // Ctrl+Z: give the terminal back, then really stop
                            term.leave(false);
                            sys::stop_self();
                        }
                        sys::SIGCONT => {
                            if term.enter().is_err() {
                                return Exit::Hangup;
                            }
                            resized = true;
                        }
                        other => return Exit::Signal(other),
                    }
                }
            }
            if ready.key {
                match sys::read_keys(&mut keys) {
                    Some(n) if n > 0 => {
                        for &k in &keys[..n] {
                            match k {
                                b'q' | b'Q' => return Exit::Quit,
                                b'p' | b'P' => {
                                    app.toggle_pause();
                                    redraw = true;
                                }
                                b'\t' => redraw |= app.set_screen(3 - app.screen),
                                b'1' => redraw |= app.set_screen(1),
                                b'2' => redraw |= app.set_screen(2),
                                // arrow and function keys: the rest of the sequence is dropped
                                0x1b => break,
                                #[cfg(debug_assertions)]
                                b'!' => panic!("test panic requested with the ! key"),
                                _ => {}
                            }
                        }
                    }
                    _ => return Exit::Hangup, // end of input: the terminal is gone
                }
            } else if ready.input_closed {
                return Exit::Hangup;
            }
            if resized {
                let (w, h) = window_size();
                canvas = Canvas::new(w, h);
                term.invalidate();
                redraw = true;
            }
            if redraw {
                ui::screens::render(&mut app, &mut canvas, glyphs);
                if term.draw(&canvas).is_err() {
                    return Exit::Hangup;
                }
            }
        }
        if !app.paused {
            app.tick();
        }
        ui::screens::render(&mut app, &mut canvas, glyphs);
        if term.draw(&canvas).is_err() {
            return Exit::Hangup;
        }
        next += interval;
        let now = Instant::now();
        if next < now {
            next = now + interval;
        }
    }
}
