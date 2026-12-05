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
    pub cores: String,
    pub thermal: String,
    pub thermal_cap: i64,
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
            cores: "all".into(),
            thermal: "auto".into(),
            thermal_cap: 0,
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
    let cores = opts
        .get("cores")
        .cloned()
        .or_else(|| std::env::var("LOGIC_AUDIO_CORES").ok())
        .unwrap_or_else(|| {
            base.get("cores")
                .and_then(|v| v.as_str())
                .unwrap_or("all")
                .to_string()
        })
        .to_lowercase();
    let thermal = opts
        .get("thermal")
        .cloned()
        .or_else(|| std::env::var("LOGIC_AUDIO_THERMAL").ok())
        .unwrap_or_else(|| {
            base.get("thermal")
                .and_then(|v| v.as_str())
                .unwrap_or("auto")
                .to_string()
        })
        .to_lowercase();
    if !["all", "big", "little"].contains(&cores.as_str()) {
        return fail(
            "E_USAGE",
            format!("--cores must be all, big or little, got \"{cores}\""),
            "",
        );
    }
    if !["auto", "off"].contains(&thermal.as_str()) {
        return fail(
            "E_USAGE",
            format!("--thermal must be auto or off, got \"{thermal}\""),
            "",
        );
    }
    let thermal_cap = if thermal == "off" { 0 } else { thermal_thread_cap() };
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
        cores,
        thermal,
        thermal_cap,
    })
}

pub fn cpu_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

fn read_num(path: String) -> Option<i64> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
}

/// Online CPUs with their maximum frequency, so callers can tell big cores
/// from little cores without trusting the kernel's CPU numbering order.
pub fn cpu_topology() -> Value {
    let mut cpus: Vec<(usize, i64)> = Vec::new();
    for id in 0..64usize {
        let dir = format!("/sys/devices/system/cpu/cpu{id}");
        if !Path::new(&dir).exists() {
            continue;
        }
        let khz = read_num(format!("{dir}/cpufreq/cpuinfo_max_freq")).unwrap_or(0);
        cpus.push((id, khz));
    }
    if cpus.is_empty() {
        for id in 0..cpu_count() {
            cpus.push((id, 0));
        }
    }
    let max_khz = cpus.iter().map(|(_, k)| *k).max().unwrap_or(0);
    // Without cpufreq data, treat every core as equally capable.
    let is_big = |khz: i64| max_khz > 0 && (khz as f64) >= (max_khz as f64) * 0.9;
    let big: Vec<Value> = cpus
        .iter()
        .filter(|(_, k)| is_big(*k))
        .map(|(id, _)| json::n(*id as f64))
        .collect();
    let little: Vec<Value> = cpus
        .iter()
        .filter(|(_, k)| !is_big(*k))
        .map(|(id, _)| json::n(*id as f64))
        .collect();
    let list: Vec<Value> = cpus
        .iter()
        .map(|(id, khz)| {
            json::o(vec![
                ("id", json::n(*id as f64)),
                (
                    "maxFreqMHz",
                    if *khz > 0 {
                        json::n((*khz as f64 / 1000.0).round())
                    } else {
                        Value::Null
                    },
                ),
                (
                    "class",
                    json::s(if max_khz == 0 {
                        "uniform"
                    } else if is_big(*khz) {
                        "big"
                    } else {
                        "little"
                    }),
                ),
            ])
        })
        .collect();
    json::o(vec![
        ("count", json::n(cpus.len() as f64)),
        (
            "maxFreqMHz",
            if max_khz > 0 {
                json::n((max_khz as f64 / 1000.0).round())
            } else {
                Value::Null
            },
        ),
        ("big", json::a(big)),
        ("little", json::a(little)),
        ("cpus", json::a(list)),
    ])
}

fn cpu_temp_is_relevant(kind: &str) -> bool {
    let k = kind.to_lowercase();
    k.contains("cpu") || k.contains("soc") || k.contains("tsap") || k.contains("gpu")
}

/// Hottest CPU/SOC thermal zone and the thread cap it implies.
pub fn thermal_snapshot() -> Value {
    let mut hottest: Option<(f64, String)> = None;
    let mut zones: Vec<Value> = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/sys/class/thermal") {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("thermal_zone") {
                continue;
            }
            let dir = entry.path();
            let kind = std::fs::read_to_string(dir.join("type"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let Some(raw) = read_num(dir.join("temp").to_string_lossy().to_string()) else {
                continue;
            };
            let celsius = raw as f64 / 1000.0;
            // Many MediaTek zones report -127 C when a sensor is absent.
            if celsius <= 0.0 || celsius > 150.0 {
                continue;
            }
            if cpu_temp_is_relevant(&kind) {
                zones.push(json::o(vec![
                    ("zone", json::s(&name)),
                    ("type", json::s(&kind)),
                    ("celsius", json::n((celsius * 10.0).round() / 10.0)),
                ]));
                if hottest.as_ref().map(|(t, _)| celsius > *t).unwrap_or(true) {
                    hottest = Some((celsius, kind));
                }
            }
        }
    }
    let (max_c, zone) = hottest
        .map(|(t, z)| (Some(t), Some(z)))
        .unwrap_or((None, None));
    let cap = thermal_cap_for(max_c.unwrap_or(0.0));
    json::o(vec![
        (
            "maxC",
            max_c.map(|t| json::n((t * 10.0).round() / 10.0)).unwrap_or(Value::Null),
        ),
        ("zone", zone.map(json::s).unwrap_or(Value::Null)),
        ("threadCap", json::n(cap as f64)),
        ("throttled", json::b(cap > 0)),
        ("zones", json::a(zones)),
    ])
}

fn thermal_cap_for(celsius: f64) -> i64 {
    if celsius <= 0.0 {
        return 0;
    }
    let cores = cpu_count() as i64;
    if celsius >= 85.0 {
        1
    } else if celsius >= 75.0 {
        (cores / 4).max(1)
    } else if celsius >= 68.0 {
        (cores / 2).max(1)
    } else {
        0
    }
}

pub fn thermal_thread_cap() -> i64 {
    // Avoid a full JSON build on every resolve; read the hot zones directly.
    let mut hottest = 0.0f64;
    if let Ok(rd) = std::fs::read_dir("/sys/class/thermal") {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("thermal_zone") {
                continue;
            }
            let kind = std::fs::read_to_string(entry.path().join("type"))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if !cpu_temp_is_relevant(&kind) {
                continue;
            }
            let Some(raw) = read_num(entry.path().join("temp").to_string_lossy().to_string()) else {
                continue;
            };
            let celsius = raw as f64 / 1000.0;
            if celsius > hottest && celsius <= 150.0 {
                hottest = celsius;
            }
        }
    }
    thermal_cap_for(hottest)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn set_cpu_affinity(ids: &[usize]) -> bool {
    #[repr(C)]
    struct CpuSet {
        bits: [u64; 16],
    }
    extern "C" {
        fn sched_setaffinity(pid: i32, cpusetsize: usize, mask: *const CpuSet) -> i32;
    }
    let mut set: CpuSet = unsafe { std::mem::zeroed() };
    for &id in ids {
        if id < 1024 {
            set.bits[id / 64] |= 1u64 << (id % 64);
        }
    }
    let rc = unsafe { sched_setaffinity(0, std::mem::size_of::<CpuSet>(), &set) };
    if rc != 0 && std::env::var("LOGIC_AUDIO_DEBUG").is_ok() {
        eprintln!(
            "sched_setaffinity failed: {}",
            std::io::Error::last_os_error()
        );
    }
    rc == 0
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn set_cpu_affinity(_ids: &[usize]) -> bool {
    false
}

/// Pin the process (and threads it creates later) to the requested core class.
/// `all` is a no-op.
pub fn apply_cpu_affinity(mode: &str) -> Result<Value> {
    let topo = cpu_topology();
    let ids: Vec<usize> = topo
        .get(if mode == "big" { "big" } else { "little" })
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_f64().map(|n| n as usize))
                .collect()
        })
        .unwrap_or_default();
    if mode == "all" {
        return Ok(json::o(vec![
            ("mode", json::s(mode)),
            ("applied", json::b(false)),
            ("cpus", Value::Null),
        ]));
    }
    if ids.is_empty() {
        return fail(
            "E_USAGE",
            format!("no {mode} cores were detected on this CPU"),
            "use --cores all",
        );
    }
    if !set_cpu_affinity(&ids) {
        return fail(
            "E_RESOURCE",
            format!("could not pin the process to {} cores", ids.len()),
            "drop --cores or run without CPU affinity restrictions",
        );
    }
    Ok(json::o(vec![
        ("mode", json::s(mode)),
        ("applied", json::b(true)),
        (
            "cpus",
            json::a(ids.iter().map(|id| json::n(*id as f64)).collect()),
        ),
    ]))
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
    if limits.thermal_cap > 0 {
        n = n.min(limits.thermal_cap);
    }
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
    // Measured on the target phone (Kokoro INT8, am_michael, 24 kHz):
    //   1 thread little cores: 127.6 MB peak RSS
    //   2 threads big cores:   141.7 MB peak RSS
    // Model load and the arena dominate; threads add a small amount. The
    // numbers keep ~40% headroom for allocator spikes and longer groups.
    let base = if engine == "kokoro" {
        180
    } else if engine == "piper" {
        420
    } else {
        120
    };
    let per_thread = if engine == "espeak" { 0 } else { (threads - 1).max(0) * 24 };
    base + per_thread + (chars as f64 * 0.01).min(72.0) as i64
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
        ("topology", cpu_topology()),
        ("thermal", thermal_snapshot()),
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
        ("cores", json::s(&limits.cores)),
        ("thermal", json::s(&limits.thermal)),
        ("thermalCap", json::n(limits.thermal_cap as f64)),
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
            ("cores", json::s(&limits.cores)),
            ("thermalCap", json::n(limits.thermal_cap as f64)),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_partitions_every_core() {
        let topo = cpu_topology();
        let count = topo.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
        let big = topo.get("big").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
        let little = topo.get("little").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
        assert!(count >= 1);
        assert_eq!(big + little, count as usize);
    }

    #[test]
    fn thermal_caps_step_down() {
        let cores = cpu_count() as i64;
        assert_eq!(thermal_cap_for(60.0), 0);
        assert_eq!(thermal_cap_for(69.0), (cores / 2).max(1));
        assert_eq!(thermal_cap_for(76.0), (cores / 4).max(1));
        assert_eq!(thermal_cap_for(86.0), 1);
    }

    #[test]
    fn memory_estimate_fits_the_phone_budget() {
        // The 350 MB target must hold at the default four Kokoro threads.
        assert!(memory_estimate("kokoro", 800, 4) <= 350);
        assert!(memory_estimate("kokoro", 800, 1) < memory_estimate("kokoro", 800, 4));
        assert_eq!(memory_estimate("espeak", 800, 4), 128);
    }

    #[test]
    fn cores_and_thermal_are_validated() {
        let mut opts = HashMap::new();
        opts.insert("cores".to_string(), "big".to_string());
        opts.insert("thermal".to_string(), "off".to_string());
        let limits = resolve_limits(&opts, &json::o(vec![])).unwrap();
        assert_eq!(limits.cores, "big");
        assert_eq!(limits.thermal_cap, 0);

        let mut bad = HashMap::new();
        bad.insert("cores".to_string(), "medium".to_string());
        assert_eq!(resolve_limits(&bad, &json::o(vec![])).unwrap_err().code, "E_USAGE");
    }
}
