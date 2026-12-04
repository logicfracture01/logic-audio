//! Durable run journals for crash recovery and resume.

use crate::json::{self, Value};
use crate::util::{
    atomic_write, cache_dir, ensure_dir, fail, file_size, hostname, now_iso, pid_alive, random_hex,
    safe_rm, sha256_parts, Result, VERSION,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const STATE_SCHEMA: i64 = 1;
const MAX_LOCK_AGE_MS: u128 = 12 * 60 * 60 * 1000;
const TERMINAL: &[&str] = &["done", "failed", "interrupted"];

pub fn runs_dir() -> PathBuf {
    cache_dir().join("runs")
}

fn timestamp() -> String {
    use std::process::Command;
    if let Ok(out) = Command::new("date").arg("+%Y%m%dT%H%M%S").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{}", secs)
}

pub fn run_id(command: &str) -> String {
    let safe: String = command
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
        .collect::<String>()
        .chars()
        .take(20)
        .collect();
    let safe = if safe.is_empty() { "run".to_string() } else { safe };
    format!("{}-{}-{}", timestamp(), safe, random_hex(3))
}

pub fn fingerprint(parts: &Value) -> String {
    sha256_parts(&[
        "run-v1".to_string(),
        VERSION.to_string(),
        parts.compact(),
    ])
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn write_json_atomic(file: &Path, value: &Value) -> Result<()> {
    atomic_write(file, (value.pretty() + "\n").as_bytes())
}

fn append_event(file: &Path, event: &Value) {
    use std::io::Write;
    if let Some(parent) = file.parent() {
        let _ = ensure_dir(parent);
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file) {
        let mut obj = event.clone();
        obj.set("at", json::s(now_iso()));
        obj.set("pid", json::n(std::process::id() as f64));
        let _ = writeln!(f, "{}", obj.compact());
        let _ = f.sync_all();
    }
}

fn read_json(file: &Path) -> Option<Value> {
    fs::read_to_string(file)
        .ok()
        .and_then(|t| json::parse(&t).ok())
}

fn sanitize(value: &Value, depth: usize) -> Value {
    if depth > 8 {
        return Value::Null;
    }
    match value {
        Value::Null | Value::Bool(_) | Value::Num(_) => value.clone(),
        Value::Str(s) => Value::Str(if s.chars().count() > 500 {
            format!("{}…", s.chars().take(500).collect::<String>())
        } else {
            s.clone()
        }),
        Value::Arr(items) => Value::Arr(items.iter().take(200).map(|v| sanitize(v, depth + 1)).collect()),
        Value::Obj(map) => {
            let mut out = crate::json::ObjMap::new();
            for (k, v) in map {
                let low = k.to_lowercase();
                if low.contains("apikey")
                    || low.contains("api_key")
                    || low.contains("token")
                    || low.contains("secret")
                    || low.contains("password")
                    || low.contains("authorization")
                {
                    out.insert(k.clone(), json::s("***"));
                } else {
                    out.insert(k.clone(), sanitize(v, depth + 1));
                }
            }
            Value::Obj(out)
        }
    }
}

pub fn error_info(err: &crate::util::LogicError) -> Value {
    json::o(vec![
        ("code", json::s(&err.code)),
        ("message", json::s(truncate(&err.message, 2000))),
        ("hint", json::s(truncate(&err.hint, 2000))),
    ])
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        s.chars().take(n).collect()
    } else {
        s.to_string()
    }
}

pub fn summarize(data: &Value) -> Value {
    let steps = data.get("steps").and_then(|v| v.as_object());
    let steps_len = steps.map(|m| m.len()).unwrap_or(0);
    let done = steps
        .map(|m| {
            m.values()
                .filter(|s| s.get("status").and_then(|v| v.as_str()) == Some("done"))
                .count()
        })
        .unwrap_or(0);
    let output = match data.get("input").and_then(|v| v.get("output")) {
        Some(Value::Str(s)) if s.is_empty() => Value::Null,
        Some(Value::Null) | None => Value::Null,
        Some(v) => v.clone(),
    };
    // Node uses `|| null`, so empty strings become null.
    let present = |key: &str| match data.get(key) {
        Some(Value::Str(s)) if s.is_empty() => Value::Null,
        Some(Value::Bool(false)) => Value::Null,
        Some(Value::Null) | None => Value::Null,
        Some(v) => v.clone(),
    };
    json::o(vec![
        ("id", data.get("id").cloned().unwrap_or(Value::Null)),
        ("command", data.get("command").cloned().unwrap_or(Value::Null)),
        ("status", data.get("status").cloned().unwrap_or(Value::Null)),
        ("createdAt", data.get("createdAt").cloned().unwrap_or(Value::Null)),
        ("updatedAt", data.get("updatedAt").cloned().unwrap_or(Value::Null)),
        ("pid", data.get("pid").cloned().unwrap_or(Value::Null)),
        ("host", data.get("host").cloned().unwrap_or(Value::Null)),
        ("output", output),
        ("progress", present("progress")),
        ("steps", json::n(steps_len as f64)),
        ("doneSteps", json::n(done as f64)),
        ("resumeCount", data.get("resumeCount").cloned().unwrap_or(json::n(0))),
        ("recoveries", data.get("recoveries").cloned().unwrap_or(json::n(0))),
        ("error", present("error")),
        ("dir", data.get("dir").cloned().unwrap_or(Value::Null)),
    ])
}

fn effective_status(data: &Value) -> String {
    let status = data.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status == "running" {
        let pid = data.get("pid").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
        if pid > 0 && !pid_alive(pid) {
            return "interrupted".into();
        }
    }
    status.to_string()
}

pub fn list_runs(command: Option<&str>, status: Option<&str>, limit: Option<usize>) -> Vec<Value> {
    let root = runs_dir();
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let dir = entry.path();
        let Some(data) = read_json(&dir.join("state.json")) else {
            continue;
        };
        if let Some(cmd) = command {
            if data.get("command").and_then(|v| v.as_str()) != Some(cmd) {
                continue;
            }
        }
        let eff = effective_status(&data);
        if let Some(want) = status {
            if eff != want {
                continue;
            }
        }
        let mut row = summarize(&data);
        row.set("status", json::s(&eff));
        row.set("dir", json::s(dir.to_string_lossy().to_string()));
        rows.push(row);
    }
    rows.sort_by(|a, b| {
        let av = a.get("updatedAt").and_then(|v| v.as_str()).unwrap_or("");
        let bv = b.get("updatedAt").and_then(|v| v.as_str()).unwrap_or("");
        bv.cmp(av)
    });
    if let Some(n) = limit {
        rows.truncate(n);
    }
    rows
}

pub fn find_run(reference: &str, command: Option<&str>) -> Option<PathBuf> {
    let raw = reference;
    if raw.is_empty() || raw == "true" || raw == "last" {
        let rows = list_runs(command, None, None);
        let row = rows
            .iter()
            .find(|r| r.get("status").and_then(|v| v.as_str()) != Some("done"))?;
        let id = row.get("id").and_then(|v| v.as_str()).unwrap_or("");
        return Some(runs_dir().join(id));
    }
    if raw.contains('/') || raw.contains('\\') || raw.ends_with(".json") {
        let p = crate::util::expand_home(raw);
        if raw.ends_with(".json") {
            return p.parent().map(|x| x.to_path_buf());
        }
        return Some(p);
    }
    let dir = runs_dir().join(raw);
    if dir.exists() {
        return Some(dir);
    }
    list_runs(command, None, None)
        .into_iter()
        .find(|r| {
            let id = r.get("id").and_then(|v| v.as_str()).unwrap_or("");
            id == raw || id.starts_with(raw)
        })
        .and_then(|r| r.get("dir").and_then(|v| v.as_str()).map(PathBuf::from))
}

fn acquire_lock(dir: &Path, command: &str) -> Result<PathBuf> {
    let file = dir.join("lock");
    let payload = json::o(vec![
        ("pid", json::n(std::process::id() as f64)),
        ("host", json::s(hostname())),
        ("command", json::s(command)),
        ("at", json::s(now_iso())),
    ]);
    for _ in 0..3 {
        match fs::OpenOptions::new().write(true).create_new(true).open(&file) {
            Ok(mut f) => {
                use std::io::Write;
                let _ = writeln!(f, "{}", payload.compact());
                let _ = f.sync_all();
                return Ok(file);
            }
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                return fail(
                    "E_IO",
                    format!("cannot lock run state: {}", file.display()),
                    e.to_string(),
                );
            }
            Err(_) => {
                let held = read_json(&file);
                let pid = held
                    .as_ref()
                    .and_then(|h| h.get("pid"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0) as u32;
                let at_ms = held
                    .as_ref()
                    .and_then(|h| h.get("at"))
                    .and_then(|v| v.as_str())
                    .and_then(parse_iso_ms)
                    .unwrap_or(0);
                let age = now_ms().saturating_sub(at_ms);
                let live = pid > 0
                    && pid != std::process::id()
                    && pid_alive(pid)
                    && age < MAX_LOCK_AGE_MS;
                if live {
                    let host = held
                        .as_ref()
                        .and_then(|h| h.get("host"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("this host");
                    return fail(
                        "E_BUSY",
                        format!("run is already in use by pid {pid} on {host}"),
                        "wait for it to finish, or use --fresh to start a separate run",
                    );
                }
                let stale = dir.join(format!("lock.stale-{}", now_ms()));
                let _ = fs::rename(&file, stale);
            }
        }
    }
    fail(
        "E_BUSY",
        format!("could not acquire the run lock: {}", file.display()),
        "remove the lock file if no logic-audio process is running",
    )
}

fn parse_iso_ms(s: &str) -> Option<u128> {
    // Minimal RFC3339 parser: YYYY-MM-DDTHH:MM:SS(.sss)Z
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    let days = days_from_civil(year, month as u32, day as u32);
    let secs = days * 86400 + hour * 3600 + min * 60 + sec;
    let mut ms = 0u128;
    if bytes.len() >= 23 && bytes[19] == b'.' {
        if let Ok(v) = s.get(20..23).unwrap_or("0").parse::<u128>() {
            ms = v;
        }
    }
    Some((secs.max(0) as u128) * 1000 + ms)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub struct Run {
    pub dir: PathBuf,
    pub data: Value,
    state_path: PathBuf,
    journal_path: PathBuf,
    pub work_dir: PathBuf,
    lock: Option<PathBuf>,
    closed: bool,
}

impl Run {
    pub fn create(
        command: &str,
        input: Value,
        options: Value,
        parts: Option<Value>,
        resume: Option<String>,
        state_path: Option<String>,
        fresh: bool,
    ) -> Result<Run> {
        let fp_parts = json::o(vec![
            ("command", json::s(command)),
            ("input", input.clone()),
            ("options", options.clone()),
            ("parts", parts.unwrap_or(Value::Null)),
        ]);
        let fp = fingerprint(&fp_parts);
        let want_resume = !fresh && (resume.is_some() || state_path.is_some());

        let mut dir: Option<PathBuf> = None;
        let mut existing: Option<Value> = None;
        if want_resume {
            if let Some(sp) = &state_path {
                dir = Some(resolve_state_dir(sp));
            } else {
                let reference = resume.clone().unwrap_or_else(|| "last".into());
                dir = find_run(&reference, Some(command));
                if dir.is_none() {
                    return fail(
                        "E_STATE",
                        if reference == "last" {
                            format!("no interrupted {command} run to resume")
                        } else {
                            format!("run \"{reference}\" was not found")
                        },
                        "start a normal run, or list saved runs with: logic-audio runs",
                    );
                }
            }
            let d = dir.clone().unwrap();
            existing = read_json(&d.join("state.json"));
            if existing.is_none() && state_path.is_some() && !d.join("state.json").exists() {
                dir = None;
            } else if existing.is_none() {
                return fail(
                    "E_STATE",
                    format!("no readable run state at {}", d.display()),
                    "check the path, or omit --resume to start fresh",
                );
            }
        }

        if let Some(mut data) = existing {
            let d = dir.clone().unwrap();
            let existing_fp = data.get("fingerprint").and_then(|v| v.as_str()).unwrap_or("");
            if !existing_fp.is_empty() && existing_fp != fp {
                return fail(
                    "E_STATE",
                    format!(
                        "run {} was created for different input or options",
                        data.get("id").and_then(|v| v.as_str()).unwrap_or("?")
                    ),
                    format!(
                        "resume it with the original command, or pass --fresh to start over (old state: {})",
                        d.display()
                    ),
                );
            }
            let mut run = Run {
                state_path: d.join("state.json"),
                journal_path: d.join("journal.ndjson"),
                work_dir: d.join("work"),
                dir: d.clone(),
                data,
                lock: None,
                closed: false,
            };
            run.recover()?;
            run.data.set("status", json::s("running"));
            run.data.set("pid", json::n(std::process::id() as f64));
            run.data.set("host", json::s(hostname()));
            run.data.set("updatedAt", json::s(now_iso()));
            let count = run.data.get("resumeCount").and_then(|v| v.as_i64()).unwrap_or(0);
            run.data.set("resumeCount", json::n((count + 1) as f64));
            run.data.set("fingerprint", json::s(&fp));
            run.lock = Some(acquire_lock(&d, command)?);
            run.save()?;
            run.event(
                "resume",
                &json::o(vec![
                    ("resumeCount", json::n((count + 1) as f64)),
                    ("recoveries", run.data.get("recoveries").cloned().unwrap_or(json::n(0))),
                ]),
            );
            return Ok(run);
        }

        let d = state_path
            .as_ref()
            .map(|p| resolve_state_dir(p))
            .unwrap_or_else(|| runs_dir().join(run_id(command)));
        ensure_dir(&d)?;
        let id = d
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "run".into());
        let data = json::o(vec![
            ("schema", json::n(STATE_SCHEMA as f64)),
            ("id", json::s(&id)),
            ("command", json::s(command)),
            ("status", json::s("running")),
            ("createdAt", json::s(now_iso())),
            ("updatedAt", json::s(now_iso())),
            ("pid", json::n(std::process::id() as f64)),
            ("host", json::s(hostname())),
            ("version", json::s(VERSION)),
            ("fingerprint", json::s(&fp)),
            ("input", sanitize(&input, 0)),
            ("options", sanitize(&options, 0)),
            (
                "progress",
                json::o(vec![
                    ("completed", json::n(0)),
                    ("total", Value::Null),
                    ("unit", json::s("step")),
                ]),
            ),
            ("steps", json::o(vec![])),
            ("artifacts", json::a(vec![])),
            ("result", Value::Null),
            ("error", Value::Null),
            ("resumeCount", json::n(0)),
            ("recoveries", json::n(0)),
            ("dir", json::s(d.to_string_lossy().to_string())),
        ]);
        let mut run = Run {
            state_path: d.join("state.json"),
            journal_path: d.join("journal.ndjson"),
            work_dir: d.join("work"),
            dir: d.clone(),
            data,
            lock: None,
            closed: false,
        };
        run.lock = Some(acquire_lock(&d, command)?);
        run.save()?;
        run.event(
            "create",
            &json::o(vec![
                ("command", json::s(command)),
                ("fingerprint", json::s(&fp)),
            ]),
        );
        Ok(run)
    }

    pub fn recover(&mut self) -> Result<()> {
        let pid = self.data.get("pid").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
        let updated = self
            .data
            .get("updatedAt")
            .and_then(|v| v.as_str())
            .and_then(parse_iso_ms)
            .unwrap_or(0);
        let live = pid > 0
            && pid != std::process::id()
            && pid_alive(pid)
            && now_ms().saturating_sub(updated) < MAX_LOCK_AGE_MS;
        if live {
            return fail(
                "E_BUSY",
                format!(
                    "run {} is still owned by pid {pid}",
                    self.data.get("id").and_then(|v| v.as_str()).unwrap_or("?")
                ),
                "wait for it to finish, or use --fresh",
            );
        }
        let mut changed = false;
        if self.data.get("status").and_then(|v| v.as_str()) == Some("running") {
            self.data.set("status", json::s("interrupted"));
            let n = self.data.get("recoveries").and_then(|v| v.as_i64()).unwrap_or(0);
            self.data.set("recoveries", json::n((n + 1) as f64));
            changed = true;
        }
        if let Some(steps) = self.data.get("steps").and_then(|v| v.as_object()).cloned() {
            for (id, step) in &steps {
                let status = step.get("status").and_then(|v| v.as_str()).unwrap_or("");
                if status == "running" {
                    let mut s = step.clone();
                    s.set("status", json::s("interrupted"));
                    s.set("endedAt", json::s(now_iso()));
                    if s.get("error").is_none() {
                        s.set("error", Value::Null);
                    }
                    if let Some(map) = self.data.get_mut("steps").and_then(|v| v.as_object_mut()) {
                        map.insert(id.clone(), s);
                    }
                    changed = true;
                } else if status == "done" {
                    if let Some(file) = step.get("file").and_then(|v| v.as_str()) {
                        if !is_usable_file(Path::new(file)) {
                            let mut s = step.clone();
                            s.set("status", json::s("missing"));
                            s.set(
                                "note",
                                json::s("artifact disappeared before resume"),
                            );
                            if let Some(map) = self.data.get_mut("steps").and_then(|v| v.as_object_mut()) {
                                map.insert(id.clone(), s);
                            }
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            self.data.set("updatedAt", json::s(now_iso()));
            self.save()?;
            self.event(
                "recover",
                &json::o(vec![
                    ("recoveries", self.data.get("recoveries").cloned().unwrap_or(json::n(0))),
                    ("status", self.data.get("status").cloned().unwrap_or(Value::Null)),
                ]),
            );
        }
        Ok(())
    }

    pub fn save(&mut self) -> Result<()> {
        self.data.set("updatedAt", json::s(now_iso()));
        write_json_atomic(&self.state_path, &self.data)
    }

    pub fn event(&self, kind: &str, data: &Value) {
        let mut obj = data.clone();
        obj.set("type", json::s(kind));
        append_event(&self.journal_path, &obj);
    }

    pub fn set_progress(&mut self, patch: Vec<(&str, Value)>) -> Result<()> {
        let mut progress = self
            .data
            .get("progress")
            .cloned()
            .unwrap_or_else(|| json::o(vec![]));
        for (k, v) in patch {
            progress.set(k, v);
        }
        self.data.set("progress", progress.clone());
        self.save()?;
        self.event("progress", &progress);
        Ok(())
    }

    pub fn step(&self, id: &str) -> Option<Value> {
        self.data.get("steps").and_then(|v| v.get(id)).cloned()
    }

    pub fn begin_step(&mut self, id: &str, meta: Vec<(&str, Value)>) -> Result<Value> {
        let prev = self.step(id).unwrap_or_else(|| json::o(vec![]));
        let mut step = prev.clone();
        for (k, v) in &meta {
            step.set(k, v.clone());
        }
        step.set("id", json::s(id));
        step.set("status", json::s("running"));
        let attempts = prev.get("attempts").and_then(|v| v.as_i64()).unwrap_or(0);
        step.set("attempts", json::n((attempts + 1) as f64));
        step.set("startedAt", json::s(now_iso()));
        step.set("endedAt", Value::Null);
        step.set("error", Value::Null);
        self.put_step(id, step.clone());
        self.save()?;
        let mut ev = json::o(vec![]);
        ev.set("id", json::s(id));
        ev.set("attempts", json::n((attempts + 1) as f64));
        for (k, v) in meta {
            ev.set(k, v);
        }
        self.event("step-begin", &ev);
        Ok(step)
    }

    pub fn complete_step(&mut self, id: &str, meta: Vec<(&str, Value)>) -> Result<Value> {
        let mut step = self.step(id).unwrap_or_else(|| json::o(vec![]));
        for (k, v) in &meta {
            step.set(k, v.clone());
        }
        step.set("id", json::s(id));
        step.set("status", json::s("done"));
        step.set("endedAt", json::s(now_iso()));
        self.put_step(id, step.clone());
        self.save()?;
        let mut ev = json::o(vec![]);
        ev.set("id", json::s(id));
        for (k, v) in meta {
            ev.set(k, v);
        }
        self.event("step-done", &ev);
        Ok(step)
    }

    pub fn fail_step(&mut self, id: &str, err: &crate::util::LogicError, meta: Vec<(&str, Value)>) -> Result<()> {
        let mut step = self.step(id).unwrap_or_else(|| json::o(vec![]));
        for (k, v) in &meta {
            step.set(k, v.clone());
        }
        step.set("id", json::s(id));
        step.set("status", json::s("failed"));
        step.set("endedAt", json::s(now_iso()));
        step.set("error", error_info(err));
        self.put_step(id, step);
        self.save()?;
        self.event(
            "step-fail",
            &json::o(vec![("id", json::s(id)), ("error", error_info(err))]),
        );
        Ok(())
    }

    fn put_step(&mut self, id: &str, step: Value) {
        if !self.data.get("steps").map(|v| v.is_object()).unwrap_or(false) {
            self.data.set("steps", json::o(vec![]));
        }
        if let Some(map) = self.data.get_mut("steps").and_then(|v| v.as_object_mut()) {
            map.insert(id.to_string(), step);
        }
    }

    pub fn reusable(&self, id: &str) -> bool {
        let Some(step) = self.step(id) else {
            return false;
        };
        if step.get("status").and_then(|v| v.as_str()) != Some("done") {
            return false;
        }
        match step.get("file").and_then(|v| v.as_str()) {
            Some(f) => is_usable_file(Path::new(f)),
            None => true,
        }
    }

    pub fn add_artifact(&mut self, artifact: Value) {
        let mut list: Vec<Value> = self
            .data
            .get("artifacts")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let path = artifact.get("path").and_then(|v| v.as_str()).unwrap_or("");
        list.retain(|a| a.get("path").and_then(|v| v.as_str()) != Some(path));
        let mut art = artifact;
        art.set("at", json::s(now_iso()));
        list.push(art);
        self.data.set("artifacts", json::a(list));
        let _ = self.save();
    }

    pub fn done(&mut self, result: &Value) -> Result<()> {
        self.data.set("status", json::s("done"));
        self.data.set("endedAt", json::s(now_iso()));
        self.data.set("result", summarize_result(result));
        let completed = self
            .data
            .get("progress")
            .and_then(|p| p.get("total"))
            .cloned()
            .or_else(|| self.data.get("progress").and_then(|p| p.get("completed")).cloned())
            .unwrap_or(json::n(0));
        if let Some(p) = self.data.get_mut("progress") {
            p.set("completed", completed);
        }
        self.save()?;
        self.event(
            "done",
            &json::o(vec![("result", self.data.get("result").cloned().unwrap_or(Value::Null))]),
        );
        self.release();
        Ok(())
    }

    pub fn fail(&mut self, err: &crate::util::LogicError) -> Result<()> {
        self.data.set("status", json::s("failed"));
        self.data.set("endedAt", json::s(now_iso()));
        self.data.set("error", error_info(err));
        self.save()?;
        self.event("fail", &error_info(err));
        self.release();
        Ok(())
    }

    pub fn release(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        if let Some(lock) = &self.lock {
            let _ = fs::remove_file(lock);
        }
    }
}

fn summarize_result(result: &Value) -> Value {
    let keep = [
        "output",
        "format",
        "duration",
        "bytes",
        "engine",
        "voice",
        "preset",
        "chunksCached",
        "chunkCount",
        "cached",
        "title",
        "totalDuration",
    ];
    let mut out = json::o(vec![]);
    for k in keep {
        if let Some(v) = result.get(k) {
            out.set(k, v.clone());
        }
    }
    if let Some(ch) = result.get("chapters").and_then(|v| v.as_array()) {
        out.set("chapters", json::n(ch.len() as f64));
    }
    out
}

pub fn resolve_state_dir(value: &str) -> PathBuf {
    let abs = crate::util::expand_home(value);
    if value.ends_with(".json") {
        abs.parent().map(|p| p.to_path_buf()).unwrap_or(abs)
    } else {
        abs
    }
}

pub fn is_usable_file(file: &Path) -> bool {
    fs::metadata(file).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
}

pub fn clean_runs(keep: i64, all: bool, failed: bool, dry_run: bool) -> Value {
    let rows = list_runs(None, None, None);
    let done: Vec<&Value> = rows
        .iter()
        .filter(|r| r.get("status").and_then(|v| v.as_str()) == Some("done"))
        .collect();
    let failed_rows: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            matches!(
                r.get("status").and_then(|v| v.as_str()),
                Some("failed") | Some("interrupted")
            )
        })
        .collect();
    let mut remove: Vec<Value> = Vec::new();
    if all {
        remove.extend(done.iter().map(|v| (*v).clone()));
    } else if keep >= 0 {
        remove.extend(done.iter().skip(keep as usize).map(|v| (*v).clone()));
    }
    if failed {
        remove.extend(failed_rows.iter().map(|v| (*v).clone()));
    }
    let mut bytes_freed = 0u64;
    let mut removed = Vec::new();
    for row in &remove {
        let dir = row.get("dir").and_then(|v| v.as_str()).unwrap_or("");
        let size = dir_size(Path::new(dir));
        if !dry_run {
            safe_rm(dir);
        }
        bytes_freed += size;
        removed.push(json::o(vec![
            ("id", row.get("id").cloned().unwrap_or(Value::Null)),
            ("status", row.get("status").cloned().unwrap_or(Value::Null)),
            ("bytes", json::n(size as f64)),
        ]));
    }
    json::o(vec![
        ("removed", json::a(removed)),
        ("kept", json::n((rows.len() as i64 - remove.len() as i64).max(0) as f64)),
        ("bytes", json::n(bytes_freed as f64)),
    ])
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            match fs::metadata(&p) {
                Ok(m) if m.is_dir() => total += dir_size(&p),
                Ok(m) => total += m.len(),
                _ => {}
            }
        }
    }
    total
}

pub fn state_root_exists() -> bool {
    runs_dir().exists()
}

#[allow(dead_code)]
fn _unused(_: Duration, _: &[&str]) {
    let _ = TERMINAL;
}
