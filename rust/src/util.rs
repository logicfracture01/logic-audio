//! Shared helpers: errors, paths, time, sizes, SHA-256, fuzzy matching.

use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const VERSION: &str = "0.4.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Ok = 0,
    Internal = 1,
    Usage = 2,
    NotFound = 3,
    Engine = 4,
    Io = 5,
    Ffmpeg = 6,
    Network = 7,
    Resource = 8,
    State = 9,
    Busy = 10,
    Limit = 11,
    Qa = 12,
}

#[derive(Debug, Clone)]
pub struct LogicError {
    pub code: String,
    pub message: String,
    pub hint: String,
    pub run_id: Option<String>,
    pub state_dir: Option<String>,
}

impl LogicError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, hint: impl Into<String>) -> Self {
        LogicError {
            code: code.into(),
            message: message.into(),
            hint: hint.into(),
            run_id: None,
            state_dir: None,
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self.code.as_str() {
            "E_USAGE" | "E_NO_TEXT" => Exit::Usage as i32,
            "E_NOT_FOUND" | "E_NO_VOICE" => Exit::NotFound as i32,
            "E_ENGINE" => Exit::Engine as i32,
            "E_IO" => Exit::Io as i32,
            "E_FFMPEG" => Exit::Ffmpeg as i32,
            "E_NETWORK" => Exit::Network as i32,
            "E_RESOURCE" => Exit::Resource as i32,
            "E_STATE" => Exit::State as i32,
            "E_BUSY" => Exit::Busy as i32,
            "E_LIMIT" => Exit::Limit as i32,
            "E_QA" => Exit::Qa as i32,
            _ => Exit::Internal as i32,
        }
    }
}

impl fmt::Display for LogicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for LogicError {}

pub type Result<T> = std::result::Result<T, LogicError>;

pub fn fail<T>(code: impl Into<String>, message: impl Into<String>, hint: impl Into<String>) -> Result<T> {
    Err(LogicError::new(code, message, hint))
}

pub fn io_err(context: &str, err: std::io::Error) -> LogicError {
    LogicError::new("E_IO", format!("{context}: {err}"), "")
}

/// Reproduce the hint text Node's `fs` errors expose (`err.message`).
pub fn fs_error_hint(err: &std::io::Error, path: &str) -> String {
    match err.kind() {
        std::io::ErrorKind::NotFound => {
            format!("ENOENT: no such file or directory, open '{path}'")
        }
        std::io::ErrorKind::PermissionDenied => {
            format!("EACCES: permission denied, open '{path}'")
        }
        std::io::ErrorKind::IsADirectory => {
            "EISDIR: illegal operation on a directory, read".to_string()
        }
        _ => err.to_string(),
    }
}

pub fn clamp(n: f64, min: f64, max: f64) -> f64 {
    n.max(min).min(max)
}

pub fn round_to(n: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (n * f).round() / f
}

pub fn parse_number(value: &str, name: &str) -> Result<f64> {
    match value.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => Ok(n),
        _ => fail("E_USAGE", format!("{name} must be a number, got \"{value}\""), ""),
    }
}

/// "500", "500ms", "0.5s", "1m" -> milliseconds
pub fn parse_pause(value: &str, name: &str) -> Result<f64> {
    let s = value.trim().to_lowercase();
    let (num, unit) = split_unit(&s);
    if num.is_empty() {
        return fail(
            "E_USAGE",
            format!("{name} must look like 250, 250ms, 0.25s or 1m, got \"{value}\""),
            "",
        );
    }
    let n: f64 = num
        .parse()
        .map_err(|_| LogicError::new("E_USAGE", format!("{name} must look like 250, 250ms, 0.25s or 1m, got \"{value}\""), ""))?;
    Ok(match unit.as_str() {
        "s" => n * 1000.0,
        "m" => n * 60000.0,
        _ => n,
    })
}

fn split_unit(s: &str) -> (String, String) {
    let digits: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let unit = s[digits.len()..].trim().to_string();
    (digits, unit)
}

/// "1.5", "90s", "1m30s", "2:10", "00:02:10.5" -> seconds
pub fn parse_time(value: &str, name: &str) -> Result<f64> {
    let s = value.trim();
    if s.contains(':') && s.split(':').all(|p| !p.is_empty()) {
        let mut sec = 0.0;
        let mut ok = true;
        for p in s.split(':') {
            match p.parse::<f64>() {
                Ok(n) => sec = sec * 60.0 + n,
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Ok(sec);
        }
    }
    let low = s.to_lowercase();
    if !low.is_empty()
        && low
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == 'h' || c == 'm' || c == 's')
    {
        let mut total = 0.0;
        let mut num = String::new();
        let mut any = false;
        for ch in low.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                num.push(ch);
            } else {
                if num.is_empty() {
                    return fail("E_USAGE", format!("{name} must look like 1.5, 90s, 1m30s or 00:02:10, got \"{value}\""), "");
                }
                let n: f64 = num.parse().unwrap_or(0.0);
                total += match ch {
                    'h' => n * 3600.0,
                    'm' => n * 60.0,
                    _ => n,
                };
                num.clear();
                any = true;
            }
        }
        if !num.is_empty() {
            total += num.parse::<f64>().unwrap_or(0.0);
        }
        if any {
            return Ok(total);
        }
    }
    if let Ok(n) = s.parse::<f64>() {
        if n.is_finite() {
            return Ok(n);
        }
    }
    fail(
        "E_USAGE",
        format!("{name} must look like 1.5, 90s, 1m30s or 00:02:10, got \"{value}\""),
        "",
    )
}

pub fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "—".into();
    }
    let h = (seconds / 3600.0).floor();
    let m = ((seconds % 3600.0) / 60.0).floor();
    let s = seconds % 60.0;
    if h > 0.0 {
        format!("{}:{:02}:{:04.1}", h as i64, m as i64, s)
    } else {
        format!("{}:{:04.1}", m as i64, s)
    }
}

pub fn format_timestamp(seconds: f64, comma: bool) -> String {
    let mut secs = if seconds.is_finite() && seconds > 0.0 { seconds } else { 0.0 };
    let h = (secs / 3600.0).floor();
    secs -= h * 3600.0;
    let m = (secs / 60.0).floor();
    secs -= m * 60.0;
    let s = secs.floor();
    let mut ms = ((secs - s) * 1000.0).round() as i64;
    let mut ss = s as i64;
    if ms == 1000 {
        ms = 0;
        ss += 1;
    }
    format!(
        "{:02}:{:02}:{:02}{}{:03}",
        h as i64,
        m as i64,
        ss,
        if comma { "," } else { "." },
        ms
    )
}

pub fn bytes(n: f64) -> String {
    if !n.is_finite() {
        return "—".into();
    }
    if n < 1024.0 {
        format!("{} B", n as i64)
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KB", n / 1024.0)
    } else if n < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", n / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", n / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

pub fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    PathBuf::from("/data/data/com.termux/files/home")
}

pub fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn expand_home(p: &str) -> PathBuf {
    if p == "~" {
        home_dir()
    } else if let Some(rest) = p.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(p)
    }
}

pub fn config_dir() -> PathBuf {
    if let Ok(v) = std::env::var("LOGIC_AUDIO_CONFIG_DIR") {
        if !v.is_empty() {
            return expand_home(&v);
        }
    }
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("logic-audio")
}

pub fn cache_dir() -> PathBuf {
    if let Ok(v) = std::env::var("LOGIC_AUDIO_CACHE_DIR") {
        if !v.is_empty() {
            return expand_home(&v);
        }
    }
    let base = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".cache"));
    base.join("logic-audio")
}

pub fn data_dir() -> PathBuf {
    if let Ok(v) = std::env::var("LOGIC_AUDIO_DATA_DIR") {
        if !v.is_empty() {
            return expand_home(&v);
        }
    }
    let base = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local").join("share"));
    base.join("logic-audio")
}

pub fn ensure_dir<P: AsRef<Path>>(dir: P) -> Result<PathBuf> {
    let p = dir.as_ref().to_path_buf();
    fs::create_dir_all(&p).map_err(|e| io_err(&format!("cannot create {}", p.display()), e))?;
    Ok(p)
}

pub fn file_exists(p: impl AsRef<Path>) -> bool {
    fs::metadata(p).is_ok()
}

pub fn file_size(p: impl AsRef<Path>) -> u64 {
    fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

pub fn safe_unlink(p: impl AsRef<Path>) {
    let _ = fs::remove_file(p);
}

pub fn safe_rm(dir: impl AsRef<Path>) {
    let _ = fs::remove_dir_all(dir);
}

pub fn atomic_write(dest: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        ensure_dir(parent)?;
    }
    let tmp = dest.with_file_name(format!(
        ".tmp-{}-{}",
        std::process::id(),
        random_hex(4)
    ));
    {
        let mut f = fs::File::create(&tmp).map_err(|e| io_err(&format!("cannot write {}", tmp.display()), e))?;
        f.write_all(data).map_err(|e| io_err("write failed", e))?;
        f.sync_all().ok();
    }
    fs::rename(&tmp, dest).map_err(|e| io_err(&format!("cannot rename into {}", dest.display()), e))?;
    Ok(())
}

pub fn slugify(s: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in s.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    let out: String = out.chars().take(60).collect();
    if out.is_empty() {
        fallback.to_string()
    } else {
        out
    }
}

pub fn nearest(word: &str, list: &[String]) -> Option<String> {
    if word.is_empty() || list.is_empty() {
        return None;
    }
    let w = word.to_lowercase();
    let mut best: Option<&String> = None;
    let mut best_score = usize::MAX;
    for item in list {
        let d = levenshtein(&w, &item.to_lowercase());
        if d < best_score {
            best_score = d;
            best = Some(item);
        }
    }
    let limit = 2usize.max(w.chars().count() / 3);
    if best_score <= limit {
        best.cloned()
    } else {
        None
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            cur[j] = (prev[j] + 1)
                .min(cur[j - 1] + 1)
                .min(prev[j - 1] + if a[i - 1] == b[j - 1] { 0 } else { 1 });
        }
        prev = cur;
    }
    prev[b.len()]
}

pub fn which(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        let p = expand_home(bin);
        if p.is_file() {
            return Some(p);
        }
        return None;
    }
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':') {
        if dir.is_empty() {
            continue;
        }
        let p = Path::new(dir).join(bin);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn command_output(cmd: &mut Command) -> (Option<i32>, String, String) {
    match cmd.output() {
        Ok(o) => (
            o.status.code(),
            String::from_utf8_lossy(&o.stdout).to_string(),
            String::from_utf8_lossy(&o.stderr).to_string(),
        ),
        Err(e) => (None, String::new(), e.to_string()),
    }
}

pub fn random_hex(bytes_len: usize) -> String {
    let mut buf = vec![0u8; bytes_len];
    if fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((nanos >> ((i % 16) * 8)) as u8) ^ (std::process::id() as u8);
        }
    }
    buf.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_millis())
        .unwrap_or(0);
    format!("{}.{:03}Z", iso_from_unix(secs), millis)
}

fn iso_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ───────────────────────────── SHA-256 ─────────────────────────────

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
    0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
    0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
    0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
    0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
    0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

pub fn sha256(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    h.iter().map(|v| format!("{:08x}", v)).collect()
}

pub fn sha256_parts(parts: &[String]) -> String {
    let mut joined = Vec::new();
    for p in parts {
        joined.extend_from_slice(p.as_bytes());
    }
    sha256(&joined)
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).map_err(|e| io_err(&format!("cannot read {}", path.display()), e))?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut all = Vec::new();
    loop {
        let n = f.read(&mut buf).map_err(|e| io_err("read failed", e))?;
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n]);
    }
    Ok(sha256(&all))
}

pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_else(|_| "localhost".into())
        .trim()
        .to_string()
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Peak resident set size of this process in MB (Linux VmHWM, VmRSS fallback).
pub fn peak_rss_mb() -> f64 {
    let Ok(text) = fs::read_to_string("/proc/self/status") else {
        return 0.0;
    };
    let mut hwm = None;
    let mut rss = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("VmHWM:") {
            hwm = parse_kb(v);
        } else if let Some(v) = line.strip_prefix("VmRSS:") {
            rss = parse_kb(v);
        }
    }
    hwm.or(rss).map(|kb| kb / 1024.0).unwrap_or(0.0)
}

fn parse_kb(value: &str) -> Option<f64> {
    value
        .trim()
        .split_whitespace()
        .next()
        .and_then(|v| v.parse::<f64>().ok())
}

/// Peak RSS of already-reaped child processes in MB (Linux only, KiB units).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn children_peak_rss_mb() -> f64 {
    #[repr(C)]
    struct Timeval {
        tv_sec: i64,
        tv_usec: i64,
    }
    #[repr(C)]
    struct Rusage {
        ru_utime: Timeval,
        ru_stime: Timeval,
        ru_maxrss: i64,
        ru_ixrss: i64,
        ru_idrss: i64,
        ru_isrss: i64,
        ru_minflt: i64,
        ru_majflt: i64,
        ru_nswap: i64,
        ru_inblock: i64,
        ru_oublock: i64,
        ru_msgsnd: i64,
        ru_msgrcv: i64,
        ru_nsignals: i64,
        ru_nvcsw: i64,
        ru_nivcsw: i64,
    }
    extern "C" {
        fn getrusage(who: i32, usage: *mut Rusage) -> i32;
    }
    const RUSAGE_CHILDREN: i32 = -1;
    let mut usage = unsafe { std::mem::zeroed::<Rusage>() };
    let rc = unsafe { getrusage(RUSAGE_CHILDREN, &mut usage) };
    if rc == 0 && usage.ru_maxrss > 0 {
        usage.ru_maxrss as f64 / 1024.0
    } else {
        0.0
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn children_peak_rss_mb() -> f64 {
    0.0
}

/// Return free allocator pages to the kernel between chunks.
///
/// Android's bionic allocator purges through `mallopt(M_PURGE)`. glibc uses
/// `malloc_trim(0)`; it is looked up at runtime so musl and older glibc
/// builds still link, and they simply return `false`.
#[cfg(unix)]
pub fn trim_memory() -> bool {
    #[cfg(target_os = "android")]
    {
        extern "C" {
            fn mallopt(param: i32, value: i32) -> i32;
        }
        const M_PURGE: i32 = -101;
        return unsafe { mallopt(M_PURGE, 0) == 1 };
    }
    #[cfg(all(target_os = "linux", not(target_os = "android")))]
    {
        type TrimFn = unsafe extern "C" fn(usize) -> i32;
        extern "C" {
            fn dlsym(handle: *mut core::ffi::c_void, symbol: *const core::ffi::c_char)
                -> *mut core::ffi::c_void;
        }
        unsafe {
            let sym = dlsym(
                std::ptr::null_mut(),
                b"malloc_trim\0".as_ptr() as *const core::ffi::c_char,
            );
            if sym.is_null() {
                return false;
            }
            let trim: TrimFn = std::mem::transmute(sym);
            trim(0) == 1
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "linux")))]
    {
        false
    }
}

#[cfg(not(unix))]
pub fn trim_memory() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha_matches() {
        assert_eq!(
            sha256(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn pauses() {
        assert_eq!(parse_pause("250ms", "x").unwrap(), 250.0);
        assert_eq!(parse_pause("0.5s", "x").unwrap(), 500.0);
        assert_eq!(parse_pause("1m", "x").unwrap(), 60000.0);
    }
}
