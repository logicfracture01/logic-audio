//! Resource governor: threads, memory/disk floors, deadlines, retries.

use crate::json::{self, Value};
use crate::util::{bytes, clamp, fail, parse_number, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct Limits {
    pub threads: i64,
    pub max_threads: i64,
    pub memory_mb: i64,
    pub min_free_mb: i64,
    pub concurrency: i64,
    pub timeout_ms: i64,
    pub engine_timeout_ms: i64,
    pub gpu: String,
    pub gpu_device: i64,
    pub nice: i64,
    pub retries: i64,
    pub backoff_ms: i64,
    pub max_chunks: i64,
    pub min_free_disk_mb: i64,
    pub max_output_mb: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            threads: 0,
            max_threads: 0,
            memory_mb: 0,
            min_free_mb: 64,
            concurrency: 1,
            timeout_ms: 0,
            engine_timeout_ms: 0,
            gpu: "auto".into(),
            gpu_device: 0,
            nice: 0,
            retries: 1,
            backoff_ms: 1200,
            max_chunks: 4000,
            min_free_disk_mb: 200,
            max_output_mb: 0,
        }
    }
}

fn env_number(name: &str) -> Option<f64> {
    std::env::var(name).ok().filter(|v| !v.is_empty()).and_then(|v| v.parse().ok())
}

pub fn resolve_limits(opts: &HashMap<String, String>, config: &Value) -> Result<Limits> {
    let base = config.get("limits").cloned().unwrap_or_else(|| json::o(vec![]));
    let get_num = |key: &str, default: f64| -> f64 {
        base.get(key).and_then(|v| v.as_f64()).unwrap_or(default)
    };
    let pick = |flag: &str, env: &str, key: &str, default: f64| -> Result<f64> {
        if let Some(v) = opts.get(flag) {
            return parse_number(v, flag);
        }
        if let Some(v) = env_number(env) {
            return Ok(v);
        }
        Ok(get_num(key, default))
    };
    let threads = pick("threads", "LOGIC_AUDIO_THREADS", "threads", 0.0)?.round() as i64;
    let max_threads = pick("max-threads", "LOGIC_AUDIO_MAX_THREADS", "maxThreads", 0.0)?.round() as i64;
    let memory_mb = pick("memory", "LOGIC_AUDIO_MEMORY_MB", "memoryMB", 0.0)?.round() as i64;
    let concurrency = pick("concurrency", "LOGIC_AUDIO_CONCURRENCY", "concurrency", 1.0)?.round() as i64;
    let timeout_sec = if let Some(v) = opts.get("timeout") {
        Some(parse_number(v, "timeout")?)
    } else {
        env_number("LOGIC_AUDIO_TIMEOUT_SEC")
    };
    let engine_timeout_sec = if let Some(v) = opts.get("engine-timeout") {
        Some(parse_number(v, "engine timeout")?)
    } else {
        env_number("LOGIC_AUDIO_ENGINE_TIMEOUT_SEC")
    };
    let nice = pick("nice", "LOGIC_AUDIO_NICE", "nice", 0.0)?.round() as i64;
    let retries = pick("retries", "LOGIC_AUDIO_RETRIES", "retries", 1.0)?.round() as i64;
    let max_chunks = pick("max-chunks", "LOGIC_AUDIO_MAX_CHUNKS", "maxChunks", 4000.0)?.round() as i64;
    let min_free_mb = pick("min-free-mb", "LOGIC_AUDIO_MIN_FREE_MB", "minFreeMB", 64.0)?.round() as i64;
    let min_free_disk_mb = pick("min-free-disk-mb", "LOGIC_AUDIO_MIN_FREE_DISK_MB", "minFreeDiskMB", 200.0)?.round() as i64;
    let max_output_mb = pick("max-output-mb", "LOGIC_AUDIO_MAX_OUTPUT_MB", "maxOutputMB", 0.0)?.round() as i64;
    let gpu = opts
        .get("gpu")
        .cloned()
        .or_else(|| std::env::var("LOGIC_AUDIO_GPU").ok())
        .unwrap_or_else(|| {
            base.get("gpu")
                .and_then(|v| v.as_str())
                .unwrap_or("auto")
                .to_string()
        })
        .to_lowercase();
    let gpu_device = if let Some(v) = opts.get("gpu-device") {
        parse_number(v, "gpu device")?.round() as i64
    } else {
        env_number("LOGIC_AUDIO_GPU_DEVICE")
            .map(|v| v.round() as i64)
            .unwrap_or_else(|| get_num("gpuDevice", 0.0) as i64)
    };
    if !["auto", "off", "on", "cpu"].contains(&gpu.as_str()) {
        return fail("E_USAGE", format!("--gpu must be auto, off or on, got \"{gpu}\""), "");
    }
    if !(0..=64).contains(&threads) {
        return fail("E_USAGE", format!("--threads must be between 0 and 64, got {threads}"), "");
    }
    if memory_mb < 0 {
        return fail("E_USAGE", format!("--memory must be zero or more MB, got {memory_mb}"), "");
    }
    if !(1..=16).contains(&concurrency) {
        return fail("E_USAGE", format!("--concurrency must be between 1 and 16, got {concurrency}"), "");
    }
    if !(0..=19).contains(&nice) {
        return fail("E_USAGE", format!("--nice must be between 0 and 19, got {nice}"), "");
    }
    if !(0..=10).contains(&retries) {
        return fail("E_USAGE", format!("--retries must be between 0 and 10, got {retries}"), "");
    }
    if max_chunks < 1 {
        return fail("E_USAGE", format!("--max-chunks must be at least 1, got {max_chunks}"), "");
    }
    if timeout_sec.map(|v| v < 0.0).unwrap_or(false) {
        return fail("E_USAGE", "--timeout must be zero or positive", "");
    }
    Ok(Limits {
        threads,
        max_threads,
        memory_mb,
        min_free_mb,
        concurrency,
        timeout_ms: if let Some(v) = timeout_sec {
            (v * 1000.0).round() as i64
        } else {
            get_num("timeoutMs", 0.0) as i64
        },
        engine_timeout_ms: if let Some(v) = engine_timeout_sec {
            (v * 1000.0).round() as i64
        } else {
            get_num("engineTimeoutMs", 0.0) as i64
        },
        gpu: if gpu == "cpu" { "off".into() } else { gpu },
        gpu_device,
        nice,
        retries,
        backoff_ms: get_num("backoffMs", 1200.0) as i64,
        max_chunks,
        min_free_disk_mb,
        max_output_mb,
    })
}

pub fn cpu_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

pub fn effective_threads(limits: &Limits, engine: &str, configured: Option<i64>) -> i64 {
    let cores = cpu_count() as i64;
    let base = configured.unwrap_or(if engine == "kokoro" { 4 } else { 2 });
    let mut n = if limits.threads > 0 { limits.threads } else { base };
    if limits.max_threads > 0 {
        n = n.min(limits.max_threads);
    }
    let headroom = if cores > 2 { cores - 1 } else { cores };
    n = n.min(headroom);
    n.max(1)
}

pub fn limit_config(config: &Value, limits: &Limits) -> Value {
    let mut out = config.clone();
    let piper_threads = effective_threads(
        limits,
        "piper",
        out.get("native").and_then(|v| v.get("threads")).and_then(|v| v.as_f64()).map(|v| v as i64),
    );
    let kokoro_threads = effective_threads(
        limits,
        "kokoro",
        out.get("kokoro").and_then(|v| v.get("threads")).and_then(|v| v.as_f64()).map(|v| v as i64),
    );
    if !out.get("native").map(|v| v.is_object()).unwrap_or(false) {
        out.set("native", json::o(vec![]));
    }
    if !out.get("kokoro").map(|v| v.is_object()).unwrap_or(false) {
        out.set("kokoro", json::o(vec![]));
    }
    if let Some(n) = out.get_mut("native") {
        n.set("threads", json::n(piper_threads as f64));
        if limits.memory_mb > 0 && limits.memory_mb < 1536 {
            n.set("lowMemory", json::b(true));
        }
    }
    if let Some(k) = out.get_mut("kokoro") {
        k.set("threads", json::n(kokoro_threads as f64));
        if limits.memory_mb > 0 && limits.memory_mb < 2048 {
            k.set("lowMemory", json::b(true));
        }
    }
    if limits.engine_timeout_ms > 0 {
        if let Some(n) = out.get_mut("native") {
            n.set("timeoutMs", json::n(limits.engine_timeout_ms as f64));
        }
        if let Some(k) = out.get_mut("kokoro") {
            k.set("timeoutMs", json::n(limits.engine_timeout_ms as f64));
        }
        if !out.get("espeak").map(|v| v.is_object()).unwrap_or(false) {
            out.set("espeak", json::o(vec![]));
        }
        if let Some(e) = out.get_mut("espeak") {
            e.set("timeoutMs", json::n(limits.engine_timeout_ms as f64));
        }
        if !out.get("piper").map(|v| v.is_object()).unwrap_or(false) {
            out.set("piper", json::o(vec![]));
        }
        if let Some(p) = out.get_mut("piper") {
            p.set("timeoutMs", json::n(limits.engine_timeout_ms as f64));
        }
    }
    out
}

pub fn ort_roots(config: &Value) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(v) = std::env::var("LOGIC_AUDIO_ORT_PREFIX") {
        if !v.is_empty() {
            roots.push(PathBuf::from(v));
        }
    }
    if let Some(v) = config.get("native").and_then(|n| n.get("ortPrefix")).and_then(|v| v.as_str()) {
        if !v.is_empty() {
            roots.push(PathBuf::from(v));
        }
    }
    if let Ok(prefix) = std::env::var("PREFIX") {
        if !prefix.is_empty() {
            roots.push(PathBuf::from(&prefix).join("opt").join("ort"));
        }
    }
    roots.push(crate::util::home_dir().join(".local").join("ort"));
    if let Ok(prefix) = std::env::var("PREFIX") {
        if !prefix.is_empty() {
            roots.push(PathBuf::from(prefix));
        }
    }
    roots.push(PathBuf::from("/usr/local"));
    roots.push(PathBuf::from("/usr"));
    roots.push(PathBuf::from("/opt/homebrew"));
    roots
}

pub fn gpu_availability(config: &Value) -> Value {
    for root in ort_roots(config) {
        for lib_dir in [root.join("lib"), root.join("bin"), root.clone()] {
            if let Ok(rd) = std::fs::read_dir(&lib_dir) {
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with("libonnxruntime_providers_cuda.")
                        || name.starts_with("libonnxruntime_providers_rocm.")
                        || name.starts_with("onnxruntime_providers_cuda.dll")
                    {
                        let kind = if name.contains("rocm") { "rocm" } else { "cuda" };
                        return json::o(vec![
                            ("available", json::b(true)),
                            ("kind", json::s(kind)),
                            ("lib", json::s(entry.path().to_string_lossy().to_string())),
                            ("dir", json::s(lib_dir.to_string_lossy().to_string())),
                        ]);
                    }
                }
            }
        }
    }
    json::o(vec![
        ("available", json::b(false)),
        ("kind", Value::Null),
        ("lib", Value::Null),
        ("dir", Value::Null),
    ])
}

pub fn memory_estimate(engine: &str, chars: usize, threads: i64) -> i64 {
    let base = if engine == "kokoro" {
        620
    } else if engine == "piper" {
        420
    } else {
        120
    };
    let per_thread = if engine == "espeak" { 0 } else { (threads - 1).max(0) * 32 };
    base + per_thread + (chars as f64 * 0.02).min(256.0) as i64
}

pub fn free_disk_mb(dir: &Path) -> Option<i64> {
    // POSIX `df -k` is portable (BusyBox's df has no -m); values are KiB.
    let out = Command::new("df").arg("-P").arg("-k").arg(dir).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().last()?;
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 4 {
        return None;
    }
    cols[3].parse::<i64>().ok().map(|kb| kb / 1024)
}

fn load_average() -> Vec<Value> {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|text| {
            text.split_whitespace()
                .take(3)
                .filter_map(|v| v.parse::<f64>().ok())
                .map(json::n)
                .collect()
        })
        .unwrap_or_default()
}

pub fn system_snapshot() -> Value {
    let (total_mb, free_mb) = meminfo();
    json::o(vec![
        (
            "cpu",
            json::o(vec![
                ("count", json::n(cpu_count() as f64)),
                ("model", json::s(cpu_model())),
                ("load", json::a(load_average())),
            ]),
        ),
        (
            "memory",
            json::o(vec![
                ("totalMB", json::n(total_mb as f64)),
                ("freeMB", json::n(free_mb as f64)),
                ("usedMB", json::n((total_mb - free_mb).max(0) as f64)),
            ]),
        ),
        (
            "disk",
            json::o(vec![(
                "cwdFreeMB",
                free_disk_mb(&crate::util::cwd())
                    .map(|v| json::n(v as f64))
                    .unwrap_or(Value::Null),
            )]),
        ),
    ])
}

fn meminfo() -> (i64, i64) {
    let text = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut total = 0i64;
    let mut avail = 0i64;
    for line in text.lines() {
        if line.starts_with("MemTotal:") {
            total = line.split_whitespace().nth(1).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) / 1024;
        } else if line.starts_with("MemAvailable:") {
            avail = line.split_whitespace().nth(1).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) / 1024;
        }
    }
    if avail == 0 {
        for line in text.lines() {
            if line.starts_with("MemFree:") {
                avail = line.split_whitespace().nth(1).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) / 1024;
            }
        }
    }
    (total, avail)
}

fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.to_lowercase().starts_with("model name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_else(|| "unknown".into())
}

pub fn check_resources(
    limits: &Limits,
    engine: &str,
    chars: usize,
    chunks: usize,
    threads: i64,
    output_path: Option<&Path>,
) -> Result<()> {
    let snap = system_snapshot();
    let free = snap
        .get("memory")
        .and_then(|m| m.get("freeMB"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    if engine != "espeak" && limits.min_free_mb > 0 && free < limits.min_free_mb as f64 {
        return fail(
            "E_RESOURCE",
            format!(
                "only {} MB free RAM; the safety floor is {} MB",
                free, limits.min_free_mb
            ),
            "close other apps, free memory, or lower limits.minFreeMB if you accept the risk",
        );
    }
    if limits.memory_mb > 0 {
        let need = memory_estimate(engine, chars, threads);
        if need > limits.memory_mb {
            return fail(
                "E_RESOURCE",
                format!(
                    "{engine} needs about {need} MB with {threads} thread(s); --memory is {} MB",
                    limits.memory_mb
                ),
                "raise --memory, lower --threads, or use a smaller graph (kokoro.model=model_quantized.onnx)",
            );
        }
    }
    if limits.max_chunks > 0 && chunks as i64 > limits.max_chunks {
        return fail(
            "E_LIMIT",
            format!(
                "the plan has {chunks} speech chunks; --max-chunks is {}",
                limits.max_chunks
            ),
            "raise --max-chunks or split the input into smaller files",
        );
    }
    if limits.min_free_disk_mb > 0 {
        let dir = output_path
            .map(|p| p.parent().map(|x| x.to_path_buf()).unwrap_or_else(|| PathBuf::from(".")))
            .unwrap_or_else(crate::util::cwd);
        let check_dir = if dir.exists() { dir } else { crate::util::cwd() };
        if let Some(free_mb) = free_disk_mb(&check_dir) {
            if free_mb < limits.min_free_disk_mb {
                return fail(
                    "E_RESOURCE",
                    format!(
                        "only {free_mb} MB free disk in {}; the safety floor is {} MB",
                        check_dir.display(),
                        limits.min_free_disk_mb
                    ),
                    "delete old renders or cache entries, or lower limits.minFreeDiskMB",
                );
            }
        }
    }
    Ok(())
}

pub fn enforce_output_size(limits: &Limits, file: &Path) -> Result<()> {
    if limits.max_output_mb <= 0 {
        return Ok(());
    }
    let size = crate::util::file_size(file);
    if size > (limits.max_output_mb as u64) * 1024 * 1024 {
        return fail(
            "E_LIMIT",
            format!(
                "output is {}; --max-output-mb is {} MB",
                bytes(size as f64),
                limits.max_output_mb
            ),
            "raise --max-output-mb, lower the bitrate/format, or split the render",
        );
    }
    Ok(())
}

pub fn apply_nice(limits: &Limits) -> Value {
    if limits.nice == 0 {
        return json::o(vec![("applied", json::b(false)), ("level", json::n(0))]);
    }
    let out = Command::new("renice")
        .arg("-n")
        .arg(limits.nice.to_string())
        .arg("-p")
        .arg(std::process::id().to_string())
        .output();
    let applied = out.map(|o| o.status.success()).unwrap_or(false);
    json::o(vec![
        ("applied", json::b(applied)),
        ("level", json::n(limits.nice as f64)),
    ])
}

#[derive(Clone, Debug)]
pub struct Deadline {
    pub ms: i64,
    pub started: Instant,
}

impl Deadline {
    pub fn new(ms: i64) -> Self {
        Deadline {
            ms,
            started: Instant::now(),
        }
    }
    pub fn active(&self) -> bool {
        self.ms > 0
    }
    pub fn elapsed(&self) -> i64 {
        self.started.elapsed().as_millis() as i64
    }
    pub fn remaining(&self) -> i64 {
        if !self.active() {
            return i64::MAX;
        }
        (self.ms - self.elapsed()).max(0)
    }
    pub fn check(&self, label: &str) -> Result<()> {
        if self.active() && self.remaining() <= 0 {
            return fail(
                "E_LIMIT",
                format!("{label} exceeded the {}s timeout", ((self.ms as f64) / 1000.0).round() as i64),
                "raise --timeout or split the job",
            );
        }
        Ok(())
    }
}

pub fn limits_base(limits: &Limits) -> Value {
    json::o(vec![
        ("threads", json::n(limits.threads as f64)),
        ("maxThreads", json::n(limits.max_threads as f64)),
        ("memoryMB", json::n(limits.memory_mb as f64)),
        ("minFreeMB", json::n(limits.min_free_mb as f64)),
        ("concurrency", json::n(limits.concurrency as f64)),
        ("timeoutMs", json::n(limits.timeout_ms as f64)),
        ("engineTimeoutMs", json::n(limits.engine_timeout_ms as f64)),
        ("gpu", json::s(&limits.gpu)),
        ("gpuDevice", json::n(limits.gpu_device as f64)),
        ("nice", json::n(limits.nice as f64)),
        ("retries", json::n(limits.retries as f64)),
        ("backoffMs", json::n(limits.backoff_ms as f64)),
        ("maxChunks", json::n(limits.max_chunks as f64)),
        ("minFreeDiskMB", json::n(limits.min_free_disk_mb as f64)),
        ("maxOutputMB", json::n(limits.max_output_mb as f64)),
    ])
}

pub fn limits_summary(limits: &Limits, config: &Value) -> Value {
    let gpu = gpu_availability(config);
    let mut out = limits_base(limits);
    out.set(
        "effective",
        json::o(vec![
            (
                "piperThreads",
                json::n(effective_threads(
                    limits,
                    "piper",
                    config.get("native").and_then(|v| v.get("threads")).and_then(|v| v.as_f64()).map(|v| v as i64),
                ) as f64),
            ),
            (
                "kokoroThreads",
                json::n(effective_threads(
                    limits,
                    "kokoro",
                    config.get("kokoro").and_then(|v| v.get("threads")).and_then(|v| v.as_f64()).map(|v| v as i64),
                ) as f64),
            ),
            ("cpuCount", json::n(cpu_count() as f64)),
            (
                "gpuAvailable",
                json::b(gpu.get("available").and_then(|v| v.as_bool()).unwrap_or(false)),
            ),
            ("gpuRequested", json::s(&limits.gpu)),
        ]),
    );
    out.set("system", system_snapshot());
    out
}

/// Retry helper. Clamps so a transient failure can't loop forever.
pub fn with_retry<F>(attempts: i64, backoff_ms: i64, mut f: F) -> Result<()>
where
    F: FnMut(i64) -> Result<()>,
{
    let mut last: Option<crate::util::LogicError> = None;
    for attempt in 0..=attempts.max(0) {
        match f(attempt) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                if attempt < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(
                        (backoff_ms * (attempt + 1)).max(0) as u64,
                    ));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| crate::util::LogicError::new("E_INTERNAL", "retry failed", "")))
}

pub fn round_limits(limits: &Limits) -> Value {
    let _ = clamp(0.0, 0.0, 1.0);
    limits_summary(limits, &json::o(vec![]))
}
