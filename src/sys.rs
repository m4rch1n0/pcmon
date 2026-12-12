//! System calls. This is the only module that contains `unsafe`: thin
//! wrappers around libc for what the standard library does not offer
//! (terminal modes, window size, waiting on keys and signals, limits).
//! No function here opens a file by path, creates a process or a socket.

#![allow(unsafe_code)]

use std::os::fd::RawFd;

const STDIN: RawFd = 0;
const STDOUT: RawFd = 1;

pub fn isatty(fd: RawFd) -> bool {
    // SAFETY: isatty only inspects the descriptor number it is given.
    unsafe { libc::isatty(fd) == 1 }
}

/// Size of the terminal on standard output: (columns, rows).
pub fn term_size() -> Option<(usize, usize)> {
    // SAFETY: winsize is plain data, valid when zeroed; TIOCGWINSZ writes
    // only inside the struct we pass.
    let ws = unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(STDOUT, libc::TIOCGWINSZ, &mut ws) != 0 {
            return None;
        }
        ws
    };
    (ws.ws_col > 0 && ws.ws_row > 0).then_some((ws.ws_col as usize, ws.ws_row as usize))
}

/// Terminal modes saved before changing them.
#[derive(Clone, Copy)]
pub struct SavedTermios(libc::termios);

/// Keys are delivered one at a time and not echoed. Signals from the keyboard
/// (Ctrl+C, Ctrl+Z) stay enabled. Returns the modes to give back on exit.
pub fn enter_key_mode() -> Option<SavedTermios> {
    // SAFETY: termios is plain data, valid when zeroed; tcgetattr and
    // tcsetattr read and write only the struct we pass.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(STDIN, &mut t) != 0 {
            return None;
        }
        let saved = SavedTermios(t);
        t.c_lflag &= !(libc::ICANON | libc::ECHO);
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
        if libc::tcsetattr(STDIN, libc::TCSANOW, &t) != 0 {
            return None;
        }
        Some(saved)
    }
}

pub fn restore_termios(saved: &SavedTermios) {
    // SAFETY: the struct comes from tcgetattr and is only read here.
    unsafe {
        libc::tcsetattr(STDIN, libc::TCSANOW, &saved.0);
    }
}

/// Signals received as data from a descriptor instead of through a handler:
/// no code ever runs in signal context.
pub struct SignalFd(RawFd);

impl SignalFd {
    /// Blocks the given signals and returns the descriptor that reports them.
    pub fn new(signals: &[i32]) -> Option<SignalFd> {
        // SAFETY: sigset_t is plain data initialised by sigemptyset; the
        // other calls only read it. signalfd returns a new descriptor that
        // this struct owns and closes.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for &s in signals {
                libc::sigaddset(&mut set, s);
            }
            if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
                return None;
            }
            let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            (fd >= 0).then_some(SignalFd(fd))
        }
    }

    /// The next pending signal, if any.
    pub fn next(&self) -> Option<i32> {
        // SAFETY: signalfd_siginfo is plain data; read writes at most its
        // size into it.
        unsafe {
            let mut info: libc::signalfd_siginfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::signalfd_siginfo>();
            let n = libc::read(self.0, (&mut info as *mut libc::signalfd_siginfo).cast(), size);
            (n == size as isize).then_some(info.ssi_signo as i32)
        }
    }
}

impl Drop for SignalFd {
    fn drop(&mut self) {
        // SAFETY: the descriptor belongs to this struct and is closed once.
        unsafe {
            libc::close(self.0);
        }
    }
}

#[derive(Default)]
pub struct Ready {
    pub key: bool,
    pub signal: bool,
    /// Standard input reports an error or a hang-up: the terminal is gone.
    pub input_closed: bool,
}

/// Waits for a key, a signal or the timeout, whichever comes first.
pub fn wait(keys: bool, signals: Option<&SignalFd>, timeout_ms: i32) -> Ready {
    let mut fds = [
        libc::pollfd { fd: if keys { STDIN } else { -1 }, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: signals.map_or(-1, |s| s.0), events: libc::POLLIN, revents: 0 },
    ];
    // SAFETY: poll reads and writes only the two entries of the array.
    let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout_ms.max(0)) };
    if n <= 0 {
        return Ready::default();
    }
    let bad = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
    Ready { key: fds[0].revents & libc::POLLIN != 0, signal: fds[1].revents & libc::POLLIN != 0, input_closed: fds[0].revents & bad != 0 }
}

/// Reads the keys waiting on standard input. Zero means end of input.
pub fn read_keys(buf: &mut [u8]) -> Option<usize> {
    // SAFETY: read writes at most buf.len() bytes into buf.
    let n = unsafe { libc::read(STDIN, buf.as_mut_ptr().cast(), buf.len()) };
    usize::try_from(n).ok()
}

/// Raises the soft limit of open descriptors towards `want`, as far as the
/// hard limit allows (no privilege is needed for that). Returns the soft
/// limit in force afterwards, whatever happened.
pub fn raise_nofile(want: u64) -> u64 {
    // SAFETY: rlimit is plain data; getrlimit writes it, setrlimit reads it.
    unsafe {
        let mut lim: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) != 0 {
            return 0;
        }
        if lim.rlim_cur < want as libc::rlim_t {
            let mut new = lim;
            new.rlim_cur = (want as libc::rlim_t).min(lim.rlim_max);
            if libc::setrlimit(libc::RLIMIT_NOFILE, &new) == 0 {
                lim = new;
            }
        }
        lim.rlim_cur as u64
    }
}

/// Clock ticks per second used by /proc/<pid>/stat.
pub fn clock_ticks() -> u64 {
    // SAFETY: sysconf takes a constant and returns a number.
    let n = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if n > 0 {
        n as u64
    } else {
        100
    }
}

/// Size of a memory page in kB.
pub fn page_kb() -> u64 {
    // SAFETY: as above.
    let n = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if n >= 1024 {
        n as u64 / 1024
    } else {
        4
    }
}

pub fn uid() -> u32 {
    // SAFETY: getuid has no arguments and cannot fail.
    unsafe { libc::getuid() }
}

/// Local time of day: (hours, minutes, seconds). The C library reads the time
/// zone from /etc/localtime the first time this is called.
pub fn local_hms() -> (u32, u32, u32) {
    // SAFETY: time accepts a null pointer; tm is plain data that localtime_r
    // fills in.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            let s = (t as i64).rem_euclid(86400) as u32;
            return (s / 3600, s / 60 % 60, s % 60);
        }
        (tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32)
    }
}

/// Suspends this process, as Ctrl+Z does. Returns when it is continued.
pub fn stop_self() {
    // SAFETY: raise only sends a signal to the calling process.
    unsafe {
        libc::raise(libc::SIGSTOP);
    }
}

pub const SIGINT: i32 = libc::SIGINT;
pub const SIGTERM: i32 = libc::SIGTERM;
pub const SIGHUP: i32 = libc::SIGHUP;
pub const SIGQUIT: i32 = libc::SIGQUIT;
pub const SIGWINCH: i32 = libc::SIGWINCH;
pub const SIGTSTP: i32 = libc::SIGTSTP;
pub const SIGCONT: i32 = libc::SIGCONT;
