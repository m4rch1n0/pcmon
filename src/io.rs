//! Reading files. Everything read here comes from /proc, /sys or the watts
//! file and is untrusted: a failed read is `None`, never an error that stops
//! the program.

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::FileExt;

use crate::parse;

/// Where the files are. The real paths are fixed; tests build a fake tree.
pub struct Root {
    pub proc: String,
    pub sys: String,
    pub watts: String,
    pub os_release: String,
}

impl Root {
    pub fn real() -> Root {
        Root { proc: "/proc".into(), sys: "/sys".into(), watts: crate::config::CPU_WATTS_FILE.into(), os_release: "/etc/os-release".into() }
    }

    #[cfg(test)]
    pub fn fake(dir: &std::path::Path) -> Root {
        let d = dir.to_string_lossy();
        Root {
            proc: format!("{d}/proc"),
            sys: format!("{d}/sys"),
            watts: format!("{d}/run/cpu_watts"),
            os_release: format!("{d}/etc/os-release"),
        }
    }
}

/// A file that is read again and again. It is opened once and then read from
/// its start each time, which saves the path lookup; after any error it is
/// closed and opened again at the next read.
pub struct Src {
    path: String,
    file: Option<File>,
}

impl Src {
    pub fn new(path: String) -> Src {
        Src { path, file: None }
    }

    pub fn read<'a>(&mut self, buf: &'a mut [u8]) -> Option<&'a [u8]> {
        if self.file.is_none() {
            self.file = File::open(&self.path).ok();
        }
        let file = self.file.as_ref()?;
        match file.read_at(buf, 0) {
            Ok(n) => Some(&buf[..n]),
            Err(_) => {
                self.file = None;
                None
            }
        }
    }

    /// The integer held by the file.
    pub fn int(&mut self) -> Option<i64> {
        let mut buf = [0u8; 32];
        parse::int(self.read(&mut buf)?)
    }

    /// Forgets the open descriptor: the next read opens the path again.
    pub fn reopen(&mut self) {
        self.file = None;
    }
}

/// Opens, reads and closes: for files read once, or too many to keep open.
pub fn read_once<'a>(path: &str, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    let mut file = File::open(path).ok()?;
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(_) => return None,
        }
    }
    Some(&buf[..n])
}

pub fn read_int(path: &str) -> Option<i64> {
    let mut buf = [0u8; 32];
    parse::int(read_once(path, &mut buf)?)
}

/// First line of a file as text, without the line end.
pub fn read_line(path: &str) -> Option<String> {
    let mut buf = [0u8; 256];
    let data = read_once(path, &mut buf)?;
    let line = data.split(|&b| b == b'\n').next()?;
    (!line.is_empty()).then(|| String::from_utf8_lossy(line).into_owned())
}

/// Reads an already open file from its start (used for the kept-open
/// /proc/<pid>/stat descriptors). A short read is the end of the file, as it
/// is for the generated files of /proc and /sys.
pub fn read_file<'a>(file: &File, buf: &'a mut [u8]) -> Option<&'a [u8]> {
    let n = file.read_at(buf, 0).ok()?;
    Some(&buf[..n])
}
