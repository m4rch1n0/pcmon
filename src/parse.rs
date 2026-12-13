//! Parsers for what is read from /proc and /sys. They are pure functions over
//! bytes: nothing here trusts its input, and a value that is missing or
//! malformed becomes `None`.

/// Digits only, with surrounding white space allowed.
pub fn uint(b: &[u8]) -> Option<u64> {
    let b = b.trim_ascii();
    if b.is_empty() || b.len() > 20 {
        return None;
    }
    let mut v: u64 = 0;
    for &c in b {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
    }
    Some(v)
}

/// An integer with an optional minus sign.
pub fn int(b: &[u8]) -> Option<i64> {
    let b = b.trim_ascii();
    match b.strip_prefix(b"-") {
        Some(rest) => i64::try_from(uint(rest)?).ok().map(|v| -v),
        None => i64::try_from(uint(b)?).ok(),
    }
}

/// A number with an optional decimal part ("12.34"), as hundredths.
pub fn hundredths(b: &[u8]) -> Option<u64> {
    let b = b.trim_ascii();
    let mut parts = b.splitn(2, |&c| c == b'.');
    let whole = uint(parts.next()?)?;
    let frac = match parts.next() {
        None => 0,
        Some(f) if f.is_empty() || f.len() > 6 => return None,
        Some(f) => {
            let v = uint(f)?;
            match f.len() {
                1 => v * 10,
                2 => v,
                n => v / 10u64.pow(n as u32 - 2),
            }
        }
    };
    whole.checked_mul(100)?.checked_add(frac)
}

pub fn fields(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    b.split(|c| c.is_ascii_whitespace()).filter(|f| !f.is_empty())
}

pub fn lines(b: &[u8]) -> impl Iterator<Item = &[u8]> {
    b.split(|&c| c == b'\n')
}

// ───────────────────────────── text made harmless ────────────────────────────

/// A process name (or command line) made harmless. The text is chosen by the
/// process itself, so it is not trusted: complete escape sequences and
/// control characters are removed, bytes outside ASCII become "?". What is
/// left is printable ASCII and cannot move the cursor, change colours or
/// reach the terminal in any other way. At most `max` characters are kept.
pub fn pname(raw: &[u8], max: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max));
    let mut i = 0;
    while i < raw.len() && out.len() < max {
        let b = raw[i];
        i += 1;
        match b {
            0x1b => {
                if raw.get(i) == Some(&b'[') {
                    // CSI: parameters, intermediates, one final byte
                    let mut j = i + 1;
                    while raw.get(j).is_some_and(|c| (0x30..=0x3f).contains(c)) {
                        j += 1;
                    }
                    while raw.get(j).is_some_and(|c| (0x20..=0x2f).contains(c)) {
                        j += 1;
                    }
                    if raw.get(j).is_some_and(|c| (0x40..=0x7e).contains(c)) {
                        i = j + 1;
                        continue;
                    }
                }
                // any other escape goes with the byte after it
                i = (i + 1).min(raw.len());
            }
            0x00..=0x1f | 0x7f => {}
            0x80..=0xff => out.push('?'),
            _ => out.push(b as char),
        }
    }
    out
}

/// A command line: arguments are separated by zero bytes in /proc.
pub fn cmdline(raw: &[u8], max: usize) -> String {
    let end = raw.iter().rposition(|&b| b != 0).map_or(0, |p| p + 1);
    let spaced: Vec<u8> = raw[..end].iter().map(|&b| if b == 0 { b' ' } else { b }).collect();
    pname(&spaced, max)
}

/// Keeps only characters that are harmless for the terminal (names of hosts,
/// interfaces, devices); the others become "?".
pub fn clean(text: &str, max: usize) -> String {
    text.chars().take(max).map(|c| if c.is_ascii_alphanumeric() || "._+@:-".contains(c) { c } else { '?' }).collect()
}

// ────────────────────────────────── /proc ────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
    /// user + nice + system
    pub busy: u64,
}

/// One "cpu" line of /proc/stat. Returns the thread number (`None` for the
/// total) and its times.
pub fn cpu_line(line: &[u8]) -> Option<(Option<usize>, CpuTimes)> {
    let mut f = fields(line);
    let name = f.next()?.strip_prefix(b"cpu")?;
    let n = if name.is_empty() { None } else { Some(uint(name)? as usize) };
    let mut v = [0u64; 8];
    for slot in v.iter_mut() {
        *slot = uint(f.next()?)?;
    }
    let total = v.iter().try_fold(0u64, |a, &x| a.checked_add(x))?;
    Some((n, CpuTimes { total, idle: v[3] + v[4], busy: v[0] + v[1] + v[2] }))
}

/// /proc/stat: calls `on_cpu` for every cpu line and returns the number of
/// processes and threads created since boot ("processes").
pub fn proc_stat(buf: &[u8], mut on_cpu: impl FnMut(Option<usize>, CpuTimes)) -> Option<u64> {
    let mut forks = None;
    for line in lines(buf) {
        if line.starts_with(b"cpu") {
            if let Some((n, t)) = cpu_line(line) {
                on_cpu(n, t);
            }
        } else if let Some(rest) = line.strip_prefix(b"processes ") {
            forks = uint(rest);
            break;
        }
    }
    forks
}

#[derive(Debug, PartialEq, Eq)]
pub struct PidStat<'a> {
    pub comm: &'a [u8],
    pub state: u8,
    pub flags: u64,
    /// user + system time, in clock ticks
    pub ticks: u64,
    pub threads: u64,
    pub start: u64,
    pub rss_pages: u64,
}

/// /proc/<pid>/stat. The name sits between the first "(" and the last ")":
/// it may hold spaces, parentheses and anything else, so the fields are
/// counted from what follows it. Only digits enter a number.
pub fn pid_stat(buf: &[u8]) -> Option<PidStat<'_>> {
    let open = buf.iter().position(|&b| b == b'(')?;
    let close = buf.iter().rposition(|&b| b == b')')?;
    if close <= open {
        return None;
    }
    let mut f = fields(&buf[close + 1..]);
    let state = match f.next()? {
        [s] if s.is_ascii_alphabetic() => *s,
        _ => return None,
    };
    // after the state (field 3): flags is field 9, utime 14, stime 15,
    // threads 20, start time 22, resident pages 24
    let mut nth = |skip: usize| uint(f.nth(skip)?);
    let flags = nth(5)?;
    let utime = nth(4)?;
    let stime = nth(0)?;
    let threads = nth(4)?;
    let start = nth(1)?;
    let rss_pages = nth(1)?;
    Some(PidStat { comm: &buf[open + 1..close], state, flags, ticks: utime.checked_add(stime)?, threads, start, rss_pages })
}

/// Effective user id from /proc/<pid>/status.
pub fn status_uid(buf: &[u8]) -> Option<u32> {
    let line = lines(buf).find(|l| l.starts_with(b"Uid:"))?;
    u32::try_from(uint(fields(&line[4..]).nth(1)?)?).ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mem {
    pub total: u64,
    pub avail: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

/// /proc/meminfo, in kB. Without a valid MemTotal there is no result.
pub fn meminfo(buf: &[u8]) -> Option<Mem> {
    let (mut total, mut avail, mut st, mut sf) = (None, None, None, None);
    for line in lines(buf) {
        let mut f = fields(line);
        let slot = match f.next() {
            Some(b"MemTotal:") => &mut total,
            Some(b"MemAvailable:") => &mut avail,
            Some(b"SwapTotal:") => &mut st,
            Some(b"SwapFree:") => &mut sf,
            _ => continue,
        };
        *slot = f.next().and_then(uint);
    }
    let total = total.filter(|&t| t > 0)?;
    Some(Mem { total, avail: avail.unwrap_or(0).min(total), swap_total: st.unwrap_or(0), swap_free: sf.unwrap_or(0).min(st.unwrap_or(0)) })
}

/// /proc/pressure/*: the ten-second average of the "some" line, in hundredths
/// of a per cent.
pub fn pressure(buf: &[u8]) -> Option<u64> {
    let line = lines(buf).next()?;
    let mut f = fields(line);
    if f.next()? != b"some" {
        return None;
    }
    hundredths(f.next()?.strip_prefix(b"avg10=")?)
}

/// /proc/loadavg: the three averages, in hundredths.
pub fn loadavg(buf: &[u8]) -> Option<[u64; 3]> {
    let mut f = fields(buf);
    Some([hundredths(f.next()?)?, hundredths(f.next()?)?, hundredths(f.next()?)?])
}

/// /proc/uptime, in hundredths of a second.
pub fn uptime(buf: &[u8]) -> Option<u64> {
    hundredths(fields(buf).next()?)
}

/// The file of the pcmon-rapl service: "tenths_of_a_watt seconds".
pub fn cpu_watts(buf: &[u8]) -> Option<(u64, u64)> {
    let mut f = fields(buf);
    let w = uint(f.next()?)?;
    let ts = uint(f.next()?)?;
    (w < 100_000).then_some((w, ts))
}

/// /sys/block/<disk>/stat: 512-byte sectors read and written.
pub fn disk_stat(buf: &[u8]) -> Option<(u64, u64)> {
    let mut f = fields(buf);
    let read = uint(f.nth(2)?)?;
    let written = uint(f.nth(3)?)?;
    Some((read, written))
}

/// /proc/net/dev: bytes received and sent, summed over the given interfaces.
pub fn net_dev(buf: &[u8], ifaces: &[String]) -> Option<(u64, u64)> {
    let (mut rx, mut tx, mut found) = (0u64, 0u64, false);
    for line in lines(buf) {
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let name = line[..colon].trim_ascii();
        if !ifaces.iter().any(|i| i.as_bytes() == name) {
            continue;
        }
        let mut f = fields(&line[colon + 1..]);
        let (Some(r), Some(t)) = (f.next().and_then(uint), f.nth(7).and_then(uint)) else {
            continue;
        };
        rx = rx.saturating_add(r);
        tx = tx.saturating_add(t);
        found = true;
    }
    found.then_some((rx, tx))
}

/// PRETTY_NAME of /etc/os-release. The file is only read as text, and only
/// plain characters of the name are kept.
pub fn os_release(buf: &[u8]) -> Option<String> {
    let line = lines(buf).find_map(|l| l.strip_prefix(b"PRETTY_NAME="))?;
    let name: String = line.iter().map(|&b| b as char).filter(|c| c.is_ascii_alphanumeric() || " ._()+-".contains(*c)).take(40).collect();
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// "model name" of /proc/cpuinfo, shortened to the commercial name:
/// "Intel(R) Core(TM) i9-10900K CPU @ 3.70GHz" becomes "Intel Core i9-10900K".
/// Only plain characters are kept, and at most 40 of them, in whole words.
pub fn cpu_model(buf: &[u8]) -> Option<String> {
    let line = lines(buf).find(|l| l.starts_with(b"model name"))?;
    let value = &line[line.iter().position(|&b| b == b':')? + 1..];
    let text: String = value.iter().map(|&b| b as char).filter(|c| c.is_ascii_alphanumeric() || " ._()+-@".contains(*c)).collect();
    let text = text.split('@').next().unwrap_or("").replace("(R)", " ").replace("(TM)", " ").replace("(tm)", " ");
    let core_count = |w: &str| w.strip_suffix("-Core").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let mut out = String::new();
    for word in text.split_whitespace().filter(|w| !matches!(*w, "CPU" | "Processor") && !core_count(w)) {
        if out.len() + word.len() + 1 > 40 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    (!out.is_empty()).then_some(out)
}

// ───────────────────────────────── addresses ─────────────────────────────────

/// A hexadecimal number of at most 8 digits, with an optional "0x".
pub fn hex32(b: &[u8]) -> Option<u32> {
    let b = b.trim_ascii();
    let b = b.strip_prefix(b"0x").unwrap_or(b);
    if b.is_empty() || b.len() > 8 {
        return None;
    }
    b.iter().try_fold(0u32, |v, &c| Some(v << 4 | (c as char).to_digit(16)?))
}

/// An IPv4 address written as four decimal numbers.
pub fn ipv4(b: &[u8]) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut parts = b.split(|&c| c == b'.');
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        *slot = u8::try_from(uint(part)?).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// /proc/net/fib_trie: the IPv4 addresses of this machine, each one once.
/// They are the leaves marked "/32 host LOCAL". The kernel offers this table
/// as a file: the addresses are found without opening a socket.
pub fn local_ipv4(buf: &[u8]) -> Vec<[u8; 4]> {
    let mut out = Vec::new();
    let mut leaf = None;
    for line in lines(buf) {
        let line = line.trim_ascii();
        if let Some(addr) = line.strip_prefix(b"|-- ") {
            leaf = ipv4(addr);
        } else if !line.starts_with(b"/") {
            leaf = None;
        } else if line == b"/32 host LOCAL" {
            if let Some(a) = leaf.filter(|a| !out.contains(a)) {
                if out.len() < 64 {
                    out.push(a);
                }
            }
        }
    }
    out
}

/// /proc/net/route: the interface whose directly connected network holds the
/// address (the narrowest one, if several do).
pub fn route_iface(buf: &[u8], addr: [u8; 4]) -> Option<&[u8]> {
    // the file prints addresses as they lie in memory, read as one number
    let addr = u32::from_ne_bytes(addr);
    let mut best: Option<(u32, &[u8])> = None;
    for line in lines(buf).skip(1) {
        let mut f = fields(line);
        let (Some(iface), Some(dest), Some(gateway), Some(flags)) =
            (f.next(), f.next().and_then(hex32), f.next().and_then(hex32), f.next().and_then(hex32))
        else {
            continue;
        };
        let Some(mask) = f.nth(3).and_then(hex32) else {
            continue;
        };
        let up = flags & 1 != 0;
        if up && gateway == 0 && mask != 0 && addr & mask == dest && best.is_none_or(|(m, _)| mask.count_ones() > m.count_ones()) {
            best = Some((mask, iface));
        }
    }
    best.map(|(_, iface)| iface)
}

// ─────────────────────────────────── GPU ─────────────────────────────────────

/// Commercial name of a card from its PCI device id and revision, as the
/// driver writes them ("0x73bf", "0xc0"). The kernel does not offer the name:
/// it comes from the short list in config.
pub fn gpu_model(device: &str, revision: &str) -> Option<&'static str> {
    let (device, revision) = (hex32(device.as_bytes())?, hex32(revision.as_bytes())?);
    crate::config::GPU_MODELS.iter().find(|m| u32::from(m.0) == device && u32::from(m.1) == revision).map(|m| m.2)
}

/// What pcmon uses of the amdgpu `gpu_metrics` table, format 1.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuMetrics {
    /// degrees
    pub edge: Option<u16>,
    pub hot: Option<u16>,
    pub mem: Option<u16>,
    /// per cent
    pub activity: u16,
    pub mem_activity: u16,
    /// watts
    pub power: u16,
    /// MHz
    pub core_clk: u16,
    pub mem_clk: u16,
    /// rpm
    pub fan: u16,
    pub pcie_width: u16,
    /// tenths of GT/s
    pub pcie_speed: u16,
    /// model-independent throttling mask: power, current, temperature, other
    pub thr_power: u8,
    pub thr_current: u8,
    pub thr_temp: u16,
    pub thr_other: u8,
}

pub const GPU_METRICS_LEN: usize = 120;

/// The binary `gpu_metrics` table. Only format 1.3 is accepted, the one
/// verified for this card, and only when the size it declares is the size
/// of that format and the data is all there.
pub fn gpu_metrics(b: &[u8]) -> Option<GpuMetrics> {
    if b.len() < GPU_METRICS_LEN {
        return None;
    }
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    if usize::from(u16_at(0)) != GPU_METRICS_LEN || b[2] != 1 || b[3] != 3 {
        return None;
    }
    // 0xffff is the driver's "not available"
    let opt = |o: usize| Some(u16_at(o)).filter(|&v| v != u16::MAX);
    let or0 = |o: usize| opt(o).unwrap_or(0);
    Some(GpuMetrics {
        edge: opt(4),
        hot: opt(6),
        mem: opt(8),
        activity: or0(16).min(100),
        mem_activity: or0(18).min(100),
        power: or0(22),
        core_clk: or0(54),
        mem_clk: or0(58),
        fan: or0(72),
        pcie_width: or0(74),
        pcie_speed: or0(76),
        // 64-bit mask from offset 112: bits 0-7 power, 16-23 current,
        // 32-47 temperature, 56-57 other
        thr_power: b[112],
        thr_current: b[114],
        thr_temp: u16_at(116),
        thr_other: b[119] & 3,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FdInfo {
    pub client: u64,
    pub vram_kb: u64,
    pub engine_ns: u64,
}

/// A size as printed in fdinfo: a number and an optional unit.
fn size_kb(v: &[u8]) -> Option<u64> {
    let mut f = fields(v);
    let n = uint(f.next()?)?;
    match f.next() {
        None => Some(n / 1024),
        Some(b"KiB") => Some(n),
        Some(b"MiB") => n.checked_mul(1024),
        Some(b"GiB") => n.checked_mul(1024 * 1024),
        _ => None,
    }
}

/// /proc/<pid>/fdinfo/<fd> of a DRM descriptor. `None` when it is not one.
pub fn fdinfo(buf: &[u8]) -> Option<FdInfo> {
    let mut client = None;
    let mut info = FdInfo::default();
    for line in lines(buf) {
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let (key, val) = (&line[..colon], &line[colon + 1..]);
        match key {
            b"drm-client-id" => client = uint(val),
            b"drm-memory-vram" => info.vram_kb = size_kb(val).unwrap_or(0),
            b"drm-engine-gfx" | b"drm-engine-compute" => {
                let ns = fields(val).next().and_then(uint).unwrap_or(0);
                info.engine_ns = info.engine_ns.saturating_add(ns);
            }
            _ => {}
        }
    }
    info.client = client?;
    Some(info)
}

/// pp_dpm_sclk: the highest clock level, in MHz ("2: 2660Mhz *").
pub fn sclk_max(buf: &[u8]) -> u64 {
    lines(buf)
        .filter_map(|l| {
            let v = &l[l.iter().position(|&b| b == b':')? + 1..];
            let v = v.trim_ascii_start();
            let end = v.iter().position(|b| !b.is_ascii_digit())?;
            uint(&v[..end])
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(uint(b"42\n"), Some(42));
        assert_eq!(uint(b" 0 "), Some(0));
        assert_eq!(uint(b""), None);
        assert_eq!(uint(b"\n"), None);
        assert_eq!(uint(b"4x2"), None);
        assert_eq!(uint(b"-3"), None);
        assert_eq!(uint(b"99999999999999999999999"), None);
        assert_eq!(uint(b"18446744073709551616"), None);
        assert_eq!(int(b"-3000\n"), Some(-3000));
        assert_eq!(int(b"--3"), None);
        assert_eq!(int(b"3.5"), None);
        assert_eq!(hundredths(b"0.00"), Some(0));
        assert_eq!(hundredths(b"12.3"), Some(1230));
        assert_eq!(hundredths(b"12.345"), Some(1234));
        assert_eq!(hundredths(b"7"), Some(700));
        assert_eq!(hundredths(b"1."), None);
        assert_eq!(hundredths(b".5"), None);
        assert_eq!(hundredths(b"1.2.3"), None);
        assert_eq!(hundredths(b"nan"), None);
    }

    #[test]
    fn names_are_made_harmless() {
        assert_eq!(pname(b"bash", 15), "bash");
        assert_eq!(pname(b"\x1b[31mred\x1b[0m", 15), "red");
        assert_eq!(pname(b"\x1b[2J\x1b[Hx", 15), "x");
        assert_eq!(pname(b"a\x1b]0;t\x07b", 15), "a0;tb");
        assert_eq!(pname(b"a\x1b", 15), "a");
        assert_eq!(pname(b"\x1b[12", 15), "12"); // incomplete sequence: its text stays, harmless
        assert_eq!(pname(b"tab\there\r\n\x7f", 15), "tabhere");
        assert_eq!(pname("caff\u{e8}".as_bytes(), 15), "caff??");
        assert_eq!(pname(b"\x9b31mx", 15), "?31mx"); // 8-bit CSI
        assert_eq!(pname(b"0123456789abcdefXYZ", 15), "0123456789abcde");
        assert_eq!(pname(b"", 15), "");
        for raw in [&b"\x1b[31;1mA\x1b(B\x00\x08\xff"[..], b"\x1b\x1b\x1b[", b"\x1b[;;;;"] {
            assert!(pname(raw, 64).bytes().all(|b| (0x20..0x7f).contains(&b)));
        }
    }

    #[test]
    fn command_lines() {
        assert_eq!(cmdline(b"python3\0train.py\0--lr\x001e-3\0", 64), "python3 train.py --lr 1e-3");
        assert_eq!(cmdline(b"", 64), "");
        assert_eq!(cmdline(b"\0\0", 64), "");
        assert_eq!(cmdline(b"a\0\x1b[5mb\0", 64), "a b");
        assert_eq!(cmdline(b"long argument", 4), "long");
    }

    #[test]
    fn clean_text() {
        assert_eq!(clean("enp7s0", 16), "enp7s0");
        assert_eq!(clean("a b\x1b[1m", 16), "a?b??1m");
        assert_eq!(clean("0123456789", 4), "0123");
    }

    const STAT: &[u8] = b"cpu  100 20 30 800 50 0 0 0 0 0\ncpu0 10 2 3 80 5 0 0 0 0 0\ncpu1 x 2 3 80 5 0 0 0 0 0\ncpu2 1 2\nintr 5 1 2\nctxt 9\nbtime 1\nprocesses 4242\nprocs_running 1\n";

    #[test]
    fn proc_stat_lines() {
        let mut seen = Vec::new();
        let forks = proc_stat(STAT, |n, t| seen.push((n, t)));
        assert_eq!(forks, Some(4242));
        assert_eq!(seen.len(), 2); // the malformed and the truncated line are skipped
        assert_eq!(seen[0], (None, CpuTimes { total: 1000, idle: 850, busy: 150 }));
        assert_eq!(seen[1].0, Some(0));
        assert_eq!(proc_stat(b"", |_, _| panic!()), None);
        assert_eq!(proc_stat(b"cpu", |_, _| panic!()), None);
        assert_eq!(proc_stat(b"processes many\n", |_, _| ()), None);
    }

    fn stat_line(comm: &str) -> Vec<u8> {
        format!("4242 ({comm}) S 1 4242 4242 0 -1 4194560 1500 0 0 0 250 50 0 0 20 0 7 0 123456 1000000 2048 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n").into_bytes()
    }

    #[test]
    fn pid_stat_plain() {
        let line = stat_line("bash");
        let s = pid_stat(&line).unwrap();
        assert_eq!(s.comm, b"bash");
        assert_eq!((s.state, s.flags, s.ticks, s.threads, s.start, s.rss_pages), (b'S', 4194560, 300, 7, 123456, 2048));
    }

    #[test]
    fn pid_stat_hostile_names() {
        for comm in
            ["my prog", "a) R 1 2 3 4 5 6 7 8 9 10 11 999999 999999 (", "((((", "))))", "x\x1b[31m\ny", ") S 0 0 0 0 0 0 0 0 0 0 0 7 7", ""]
        {
            let line = stat_line(comm);
            let s = pid_stat(&line).unwrap_or_else(|| panic!("{comm:?}"));
            assert_eq!(s.comm, comm.as_bytes());
            assert_eq!((s.ticks, s.threads, s.start, s.rss_pages), (300, 7, 123456, 2048), "{comm:?}");
        }
    }

    #[test]
    fn pid_stat_broken() {
        let line = stat_line("bash");
        for cut in [0, 3, 6, 12, 40, 60, 70] {
            assert_eq!(pid_stat(&line[..cut]), None, "cut at {cut}");
        }
        assert_eq!(pid_stat(b""), None);
        assert_eq!(pid_stat(b"1 bash S 1 2 3"), None);
        assert_eq!(pid_stat(b"1 (x) SS 1 1 1 0 -1 1 1 0 0 0 1 1 0 0 20 0 1 0 1 1 1"), None);
        assert_eq!(pid_stat(b"1 (x) S 1 1 1 0 -1 1 1 0 0 0 -1 1 0 0 20 0 1 0 1 1 1"), None);
        assert_eq!(pid_stat(b"1 (x) S 1 1 1 0 -1 1 1 0 0 0 1e3 1 0 0 20 0 1 0 1 1 1"), None);
        assert_eq!(pid_stat(b")("), None);
    }

    #[test]
    fn status_and_meminfo() {
        assert_eq!(status_uid(b"Name:\tx\nUid:\t1000\t1001\t1000\t1000\nGid:\t5\n"), Some(1001));
        assert_eq!(status_uid(b"Name:\tUid: 0 0\n"), None);
        assert_eq!(status_uid(b"Uid:\troot\troot\n"), None);
        let m = meminfo(b"MemTotal:       65756284 kB\nMemFree: 1 kB\nMemAvailable:   60000000 kB\nSwapTotal: 100 kB\nSwapFree: 40 kB\n")
            .unwrap();
        assert_eq!(m, Mem { total: 65756284, avail: 60000000, swap_total: 100, swap_free: 40 });
        assert_eq!(meminfo(b""), None);
        assert_eq!(meminfo(b"MemTotal: 0 kB\n"), None);
        assert_eq!(meminfo(b"MemTotal: lots kB\n"), None);
        let m = meminfo(b"MemTotal: 10 kB\nMemAvailable: 99 kB\n").unwrap();
        assert_eq!((m.avail, m.swap_total, m.swap_free), (10, 0, 0));
    }

    #[test]
    fn small_proc_files() {
        assert_eq!(pressure(b"some avg10=1.25 avg60=0.00 avg300=0.00 total=1\nfull avg10=9.00\n"), Some(125));
        assert_eq!(pressure(b"full avg10=1.25\n"), None);
        assert_eq!(pressure(b"some avg60=1.25\n"), None);
        assert_eq!(pressure(b""), None);
        assert_eq!(loadavg(b"0.02 1.50 12.04 1/1658 810195\n"), Some([2, 150, 1204]));
        assert_eq!(loadavg(b"0.02 x 0.1"), None);
        assert_eq!(loadavg(b"0.02"), None);
        assert_eq!(uptime(b"432000.57 8000000.00\n"), Some(43200057));
        assert_eq!(uptime(b""), None);
        assert_eq!(cpu_watts(b"653 1765459200\n"), Some((653, 1765459200)));
        assert_eq!(cpu_watts(b"653\n"), None);
        assert_eq!(cpu_watts(b""), None);
        assert_eq!(cpu_watts(b"-5 10"), None);
        assert_eq!(cpu_watts(b"99999999 10"), None);
        assert_eq!(
            disk_stat(b"  783539   158729 94992168   255163  8135987  3377261 421428586 36138149 0 1\n"),
            Some((94992168, 421428586))
        );
        assert_eq!(disk_stat(b"1 2 3 4 5 6"), None);
        assert_eq!(disk_stat(b"1 2 x 4 5 6 7"), None);
    }

    #[test]
    fn net_counters() {
        let dev = b"Inter-|   Receive  |  Transmit\n face |bytes packets|bytes packets\n    lo: 5 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\nenp7s0: 1000 9 0 0 0 0 0 0 2000 9 0 0 0 0 0 0\n wlan0:300 1 0 0 0 0 0 0 400 1 0 0 0 0 0 0\n  bad0: 1 2 3\n";
        let want = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(net_dev(dev, &want(&["enp7s0"])), Some((1000, 2000)));
        assert_eq!(net_dev(dev, &want(&["enp7s0", "wlan0"])), Some((1300, 2400)));
        assert_eq!(net_dev(dev, &want(&["eth9"])), None);
        assert_eq!(net_dev(dev, &want(&["bad0"])), None);
        assert_eq!(net_dev(b"", &want(&["enp7s0"])), None);
    }

    #[test]
    fn os_name() {
        assert_eq!(os_release(b"NAME=x\nPRETTY_NAME=\"Ubuntu 26.04.1 LTS\"\n").as_deref(), Some("Ubuntu 26.04.1 LTS"));
        assert_eq!(os_release(b"PRETTY_NAME=\"\x1b[31mEvil\x1b[0m $(rm -rf)\"\n").as_deref(), Some("31mEvil0m (rm -rf)"));
        assert_eq!(os_release(b"NAME=x\n"), None);
        assert_eq!(os_release(b"PRETTY_NAME=\"\"\n"), None);
    }

    #[test]
    fn cpu_model_names() {
        let intel = b"processor\t: 0\nvendor_id\t: GenuineIntel\nmodel\t\t: 165\nmodel name\t: Intel(R) Core(TM) i9-10900K CPU @ 3.70GHz\nstepping\t: 5\n";
        assert_eq!(cpu_model(intel).as_deref(), Some("Intel Core i9-10900K"));
        let name = |s: &str| cpu_model(format!("model name\t: {s}\n").as_bytes());
        assert_eq!(name("AMD Ryzen 9 5950X 16-Core Processor").as_deref(), Some("AMD Ryzen 9 5950X"));
        assert_eq!(name("13th Gen Intel(R) Core(TM) i9-13900K").as_deref(), Some("13th Gen Intel Core i9-13900K"));
        assert_eq!(name("Intel(R) Xeon(R) Gold 6248R CPU @ 3.00GHz").as_deref(), Some("Intel Xeon Gold 6248R"));
        // hostile or useless content
        assert_eq!(name("\x1b[2J\x1b]0;x\x07Evil\u{9b}31m CPU").as_deref(), Some("2J0xEvil31m"));
        assert_eq!(name(&"word ".repeat(100)).map(|n| n.len()), Some(39));
        assert_eq!(name(&"x".repeat(500)), None);
        assert_eq!(name("  "), None);
        assert_eq!(name("@ 3.70GHz"), None);
        assert_eq!(cpu_model(b"model name"), None);
        assert_eq!(cpu_model(b"processor\t: 0\nBogoMIPS\t: 50.00\n"), None);
        assert_eq!(cpu_model(b""), None);
    }

    #[test]
    fn addresses() {
        assert_eq!(hex32(b"0x73bf"), Some(0x73bf));
        assert_eq!(hex32(b"00FFFFFF\n"), Some(0x00ff_ffff));
        assert_eq!((hex32(b""), hex32(b"0x"), hex32(b"123456789"), hex32(b"12g4"), hex32(b"-1")), (None, None, None, None, None));
        assert_eq!(ipv4(b"192.168.1.10"), Some([192, 168, 1, 10]));
        for bad in ["", "1.2.3", "1.2.3.4.5", "256.1.1.1", "1..2.3", "a.b.c.d", "1.2.3.4 ", "0001.2.3.4", "-1.2.3.4"] {
            assert_eq!(ipv4(bad.as_bytes()), None, "{bad:?}");
        }

        // the same trie is printed for both tables when they are one
        let table = "  +-- 0.0.0.0/0 3 0 5\n     |-- 0.0.0.0\n        /0 universe UNICAST\n     +-- 127.0.0.0/8 2 0 2\n        +-- 127.0.0.0/31 1 0 0\n           |-- 127.0.0.0\n              /8 host LOCAL\n           |-- 127.0.0.1\n              /32 host LOCAL\n        |-- 127.255.255.255\n           /32 link BROADCAST\n     +-- 192.168.1.0/24 2 0 2\n        |-- 192.168.1.0\n           /24 link UNICAST\n        |-- 192.168.1.10\n           /32 host LOCAL\n        |-- 192.168.1.255\n           /32 link BROADCAST\n     |-- 172.17.0.1\n        /32 host LOCAL\n";
        let trie = format!("Main:\n{table}Local:\n{table}");
        assert_eq!(local_ipv4(trie.as_bytes()), vec![[127, 0, 0, 1], [192, 168, 1, 10], [172, 17, 0, 1]]);
        // a mark without its address, an address that is not one, rubbish
        assert_eq!(
            local_ipv4(b"/32 host LOCAL\n|-- 999.1.1.1\n/32 host LOCAL\n+-- 10.0.0.0/8 2 0 2\n/32 host LOCAL\n"),
            Vec::<[u8; 4]>::new()
        );
        assert_eq!(local_ipv4(b"|-- 10.0.0.1\n\x1b[2J\n/32 host LOCAL\n"), Vec::<[u8; 4]>::new());
        assert_eq!(local_ipv4(b"\xff\xfe\0\0|-- "), Vec::<[u8; 4]>::new());
        assert_eq!(local_ipv4(b""), Vec::<[u8; 4]>::new());

        // /proc/net/route prints each address as the number its bytes make in memory
        let n = |a: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(a));
        #[cfg(target_endian = "little")]
        assert_eq!(n([192, 168, 50, 0]), "0032A8C0", "as a real x86 machine prints it");
        let row = |iface: &str, dest: [u8; 4], gw: [u8; 4], flags: &str, mask: [u8; 4]| {
            format!("{iface}\t{}\t{}\t{flags}\t0\t0\t100\t{}\t0\t0\t0\n", n(dest), n(gw), n(mask))
        };
        let route = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n".to_string()
            + &row("enp7s0", [0, 0, 0, 0], [192, 168, 1, 1], "0003", [0, 0, 0, 0])
            + &row("docker0", [172, 17, 0, 0], [0, 0, 0, 0], "0001", [255, 255, 0, 0])
            + &row("wide0", [192, 168, 0, 0], [0, 0, 0, 0], "0001", [255, 255, 0, 0])
            + &row("enp7s0", [192, 168, 1, 0], [0, 0, 0, 0], "0001", [255, 255, 255, 0])
            + &row("down0", [10, 0, 0, 0], [0, 0, 0, 0], "0000", [255, 0, 0, 0])
            + "short0\t00000000\n"
            + "bad0\tzz\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n";
        let iface = |a: [u8; 4]| route_iface(route.as_bytes(), a).map(|i| String::from_utf8_lossy(i).into_owned());
        assert_eq!(iface([192, 168, 1, 10]).as_deref(), Some("enp7s0"), "the narrowest network wins");
        assert_eq!(iface([192, 168, 7, 7]).as_deref(), Some("wide0"));
        assert_eq!(iface([172, 17, 0, 1]).as_deref(), Some("docker0"));
        assert_eq!(iface([10, 1, 2, 3]), None, "a route that is not up");
        assert_eq!(iface([8, 8, 8, 8]), None, "the default route is not a connected network");
        assert_eq!(route_iface(b"", [192, 168, 1, 10]), None);
    }

    #[test]
    fn gpu_model_names() {
        assert_eq!(gpu_model("0x73bf", "0xc0"), Some("AMD Radeon RX 6900 XT"));
        assert_eq!(gpu_model("0x73bf", "0xc1"), Some("AMD Radeon RX 6800 XT"));
        assert_eq!(gpu_model("0x73BF", "0xC3"), Some("AMD Radeon RX 6800"));
        assert_eq!(gpu_model("0x73bf", "0x00"), None);
        assert_eq!(gpu_model("0x1234", "0xc0"), None);
        assert_eq!(gpu_model("", "0xc0"), None);
        assert_eq!(gpu_model("0x73bf", "?"), None);
    }

    pub fn metrics_table() -> Vec<u8> {
        let mut b = vec![0u8; 120];
        let mut put = |o: usize, v: u16| b[o..o + 2].copy_from_slice(&v.to_le_bytes());
        put(0, 120);
        put(4, 71);
        put(6, 84);
        put(8, 78);
        put(16, 97);
        put(18, 41);
        put(22, 281);
        put(54, 2284);
        put(58, 1988);
        put(72, 1630);
        put(74, 16);
        put(76, 80);
        b[2] = 1;
        b[3] = 3;
        b[112] = 1;
        b
    }

    #[test]
    fn gpu_metrics_table() {
        let b = metrics_table();
        let m = gpu_metrics(&b).unwrap();
        assert_eq!((m.edge, m.hot, m.mem), (Some(71), Some(84), Some(78)));
        assert_eq!((m.activity, m.mem_activity, m.power, m.core_clk, m.mem_clk), (97, 41, 281, 2284, 1988));
        assert_eq!((m.fan, m.pcie_width, m.pcie_speed), (1630, 16, 80));
        assert_eq!((m.thr_power, m.thr_current, m.thr_temp, m.thr_other), (1, 0, 0, 0));
    }

    #[test]
    fn gpu_metrics_wrong_tables() {
        let good = metrics_table();
        assert_eq!(gpu_metrics(&[]), None);
        assert_eq!(gpu_metrics(&good[..119]), None); // truncated
        assert_eq!(gpu_metrics(&good[..4]), None);
        let mut b = good.clone();
        b[0] = 96; // declares another size
        assert_eq!(gpu_metrics(&b), None);
        let mut b = good.clone();
        b[0] = 140; // declares more than the format holds
        b.resize(140, 0);
        assert_eq!(gpu_metrics(&b), None);
        let mut b = good.clone();
        b[3] = 4; // another content revision
        assert_eq!(gpu_metrics(&b), None);
        let mut b = good.clone();
        b[2] = 2; // another format
        assert_eq!(gpu_metrics(&b), None);
        // longer than declared (the read buffer is larger): the declared part is used
        let mut b = good.clone();
        b.resize(4096, 0xff);
        assert!(gpu_metrics(&b).is_some());
        // values the driver marks as not available, and out of range
        let mut b = good;
        b[6] = 0xff;
        b[7] = 0xff;
        b[16] = 0xe8;
        b[17] = 0x03;
        b[116] = 0x10;
        b[119] = 0xff;
        let m = gpu_metrics(&b).unwrap();
        assert_eq!((m.hot, m.activity, m.thr_temp, m.thr_other), (None, 100, 0x10, 3));
    }

    #[test]
    fn drm_fdinfo() {
        let text = b"pos:\t0\ndrm-driver:\tamdgpu\ndrm-client-id:\t13\ndrm-memory-vram:\t126272 KiB\ndrm-memory-gtt: \t142300 KiB\ndrm-engine-gfx:\t13968902272 ns\ndrm-engine-compute:\t422041370 ns\n";
        assert_eq!(fdinfo(text), Some(FdInfo { client: 13, vram_kb: 126272, engine_ns: 14390943642 }));
        assert_eq!(fdinfo(b"pos:\t0\nflags:\t02\n"), None);
        assert_eq!(fdinfo(b""), None);
        assert_eq!(fdinfo(b"drm-client-id:\tx\n"), None);
        assert_eq!(fdinfo(b"drm-client-id:\t1\ndrm-memory-vram:\t3 MiB\n").unwrap().vram_kb, 3072);
        assert_eq!(fdinfo(b"drm-client-id:\t1\ndrm-memory-vram:\t4096\n").unwrap().vram_kb, 4);
        assert_eq!(
            fdinfo(b"drm-client-id:\t1\ndrm-memory-vram:\tlots KiB\ndrm-engine-gfx:\t-5 ns\n"),
            Some(FdInfo { client: 1, vram_kb: 0, engine_ns: 0 })
        );
    }

    #[test]
    fn clock_levels() {
        assert_eq!(sclk_max(b"S: 0Mhz *\n1: 500Mhz \n2: 2660Mhz \n"), 2660);
        assert_eq!(sclk_max(b""), 0);
        assert_eq!(sclk_max(b"garbage\n0: fastMhz\n"), 0);
    }
}
