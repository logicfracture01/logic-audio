//! Logic Audio CLI (Rust port).
//!
//! Feature-parity rewrite of the Node implementation: local-first synthesis,
//! performance markup, mastering, crash-safe run journals and JSON output.
//! No runtime crates: JSON, hashing, HTTP and terminal handling are local.

mod audio;
mod audit;
mod cache;
mod config;
mod engines;
mod json;
mod limits;
mod markup;
mod output;
mod presets;
mod script;
mod speech;
mod state;
mod subtitles;
mod text;
mod ui;
mod util;
mod voices;

use audio::{
    analyze_loudness, concat_wavs, convert_to_wav, duration, format_info, format_names,
    has_ffmpeg, has_ffprobe, has_player, master, probe, run_ffmpeg, write_silence,
    MasterOpts,
};
use cache::Cache;
use config::{
    get_str, load_config, load_lexicon, local_config_paths, redact, user_config_path, voice_dirs,
    write_default_config,
};
use json::Value;
use limits::{
    apply_cpu_affinity, apply_nice, cpu_topology, enforce_output_size, limit_config,
    limits_summary, resolve_limits, thermal_snapshot, Deadline, Limits,
};
use output::Out;
use presets::{get_preset, preset_names_with, PRESET_NAMES};
use speech::{resolve_out_path, synthesize_speech, Item, Options as SpeechOptions};
use state::{clean_runs, find_run, list_runs, runs_dir, Run};
use std::collections::HashMap;
use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static DOCTOR_EXIT: AtomicBool = AtomicBool::new(false);
use ui::Colors;
use util::{
    bytes, ensure_dir, expand_home, format_duration, slugify, LogicError, Result, VERSION,
};

// ─────────────────────────── argv ───────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum OptType {
    Str,
    Bool,
    Optional,
}

#[derive(Clone, Copy)]
struct OptDef {
    alias: Option<&'static str>,
    typ: OptType,
    multi: bool,
}

#[derive(Clone, Debug)]
enum OptVal {
    Bool(bool),
    Str(String),
    Multi(Vec<String>),
}

/// Insertion-ordered option map. Node keeps `opts` in the order flags were
/// parsed, and that order is part of the run fingerprint, so a resume from
/// either runtime must hash the same option object.
#[derive(Default, Clone, Debug)]
struct OptMap(Vec<(String, OptVal)>);

impl OptMap {
    fn get(&self, key: &str) -> Option<&OptVal> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn get_mut(&mut self, key: &str) -> Option<&mut OptVal> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    fn insert(&mut self, key: String, value: OptVal) -> Option<OptVal> {
        if let Some(slot) = self.0.iter_mut().find(|(k, _)| *k == key) {
            return Some(std::mem::replace(&mut slot.1, value));
        }
        self.0.push((key, value));
        None
    }
    fn iter(&self) -> impl Iterator<Item = &(String, OptVal)> {
        self.0.iter()
    }
}

#[derive(Default, Clone, Debug)]
struct Opts {
    map: OptMap,
}

impl Opts {
    fn get(&self, key: &str) -> Option<&OptVal> {
        self.map.get(key)
    }
    fn str(&self, key: &str) -> Option<&str> {
        match self.map.get(key) {
            Some(OptVal::Str(s)) => Some(s),
            _ => None,
        }
    }
    fn string(&self, key: &str) -> Option<String> {
        self.str(key).map(|s| s.to_string())
    }
    fn bool(&self, key: &str) -> bool {
        matches!(self.map.get(key), Some(OptVal::Bool(true)))
    }
    fn is_false(&self, key: &str) -> bool {
        matches!(self.map.get(key), Some(OptVal::Bool(false)))
    }
    fn multi(&self, key: &str) -> Vec<String> {
        match self.map.get(key) {
            Some(OptVal::Multi(v)) => v.clone(),
            Some(OptVal::Str(s)) => vec![s.clone()],
            _ => Vec::new(),
        }
    }
    fn strings(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for (k, v) in self.map.iter() {
            if let OptVal::Str(s) = v {
                out.insert(k.clone(), s.clone());
            }
        }
        out
    }
}

fn def(typ: OptType) -> OptDef {
    OptDef { alias: None, typ, multi: false }
}
fn def_alias(alias: &'static str, typ: OptType) -> OptDef {
    OptDef { alias: Some(alias), typ, multi: false }
}
fn def_multi(typ: OptType) -> OptDef {
    OptDef { alias: None, typ, multi: true }
}

type Spec = HashMap<&'static str, OptDef>;

fn add_run(spec: &mut Spec) {
    spec.insert("resume", def(OptType::Optional));
    spec.insert("state", def(OptType::Optional));
    spec.insert("fresh", def(OptType::Bool));
}

fn add_limits(spec: &mut Spec) {
    for key in [
        "threads",
        "max-threads",
        "memory",
        "gpu-device",
        "timeout",
        "engine-timeout",
        "nice",
        "retries",
        "max-chunks",
        "min-free-mb",
        "min-free-disk-mb",
        "max-output-mb",
        "cores",
        "thermal",
    ] {
        spec.insert(key, def(OptType::Str));
    }
    spec.insert("gpu", def(OptType::Optional));
}

fn output_spec() -> Spec {
    let mut s = Spec::new();
    add_run(&mut s);
    add_limits(&mut s);
    s.insert("out", def_alias("o", OptType::Str));
    for key in [
        "voice", "engine", "provider", "model", "preset", "emotion", "style", "rate", "speed",
        "pitch", "volume", "format", "sample-rate", "gap", "paragraph-gap", "lufs", "true-peak",
        "room", "presence", "bass", "comp", "highpass", "lowpass", "lexicon", "instructions",
        "max-chars", "cache-dir", "file", "fade-in", "fade-out",
    ] {
        s.insert(key, def(OptType::Str));
    }
    s.insert("format", def_alias("f", OptType::Str));
    s.insert("text", def_alias("t", OptType::Str));
    s.insert("text", OptDef { alias: Some("t"), typ: OptType::Str, multi: true });
    s.insert("subtitles", def_multi(OptType::Optional));
    for key in ["srt", "vtt"] {
        s.insert(key, def(OptType::Optional));
    }
    for key in [
        "ssml", "raw", "words", "play", "wait", "cache", "normalize", "denoise", "deess",
        "keep-work", "qa", "progress-json",
    ] {
        s.insert(key, def(OptType::Bool));
    }
    s
}

fn parse_args(argv: &[String], spec: &Spec, command: &str) -> Result<(Opts, Vec<String>)> {
    let mut opts = Opts::default();
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < argv.len() {
        let a = &argv[i];
        if a == "--" {
            positional.extend(argv[i + 1..].iter().cloned());
            break;
        }
        let negative_number = a.len() > 1 && a.starts_with('-') && a.as_bytes()[1].is_ascii_digit();
        if !a.starts_with('-') || a == "-" || negative_number {
            positional.push(a.clone());
            i += 1;
            continue;
        }
        if a.starts_with("--") {
            let raw = &a[2..];
            let (key_raw, inline) = match raw.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (raw, None),
            };
            let is_no = key_raw.starts_with("no-");
            let base = if is_no { &key_raw[3..] } else { key_raw };
            let Some(defn) = spec.get(base) else {
                return util::fail(
                    "E_USAGE",
                    format!("unknown option --{key_raw}"),
                    format!("run: logic-audio help {command}"),
                );
            };
            if is_no {
                if defn.typ == OptType::Str {
                    return util::fail("E_USAGE", format!("--no-{base} is not a flag"), "");
                }
                opts.map.insert(base.to_string(), OptVal::Bool(false));
                i += 1;
                continue;
            }
            if let Some(v) = inline {
                insert_value(&mut opts, base, v, defn.multi);
                i += 1;
                continue;
            }
            match defn.typ {
                OptType::Bool => {
                    opts.map.insert(base.to_string(), OptVal::Bool(true));
                }
                OptType::Optional => {
                    if i + 1 < argv.len() && !argv[i + 1].starts_with('-') {
                        insert_value(&mut opts, base, argv[i + 1].clone(), defn.multi);
                        i += 1;
                    } else {
                        opts.map.insert(base.to_string(), OptVal::Bool(true));
                    }
                }
                OptType::Str => {
                    let next = argv.get(i + 1);
                    let ok = match next {
                        Some(n) => !n.starts_with('-') || (n.len() > 1 && n.as_bytes()[1].is_ascii_digit()),
                        None => false,
                    };
                    if !ok {
                        return util::fail("E_USAGE", format!("option --{base} needs a value"), "");
                    }
                    insert_value(&mut opts, base, next.unwrap().clone(), defn.multi);
                    i += 1;
                }
            }
            i += 1;
            continue;
        }
        // short options (-o value, -j)
        let short = &a[1..];
        let found = spec.iter().find(|(_, d)| d.alias == Some(short));
        let Some((key, defn)) = found else {
            return util::fail(
                "E_USAGE",
                format!("unknown option -{short}"),
                format!("run: logic-audio help {command}"),
            );
        };
        if defn.typ == OptType::Bool {
            opts.map.insert(key.to_string(), OptVal::Bool(true));
        } else {
            let Some(next) = argv.get(i + 1) else {
                return util::fail("E_USAGE", format!("option -{short} needs a value"), "");
            };
            insert_value(&mut opts, key, next.clone(), defn.multi);
            i += 1;
        }
        i += 1;
    }
    Ok((opts, positional))
}

fn insert_value(opts: &mut Opts, key: &str, value: String, multi: bool) {
    if multi {
        match opts.map.get_mut(key) {
            Some(OptVal::Multi(v)) => v.push(value),
            _ => {
                opts.map.insert(key.to_string(), OptVal::Multi(vec![value]));
            }
        }
    } else {
        opts.map.insert(key.to_string(), OptVal::Str(value));
    }
}

fn split_globals(argv: &[String]) -> (Vec<String>, bool, bool, bool, bool) {
    let mut rest = Vec::new();
    let mut json = false;
    let mut quiet = false;
    let mut dry_run = false;
    let mut verbose = false;
    let mut literal = false;
    for a in argv {
        if literal {
            rest.push(a.clone());
            continue;
        }
        match a.as_str() {
            "--" => {
                literal = true;
                rest.push(a.clone());
            }
            "--json" | "-j" => json = true,
            "--quiet" | "-q" => quiet = true,
            "--dry-run" => dry_run = true,
            "--verbose" => verbose = true,
            _ => rest.push(a.clone()),
        }
    }
    (rest, json, quiet, dry_run, verbose)
}

fn normalize_command(name: &str) -> String {
    match name {
        "tts" | "speak" => "say".into(),
        "voice" | "list-voices" => "voices".into(),
        "check" => "doctor".into(),
        "caps" => "capabilities".into(),
        "audit" => "inspect".into(),
        "-h" | "--help" => "help".into(),
        "-V" | "--version" => "version".into(),
        "" => "help".into(),
        other => other.into(),
    }
}

// ─────────────────────────── shared helpers ───────────────────────────

struct Runtime {
    limits: Limits,
    config: Value,
    deadline: Deadline,
}

fn load_cfg() -> Result<Value> {
    load_config(&util::cwd())
}

fn state_requested(opts: &Opts, cfg: &Value) -> bool {
    if opts.is_false("state") {
        return false;
    }
    cfg.get("state")
        .and_then(|s| s.get("enabled"))
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

fn stable_options(opts: &Opts) -> Value {
    let skip = [
        "resume", "state", "fresh", "dryRun", "keepWork", "cacheDir", "play", "wait", "json",
        "quiet", "verbose", "memory", "gpu", "gpu-device", "concurrency", "timeout",
        "engine-timeout", "nice", "retries", "max-chunks", "min-free-mb", "min-free-disk-mb",
        "max-output-mb", "max-threads", "threads", "cores", "thermal",
    ];
    let mut out = json::o(vec![]);
    for (key, value) in opts.map.iter() {
        if skip.contains(&key.as_str()) {
            continue;
        }
        let v = match value {
            OptVal::Bool(b) => json::b(*b),
            OptVal::Str(s) => json::s(s),
            OptVal::Multi(items) => json::a(items.iter().map(json::s).collect()),
        };
        out.set(key, v);
    }
    out
}

fn begin_run(
    command: &str,
    opts: &Opts,
    cfg: &Value,
    input: Value,
    options: Value,
    parts: Option<Value>,
) -> Result<Option<Run>> {
    if !state_requested(opts, cfg) {
        return Ok(None);
    }
    let resume = match opts.get("resume") {
        Some(OptVal::Bool(true)) => Some("last".to_string()),
        Some(OptVal::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let state_path = match opts.get("state") {
        Some(OptVal::Str(s)) => Some(s.clone()),
        _ => None,
    };
    let run = Run::create(
        command,
        input,
        options,
        parts,
        resume,
        state_path,
        opts.bool("fresh"),
    )?;
    let resumed = run.data.get("resumeCount").and_then(|v| v.as_i64()).unwrap_or(0);
    if resumed == 0 {
        let keep = cfg
            .get("state")
            .and_then(|s| s.get("keep"))
            .and_then(|v| v.as_i64())
            .unwrap_or(20);
        let _ = clean_runs(keep, false, false, false);
    }
    Ok(Some(run))
}

fn fail_run(mut run: Option<Run>, command: &str, mut err: LogicError) -> LogicError {
    if let Some(r) = run.as_mut() {
        let _ = r.fail(&err);
        let id = r.data.get("id").and_then(|v| v.as_str()).unwrap_or("?").to_string();
        err.run_id = Some(id.clone());
        err.state_dir = Some(r.dir.to_string_lossy().to_string());
        let mut hint = err.hint.clone();
        if !hint.is_empty() {
            hint.push_str("; ");
        }
        hint.push_str(&format!("resume with the same command plus --resume={id}"));
        hint.push_str(&format!("; state: {}", r.dir.display()));
        err.hint = hint;
        let _ = command;
    }
    err
}

fn finish_run(run: Option<&mut Run>, result: &Value) {
    if let Some(r) = run {
        let _ = r.done(result);
    }
}

fn prepare_runtime(opts: &Opts, cfg: &Value) -> Result<Runtime> {
    let limits = resolve_limits(&opts.strings(), cfg)?;
    let affinity = apply_cpu_affinity(&limits.cores)?;
    if std::env::var("LOGIC_AUDIO_DEBUG").is_ok() {
        let _ = writeln!(
            std::io::stderr(),
            "limits: cores={} affinity={} thermalCap={}",
            limits.cores,
            affinity.compact(),
            limits.thermal_cap
        );
    }
    let mut config = limit_config(cfg, &limits);
    let device = match limits.gpu.as_str() {
        "on" | "cuda" | "gpu" => "gpu",
        "off" | "none" | "cpu" => "cpu",
        _ => "auto",
    };
    if !config.get("native").map(|v| v.is_object()).unwrap_or(false) {
        config.set("native", json::o(vec![]));
    }
    if let Some(n) = config.get_mut("native") {
        n.set("device", json::s(device));
        n.set("deviceId", json::n(limits.gpu_device as f64));
        n.set("provider", json::s(if limits.gpu == "auto" { "auto" } else { &limits.gpu }));
    }
    let _ = apply_nice(&limits);
    let deadline = Deadline::new(limits.timeout_ms);
    Ok(Runtime { limits, config, deadline })
}

fn check_range(n: f64, min: f64, max: f64, name: &str) -> Result<f64> {
    if n < min || n > max {
        return util::fail(
            "E_USAGE",
            format!("{name} must be between {min} and {max}, got {n}"),
            "",
        );
    }
    Ok(n)
}

fn infer_format_from_out(out: Option<&str>) -> Option<String> {
    let out = out?;
    if out == "-" {
        return None;
    }
    let ext = Path::new(out).extension()?.to_string_lossy().to_lowercase();
    if format_info(&ext).is_some() {
        Some(ext)
    } else {
        None
    }
}

fn common_audio_opts(opts: &Opts, config: &Value) -> Result<SpeechOptions> {
    let inferred_format = infer_format_from_out(opts.str("out"));
    let format = opts
        .str("format")
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or(inferred_format)
        .or_else(|| get_str(config, "format").map(|s| s.to_string()))
        .unwrap_or_else(|| "wav".into())
        .to_lowercase();
    if format_info(&format).is_none() {
        return util::fail(
            "E_USAGE",
            format!("unsupported format \"{format}\""),
            format!("use: {}", format_names().join(", ")),
        );
    }
    if let Some(room) = opts.str("room") {
        let room = room.to_lowercase();
        if !["none", "small", "medium", "large"].contains(&room.as_str()) {
            return util::fail(
                "E_USAGE",
                format!("room must be none, small, medium or large, got \"{room}\""),
                "",
            );
        }
    }
    if let Some(engine) = opts.str("engine") {
        let engines = [
            "auto", "piper", "native", "kokoro", "espeak", "openai", "elevenlabs", "http",
        ];
        if !engines.contains(&engine) {
            return util::fail(
                "E_USAGE",
                format!("unknown engine \"{engine}\""),
                format!("use: {}", engines.join(", ")),
            );
        }
    }
    let preset_name = opts
        .str("preset")
        .or_else(|| opts.str("emotion"))
        .or_else(|| opts.str("style"));
    if let Some(name) = preset_name {
        get_preset(name, config)?;
    }
    let rate_value = opts.str("rate").or_else(|| opts.str("speed"));
    let mut o = SpeechOptions {
        format,
        engine: opts.string("engine"),
        voice: opts.string("voice"),
        provider: opts.string("provider"),
        model: opts.string("model"),
        preset: preset_name.map(|s| s.to_string()),
        rate: match rate_value {
            Some(v) => Some(check_range(util::parse_number(v, "rate")?, 0.25, 4.0, "rate")?),
            None => None,
        },
        pitch: match opts.str("pitch") {
            Some(v) => Some(check_range(util::parse_number(v, "pitch")?, -12.0, 12.0, "pitch")?),
            None => None,
        },
        volume: match opts.str("volume") {
            Some(v) => Some(check_range(util::parse_number(v, "volume")?, -60.0, 12.0, "volume")?),
            None => None,
        },
        gap: match opts.str("gap") {
            Some(v) => Some(util::parse_pause(v, "gap")?.max(0.0)),
            None => None,
        },
        paragraph_gap: match opts.str("paragraph-gap") {
            Some(v) => Some(util::parse_pause(v, "paragraph gap")?.max(0.0)),
            None => None,
        },
        sample_rate: match opts.str("sample-rate") {
            Some(v) => Some(util::parse_number(v, "sample rate")?),
            None => None,
        },
        lufs: match opts.str("lufs") {
            Some(v) => Some(check_range(util::parse_number(v, "lufs")?, -40.0, -5.0, "lufs")?),
            None => None,
        },
        true_peak: match opts.str("true-peak") {
            Some(v) => Some(check_range(util::parse_number(v, "true peak")?, -20.0, 0.0, "true peak")?),
            None => None,
        },
        room: opts.str("room").map(|s| s.to_lowercase()),
        presence: match opts.str("presence") {
            Some(v) => Some(check_range(util::parse_number(v, "presence")?, -24.0, 24.0, "presence")?),
            None => None,
        },
        bass: match opts.str("bass") {
            Some(v) => Some(check_range(util::parse_number(v, "bass")?, -24.0, 24.0, "bass")?),
            None => None,
        },
        comp: match opts.str("comp") {
            Some(v) => Some(check_range(util::parse_number(v, "comp")?, 0.0, 1.0, "comp")?),
            None => None,
        },
        highpass: match opts.str("highpass") {
            Some(v) => Some(check_range(util::parse_number(v, "highpass")?, 0.0, 400.0, "highpass")?),
            None => None,
        },
        lowpass: match opts.str("lowpass") {
            Some(v) => Some(check_range(util::parse_number(v, "lowpass")?, 0.0, 20000.0, "lowpass")?),
            None => None,
        },
        denoise: if opts.is_false("denoise") { Some(false) } else if opts.bool("denoise") { Some(true) } else { None },
        deess: if opts.is_false("deess") { Some(false) } else if opts.bool("deess") { Some(true) } else { None },
        normalize: !opts.is_false("normalize"),
        cache: !opts.is_false("cache"),
        cache_dir: opts.string("cache-dir"),
        instructions: opts.string("instructions"),
        max_chunk_chars: match opts.str("max-chars") {
            Some(v) => Some(check_range(util::parse_number(v, "max chars")?, 40.0, 2000.0, "max chars")? as usize),
            None => None,
        },
        ssml: opts.bool("ssml"),
        clean: !opts.bool("raw"),
        words: opts.bool("words"),
        play: opts.bool("play"),
        wait: opts.bool("wait"),
        keep_work: opts.bool("keep-work"),
        progress_json: opts.bool("progress-json"),
        fade_in: match opts.str("fade-in") {
            Some(v) => util::parse_number(v, "fade in")?.max(0.0),
            None => 0.0,
        },
        fade_out: match opts.str("fade-out") {
            Some(v) => util::parse_number(v, "fade out")?.max(0.0),
            None => 0.0,
        },
        out: None,
        ..SpeechOptions::default()
    };
    Ok(o)
}

fn load_lexicon_for(opts: &Opts, config: &Value) -> Result<Value> {
    load_lexicon(config, opts.str("lexicon"))
}

fn read_stdin() -> Result<String> {
    if std::io::stdin().is_terminal() {
        return Ok(String::new());
    }
    let mut data = String::new();
    std::io::stdin()
        .read_to_string(&mut data)
        .map_err(|e| util::io_err("cannot read stdin", e))?;
    Ok(data)
}

fn collect_text(opts: &Opts, positional: &[String]) -> Result<String> {
    let mut parts: Vec<String> = opts.multi("text");
    if !positional.is_empty() {
        parts.push(positional.join(" "));
    }
    if positional.len() == 1 && positional[0] == "-" {
        if opts.multi("text").len() > 0 || opts.str("file").is_some() {
            return util::fail("E_USAGE", "give either stdin or text, not both", "");
        }
        return read_stdin();
    }
    if let Some(file) = opts.str("file") {
        if !parts.is_empty() {
            return util::fail("E_USAGE", "give either text or --file, not both", "");
        }
        if file == "-" {
            return read_stdin();
        }
        let path = std::path::absolute(PathBuf::from(expand_home(file)))
            .unwrap_or_else(|_| PathBuf::from(expand_home(file)));
        return fs::read_to_string(&path).map_err(|e| {
            util::fail::<String>(
                "E_NOT_FOUND",
                format!("cannot read text file: {}", path.display()),
                util::fs_error_hint(&e, &path.display().to_string()),
            )
            .unwrap_err()
        });
    }
    if !parts.is_empty() {
        return Ok(parts.join("\n"));
    }
    Ok(read_stdin()?.trim().to_string())
}

fn out_path(opts: &Opts, format: &str) -> String {
    resolve_out_path(opts.str("out"), format)
}

fn human(out: &Out, line: &str) {
    out.human(line);
}

fn emit_warnings(out: &Out, warnings: &[String]) {
    if out.json {
        return;
    }
    for w in warnings {
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "  ! {w}");
    }
}

/// Run the optional QA gate on a finished render. `--qa` is a Rust-only flag
/// (the Node CLI has no equivalent), so it only appears where we choose to
/// call it.
fn qa_check(opts: &Opts, path: &str) -> Result<()> {
    if !opts.bool("qa") || path.is_empty() || path == "-" {
        return Ok(());
    }
    audit::qa_gate(Path::new(path))
}

// ─────────────────────────── main ───────────────────────────

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (rest, json, quiet, dry_run, verbose) = split_globals(&argv);
    let started = Instant::now();
    let out = Out {
        json,
        quiet,
        verbose,
        started,
        loaded_at: started,
    };
    Out::configure(json, quiet, verbose);

    let raw_command = rest.first().map(|s| s.as_str()).unwrap_or("help");
    let command = normalize_command(raw_command);
    let args: Vec<String> = rest.iter().skip(1).cloned().collect();

    let result = dispatch(&command, raw_command, &args, &out, dry_run);
    match result {
        Ok((command_name, data, warnings)) => {
            out.emit(&command_name, &data, &warnings);
            if DOCTOR_EXIT.load(Ordering::SeqCst) {
                6
            } else {
                0
            }
        }
        Err(err) => {
            out.emit_error(&command, &err);
            if std::env::var("LOGIC_AUDIO_DEBUG").is_ok() && !out.json {
                let mut stderr = std::io::stderr();
                let _ = writeln!(stderr, "\n{err:?}");
            }
            err.exit_code()
        }
    }
}

fn dispatch(
    command: &str,
    raw_command: &str,
    args: &[String],
    out: &Out,
    dry_run: bool,
) -> Result<(String, Value, Vec<String>)> {
    if command == "help" {
        let data = help_text(out, args);
        return Ok(("help".into(), data, Vec::new()));
    }
    if command == "version" {
        if out.json {
            let data = json::o(vec![
                ("version", json::s(VERSION)),
                ("name", json::s("logic-audio")),
            ]);
            return Ok(("version".into(), data, Vec::new()));
        }
        println!("{VERSION}");
        return Ok(("version".into(), json::o(vec![("version", json::s(VERSION))]), Vec::new()));
    }

    let known = [
        "say", "script", "master", "analyze", "inspect", "bench", "voices", "doctor", "cache",
        "config", "runs", "capabilities", "completions",
    ];
    if !known.contains(&command) {
        let near = util::nearest(raw_command, &known.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let msg = match near {
            Some(n) => format!("unknown command \"{raw_command}\", did you mean \"{n}\"?"),
            None => format!("unknown command \"{raw_command}\""),
        };
        return util::fail("E_USAGE", msg, "run: logic-audio help");
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        let data = help_text(out, &[command.to_string()]);
        return Ok(("help".into(), data, Vec::new()));
    }
    let mut out2 = out.clone();
    let _ = &mut out2;

    let (data, warnings) = match command {
        "say" => {
            let data = cmd_say(args, out, dry_run)?;
            (data.clone(), warnings_of(&data))
        }
        "script" => {
            let data = cmd_script(args, out, dry_run)?;
            (data.clone(), warnings_of(&data))
        }
        "master" => {
            let data = cmd_master(args, out, dry_run)?;
            (data.clone(), warnings_of(&data))
        }
        "analyze" => (cmd_analyze(args, out)?, Vec::new()),
        "inspect" => (cmd_inspect(args, out)?, Vec::new()),
        "bench" => (cmd_bench(args, out, dry_run)?, Vec::new()),
        "voices" => (cmd_voices(args, out, dry_run)?, Vec::new()),
        "doctor" => (cmd_doctor(args, out)?, Vec::new()),
        "cache" => (cmd_cache(args, out, dry_run)?, Vec::new()),
        "config" => (cmd_config(args, out, dry_run)?, Vec::new()),
        "runs" => (cmd_runs(args, out, dry_run)?, Vec::new()),
        "capabilities" => (cmd_capabilities(out)?, Vec::new()),
        "completions" => (cmd_completions(args, out)?, Vec::new()),
        _ => unreachable!(),
    };
    Ok((command.to_string(), data, warnings))
}

fn warnings_of(data: &Value) -> Vec<String> {
    data.get("warnings")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

// ─────────────────────────── say ───────────────────────────

fn cmd_say(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let spec = output_spec();
    let (opts, positional) = parse_args(args, &spec, "say")?;
    let cfg = load_cfg()?;
    let text = collect_text(&opts, &positional)?;
    if text.trim().is_empty() {
        return util::fail(
            "E_NO_TEXT",
            "no text to speak",
            "pass text, --text, --file, or pipe it on stdin",
        );
    }
    let rt = prepare_runtime(&opts, &cfg)?;
    let run = if dry_run {
        None
    } else {
        begin_run(
            "say",
            &opts,
            &cfg,
            json::o(vec![
                ("output", json::s(opts.str("out").unwrap_or_default())),
                ("format", json::s(opts.str("format").unwrap_or_else(|| get_str(&cfg, "format").unwrap_or("wav")))),
                ("chars", json::n(text.chars().count() as f64)),
            ]),
            stable_options(&opts),
            Some(json::o(vec![
                ("text", json::s(util::sha256(text.as_bytes()))),
                ("cwd", json::s(util::cwd().to_string_lossy().to_string())),
            ])),
        )?
    };
    let mut run = run;

    let body = (|| -> Result<Value> {
    let mut audio_opts = common_audio_opts(&opts, &rt.config)?;
    audio_opts.out = Some(out_path(&opts, &audio_opts.format));
    audio_opts.dry_run = dry_run;
    audio_opts.json = out.json;
    audio_opts.limits = Some(rt.limits.clone());
    audio_opts.deadline = Some(rt.deadline.clone());
    audio_opts.lexicon = load_lexicon_for(&opts, &rt.config)?;
    let result = synthesize_speech(
        Some(&text),
        None,
        &audio_opts,
        &rt.config,
        run.as_mut(),
        "",
    )?;
    let mut data = result.data;
    if !dry_run {
        if let Some(outp) = data.get("output").and_then(|v| v.as_str()) {
            qa_check(&opts, outp)?;
        }
    }
    add_subtitles(&opts, &mut data)?;
    let warnings = warnings_of(&data);
    if let Some(buffer) = result.buffer {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(&buffer);
        let _ = stdout.flush();
        data.set("stdout", json::b(true));
        print_speech(out, &data, None);
        finish_run(run.as_mut(), &data);
        return Ok(data);
    }
    print_speech(out, &data, None);
    print_warnings(out, &warnings);
    run_note(out, run.as_ref());
    finish_run(run.as_mut(), &data);
    Ok(data)
    })();
    match body {
        Ok(result) => Ok(result),
        Err(err) => Err(fail_run(run.take(), "say", err)),
    }
}

fn cmd_script(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let mut spec = output_spec();
    spec.insert("cast", def_multi(OptType::Str));
    spec.insert("title", def(OptType::Str));
    spec.insert("chapter-dir", def(OptType::Str));
    spec.insert("chapter-pause", def(OptType::Str));
    spec.insert("split-chapters", def(OptType::Bool));
    spec.insert("m4b", def(OptType::Optional));
    let (opts, positional) = parse_args(args, &spec, "script")?;
    let cfg = load_cfg()?;
    let source_path = opts
        .str("file")
        .map(|s| s.to_string())
        .or_else(|| positional.first().cloned());
    let Some(source_path) = source_path else {
        return util::fail(
            "E_USAGE",
            "script needs a file",
            "logic-audio script story.txt -o story.wav",
        );
    };
    let source = if source_path == "-" {
        read_stdin()?
    } else {
        let file = std::path::absolute(PathBuf::from(expand_home(&source_path)))
            .unwrap_or_else(|_| PathBuf::from(expand_home(&source_path)));
        fs::read_to_string(&file).map_err(|e| {
            util::fail::<String>(
                "E_NOT_FOUND",
                format!("cannot read script: {}", file.display()),
                util::fs_error_hint(&e, &file.display().to_string()),
            )
            .unwrap_err()
        })?
    };
    if source.trim().is_empty() {
        return util::fail("E_NO_TEXT", "the script is empty", "");
    }
    let rt = prepare_runtime(&opts, &cfg)?;
    let run = if dry_run {
        None
    } else {
        begin_run(
            "script",
            &opts,
            &cfg,
            json::o(vec![
                ("source", json::s(if source_path == "-" { "stdin".into() } else { PathBuf::from(expand_home(&source_path)).to_string_lossy().to_string() })),
                ("chars", json::n(source.chars().count() as f64)),
                ("title", opts.str("title").map(|v| json::s(v)).unwrap_or(Value::Null)),
            ]),
            stable_options(&opts),
            Some(json::o(vec![
                ("source", json::s(util::sha256(source.as_bytes()))),
                ("cwd", json::s(util::cwd().to_string_lossy().to_string())),
            ])),
        )?
    };
    let mut run = run;

    let body = (|| -> Result<Value> {
    let mut audio_opts = common_audio_opts(&opts, &rt.config)?;
    audio_opts.limits = Some(rt.limits.clone());
    audio_opts.deadline = Some(rt.deadline.clone());
    audio_opts.lexicon = load_lexicon_for(&opts, &rt.config)?;
    audio_opts.dry_run = dry_run;
    audio_opts.json = out.json;

    let parsed = script::parse_script(
        &source,
        &audio_opts,
        &cfg,
        &opts.multi("cast"),
        opts.str("title"),
    )?;
    let base_name = if source_path != "-" {
        Path::new(&source_path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "script".into())
    } else {
        "script".into()
    };
    let title = parsed.title.clone().unwrap_or(base_name);
    let chapter_pause = match opts.str("chapter-pause") {
        Some(v) => util::parse_pause(v, "chapter pause")?,
        None => 1200.0,
    };
    audio_opts.preset = Some(parsed.default_preset.clone());

    if opts.get("m4b").is_some() && opts.bool("split-chapters") {
        return util::fail(
            "E_USAGE",
            "--m4b and --split-chapters are mutually exclusive",
            "pick one chaptered output",
        );
    }

    if opts.get("m4b").is_some() {
        let requested = match opts.get("m4b") {
            Some(OptVal::Str(s)) => s.clone(),
            _ => match opts.str("out") {
                Some(o) if o != "-" => {
                    let lower = o.to_lowercase();
                    if lower.ends_with(".m4b") || lower.ends_with(".mp4") || lower.ends_with(".m4a") {
                        o.to_string()
                    } else {
                        let mut base = o.to_string();
                        for ext in [".wav", ".mp3", ".ogg", ".opus", ".flac"] {
                            if base.to_lowercase().ends_with(ext) {
                                base.truncate(base.len() - ext.len());
                                break;
                            }
                        }
                        format!("{base}.m4b")
                    }
                }
                _ => format!("{}.m4b", slugify(&title, "audiobook")),
            },
        };
        let target = PathBuf::from(expand_home(&requested));
        let result = render_m4b(&parsed, &audio_opts, &rt.config, &mut run, &title, &target, out, dry_run)?;
        finish_run(run.as_mut(), &result);
        return Ok(result);
    }

    if opts.bool("split-chapters") {
        let dir = PathBuf::from(expand_home(opts.str("chapter-dir").unwrap_or_else(|| {
            match opts.str("out") {
                Some(o) if !o.is_empty() && Path::new(o).extension().is_none() && o != "-" => o,
                _ => "chapters",
            }
        })));
        if !dry_run {
            ensure_dir(&dir)?;
        }
        let ext = format_info(&audio_opts.format).map(|f| f.ext).unwrap_or("wav");
        let mut chapters = Vec::new();
        let mut total = 0.0f64;
        for (i, chapter) in parsed.chapters.iter().enumerate() {
            let name = format!("{:02}-{}.{}", i + 1, slugify(&chapter.title, "chapter"), ext);
            let chapter_out = dir.join(name);
            let mut o = audio_opts.clone();
            o.out = Some(chapter_out.to_string_lossy().to_string());
            o.dry_run = dry_run;
            o.limits = Some(rt.limits.clone());
            o.deadline = Some(rt.deadline.clone());
            let prefix = format!("chapter-{:02}:", i + 1);
            let r = synthesize_speech(None, Some(&chapter.items), &o, &rt.config, run.as_mut(), &prefix)?;
            let mut d = r.data;
            if !dry_run {
                if let Some(outp) = d.get("output").and_then(|v| v.as_str()) {
                    qa_check(&opts, outp)?;
                }
            }
            add_subtitles(&opts, &mut d)?;
            let duration = d.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
            total += duration;
            let mut obj = json::o(vec![
                ("index", json::n((i + 1) as f64)),
                ("title", json::s(&chapter.title)),
                ("output", d.get("output").cloned().unwrap_or(Value::Null)),
                ("duration", json::n(duration)),
            ]);
            if let Some(bytes) = d.get("bytes") {
                obj.set("bytes", bytes.clone());
            }
            obj.set(
                "segments",
                json::n(d.get("segments").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0) as f64),
            );
            if let Some(subs) = d.get("subtitles") {
                obj.set("subtitles", subs.clone());
            }
            chapters.push(obj);
            if !out.json && !out.quiet {
                human(out, &format!("  ✓ {}  {}  {}", chapter_out.display(), format_duration(duration), chapter.title));
            }
        }
        let mut index_file = Value::Null;
        if !dry_run {
            let path = dir.join("index.json");
            let index = json::o(vec![
                ("title", json::s(&title)),
                ("chapters", json::a(chapters.clone())),
                ("totalDuration", json::n((total * 1000.0).round() / 1000.0)),
            ]);
            if let Some(parent) = path.parent() {
                ensure_dir(parent)?;
            }
            util::atomic_write(&path, (index.pretty() + "\n").as_bytes())?;
            index_file = json::s(path.to_string_lossy().to_string());
        }
        let mut result = json::o(vec![
            ("title", json::s(&title)),
            ("output", json::s(dir.to_string_lossy().to_string())),
            ("chapters", json::a(chapters)),
            ("totalDuration", json::n((total * 1000.0).round() / 1000.0)),
        ]);
        if !index_file.is_null() {
            result.set("index", index_file);
        }
        if dry_run {
            result.set("dryRun", json::b(true));
        }
        result.set(
            "warnings",
            json::a(parsed.warnings.iter().map(|w| json::s(w)).collect()),
        );
        if !out.json {
            human(out, &format!("\n  {} · {} chapters · {}{}", title, parsed.chapters.len(), format_duration(total), if dry_run { "  (dry run)" } else { "" }));
        }
        finish_run(run.as_mut(), &result);
        return Ok(result);
    }

    let items = script::merge_chapter_items(&parsed.chapters, chapter_pause);
    let default_name = format!("{}.{}", slugify(&title, "script"), format_info(&audio_opts.format).map(|f| f.ext).unwrap_or("wav"));
    let resolved = match opts.str("out") {
        Some(o) => resolve_out_path(Some(o), &audio_opts.format),
        None => resolve_out_path(Some(&default_name), &audio_opts.format),
    };
    if resolved == "-" && out.json {
        return util::fail("E_USAGE", "cannot combine --json with -o -", "");
    }
    audio_opts.out = Some(resolved);
    let r = synthesize_speech(None, Some(&items), &audio_opts, &rt.config, run.as_mut(), "")?;
    let mut data = r.data;
    if !dry_run {
        if let Some(outp) = data.get("output").and_then(|v| v.as_str()) {
            qa_check(&opts, outp)?;
        }
    }
    add_subtitles(&opts, &mut data)?;
    data.set("title", json::s(&title));
    data.set(
        "chapters",
        json::a(parsed.chapters.iter().enumerate().map(|(i, ch)| json::o(vec![("index", json::n((i + 1) as f64)), ("title", json::s(&ch.title))])).collect()),
    );
    let mut warnings = parsed.warnings.clone();
    for w in warnings_of(&data) {
        if !warnings.contains(&w) {
            warnings.push(w);
        }
    }
    data.set("warnings", json::a(warnings.iter().map(|w| json::s(w)).collect()));
    if let Some(buffer) = r.buffer {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(&buffer);
        let _ = stdout.flush();
        data.set("stdout", json::b(true));
        finish_run(run.as_mut(), &data);
        return Ok(data);
    }
    print_speech(out, &data, Some(&title));
    print_warnings(out, &warnings);
    run_note(out, run.as_ref());
    finish_run(run.as_mut(), &data);
    Ok(data)
    })();
    match body {
        Ok(result) => Ok(result),
        Err(err) => Err(fail_run(run.take(), "script", err)),
    }
}

fn render_m4b(
    parsed: &script::Script,
    audio_opts: &SpeechOptions,
    config: &Value,
    run: &mut Option<Run>,
    title: &str,
    target: &Path,
    out: &Out,
    dry_run: bool,
) -> Result<Value> {
    if let Some(r) = run.as_ref() {
        if r.reusable("m4b") {
            if let Some(step) = r.step("m4b") {
                if let (Some(file), Some(res)) = (
                    step.get("file").and_then(|v| v.as_str()),
                    step.get("result"),
                ) {
                    if Path::new(file).exists() {
                        let mut data = res.clone();
                        data.set("output", json::s(file));
                        if !out.json {
                            human(out, &format!("  ✓ {} (resumed)", file));
                        }
                        return Ok(data);
                    }
                }
            }
        }
    }
    let work = match run.as_ref() {
        Some(r) => r.work_dir.join("m4b"),
        None => audio::temp_dir("logic-audio-m4b-"),
    };
    ensure_dir(&work)?;
    let mut wavs: Vec<PathBuf> = Vec::new();
    let mut chapters: Vec<Value> = Vec::new();
    let mut cursor = 0.0f64;
    let mut chapter_warnings: Vec<String> = Vec::new();
    for (i, chapter) in parsed.chapters.iter().enumerate() {
        let wav = work.join(format!("chapter-{:02}.wav", i + 1));
        let mut o = audio_opts.clone();
        o.out = Some(wav.to_string_lossy().to_string());
        o.format = "wav".into();
        o.dry_run = dry_run;
        let prefix = format!("chapter-{:02}:", i + 1);
        let r = synthesize_speech(None, Some(&chapter.items), &o, config, run.as_mut(), &prefix)?;
        let start = cursor;
        let dur = r.data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let end = start + dur;
        cursor = end;
        chapters.push(json::o(vec![
            ("index", json::n((i + 1) as f64)),
            ("title", json::s(&chapter.title)),
            ("start", json::n((start * 1000.0).round() / 1000.0)),
            ("end", json::n((end * 1000.0).round() / 1000.0)),
            ("duration", json::n((dur * 1000.0).round() / 1000.0)),
        ]));
        wavs.push(wav);
        for w in warnings_of(&r.data) {
            if !chapter_warnings.contains(&w) {
                chapter_warnings.push(w);
            }
        }
        if !dry_run && !out.json && !out.quiet {
            human(out, &format!("  ✓ {}  {}", chapter.title, format_duration(dur)));
        }
    }
    if dry_run {
        if !out.json {
            human(out, &format!("  dry run would write {} with {} chapters", target.display(), chapters.len()));
        }
        return Ok(json::o(vec![
            ("dryRun", json::b(true)),
            ("output", json::s(target.to_string_lossy().to_string())),
            ("format", json::s("m4b")),
            ("title", json::s(title)),
            ("chapters", json::a(chapters)),
            ("totalDuration", json::n((cursor * 1000.0).round() / 1000.0)),
            ("warnings", json::a(parsed.warnings.iter().map(|w| json::s(w)).collect())),
        ]));
    }

    let joined = work.join("book.wav");
    audio::concat_wavs(&wavs, &joined, INTERNAL_RATE_FOR_JOIN)?;
    let meta_file = work.join("chapters.txt");
    fs::write(&meta_file, build_ffmetadata(title, &chapters))
        .map_err(|e| util::io_err("cannot write chapter metadata", e))?;
    if let Some(parent) = target.parent() {
        ensure_dir(parent)?;
    }
    if let Some(r) = run.as_mut() {
        let _ = r.begin_step("m4b", vec![("target", json::s(target.to_string_lossy().to_string())), ("chapters", json::n(chapters.len() as f64))]);
    }
    let tmp = target.with_file_name(format!(".tmp-{}-{}.m4b", std::process::id(), util::random_hex(4)));
    let args: Vec<String> = vec![
        "-i".into(), joined.to_string_lossy().into(),
        "-i".into(), meta_file.to_string_lossy().into(),
        "-map".into(), "0:a".into(),
        "-map_metadata".into(), "1".into(),
        "-map_chapters".into(), "1".into(),
        "-c:a".into(), "aac".into(),
        "-b:a".into(), "128k".into(),
        "-ac".into(), "1".into(),
        "-movflags".into(), "+faststart".into(),
        "-f".into(), "mp4".into(),
        tmp.to_string_lossy().into(),
    ];
    run_ffmpeg(&args, 900000)?;
    fs::rename(&tmp, target).map_err(|e| util::io_err("rename m4b failed", e))?;
    let info = probe(target)?;
    let result = json::o(vec![
        ("output", json::s(target.to_string_lossy().to_string())),
        ("format", json::s("m4b")),
        ("title", json::s(title)),
        ("duration", json::n((info.duration * 1000.0).round() / 1000.0)),
        ("totalDuration", json::n((cursor * 1000.0).round() / 1000.0)),
        ("bytes", json::n(util::file_size(target) as f64)),
        ("chapters", json::a(chapters.clone())),
        ("warnings", json::a(parsed.warnings.iter().map(|w| json::s(w)).collect())),
    ]);
    if !out.json {
        human(out, &format!("  ✓ {}  {}  {}  {} chapters", target.display(), format_duration(info.duration), bytes(util::file_size(target) as f64), chapters.len()));
    }
    if let Some(r) = run.as_mut() {
        let _ = r.complete_step("m4b", vec![("file", json::s(target.to_string_lossy().to_string())), ("result", result.clone())]);
    }
    Ok(result)
}

const INTERNAL_RATE_FOR_JOIN: f64 = 44100.0;

fn build_ffmetadata(title: &str, chapters: &[Value]) -> String {
    let escape = |v: &str| -> String {
        v.replace('\\', "\\\\")
            .replace('=', "\\=")
            .replace(';', "\\;")
            .replace('#', "\\#")
            .replace('\n', "\\\n")
    };
    let mut lines = vec![";FFMETADATA1".to_string()];
    if !title.is_empty() {
        lines.push(format!("title={}", escape(title)));
    }
    for ch in chapters {
        let start = ch.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let end = ch.get("end").and_then(|v| v.as_f64()).unwrap_or(0.0);
        lines.push(String::new());
        lines.push("[CHAPTER]".into());
        lines.push("TIMEBASE=1/1000".into());
        lines.push(format!("START={}", (start * 1000.0).round() as i64));
        lines.push(format!("END={}", ((end * 1000.0).round() as i64).max((start * 1000.0).round() as i64 + 1)));
        lines.push(format!("title={}", escape(ch.get("title").and_then(|v| v.as_str()).unwrap_or(""))));
    }
    lines.join("\n") + "\n"
}

// ─────────────────────────── master / analyze ───────────────────────────

fn master_numbers(opts: &Opts, cfg: &Value) -> Result<(f64, f64, f64, f64, String)> {
    let lufs = match opts.str("lufs") {
        Some(v) => check_range(util::parse_number(v, "lufs")?, -40.0, -5.0, "lufs")?,
        None => cfg.get("lufs").and_then(|v| v.as_f64()).unwrap_or(-16.0),
    };
    let true_peak = match opts.str("true-peak") {
        Some(v) => check_range(util::parse_number(v, "true peak")?, -20.0, 0.0, "true peak")?,
        None => cfg.get("truePeak").and_then(|v| v.as_f64()).unwrap_or(-1.5),
    };
    let sample_rate = match opts.str("sample-rate") {
        Some(v) => util::parse_number(v, "sample rate")?,
        None => cfg.get("sampleRate").and_then(|v| v.as_f64()).filter(|v| *v > 0.0).unwrap_or(44100.0),
    };
    let gap_ms = match opts.str("gap") {
        Some(v) => util::parse_pause(v, "gap")?,
        None => 0.0,
    };
    let room = opts
        .str("room")
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| get_str(cfg, "room").unwrap_or("none").to_string());
    Ok((lufs, true_peak, sample_rate, gap_ms, room))
}

fn cmd_master(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let mut spec = Spec::new();
    add_run(&mut spec);
    add_limits(&mut spec);
    spec.insert("out", def_alias("o", OptType::Str));
    spec.insert("format", def_alias("f", OptType::Str));
    for key in [
        "sample-rate", "lufs", "true-peak", "room", "fade-in", "fade-out", "highpass", "lowpass",
        "presence", "bass", "comp", "gap",
    ] {
        spec.insert(key, def(OptType::Str));
    }
    for key in ["denoise", "deess", "normalize", "trim-silence", "concat", "keep-work", "qa"] {
        spec.insert(key, def(OptType::Bool));
    }
    let (opts, positional) = parse_args(args, &spec, "master")?;
    if positional.is_empty() {
        return util::fail("E_USAGE", "master needs an audio file", "logic-audio master voice.wav -o mastered.wav");
    }
    if opts.str("out") == Some("-") && out.json {
        return util::fail("E_USAGE", "cannot combine --json with -o -", "");
    }
    let cfg = load_cfg()?;
    let rt = prepare_runtime(&opts, &cfg)?;
    let inferred_format = infer_format_from_out(opts.str("out"));
    let format = opts
        .str("format")
        .map(|s| s.to_string())
        .or(inferred_format)
        .unwrap_or_else(|| "wav".into())
        .to_lowercase();
    if format_info(&format).is_none() {
        return util::fail("E_USAGE", format!("unsupported format \"{format}\""), "");
    }
    let inputs: Vec<PathBuf> = positional
        .iter()
        .map(|p| {
            let path = PathBuf::from(expand_home(p));
            std::path::absolute(&path).unwrap_or(path)
        })
        .collect();
    for file in &inputs {
        if !file.exists() {
            return util::fail("E_NOT_FOUND", format!("audio file not found: {}", file.display()), "");
        }
    }
    if let Some(room) = opts.str("room") {
        if !["none", "small", "medium", "large"].contains(&room.to_lowercase().as_str()) {
            return util::fail("E_USAGE", format!("room must be none, small, medium or large, got \"{room}\""), "");
        }
    }
    let ext = format_info(&format).map(|f| f.ext).unwrap_or("wav");
    let target_out = match opts.str("out") {
        Some(o) => resolve_out_path(Some(o), &format),
        None => {
            let base = inputs[0]
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "audio".into());
            // Node resolves the default `<name>.mastered.<ext>` against the
            // current directory, not against the input file's directory.
            util::cwd().join(format!("{base}.mastered.{ext}")).to_string_lossy().to_string()
        }
    };

    if dry_run {
        let (lufs, true_peak, sample_rate, gap_ms, room) = master_numbers(&opts, &cfg)?;
        if !out.json {
            human(out, &format!("  dry run no audio written"));
            human(out, &format!("  output  {target_out}\n  format  {format}\n  inputs  {}\n  lufs    {lufs}\n  room    {room}", inputs.len()));
        }
        return Ok(json::o(vec![
            ("dryRun", json::b(true)),
            ("inputs", json::a(inputs.iter().map(|p| json::s(p.to_string_lossy().to_string())).collect())),
            ("output", json::s(&target_out)),
            ("format", json::s(&format)),
            ("lufs", json::n(lufs)),
            ("truePeak", json::n(true_peak)),
            ("sampleRate", json::n(sample_rate)),
            ("concat", json::b(opts.bool("concat"))),
            ("gap", json::n(gap_ms)),
            ("room", json::s(&room)),
        ]));
    }

    let input_print: Vec<String> = inputs
        .iter()
        .map(|f| {
            fs::metadata(f)
                .map(|m| format!("{}:{}:{}", f.display(), m.len(), m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0)))
                .unwrap_or_else(|_| f.to_string_lossy().to_string())
        })
        .collect();
    let mut run = begin_run(
        "master",
        &opts,
        &cfg,
        json::o(vec![
            ("inputs", json::a(inputs.iter().map(|p| json::s(p.to_string_lossy().to_string())).collect())),
            ("output", json::s(&target_out)),
            ("format", json::s(&format)),
        ]),
        stable_options(&opts),
        Some(json::o(vec![
            ("inputs", json::s(util::sha256(input_print.join("|").as_bytes()))),
            ("cwd", json::s(util::cwd().to_string_lossy().to_string())),
        ])),
    )?;

    if let Some(r) = run.as_ref() {
        if r.reusable("master") {
            if let Some(step) = r.step("master") {
                if let (Some(file), Some(res)) = (step.get("file").and_then(|v| v.as_str()), step.get("result")) {
                    if file != "-" && Path::new(file).exists() {
                        let mut data = res.clone();
                        data.set("output", json::s(file));
                        if !out.json {
                            human(out, &format!("  ✓ {} (resumed)", file));
                        }
                        finish_run(run.as_mut(), &data);
                        return Ok(data);
                    }
                }
            }
        }
    }

    let (lufs, true_peak, sample_rate, gap_ms, room) = match master_numbers(&opts, &cfg) {
        Ok(values) => values,
        Err(err) => return Err(fail_run(run, "master", err)),
    };

    let work = match run.as_ref() {
        Some(r) => r.work_dir.join("master"),
        None => audio::temp_dir("logic-audio-master-"),
    };
    ensure_dir(&work)?;
    let result = (|| -> Result<Value> {
        let mut source = inputs[0].clone();
        if opts.bool("trim-silence") || opts.bool("concat") {
            let mut wavs: Vec<PathBuf> = Vec::new();
            for (i, input) in inputs.iter().enumerate() {
                if !opts.bool("concat") && i > 0 {
                    break;
                }
                let step_id = format!("convert:{i}");
                let wav = work.join(format!("in-{i}-{}.wav", &util::sha256(input_print[i].as_bytes())[..8]));
                if let Some(r) = run.as_ref() {
                    if r.reusable(&step_id) {
                        let saved = r.step(&step_id).and_then(|v| v.get("file").and_then(|x| x.as_str()).map(|x| x.to_string()));
                        if let Some(f) = saved {
                            if Path::new(&f).exists() {
                                wavs.push(PathBuf::from(f));
                                continue;
                            }
                        }
                    }
                }
                if let Some(r) = run.as_mut() {
                    let _ = r.begin_step(&step_id, vec![("input", json::s(input.to_string_lossy().to_string())), ("file", json::s(wav.to_string_lossy().to_string()))]);
                }
                convert_to_wav(input, &wav, 44100.0, opts.bool("trim-silence"), 0.0)?;
                if let Some(r) = run.as_mut() {
                    let _ = r.complete_step(&step_id, vec![("input", json::s(input.to_string_lossy().to_string())), ("file", json::s(wav.to_string_lossy().to_string())), ("bytes", json::n(util::file_size(&wav) as f64))]);
                }
                wavs.push(wav);
            }
            if !opts.bool("concat") {
                source = wavs[0].clone();
            } else {
                let joined_file = work.join("joined.wav");
                let join_reused = run.as_ref().map(|r| r.reusable("join")).unwrap_or(false);
                if join_reused {
                    let saved_join = run.as_ref().and_then(|r| r.step("join")).and_then(|v| v.get("file").and_then(|x| x.as_str()).map(|x| x.to_string()));
                    if let Some(f) = saved_join {
                        source = PathBuf::from(f);
                    } else {
                        source = joined_file.clone();
                    }
                } else {
                    if let Some(r) = run.as_mut() {
                        let _ = r.begin_step("join", vec![("file", json::s(joined_file.to_string_lossy().to_string())), ("inputs", json::n(wavs.len() as f64)), ("gapMs", json::n(gap_ms))]);
                    }
                    if gap_ms > 0.0 {
                        let silence = work.join("gap.wav");
                        if !silence.exists() {
                            write_silence(gap_ms, &silence, 44100.0)?;
                        }
                        let mut joined: Vec<PathBuf> = Vec::new();
                        for (i, w) in wavs.iter().enumerate() {
                            if i > 0 {
                                joined.push(silence.clone());
                            }
                            joined.push(w.clone());
                        }
                        concat_wavs(&joined, &joined_file, 44100.0)?;
                    } else {
                        concat_wavs(&wavs, &joined_file, 44100.0)?;
                    }
                    source = joined_file;
                    if let Some(r) = run.as_mut() {
                        let _ = r.complete_step("join", vec![("file", json::s(source.to_string_lossy().to_string())), ("inputs", json::n(wavs.len() as f64)), ("gapMs", json::n(gap_ms))]);
                    }
                }
            }
        }

        let opts_master = MasterOpts {
            format: format.clone(),
            sample_rate,
            lufs,
            true_peak,
            normalize: !opts.is_false("normalize") && cfg.get("normalize").and_then(|v| v.as_bool()).unwrap_or(true),
            presence: opts.str("presence").map(|v| util::parse_number(v, "presence")).transpose()?.unwrap_or(1.0),
            bass: opts.str("bass").map(|v| util::parse_number(v, "bass")).transpose()?.unwrap_or(0.0),
            comp: opts.str("comp").map(|v| check_range(util::parse_number(v, "comp")?, 0.0, 1.0, "comp")).transpose()?.unwrap_or(0.4),
            deess: !opts.is_false("deess"),
            denoise: if opts.is_false("denoise") { false } else if opts.bool("denoise") { true } else { cfg.get("denoise").and_then(|v| v.as_bool()).unwrap_or(false) },
            room: room.clone(),
            lowpass: opts.str("lowpass").map(|v| util::parse_number(v, "lowpass")).transpose()?.unwrap_or(0.0),
            highpass: opts.str("highpass").map(|v| util::parse_number(v, "highpass")).transpose()?.unwrap_or(75.0),
            fade_in: opts.str("fade-in").map(|v| util::parse_number(v, "fade in")).transpose()?.unwrap_or(0.0),
            fade_out: opts.str("fade-out").map(|v| util::parse_number(v, "fade out")).transpose()?.unwrap_or(0.0),
            total_duration: duration(&source),
            work_dir: Some(work.clone()),
        };
        if let Some(r) = run.as_mut() {
            let _ = r.begin_step("master", vec![("source", json::s(source.to_string_lossy().to_string())), ("output", json::s(&target_out)), ("format", json::s(&format))]);
        }
        let master_target = if target_out == "-" {
            work.join(format!("mastered.{ext}")).to_string_lossy().to_string()
        } else {
            target_out.clone()
        };
        let mastered = master(&source, &master_target, &opts_master)?;
        enforce_output_size(&rt.limits, &mastered.file)?;
        if target_out != "-" {
            qa_check(&opts, &mastered.file.to_string_lossy())?;
        }
        let info = probe(&mastered.file)?;
        let mut result = json::o(vec![
            ("output", json::s(if target_out == "-" { "-" } else { &target_out })),
            ("format", json::s(&format)),
            ("duration", json::n((info.duration * 1000.0).round() / 1000.0)),
            ("bytes", json::n(util::file_size(&mastered.file) as f64)),
            ("sampleRate", json::n(sample_rate)),
            ("channels", json::n(1)),
            ("targetLufs", json::n(lufs)),
            ("sourceLufs", mastered.measured.integrated_lufs.map(|v| json::n((v * 100.0).round() / 100.0)).unwrap_or(Value::Null)),
            ("achievedLufs", mastered.achieved_lufs.map(|v| json::n((v * 100.0).round() / 100.0)).unwrap_or(Value::Null)),
            ("truePeakDb", mastered.true_peak_db.map(|v| json::n((v * 100.0).round() / 100.0)).unwrap_or(Value::Null)),
            ("targetMet", json::b(mastered.target_met)),
            ("normalize", json::b(opts_master.normalize)),
            ("warnings", json::a(mastered.warning.iter().map(|w| json::s(w)).collect())),
        ]);
        if let Some(r) = run.as_mut() {
            let _ = r.complete_step("master", vec![("file", json::s(if target_out == "-" { "" } else { &target_out })), ("result", result.clone())]);
        }
        if target_out == "-" {
            let buf = fs::read(&mastered.file).map_err(|e| util::io_err("cannot read mastered output", e))?;
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(&buf);
            let _ = stdout.flush();
            result.set("stdout", json::b(true));
        } else if !out.json {
            human(out, &format!("  ✓ {}  {}  {}  {} → {} LUFS (target {})", target_out, format_duration(info.duration), bytes(util::file_size(&mastered.file) as f64), result.get("sourceLufs").and_then(|v| v.as_f64()).map(|v| v.to_string()).unwrap_or_else(|| "?".into()), result.get("achievedLufs").and_then(|v| v.as_f64()).map(|v| v.to_string()).unwrap_or_else(|| "?".into()), lufs));
        }
        Ok(result)
    })();

    let result = match result {
        Ok(v) => v,
        Err(err) => {
            if run.is_none() {
                util::safe_rm(&work);
            }
            return Err(fail_run(run, "master", err));
        }
    };
    if run.is_none() && !opts.bool("keep-work") {
        util::safe_rm(&work);
    }
    print_warnings(out, &warnings_of(&result));
    run_note(out, run.as_ref());
    finish_run(run.as_mut(), &result);
    Ok(result)
}

fn cmd_analyze(args: &[String], out: &Out) -> Result<Value> {
    let (_, positional) = parse_args(args, &Spec::new(), "analyze")?;
    if positional.is_empty() {
        return util::fail("E_USAGE", "analyze needs an audio file", "logic-audio analyze voice.wav");
    }
    let mut files: Vec<Value> = Vec::new();
    for p in &positional {
        let expanded = PathBuf::from(expand_home(p));
        let file = std::path::absolute(&expanded).unwrap_or(expanded);
        if !file.exists() {
            return util::fail("E_NOT_FOUND", format!("audio file not found: {}", file.display()), "");
        }
        let info = probe(&file)?;
        let Some(a) = analyze_loudness(&file) else {
            return util::fail("E_FFMPEG", format!("cannot measure {}", file.display()), "check that ffmpeg can decode it");
        };
        files.push(json::o(vec![
            ("file", json::s(file.to_string_lossy().to_string())),
            ("duration", json::n((info.duration * 1000.0).round() / 1000.0)),
            ("sampleRate", json::n(info.sample_rate)),
            ("channels", json::n(info.channels)),
            ("codec", json::s(&info.codec)),
            ("integratedLufs", a.integrated_lufs.map(|v| json::n((v * 100.0).round() / 100.0)).unwrap_or(Value::Null)),
            ("lra", a.lra.map(|v| json::n((v * 100.0).round() / 100.0)).unwrap_or(Value::Null)),
            ("truePeakDb", a.true_peak_db.map(|v| json::n((v * 100.0).round() / 100.0)).unwrap_or(Value::Null)),
        ]));
    }
    if !out.json {
        let colors = Colors::new();
        let rows: Vec<Vec<String>> = files.iter().map(|f| {
            vec![
                Path::new(f.get("file").and_then(|v| v.as_str()).unwrap_or("")).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
                format_duration(f.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                f.get("integratedLufs").and_then(|v| v.as_f64()).map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                f.get("lra").and_then(|v| v.as_f64()).map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                f.get("truePeakDb").and_then(|v| v.as_f64()).map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
            ]
        }).collect();
        human(out, &ui::table(colors, &["file", "duration", "LUFS", "LRA", "dBTP"], &rows, "  "));
    }
    if files.len() == 1 {
        Ok(files.remove(0))
    } else {
        Ok(json::o(vec![("files", json::a(files))]))
    }
}

// ─────────────────────────── inspect ───────────────────────────

fn cmd_inspect(args: &[String], out: &Out) -> Result<Value> {
    let mut spec = Spec::new();
    spec.insert("sample-rate", def(OptType::Str));
    let (opts, positional) = parse_args(args, &spec, "inspect")?;
    if positional.is_empty() {
        return util::fail(
            "E_USAGE",
            "inspect needs an audio file",
            "logic-audio inspect voice.wav",
        );
    }
    let rate = match opts.str("sample-rate") {
        Some(v) => Some(check_range(util::parse_number(v, "sample rate")?, 8000.0, 384000.0, "sample rate")?),
        None => None,
    };
    let mut files: Vec<Value> = Vec::new();
    for p in &positional {
        let expanded = PathBuf::from(expand_home(p));
        let file = std::path::absolute(&expanded).unwrap_or(expanded);
        if !file.exists() {
            return util::fail(
                "E_NOT_FOUND",
                format!("audio file not found: {}", file.display()),
                "",
            );
        }
        let info = probe(&file)?;
        let Some(stats) = audit::inspect_file(&file, rate) else {
            return util::fail(
                "E_FFMPEG",
                format!("cannot decode {}", file.display()),
                "check that ffmpeg can read it",
            );
        };
        let loud = analyze_loudness(&file);
        files.push(audit::stats_json(&file, &stats, &info, loud.as_ref()));
    }
    if !out.json {
        let colors = Colors::new();
        let rows: Vec<Vec<String>> = files
            .iter()
            .map(|f| {
                let num = |key: &str| {
                    f.get(key)
                        .and_then(|v| v.as_f64())
                        .map(|v| format!("{v:.1}"))
                        .unwrap_or_else(|| "?".into())
                };
                let ok = f
                    .get("qa")
                    .and_then(|q| q.get("ok"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                vec![
                    Path::new(f.get("file").and_then(|v| v.as_str()).unwrap_or(""))
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    format_duration(f.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                    num("integratedLufs"),
                    num("peakDb"),
                    num("crestDb"),
                    num("noiseFloorDb"),
                    num("sibilanceDb"),
                    format!("{:.3}%", f.get("clippedRatio").and_then(|v| v.as_f64()).unwrap_or(0.0) * 100.0),
                    if ok { "ok".into() } else { "issues".into() },
                ]
            })
            .collect();
        human(
            out,
            &ui::table(
                colors,
                &["file", "duration", "LUFS", "peak", "crest", "noise", "sibilance", "clip", "qa"],
                &rows,
                "  ",
            ),
        );
        for f in &files {
            if let Some(issues) = f
                .get("qa")
                .and_then(|q| q.get("issues"))
                .and_then(|v| v.as_array())
            {
                for issue in issues {
                    let code = issue.get("code").and_then(|v| v.as_str()).unwrap_or("?");
                    let msg = issue.get("message").and_then(|v| v.as_str()).unwrap_or("");
                    human(out, &format!("  ! {code}: {msg}"));
                }
            }
        }
    }
    if files.len() == 1 {
        Ok(files.remove(0))
    } else {
        Ok(json::o(vec![("files", json::a(files))]))
    }
}

// ─────────────────────────── bench ───────────────────────────

const BENCH_TEXT: &str = "Logic Audio turns plain text into clean, mastered speech without a cloud \
round trip. It chunks long documents, keeps every finished chunk on disk, and can \
resume after a crash. This paragraph is the default benchmark sample: it is long \
enough to get past model warm-up and short enough to finish inside one phone \
session. Speech should sound natural, with steady pacing and no clicks between \
sentences. The quick brown fox jumps over the lazy dog while the narrator keeps a \
calm, even tone. Numbers such as 2026 and 42.5 are spoken clearly, and punctuation \
gets a short, believable pause.";

fn cmd_bench(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    if dry_run {
        return util::fail(
            "E_USAGE",
            "bench cannot run with --dry-run",
            "bench needs a real render to measure time and memory",
        );
    }
    let spec = output_spec();
    let (mut opts, positional) = parse_args(args, &spec, "bench")?;
    let cfg = load_cfg()?;
    let text = collect_text(&opts, &positional)?;
    let text = if text.trim().is_empty() {
        BENCH_TEXT.to_string()
    } else {
        text
    };
    // A benchmark must not be shortened by an earlier render.
    if opts.map.get("cache").is_none() {
        opts.map.insert("cache".into(), OptVal::Bool(false));
    }
    let rt = prepare_runtime(&opts, &cfg)?;
    let mut audio_opts = common_audio_opts(&opts, &rt.config)?;
    if audio_opts.out.as_deref() == Some("-") {
        return util::fail("E_USAGE", "bench needs a real output file", "");
    }
    let work = audio::temp_dir("logic-audio-bench-");
    let ext = format_info(&audio_opts.format).map(|f| f.ext).unwrap_or("wav");
    let sample_out = work.join(format!("bench.{ext}"));
    audio_opts.out = Some(sample_out.to_string_lossy().to_string());
    audio_opts.dry_run = false;
    audio_opts.json = out.json;
    audio_opts.limits = Some(rt.limits.clone());
    audio_opts.deadline = Some(rt.deadline.clone());
    audio_opts.lexicon = load_lexicon_for(&opts, &rt.config)?;

    let started = Instant::now();
    let result = synthesize_speech(Some(&text), None, &audio_opts, &rt.config, None, "");
    let wall = started.elapsed().as_secs_f64();
    let result = match result {
        Ok(r) => r,
        Err(err) => {
            if !opts.bool("keep-work") {
                util::safe_rm(&work);
            }
            return Err(err);
        }
    };
    let data = result.data;
    let audio_seconds = data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let peak_rss = util::peak_rss_mb();
    let child_rss = util::children_peak_rss_mb();
    let rtf = if audio_seconds > 0.0 { wall / audio_seconds } else { 0.0 };
    let projected = rtf * 3600.0;
    let mut payload = json::o(vec![
        (
            "engine",
            data.get("engine").cloned().unwrap_or(Value::Null),
        ),
        ("voice", data.get("voice").cloned().unwrap_or(Value::Null)),
        ("preset", data.get("preset").cloned().unwrap_or(Value::Null)),
        ("format", data.get("format").cloned().unwrap_or(Value::Null)),
        ("threads", json::n(rt.limits.threads as f64)),
        ("memoryMB", json::n(rt.limits.memory_mb as f64)),
        ("cores", json::s(&rt.limits.cores)),
        ("thermalCap", json::n(rt.limits.thermal_cap as f64)),
        ("chars", json::n(text.chars().count() as f64)),
        ("audioSeconds", json::n((audio_seconds * 1000.0).round() / 1000.0)),
        ("wallSeconds", json::n((wall * 1000.0).round() / 1000.0)),
        ("realtimeFactor", json::n((rtf * 100.0).round() / 100.0)),
        (
            "audioPerWallSecond",
            json::n(if wall > 0.0 {
                ((audio_seconds / wall) * 1000.0).round() / 1000.0
            } else {
                0.0
            }),
        ),
        ("peakRssMb", json::n((peak_rss * 10.0).round() / 10.0)),
        ("childPeakRssMb", json::n((child_rss * 10.0).round() / 10.0)),
        (
            "chunkCount",
            data.get("chunkCount").cloned().unwrap_or(json::n(0)),
        ),
        (
            "chunksCached",
            data.get("chunksCached").cloned().unwrap_or(json::n(0)),
        ),
        (
            "bytes",
            data.get("bytes").cloned().unwrap_or(json::n(0)),
        ),
        (
            "projection",
            json::o(vec![
                ("oneHourAudioSeconds", json::n(3600.0)),
                (
                    "estimatedWallSeconds",
                    json::n((projected * 10.0).round() / 10.0),
                ),
                (
                    "estimatedWall",
                    json::s(if rtf > 0.0 {
                        format_duration(projected)
                    } else {
                        "—".into()
                    }),
                ),
                (
                    "note",
                    json::s("conservative: includes about one model load; longer renders converge lower"),
                ),
            ]),
        ),
    ]);
    if opts.bool("keep-work") {
        payload.set(
            "sampleOutput",
            json::s(sample_out.to_string_lossy().to_string()),
        );
    } else {
        util::safe_rm(&work);
    }
    if !out.json {
        let engine = payload
            .get("engine")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let voice = payload.get("voice").and_then(|v| v.as_str()).unwrap_or("?");
        let preset = payload.get("preset").and_then(|v| v.as_str()).unwrap_or("?");
        let threads = payload.get("threads").and_then(|v| v.as_i64()).unwrap_or(0);
        let cores = payload.get("cores").and_then(|v| v.as_str()).unwrap_or("all");
        let thermal_cap = payload.get("thermalCap").and_then(|v| v.as_i64()).unwrap_or(0);
        human(
            out,
            &format!(
                "  bench  {engine} · {voice} · {preset} · {threads} thread(s) · {cores} cores{}",
                if thermal_cap > 0 {
                    format!(" · thermal cap {thermal_cap}")
                } else {
                    String::new()
                }
            ),
        );
        human(
            out,
            &format!(
                "  sample  {} chars → {} audio in {} wall",
                text.chars().count(),
                format_duration(audio_seconds),
                format_duration(wall)
            ),
        );
        human(
            out,
            &format!(
                "  speed   {rtf:.2}× real-time ({:.2}× audio per wall second)",
                if wall > 0.0 { audio_seconds / wall } else { 0.0 }
            ),
        );
        human(
            out,
            &format!(
                "  memory  peak {peak_rss:.1} MB RSS (largest child {child_rss:.1} MB)",
            ),
        );
        human(
            out,
            &format!(
                "  chunks  {} ({} cached)",
                payload.get("chunkCount").and_then(|v| v.as_f64()).unwrap_or(0.0),
                payload.get("chunksCached").and_then(|v| v.as_f64()).unwrap_or(0.0),
            ),
        );
        human(
            out,
            &format!("  project 1 h audio ≈ {}", format_duration(projected)),
        );
        human(
            out,
            "  note    projection includes about one model load, so it is conservative",
        );
    }
    Ok(payload)
}

// ─────────────────────────── completions ───────────────────────────

fn completion_script(shell: &str) -> Result<String> {
    let commands = [
        "say", "script", "master", "analyze", "inspect", "bench", "voices", "doctor", "cache",
        "config", "runs", "capabilities", "completions", "help", "version",
    ];
    let say_flags = [
        "--out", "-o", "--format", "-f", "--text", "-t", "--file", "--voice", "--engine",
        "--preset", "--rate", "--pitch", "--volume", "--gap", "--paragraph-gap", "--sample-rate",
        "--lufs", "--true-peak", "--room", "--presence", "--bass", "--comp", "--highpass",
        "--lowpass", "--max-chars", "--srt", "--vtt", "--words", "--ssml", "--raw", "--qa",
        "--play", "--wait", "--cache", "--no-cache", "--threads", "--memory", "--timeout",
        "--retries", "--resume", "--state", "--fresh", "--no-state", "--keep-work",
        "--json", "-j", "--quiet", "-q", "--verbose", "--dry-run", "--help", "-h",
    ];
    let global = ["--json", "-j", "--quiet", "-q", "--verbose", "--dry-run", "--help", "-h", "--version"];
    let words = |list: &[&str]| list.join(" ");
    let script = match shell {
        "bash" => format!(
            "# bash completion for logic-audio\n\
             _logic_audio() {{\n\
               local cur prev\n\
               cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
               prev=\"${{COMP_WORDS[COMP_CWORD-1]}}\"\n\
               case \"$prev\" in\n\
                 --engine) COMPREPLY=( $(compgen -W \"auto kokoro piper native espeak openai elevenlabs\" -- \"$cur\") ); return ;;\n\
                 --format|-f) COMPREPLY=( $(compgen -W \"wav mp3 ogg opus flac\" -- \"$cur\") ); return ;;\n\
                 --preset|--emotion|--style) COMPREPLY=( $(compgen -W \"natural narration audiobook calm excited whisper\" -- \"$cur\") ); return ;;\n\
                 --room) COMPREPLY=( $(compgen -W \"none small medium large\" -- \"$cur\") ); return ;;\n\
                 --threads|--memory|--timeout|--retries|--max-chars|--rate|--pitch|--volume|--lufs|--true-peak) return ;;\n\
                 --resume|--state|--file|--voice|--out|-o|--lexicon) COMPREPLY=( $(compgen -f -- \"$cur\") ); return ;;\n\
               esac\n\
               if [[ $COMP_CWORD -eq 1 ]]; then COMPREPLY=( $(compgen -W \"{commands} {global}\" -- \"$cur\") ); return; fi\n\
               case \"${{COMP_WORDS[1]}}\" in\n\
                 say|script|master|bench) COMPREPLY=( $(compgen -W \"{sayflags}\" -- \"$cur\") ) ;;\n\
                 completions) COMPREPLY=( $(compgen -W \"bash zsh fish powershell\" -- \"$cur\") ) ;;\n\
                 *) COMPREPLY=( $(compgen -W \"{global}\" -- \"$cur\") ) ;;\n\
               esac\n\
             }}\n\
             complete -F _logic_audio logic-audio\n",
            commands = words(&commands),
            global = words(&global),
            sayflags = words(&say_flags),
        ),
        "zsh" => format!(
            "#compdef logic-audio\n\
             _logic_audio() {{\n\
               local -a commands\n\
               commands=({commands})\n\
               if (( CURRENT == 2 )); then\n\
                 _describe 'command' commands\n\
                 _arguments '*: :->args'\n\
                 return\n\
               fi\n\
               _arguments \\\n\
                 '--engine[engine]:engine:(auto kokoro piper native espeak openai elevenlabs)' \\\n\
                 '--format[format]:format:(wav mp3 ogg opus flac)' \\\n\
                 '--preset[preset]:preset:(natural narration audiobook calm excited whisper)' \\\n\
                 '--room[room]:room:(none small medium large)' \\\n\
                 '--threads[threads]:n:' '--memory[MB]:mb:' '--timeout[seconds]:s:' \\\n\
                 '--json[JSON output]' '--quiet[no human output]' '--dry-run[plan only]' \\\n\
                 '*:file:_files'\n\
             }}\n\
             _logic_audio \"$@\"\n",
            commands = commands.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(" "),
        ),
        "fish" => {
            let mut s = String::from("# fish completion for logic-audio\n");
            for c in commands {
                s.push_str(&format!(
                    "complete -c logic-audio -n __fish_use_subcommand -a {c}\n"
                ));
            }
            for f in say_flags.iter().filter(|f| f.starts_with("--")) {
                s.push_str(&format!("complete -c logic-audio -l {}\n", f.trim_start_matches("--")));
            }
            s
        }
        "powershell" => format!(
            "Register-ArgumentCompleter -Native -CommandName logic-audio -ScriptBlock {{\n\
               param($wordToComplete, $commandAst, $cursorPosition)\n\
               $commands = @({commands})\n\
               $flags = @({flags})\n\
               ($commands + $flags) | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{\n\
                 [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n\
               }}\n\
             }}\n",
            commands = commands.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(", "),
            flags = say_flags.iter().map(|f| format!("'{f}'")).collect::<Vec<_>>().join(", "),
        ),
        other => {
            return util::fail(
                "E_USAGE",
                format!("unknown shell \"{other}\""),
                "use bash, zsh, fish or powershell",
            )
        }
    };
    Ok(script)
}

fn cmd_completions(args: &[String], out: &Out) -> Result<Value> {
    let (_, positional) = parse_args(args, &Spec::new(), "completions")?;
    let Some(shell) = positional.first() else {
        return util::fail(
            "E_USAGE",
            "completions needs a shell",
            "logic-audio completions bash > ~/.local/share/bash-completion/completions/logic-audio",
        );
    };
    let script = completion_script(&shell.to_lowercase())?;
    if out.json {
        return Ok(json::o(vec![
            ("shell", json::s(shell.to_lowercase())),
            ("script", json::s(script)),
        ]));
    }
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(script.as_bytes());
    let _ = stdout.flush();
    Ok(json::o(vec![("shell", json::s(shell.to_lowercase()))]))
}

// ─────────────────────────── voices ───────────────────────────

fn cmd_voices(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let mut spec = Spec::new();
    add_run(&mut spec);
    spec.insert("engine", def(OptType::Str));
    spec.insert("install", def_multi(OptType::Str));
    spec.insert("dir", def(OptType::Str));
    spec.insert("force", def(OptType::Bool));
    spec.insert("all", def(OptType::Bool));
    spec.insert("catalog", def(OptType::Bool));
    let (mut opts, positional) = parse_args(args, &spec, "voices")?;
    let cfg = load_cfg()?;
    if let Some(engine) = opts.str("engine") {
        if !["auto", "piper", "native", "kokoro", "espeak"].contains(&engine) {
            return util::fail(
                "E_USAGE",
                format!("unknown voice engine \"{engine}\""),
                "use: kokoro, piper or espeak",
            );
        }
    }
    if !positional.is_empty() {
        let mut installs = opts.multi("install");
        installs.extend(positional.iter().cloned());
        opts.map.insert("install".into(), OptVal::Multi(installs));
    }
    if opts.bool("catalog") {
        let data = json::o(vec![
            ("kokoro", json::s("https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX")),
            ("piper", json::s("https://huggingface.co/rhasspy/piper-voices")),
            ("note", json::s("install with: logic-audio voices --install kokoro")),
            ("examples", json::a(vec![
                json::s("kokoro"),
                json::s("kokoro:am_michael"),
                json::s("en_US-lessac-medium"),
                json::s("en_US-amy-medium"),
                json::s("en_GB-alba-medium"),
                json::s("de_DE-thorsten-medium"),
                json::s("fr_FR-siwis-medium"),
            ])),
        ]);
        if !out.json {
            human(out, "  kokoro catalog  https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX");
            human(out, "  piper catalog   https://huggingface.co/rhasspy/piper-voices");
            human(out, "  install kokoro  logic-audio voices --install kokoro");
        }
        return Ok(data);
    }
    let installs = opts.multi("install");
    if !installs.is_empty() {
        if dry_run {
            if !out.json {
                human(out, "  dry run nothing downloaded");
                human(out, &format!("  voices  {}", installs.join(", ")));
                human(out, &format!("  dir     {}", opts.str("dir").unwrap_or("auto")));
            }
            return Ok(json::o(vec![
                ("dryRun", json::b(true)),
                ("wouldInstall", json::a(installs.iter().map(|s| json::s(s)).collect())),
                ("dir", opts.str("dir").map(json::s).unwrap_or(Value::Null)),
            ]));
        }
        let mut run = begin_run(
            "voices",
            &opts,
            &cfg,
            json::o(vec![
                ("install", json::a(installs.iter().map(|s| json::s(s)).collect())),
                ("dir", opts.str("dir").map(json::s).unwrap_or(Value::Null)),
            ]),
            stable_options(&opts),
            None,
        )?;
        let mut installed: Vec<Value> = Vec::new();
        for name in &installs {
            let step_id = format!("install:{name}");
            if let Some(r) = run.as_ref() {
                if r.reusable(&step_id) {
                    if let Some(step) = r.step(&step_id) {
                      if let Some(res) = step.get("result").cloned() {
                        let files_ok = res
                            .get("files")
                            .and_then(|v| v.as_array())
                            .map(|a| a.iter().filter_map(|f| f.as_str()).all(|f| Path::new(f).exists()))
                            .unwrap_or(false);
                        if files_ok {
                            installed.push(res);
                            continue;
                        }
                      }
                    }
                }
            }
            if !out.json && !out.quiet {
                let mut stderr = std::io::stderr();
                let _ = writeln!(stderr, "  downloading {name}…");
            }
            if let Some(r) = run.as_mut() {
                let _ = r.begin_step(&step_id, vec![("name", json::s(name))]);
            }
            let r = match voices::install_voice(name, &cfg, opts.str("dir"), opts.bool("force")) {
                Ok(v) => v,
                Err(err) => return Err(fail_run(run, "voices", err)),
            };
            if let Some(run) = run.as_mut() {
                let _ = run.complete_step(&step_id, vec![
                    ("name", json::s(name)),
                    ("result", r.clone()),
                    ("files", r.get("files").cloned().unwrap_or_else(|| json::a(vec![]))),
                ]);
            }
            if !out.json && !out.quiet {
                let label = r.get("name").and_then(|v| v.as_str()).unwrap_or(name);
                let mut stderr = std::io::stderr();
                let _ = writeln!(stderr, "  ✓ {label}");
            }
            installed.push(r);
        }
        let result = json::o(vec![("installed", json::a(installed))]);
        finish_run(run.as_mut(), &result);
        return Ok(result);
    }

    let all_voices = voices::list_voices(&cfg, opts.str("engine"));
    let kokoro: Vec<&voices::Voice> = all_voices.iter().filter(|v| v.engine == "kokoro").collect();
    let piper: Vec<&voices::Voice> = all_voices.iter().filter(|v| v.engine == "piper").collect();
    let espeak: Vec<&voices::Voice> = all_voices.iter().filter(|v| v.engine == "espeak").collect();
    let aliases: Vec<&voices::Voice> = all_voices.iter().filter(|v| v.alias).collect();
    let colors = Colors::new();
    if !out.json {
        if !kokoro.is_empty() {
            human(out, &ui::heading(colors, "Kokoro voices (neural, 82M)"));
            let rows: Vec<Vec<String>> = kokoro.iter().map(|v| vec![
                v.name.clone(), v.language.clone(),
                v.path.as_ref().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            ]).collect();
            human(out, &ui::table(colors, &["name", "language", "model"], &rows, "  "));
        } else {
            human(out, "  ! Kokoro is not installed  install it: logic-audio voices --install kokoro");
        }
        if !piper.is_empty() {
            human(out, &ui::heading(colors, "Piper voices (neural, offline)"));
            let rows: Vec<Vec<String>> = piper.iter().map(|v| vec![
                v.name.clone(), v.language.clone(), v.quality.clone(), format!("{} Hz", v.sample_rate),
            ]).collect();
            human(out, &ui::table(colors, &["name", "language", "quality", "sample rate"], &rows, "  "));
        } else {
            human(out, "  ! no piper voices installed  install one: logic-audio voices --install en_US-lessac-medium");
        }
        if !aliases.is_empty() {
            human(out, &ui::heading(colors, "Aliases"));
            let rows: Vec<Vec<String>> = aliases.iter().map(|v| vec![v.name.clone(), v.target.clone()]).collect();
            human(out, &ui::table(colors, &["alias", "target"], &rows, "  "));
        }
        if opts.str("engine") == Some("espeak") || opts.bool("all") {
            human(out, &ui::heading(colors, &format!("eSpeak voices ({})", espeak.len())));
            let rows: Vec<Vec<String>> = espeak.iter().take(if opts.bool("all") { usize::MAX } else { 40 }).map(|v| vec![
                v.name.clone(), v.language.clone(), v.gender.clone(), v.label.clone(),
            ]).collect();
            human(out, &ui::table(colors, &["name", "code", "gender", "label"], &rows, "  "));
            if !opts.bool("all") && espeak.len() > 40 {
                human(out, &format!("  … {} more; use --all", espeak.len() - 40));
            }
        } else if !espeak.is_empty() {
            human(out, &format!("  {} eSpeak voices available (fallback); use --engine espeak --all to list", espeak.len()));
        }
    }
    let espeak_out: Vec<Value> = if opts.str("engine") == Some("espeak") || opts.bool("all") {
        espeak.iter().map(|v| v.to_value()).collect()
    } else {
        espeak.iter().map(|v| json::o(vec![
            ("name", json::s(&v.name)),
            ("language", json::s(&v.language)),
        ])).collect()
    };
    Ok(json::o(vec![
        ("kokoro", json::a(kokoro.iter().map(|v| v.to_value()).collect())),
        ("piper", json::a(piper.iter().map(|v| v.to_value()).collect())),
        ("espeak", json::a(espeak_out)),
        ("aliases", json::a(aliases.iter().map(|v| v.to_value()).collect())),
        ("dirs", json::a(voice_dirs(&cfg).iter().map(|p| json::s(p.to_string_lossy().to_string())).collect())),
    ]))
}

// ─────────────────────────── doctor ───────────────────────────

fn cmd_doctor(args: &[String], out: &Out) -> Result<Value> {
    let mut spec = Spec::new();
    spec.insert("synth", def(OptType::Bool));
    spec.insert("json", def(OptType::Bool));
    let (opts, _) = parse_args(args, &spec, "doctor")?;
    let cfg = load_cfg()?;
    let mut checks: Vec<Value> = Vec::new();
    macro_rules! add {
        ($name:expr, $ok:expr, $detail:expr, $hint:expr $(,)?) => {{
            let obj = json::o(vec![
                ("name", json::s($name)),
                ("ok", json::b($ok)),
                ("detail", json::s($detail)),
                ("hint", json::s($hint)),
            ]);
            checks.push(obj);
        }};
    }

    add!("rust", true, format!("logic-audio {VERSION}"), "");
    match has_ffmpeg() {
        Some(detail) => add!("ffmpeg", true, detail, "pkg install ffmpeg"),
        None => add!("ffmpeg", false, "not found", "pkg install ffmpeg"),
    }
    match has_ffprobe() {
        Some(detail) => add!("ffprobe", true, detail, "pkg install ffmpeg"),
        None => add!("ffprobe", false, "not found", "pkg install ffmpeg"),
    }
    let piper_voices = voices::discover_piper(&cfg);
    let kokoro_voices = voices::discover_kokoro(&cfg);
    let native = engines::native::native_status(&cfg);
    add!(
        "native engine",
        native.ok,
        if native.ok {
            native.ort.as_ref().map(|o| format!("ONNX Runtime at {}", o.root.display())).unwrap_or_default()
        } else {
            native.reason.clone()
        },
        &native.hint
    );
    add!("kokoro", !kokoro_voices.is_empty(), if kokoro_voices.is_empty() { "no model installed".to_string() } else { format!("{} voice(s)", kokoro_voices.len()) }, "logic-audio voices --install kokoro");
    add!("piper", !piper_voices.is_empty(), if piper_voices.is_empty() { "no voices installed".to_string() } else { format!("{} voice(s)", piper_voices.len()) }, "logic-audio voices --install en_US-lessac-medium");
    let espeak = voices::list_voices(&cfg, Some("espeak"));
    add!("espeak", !espeak.is_empty(), format!("{} voice(s)", espeak.len()), "pkg install espeak-ng");
    add!("local voices", !(piper_voices.len() + kokoro_voices.len() + espeak.len() == 0), format!("{} kokoro, {} piper, {} espeak", kokoro_voices.len(), piper_voices.len(), espeak.len()), "install a local voice or espeak-ng");
    add!("playback", has_player(&cfg), cfg.get("playback").and_then(|p| p.get("command")).and_then(|v| v.as_str()).unwrap_or("termux-media-player").to_string(), "pkg install termux-api");
    let cache = Cache::new(None, true)?;
    add!("cache", true, cache.root.to_string_lossy().to_string(), "");
    add!("config", user_config_path().exists(), user_config_path().to_string_lossy().to_string(), "logic-audio config init");
    let limits = resolve_limits(&HashMap::new(), &cfg)?;
    let resources = limits_summary(&limits, &cfg);
    let gpu = resources.get("effective").and_then(|e| e.get("gpuAvailable")).and_then(|v| v.as_bool()).unwrap_or(false);
    add!("gpu", true, if gpu { format!("ONNX Runtime GPU provider available ({})", limits.gpu) } else { format!("CPU only ({})", limits.gpu) }, "install an ONNX Runtime CUDA/ROCm build to use --gpu on");
    let free_mb = resources.get("system").and_then(|s| s.get("memory")).and_then(|m| m.get("freeMB")).and_then(|v| v.as_f64()).unwrap_or(0.0);
    let total_mb = resources.get("system").and_then(|s| s.get("memory")).and_then(|m| m.get("totalMB")).and_then(|v| v.as_f64()).unwrap_or(0.0);
    add!("free memory", free_mb >= limits.min_free_mb as f64, format!("{free_mb} MB free / {total_mb} MB"), "close other apps; the floor is limits.minFreeMB");
    let disk_free = resources.get("system").and_then(|s| s.get("disk")).and_then(|d| d.get("cwdFreeMB")).and_then(|v| v.as_f64());
    add!("free disk", disk_free.map(|d| d >= limits.min_free_disk_mb as f64).unwrap_or(true), disk_free.map(|d| format!("{d} MB free")).unwrap_or_else(|| "unknown".into()), "clear the cache or old runs; the floor is limits.minFreeDiskMB");
    let topo = cpu_topology();
    let core_count = topo.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
    let big = topo.get("big").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    let little = topo.get("little").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    let max_mhz = topo.get("maxFreqMHz").and_then(|v| v.as_f64());
    add!(
        "cpu topology",
        core_count > 0,
        format!(
            "{core_count} cores ({big} big, {little} little){}",
            max_mhz.map(|m| format!(", max {m:.0} MHz")).unwrap_or_default()
        ),
        "core classes are read from cpufreq; use --cores big|little to pin"
    );
    let thermal = thermal_snapshot();
    let max_c = thermal.get("maxC").and_then(|v| v.as_f64());
    let cap = thermal.get("threadCap").and_then(|v| v.as_i64()).unwrap_or(0);
    add!(
        "thermal",
        true,
        format!(
            "{}{}",
            max_c
                .map(|c| format!("{c:.1} C at {}", thermal.get("zone").and_then(|v| v.as_str()).unwrap_or("sensor")))
                .unwrap_or_else(|| "no CPU sensor exposed".into()),
            if cap > 0 {
                format!("; throttling to {cap} thread(s)")
            } else {
                "; no throttle".into()
            }
        ),
        "cool the phone or pass --thermal off to ignore the cap"
    );
    add!("saved runs", true, list_runs(None, None, Some(1000)).len().to_string(), "logic-audio runs clean --keep 20");

    if opts.bool("synth") {
        let work = audio::temp_dir("logic-audio-doctor-");
        ensure_dir(&work)?;
        let kokoro_pick = kokoro_voices.iter().find(|v| cfg.get("kokoro").and_then(|k| k.get("voice")).and_then(|v| v.as_str()) == Some(v.name.as_str())).or_else(|| kokoro_voices.first());
        let (engine, voice) = if let Some(v) = kokoro_pick {
            ("kokoro", v.name.clone())
        } else if let Some(v) = piper_voices.first() {
            ("piper", v.name.clone())
        } else {
            ("espeak", "en-us".into())
        };
        let speech_opts = SpeechOptions {
            out: Some(work.join("check.wav").to_string_lossy().to_string()),
            format: "wav".into(),
            cache: false,
            voice: Some(voice.clone()),
            engine: Some(engine.into()),
            play: false,
            ..SpeechOptions::default()
        };
        match synthesize_speech(Some("Logic Audio is ready."), None, &speech_opts, &cfg, None, "") {
            Ok(r) => {
                let dur = r.data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let got_engine = r.data.get("engine").and_then(|v| v.as_str()).unwrap_or(engine);
                let got_voice = r.data.get("voice").and_then(|v| v.as_str()).unwrap_or(&voice);
                add!("speech test", dur > 0.3, format!("{dur}s via {got_engine} · {got_voice}"), "");
            }
            Err(err) => add!("speech test", false, err.message.clone(), &err.hint),
        }
        util::safe_rm(&work);
    }

    let needed = ["ffmpeg", "ffprobe", "speech test"];
    let failed_count = checks.iter().filter(|c| {
        !c.get("ok").and_then(|v| v.as_bool()).unwrap_or(false)
            && needed.contains(&c.get("name").and_then(|v| v.as_str()).unwrap_or(""))
    }).count();
    if failed_count > 0 {
        DOCTOR_EXIT.store(true, Ordering::SeqCst);
    }
    if !out.json {
        for ch in &checks {
            let ok = ch.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            let name = ch.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let detail = ch.get("detail").and_then(|v| v.as_str()).unwrap_or("");
            human(out, &format!("{} {:<12} {}", if ok { "✓" } else { "!" }, name, detail));
            if !ok {
                if let Some(hint) = ch.get("hint").and_then(|v| v.as_str()) {
                    if !hint.is_empty() {
                        human(out, &format!("  → {hint}"));
                    }
                }
            }
        }
        human(out, if failed_count == 0 { "\n  everything needed for speech is ready" } else { "\n  some checks need attention" });
    }
    Ok(json::o(vec![
        ("checks", json::a(checks)),
        ("ok", json::b(failed_count == 0)),
        ("resources", resources.clone()),
        ("limits", limits::limits_base(&limits)),
    ]))
}

// ─────────────────────────── cache / config / runs ───────────────────────────

fn parse_bytes(value: &str) -> Result<f64> {
    let trimmed = value.trim().to_lowercase();
    let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    if digits.is_empty() {
        return util::fail("E_USAGE", format!("invalid size \"{value}\""), "example: 512MB");
    }
    let n: f64 = digits.parse().map_err(|_| LogicError::new("E_USAGE", format!("invalid size \"{value}\""), ""))?;
    let unit = trimmed[digits.len()..].trim();
    Ok(match unit {
        "gb" => n * 1024.0 * 1024.0 * 1024.0,
        "mb" => n * 1024.0 * 1024.0,
        "kb" => n * 1024.0,
        _ => n,
    })
}

fn cmd_cache(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let mut spec = Spec::new();
    spec.insert("max-size", def(OptType::Str));
    spec.insert("max", def(OptType::Str));
    let (opts, positional) = parse_args(args, &spec, "cache")?;
    let cache = Cache::new(None, true)?;
    let action = positional.first().map(|s| s.as_str()).unwrap_or("stats");
    if action == "path" {
        if !out.json {
            human(out, &cache.root.to_string_lossy());
        }
        return Ok(json::o(vec![("dir", json::s(cache.root.to_string_lossy().to_string()))]));
    }
    if action == "clear" {
        if dry_run {
            let stats = cache.stats();
            let files = stats.get("files").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let bytes_n = stats.get("bytes").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if !out.json {
                human(out, &format!("  dry run would clear {files} files ({})", bytes(bytes_n)));
            }
            return Ok(json::o(vec![
                ("dryRun", json::b(true)),
                ("wouldClear", json::n(files)),
                ("bytes", json::n(bytes_n)),
                ("dir", json::s(cache.root.to_string_lossy().to_string())),
            ]));
        }
        let (files, bytes_n) = cache.clear();
        if !out.json {
            human(out, &format!("  ✓ cleared {files} files ({})", bytes(bytes_n as f64)));
        }
        return Ok(json::o(vec![
            ("cleared", json::n(files as f64)),
            ("bytes", json::n(bytes_n as f64)),
            ("dir", json::s(cache.root.to_string_lossy().to_string())),
        ]));
    }
    if action == "prune" {
        let max = if let Some(v) = opts.str("max") {
            if v.trim().chars().all(|c| c.is_ascii_digit() || c == '.') {
                util::parse_number(v, "max")? * 1024.0 * 1024.0
            } else {
                parse_bytes(v)?
            }
        } else {
            parse_bytes(opts.str("max-size").unwrap_or("512MB"))?
        };
        if dry_run {
            let stats = cache.stats();
            if !out.json {
                human(out, &format!("  dry run would prune to {} (now {})", bytes(max), stats.get("human").and_then(|v| v.as_str()).unwrap_or("?")));
            }
            return Ok(json::o(vec![
                ("dryRun", json::b(true)),
                ("files", stats.get("files").cloned().unwrap_or(json::n(0))),
                ("bytes", stats.get("bytes").cloned().unwrap_or(json::n(0))),
                ("limit", json::n(max)),
                ("dir", json::s(cache.root.to_string_lossy().to_string())),
            ]));
        }
        let (used, remaining, removed) = cache.prune(max as u64);
        if !out.json {
            human(out, &format!("  ✓ removed {removed} files · {} remaining (limit {})", bytes(remaining as f64), bytes(max)));
        }
        return Ok(json::o(vec![
            ("used", json::n(used as f64)),
            ("remaining", json::n(remaining as f64)),
            ("removed", json::n(removed as f64)),
            ("human", json::s(bytes(remaining as f64))),
            ("limit", json::n(max)),
        ]));
    }
    if action != "stats" && action != "list" {
        return util::fail("E_USAGE", format!("unknown cache action \"{action}\""), "use: stats, prune, clear, path");
    }
    let stats = cache.stats();
    if !out.json {
        human(out, &format!("  dir      {}", stats.get("dir").and_then(|v| v.as_str()).unwrap_or("")));
        human(out, &format!("  files    {}", stats.get("files").and_then(|v| v.as_f64()).unwrap_or(0.0)));
        human(out, &format!("  size     {}", stats.get("human").and_then(|v| v.as_str()).unwrap_or("0 B")));
        human(out, &format!("  chunks   {}", stats.get("chunks").and_then(|v| v.as_f64()).unwrap_or(0.0)));
        human(out, &format!("  finals   {}", stats.get("finals").and_then(|v| v.as_f64()).unwrap_or(0.0)));
    }
    Ok(stats)
}

fn cmd_config(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let mut spec = Spec::new();
    spec.insert("force", def(OptType::Bool));
    let (opts, positional) = parse_args(args, &spec, "config")?;
    let action = positional.first().map(|s| s.as_str()).unwrap_or("show");
    if action == "path" {
        let cache = Cache::new(None, true)?;
        let local: Vec<String> = local_config_paths(&util::cwd())
            .into_iter()
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        if !out.json {
            human(out, &format!("  user   {}", user_config_path().display()));
            human(out, &format!("  local  {}", if local.is_empty() { "—".into() } else { local.join(", ") }));
            human(out, &format!("  cache  {}", cache.root.display()));
        }
        return Ok(json::o(vec![
            ("user", json::s(user_config_path().to_string_lossy().to_string())),
            ("local", json::a(local.iter().map(|s| json::s(s)).collect())),
            ("cache", json::s(cache.root.to_string_lossy().to_string())),
        ]));
    }
    if action == "init" {
        if dry_run {
            let file = user_config_path();
            if !out.json {
                human(out, &format!("  dry run {} {}", if file.exists() { "config already exists" } else { "would write" }, file.display()));
            }
            return Ok(json::o(vec![
                ("file", json::s(file.to_string_lossy().to_string())),
                ("created", json::b(false)),
                ("dryRun", json::b(true)),
                ("exists", json::b(file.exists())),
            ]));
        }
        let (file, created) = write_default_config(opts.bool("force"))?;
        if !out.json {
            human(out, &format!("  ✓ {} {}", if created { "wrote" } else { "already exists" }, file.display()));
        }
        return Ok(json::o(vec![
            ("file", json::s(file.to_string_lossy().to_string())),
            ("created", json::b(created)),
        ]));
    }
    if action != "show" {
        return util::fail("E_USAGE", format!("unknown config action \"{action}\""), "use: show, path, init");
    }
    let cfg = load_cfg()?;
    let redacted = redact(&cfg);
    if !out.json {
        human(out, &redacted.pretty());
    }
    Ok(redacted)
}

fn cmd_runs(args: &[String], out: &Out, dry_run: bool) -> Result<Value> {
    let mut spec = Spec::new();
    for key in ["keep", "status", "command", "limit"] {
        spec.insert(key, def(OptType::Str));
    }
    for key in ["all", "failed"] {
        spec.insert(key, def(OptType::Bool));
    }
    let (opts, positional) = parse_args(args, &spec, "runs")?;
    let action = positional.first().map(|s| s.as_str()).unwrap_or("list");
    if action == "path" {
        if !out.json {
            human(out, &runs_dir().to_string_lossy());
        }
        return Ok(json::o(vec![("dir", json::s(runs_dir().to_string_lossy().to_string()))]));
    }
    if action == "show" || action == "last" {
        let reference = if action == "last" { "last".to_string() } else { positional.get(1).cloned().unwrap_or_else(|| "last".into()) };
        let Some(dir) = find_run(&reference, opts.str("command")) else {
            return util::fail("E_STATE", format!("run \"{reference}\" was not found"), "list them with: logic-audio runs");
        };
        let state_path = dir.join("state.json");
        let text = fs::read_to_string(&state_path).map_err(|e| {
            LogicError::new(
                "E_STATE",
                format!("cannot read run state at {}", dir.display()),
                util::fs_error_hint(&e, &state_path.display().to_string()),
            )
        })?;
        let mut data = json::parse(&text).map_err(|e| LogicError::new("E_STATE", format!("cannot read run state at {}", dir.display()), e))?;
        data.set("dir", json::s(dir.to_string_lossy().to_string()));
        if !out.json {
            for key in ["id", "status", "command", "createdAt", "updatedAt", "dir"] {
                if let Some(v) = data.get(key) {
                    human(out, &format!("  {key:<8} {}", v.as_str().unwrap_or("")));
                }
            }
            if let Some(progress) = data.get("progress") {
                let completed = progress.get("completed").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let total = progress.get("total").and_then(|v| v.as_f64()).map(|v| v.to_string()).unwrap_or_else(|| "?".into());
                let unit = progress.get("unit").and_then(|v| v.as_str()).unwrap_or("");
                human(out, &format!("  progress {completed}/{total} {unit}"));
            }
            if let Some(arts) = data.get("artifacts").and_then(|v| v.as_array()) {
                for art in arts {
                    if let Some(path) = art.get("path").and_then(|v| v.as_str()) {
                        human(out, &format!("  artifact {path}"));
                    }
                }
            }
            if let Some(err) = data.get("error") {
                human(out, &format!("  {} {}", err.get("code").and_then(|v| v.as_str()).unwrap_or(""), err.get("message").and_then(|v| v.as_str()).unwrap_or("")));
            }
        }
        return Ok(data);
    }
    if action == "clean" || action == "prune" {
        let keep = match opts.str("keep") {
            Some(v) => util::parse_number(v, "keep")?.round().max(0.0) as i64,
            None => 20,
        };
        let result = clean_runs(keep, opts.bool("all"), opts.bool("failed"), dry_run);
        if !out.json {
            let removed = result.get("removed").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
            let rem_bytes = result.get("bytes").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let kept = result.get("kept").and_then(|v| v.as_f64()).unwrap_or(0.0);
            human(out, &format!("  {} {removed} run(s) {} removed · {} · {kept} kept", if dry_run { "·" } else { "✓" }, if dry_run { "would be" } else { "" }, bytes(rem_bytes)));
        }
        let mut result = result;
        if dry_run {
            result.set("dryRun", json::b(true));
        }
        return Ok(result);
    }
    if action != "list" {
        return util::fail("E_USAGE", format!("unknown runs action \"{action}\""), "use: list, show, last, clean, path");
    }
    let limit = match opts.str("limit") {
        Some(v) => Some(util::parse_number(v, "limit")?.round().max(0.0) as usize),
        None => None,
    };
    let rows = list_runs(opts.str("command"), opts.str("status"), limit);
    if !out.json {
        if rows.is_empty() {
            human(out, "  no saved runs");
        } else {
            let colors = Colors::new();
            let table_rows: Vec<Vec<String>> = rows.iter().map(|r| vec![
                r.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                r.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                r.get("command").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                format!("{}/{}", r.get("doneSteps").and_then(|v| v.as_i64()).unwrap_or(0), r.get("steps").and_then(|v| v.as_i64()).unwrap_or(0)),
                r.get("output").and_then(|v| v.as_str()).and_then(|s| Path::new(s).file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "—".into()),
                r.get("updatedAt").and_then(|v| v.as_str()).map(|s| s.replace('T', " ").chars().take(19).collect()).unwrap_or_default(),
            ]).collect();
            human(out, &ui::table(colors, &["id", "status", "what", "progress", "output", "updated"], &table_rows, "  "));
        }
    }
    Ok(json::o(vec![
        ("runs", json::a(rows)),
        ("dir", json::s(runs_dir().to_string_lossy().to_string())),
    ]))
}

// ─────────────────────────── capabilities ───────────────────────────

fn cmd_capabilities(out: &Out) -> Result<Value> {
    let cfg = load_cfg()?;
    let names = preset_names_with(&cfg);
    let presets: Vec<Value> = names.iter().filter_map(|name| {
        get_preset(name, &cfg).ok().map(|p| json::o(vec![
            ("name", json::s(name)),
            ("description", json::s(&p.description)),
            ("custom", json::b(p.custom)),
        ]))
    }).collect();
    let commands = vec![
        ("say", "Synthesize text into a mastered audio file"),
        ("script", "Render a multi-speaker script or audiobook"),
        ("master", "Clean, loudness-normalize and export an existing recording"),
        ("analyze", "Measure integrated loudness, loudness range and true peak"),
        ("inspect", "Full PCM audit: crest, noise floor, sibilance, clipping, NaN"),
        ("bench", "Measure real-time factor, peak RSS and projected render time"),
        ("voices", "List installed voices, or install Kokoro/Piper models"),
        ("doctor", "Check ffmpeg, engines, voices, playback and cache"),
        ("cache", "Inspect or clean the synthesis cache"),
        ("config", "Show paths and configuration"),
        ("runs", "List, inspect and clean crash-recovery run journals"),
        ("capabilities", "Machine-readable feature list for agents"),
        ("completions", "Shell completion scripts for bash, zsh, fish and powershell"),
    ];
    let commands_json: Vec<Value> = commands.iter().map(|(name, summary)| json::o(vec![
        ("name", json::s(*name)),
        ("summary", json::s(*summary)),
    ])).collect();
    let errors = json::o(vec![
        ("E_USAGE", json::s("bad arguments")),
        ("E_NO_TEXT", json::s("no speakable text")),
        ("E_NOT_FOUND", json::s("file or voice missing")),
        ("E_NO_VOICE", json::s("voice/model not installed")),
        ("E_ENGINE", json::s("engine, compile or GPU failure")),
        ("E_IO", json::s("filesystem failure")),
        ("E_FFMPEG", json::s("ffmpeg/ffprobe failure")),
        ("E_NETWORK", json::s("download failure")),
        ("E_RESOURCE", json::s("RAM or disk below the safety floor")),
        ("E_STATE", json::s("run state missing, corrupted or for different input")),
        ("E_BUSY", json::s("run or download is locked by another process")),
        ("E_LIMIT", json::s("timeout, chunk or output-size limit reached")),
        ("E_QA", json::s("rendered audio failed the quality gate")),
        ("E_INTERNAL", json::s("unexpected failure")),
    ]);
    let exit_codes = json::o(vec![
        ("OK", json::n(0.0)), ("INTERNAL", json::n(1.0)), ("USAGE", json::n(2.0)),
        ("NOT_FOUND", json::n(3.0)), ("ENGINE", json::n(4.0)), ("IO", json::n(5.0)),
        ("FFMPEG", json::n(6.0)), ("NETWORK", json::n(7.0)), ("RESOURCE", json::n(8.0)),
        ("STATE", json::n(9.0)), ("BUSY", json::n(10.0)), ("LIMIT", json::n(11.0)),
        ("QA", json::n(12.0)),
    ]);
    let data = json::o(vec![
        ("name", json::s("logic-audio")),
        ("version", json::s(VERSION)),
        ("description", json::s("Studio-grade TTS for AI agents: local voices, expressive markup, mastering, subtitles.")),
        ("commands", json::a(commands_json)),
        ("engines", json::a(vec![
            json::s("auto"), json::s("kokoro"), json::s("piper"), json::s("native"),
            json::s("espeak"), json::s("openai"), json::s("elevenlabs"),
        ])),
        ("presets", json::a(presets)),
        ("formats", json::a(format_names().iter().map(|f| json::s(*f)).collect())),
        ("recovery", json::o(vec![
            ("state", json::s("atomic run journal under <cache>/runs/<id> (state.json + journal.ndjson + work/)")),
            ("schema", json::n(1.0)),
            ("resume", json::s("--resume for the last interrupted run, --resume=<id> for a specific one; same input/options required")),
            ("statePath", json::s("--state PATH (or --no-state)")),
            ("crashSafety", json::s("atomic state writes, stale-lock recovery, per-chunk and per-chapter idempotent steps")),
            ("commands", json::a(vec![json::s("runs list"), json::s("runs show <id>"), json::s("runs clean")])),
            ("downloads", json::s("HTTP Range resume from <file>.part with sha256 verification and retries")),
        ])),
        ("limits", limits_summary(&resolve_limits(&HashMap::new(), &cfg)?, &cfg)),
        ("errors", errors),
        ("exitCodes", exit_codes),
        ("docs", json::o(vec![
            ("human", json::s("https://raw.githubusercontent.com/logicfracture01/logic-audio/master/README.md")),
            ("agent", json::s("https://raw.githubusercontent.com/logicfracture01/logic-audio/master/AGENT.md")),
            ("localAgent", json::s("AGENT.md")),
        ])),
        ("markup", json::a(vec![
            json::s("[pause 500] or [break 500ms]"),
            json::s("[rate 0.9] / [pitch -2] (semitones) / [volume -3] (dB) / [voice name]"),
            json::s("[preset whisper] / [style excited]"),
            json::s("SSML: <speak>, <break>, <prosody>, <voice>, <emphasis>, <say-as>, <sub>, <phoneme>"),
        ])),
        ("env", json::a(vec![
            json::s("LOGIC_AUDIO_VOICE"), json::s("LOGIC_AUDIO_ENGINE"), json::s("LOGIC_AUDIO_PRESET"),
            json::s("LOGIC_AUDIO_FORMAT"), json::s("PIPER_VOICE_PATH"), json::s("OPENAI_API_KEY"),
            json::s("ELEVENLABS_API_KEY"),
        ])),
        ("json", json::s("Every command accepts --json and returns {ok, command, data}.")),
        ("examples", json::a(vec![
            json::s("logic-audio say \"Hello.\" -o hello.wav"),
            json::s("echo \"Long text\" | logic-audio say -o read.mp3 --preset audiobook --words --srt"),
            json::s("logic-audio script story.txt --split-chapters -o chapters/"),
            json::s("logic-audio script story.txt -o book.m4b --m4b"),
            json::s("logic-audio analyze voice.wav"),
            json::s("logic-audio say \"[voice narrator] [pause 400] Chapter one.\" --engine kokoro"),
            json::s("logic-audio say \"A local neural voice.\" --engine piper"),
            json::s("logic-audio say --file book.md -o book.wav --preset audiobook --resume"),
            json::s("logic-audio say --file book.md -o book.wav --threads 1 --memory 900 --resume=<id>"),
            json::s("logic-audio runs"),
            json::s("logic-audio runs show last"),
            json::s("logic-audio doctor --json"),
        ])),
    ]);
    if !out.json {
        let colors = Colors::new();
        human(out, ui::BANNER);
        human(out, &format!("\n  Logic Audio {VERSION}"));
        human(out, &ui::table(colors, &["command", "what it does"], &commands.iter().map(|(n, s)| vec![n.to_string(), s.to_string()]).collect::<Vec<_>>(), "  "));
        human(out, &format!("\n  presets: {}", PRESET_NAMES.join(", ")));
        human(out, &format!("  formats: {}", format_names().join(", ")));
    }
    Ok(data)
}

// ─────────────────────────── speech output helpers ───────────────────────────

fn subtitle_targets(opts: &Opts, data: &Value) -> Vec<(String, String)> {
    let output = data.get("output").and_then(|v| v.as_str()).unwrap_or("speech");
    let stem = if output == "-" {
        "speech".to_string()
    } else {
        let p = Path::new(output);
        p.with_extension("").to_string_lossy().to_string()
    };
    let mut targets: Vec<(String, String)> = Vec::new();
    if opts.get("srt").is_some() {
        let file = match opts.get("srt") {
            Some(OptVal::Str(s)) => PathBuf::from(expand_home(s)).to_string_lossy().to_string(),
            _ => format!("{stem}.srt"),
        };
        targets.push((file, "srt".into()));
    }
    if opts.get("vtt").is_some() {
        let file = match opts.get("vtt") {
            Some(OptVal::Str(s)) => PathBuf::from(expand_home(s)).to_string_lossy().to_string(),
            _ => format!("{stem}.vtt"),
        };
        targets.push((file, "vtt".into()));
    }
    if matches!(opts.get("subtitles"), Some(OptVal::Bool(true))) {
        targets.push((format!("{stem}.srt"), "srt".into()));
    }
    for item in opts.multi("subtitles") {
        if item.is_empty() {
            continue;
        }
        let lower = item.to_lowercase();
        let fmt = if lower.ends_with(".vtt") { "vtt" } else { "srt" };
        targets.push((PathBuf::from(expand_home(&item)).to_string_lossy().to_string(), fmt.into()));
    }
    targets
}

fn add_subtitles(opts: &Opts, data: &mut Value) -> Result<()> {
    let targets = subtitle_targets(opts, data);
    if targets.is_empty() {
        return Ok(());
    }
    let segments = data
        .get("segments")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut written: Vec<Value> = Vec::new();
    for (file, format) in targets {
        let w = subtitles::write_subtitles(&file, &segments, Some(&format))?;
        written.push(w);
    }
    data.set("subtitles", json::a(written));
    Ok(())
}

fn print_speech(out: &Out, data: &Value, title: Option<&str>) {
    if out.json {
        return;
    }
    let colors = Colors::new();
    let dry = data.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);
    if dry {
        human(out, &format!("  {} {}", colors.bold("dry run"), colors.gray("no audio written")));
        let pairs = vec![
            ("output".to_string(), data.get("output").and_then(|v| v.as_str()).unwrap_or("?").to_string()),
            ("format".to_string(), data.get("format").and_then(|v| v.as_str()).unwrap_or("?").to_string()),
            ("engine".to_string(), data.get("engine").and_then(|v| v.as_str()).unwrap_or("?").to_string()),
            ("voice".to_string(), data.get("voice").and_then(|v| v.as_str()).unwrap_or("?").to_string()),
            ("preset".to_string(), data.get("preset").and_then(|v| v.as_str()).unwrap_or("?").to_string()),
            ("segments".to_string(), data.get("segments").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0).to_string()),
            ("est. duration".to_string(), format_duration(data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0))),
        ];
        human(out, &ui::kv(colors, &pairs, "  "));
        if let Some(segs) = data.get("segments").and_then(|v| v.as_array()) {
            for seg in segs {
                let id = seg.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                let voice = seg.get("voice").and_then(|v| v.as_str()).unwrap_or("default");
                let text = seg.get("text").and_then(|v| v.as_str()).unwrap_or("");
                human(out, &format!("  {id:>3}  {}  {text}", colors.cyan(voice)));
            }
        }
        return;
    }
    if data.get("stdout").and_then(|v| v.as_bool()).unwrap_or(false) {
        if out.verbose {
            let mut stderr = std::io::stderr();
            let _ = writeln!(stderr, "{}", ui::speech_result(colors, data));
        }
        return;
    }
    human(out, &ui::speech_result(colors, data));
    let segs = data.get("segments").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if out.verbose {
        let rows: Vec<Vec<String>> = segs.iter().map(|s| {
            let text = s.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let short: String = if text.chars().count() > 56 {
                format!("{}…", text.chars().take(53).collect::<String>())
            } else {
                text.to_string()
            };
            vec![
                s.get("id").and_then(|v| v.as_i64()).unwrap_or(0).to_string(),
                format_duration(s.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                format_duration(s.get("end").and_then(|v| v.as_f64()).unwrap_or(0.0)),
                s.get("engine").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                s.get("voice").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                short,
            ]
        }).collect();
        human(out, &ui::table(colors, &["#", "start", "end", "engine", "voice", "text"], &rows, "  "));
    } else {
        human(out, &format!("  {}", colors.gray(&format!(
            "{} segments · {} · {} LUFS target",
            segs.len(),
            format_duration(data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0)),
            data.get("targetLufs").map(|v| v.as_f64().map(|n| n.to_string()).unwrap_or_else(|| "?".into())).unwrap_or_else(|| "?".into())
        ))));
    }
    if let Some(subs) = data.get("subtitles").and_then(|v| v.as_array()) {
        for s in subs {
            human(out, &format!("  subs {} ({} cues)", s.get("file").and_then(|v| v.as_str()).unwrap_or(""), s.get("cues").and_then(|v| v.as_f64()).unwrap_or(0.0)));
        }
    }
    if let Some(title) = title {
        human(out, &format!("  title {title}"));
    }
}

fn print_warnings(out: &Out, warnings: &[String]) {
    if out.json {
        return;
    }
    for w in warnings {
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "  ! {w}");
    }
}

fn run_note(out: &Out, run: Option<&Run>) {
    if !out.verbose || out.json {
        return;
    }
    if let Some(r) = run {
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "  state {}", r.dir.display());
        let id = r.data.get("id").and_then(|v| v.as_str()).unwrap_or("?");
        let _ = writeln!(stderr, "  resume --resume={id}");
    }
}

// ─────────────────────────── help ───────────────────────────

fn help_text(out: &Out, args: &[String]) -> Value {
    let topic = args.first().map(|s| s.as_str()).unwrap_or("");
    let colors = Colors::new();
    if !topic.is_empty() {
        if let Some(text) = help_topic(colors, topic) {
            if !out.json {
                human(out, &text);
            }
            return json::o(vec![("help", json::s(topic))]);
        }
    }
    if out.json {
        return json::o(vec![("help", json::s("overview"))]);
    }
    let dirs = voice_dirs(&load_cfg().unwrap_or_else(|_| json::o(vec![])));
    let dirs_text = if dirs.is_empty() {
        "~/voices".to_string()
    } else {
        dirs.iter().map(|d| d.to_string_lossy().to_string()).collect::<Vec<_>>().join(", ")
    };
    let rows = vec![
        vec!["say [text…]".to_string(), "Synthesize text to wav/mp3/ogg/flac (the main command)".to_string()],
        vec!["script <file>".to_string(), "Multi-speaker script / audiobook, optional chapter split".to_string()],
        vec!["master <file>".to_string(), "Fix and master an existing recording".to_string()],
        vec!["analyze <file>".to_string(), "Measure integrated LUFS, LRA and true peak".to_string()],
        vec!["inspect <file>".to_string(), "Full PCM audit: crest, noise floor, sibilance, clipping, NaN".to_string()],
        vec!["bench".to_string(), "Measure real-time factor, peak RSS and projected render time".to_string()],
        vec!["voices".to_string(), "List voices, install Kokoro/Piper models (--install NAME)".to_string()],
        vec!["doctor".to_string(), "Check ffmpeg, engines, voices and playback".to_string()],
        vec!["cache".to_string(), "Stats / prune / clear the synthesis cache".to_string()],
        vec!["runs".to_string(), "List / inspect / clean resumable run journals".to_string()],
        vec!["config".to_string(), "Show paths and settings, or create a config".to_string()],
        vec!["capabilities".to_string(), "Machine-readable feature list (use --json)".to_string()],
        vec!["completions <shell>".to_string(), "Shell completion for bash, zsh, fish or powershell".to_string()],
        vec!["help [command]".to_string(), "This help, or detailed help for one command".to_string()],
        vec!["version".to_string(), "Print the version".to_string()],
    ];
    let text = format!(
        "{banner}\n\n  Studio-grade text-to-speech for AI agents and the terminal.\n  Local neural voices through Logic Audio's own ONNX runner: Kokoro-82M and\n  Piper/VITS, with eSpeak as a fallback and cloud voices when you want them.\n  Every utterance is cleaned, de-essed, EQ'd, compressed and loudness-mastered.\n\n{commands}\n{cmdtable}\n\n{examples_head}\n  logic-audio say \"Welcome to Logic Audio.\" -o hello.wav\n  echo \"A long article…\" | logic-audio say -o article.mp3 --preset audiobook --srt\n  logic-audio say \"One.[pause 600] Two.\" --voice en_US-lessac-medium --words\n  logic-audio script story.txt -o story.wav --cast alice=en_US-amy-medium\n  logic-audio voices --install kokoro\n  logic-audio voices --install en_US-lessac-medium\n  logic-audio master raw.wav -o clean.wav --lufs -16 --denoise\n  logic-audio say --file book.md -o book.wav --resume\n  logic-audio runs\n\n{recovery_head}\n  Every long command writes a durable run journal under the cache and can be\n  resumed after a crash, OOM kill or Ctrl-C without redoing finished chunks:\n    --resume              resume the newest unfinished run of this command\n    --resume=<id>         resume a specific run\n    --state PATH          keep the journal somewhere else\n    --fresh               start a new run even if one is unfinished\n    --no-state            disable journals for this call\n  It refuses to mix different input/options into one run. List saved runs with\n  logic-audio runs; inspect one with logic-audio runs show <id>.\n\n{limits_head}\n  --threads N           native graph threads (0 = engine default)\n  --memory MB           engine memory budget (admission + low-memory mode)\n  --gpu auto|off|on     use an installed ONNX Runtime GPU provider, or fail\n  --timeout SEC         whole-run deadline\n  --nice N              process priority 0..19
  --cores all|big|little pin the process to a core class
  --thermal auto|off    cap threads when the CPU/SOC is hot\n  --retries N           extra attempts after a transient engine/OOM failure\n  --max-chunks N        refuse runaway plans\n  --min-free-mb N       RAM safety floor (default 64)\n  --max-output-mb N     refuse oversized output\n\n{global_head}\n  --json, -j     JSON output (schema: {{ok, command, data}})\n  --quiet, -q    No human output\n  --dry-run      Plan only, synthesize nothing\n  --verbose      Per-segment details\n\n{voice_head}\n  Presets: {presets}\n  Markup:  [pause 500] [rate 0.9] [pitch -2] [volume -3] [voice name]\n           [preset whisper] plus practical SSML (<break>, <prosody>, <voice>…)\n  Subtitles: --srt / --vtt / --words for agent-aligned captions.\n\n  Run logic-audio help say for every option.\n  Voices live in: {dirs_text}\n",
        banner = ui::BANNER,
        commands = ui::heading(colors, "Commands"),
        cmdtable = ui::table(colors, &["command", "what it does"], &rows, "  "),
        examples_head = ui::heading(colors, "Examples"),
        recovery_head = ui::heading(colors, "Crash recovery"),
        limits_head = ui::heading(colors, "Resource limits"),
        global_head = ui::heading(colors, "Global flags"),
        voice_head = ui::heading(colors, "Make it sound real"),
        presets = PRESET_NAMES.join(", "),
        dirs_text = dirs_text,
    );
    human(out, &text);
    json::o(vec![("help", json::s("overview"))])
}

fn help_row(a: &str, b: &str, d: &str) -> Vec<String> {
    vec![a.to_string(), b.to_string(), d.to_string()]
}

fn help_topic(c: Colors, topic: &str) -> Option<String> {
    let banner = ui::BANNER;
    Some(match topic {
        "say" => {
            let rows = vec![
                help_row("-o, --out PATH", "speech.wav", "Output file, directory, or - for stdout"),
                help_row("-f, --format FMT", "wav", "wav, mp3, ogg, opus, flac"),
                help_row("-t, --text TEXT", "—", "Text to speak (repeatable)"),
                help_row("--file PATH", "stdin", "Read text from a file (- for stdin)"),
                help_row("--voice NAME", "first local", "Kokoro/Piper model, espeak voice, alias, or cloud voice"),
                help_row("--engine NAME", "auto", "auto, kokoro, piper, native, espeak, openai, elevenlabs"),
                help_row("--provider NAME", "—", "Cloud provider key from config"),
                help_row("--model NAME", "—", "Cloud model id"),
                help_row("--preset NAME", "natural", "Performance + mastering preset"),
                help_row("--emotion NAME", "—", "Alias for --preset (e.g. calm, excited)"),
                help_row("--style NAME", "—", "Alias for --preset"),
                help_row("--rate N", "preset", "Speed multiplier 0.25–4 (pitch preserved)"),
                help_row("--speed N", "—", "Alias for --rate"),
                help_row("--pitch N", "preset", "Pitch shift in semitones -12…12"),
                help_row("--volume N", "preset", "Level in dB -60…12"),
                help_row("--gap MS", "preset", "Pause between sentences"),
                help_row("--paragraph-gap MS", "preset", "Pause between paragraphs"),
                help_row("--lufs N", "preset", "Loudness target (e.g. -16)"),
                help_row("--true-peak N", "-1.5", "True peak ceiling in dBTP"),
                help_row("--room SIZE", "preset", "none, small, medium, large"),
                help_row("--presence DB", "preset", "Intelligibility EQ around 3 kHz"),
                help_row("--bass DB", "preset", "Warmth around 180 Hz"),
                help_row("--comp 0..1", "preset", "Bus compression amount"),
                help_row("--highpass HZ", "75", "Remove rumble below HZ"),
                help_row("--lowpass HZ", "0", "Darken the master (0 = off)"),
                help_row("--denoise", "off", "FFT denoise before mastering"),
                help_row("--no-deess / --deess", "preset", "Toggle de-esser"),
                help_row("--no-normalize", "on", "Disable EBU R128 loudness"),
                help_row("--ssml", "auto", "Parse SSML instead of bracket markup"),
                help_row("--raw", "off", "Do not strip Markdown"),
                help_row("--words", "off", "Word timings (approximate) in JSON"),
                help_row("--qa", "off", "Fail the render if the PCM audit finds clipping, silence, NaN or bad DC"),
                help_row("--progress-json", "off", "Emit NDJSON progress events on stderr"),
                help_row("--srt [PATH]", "—", "Write SRT subtitles from segment timings"),
                help_row("--vtt [PATH]", "—", "Write WebVTT subtitles"),
                help_row("--subtitles PATH", "—", "Either .srt or .vtt, inferred by extension"),
                help_row("--play", "off", "Play the result (termux-media-player)"),
                help_row("--wait", "off", "Wait for playback to finish"),
                help_row("--no-cache", "on", "Bypass the chunk/final cache"),
                help_row("--cache-dir PATH", "auto", "Override cache location"),
                help_row("--max-chars N", "320", "Longest chunk sent to the engine"),
                help_row("--threads N", "config", "Native model threads (1–16); lower on a memory-tight phone"),
                help_row("--lexicon PATH", "auto", "JSON pronunciation dictionary"),
                help_row("--instructions TEXT", "—", "Steer cloud voices (e.g. 'warm, close mic')"),
                help_row("--fade-in SEC", "0", "Fade the final master in"),
                help_row("--fade-out SEC", "0", "Fade the final master out"),
                help_row("--dry-run", "off", "Print the plan and timings, write nothing"),
                help_row("--resume[=ID]", "off", "Resume the last unfinished run (or ID)"),
                help_row("--state PATH", "auto", "Store the run journal at PATH"),
                help_row("--fresh", "off", "Start a new run even if one is unfinished"),
                help_row("--no-state", "off", "Disable the run journal for this call"),
                help_row("--max-threads N", "CPU count", "Hard ceiling for native threads"),
                help_row("--memory MB", "auto", "Engine memory budget; low-memory mode below 2 GB"),
                help_row("--gpu auto|off|on", "auto", "Use an ONNX Runtime GPU provider"),
                help_row("--gpu-device N", "0", "GPU device id"),
                help_row("--timeout SEC", "0", "Whole-run deadline"),
                help_row("--engine-timeout SEC", "engine", "Per-engine-call deadline"),
                help_row("--nice N", "0", "Lower process priority (0..19)"),
                help_row("--cores all|big|little", "all", "Pin the process to big or little cores"),
                help_row("--thermal auto|off", "auto", "Cap threads when CPU/SOC zones are hot"),
                help_row("--retries N", "1", "Extra attempts after a transient failure"),
                help_row("--max-chunks N", "4000", "Refuse plans longer than this"),
                help_row("--min-free-mb N", "64", "RAM safety floor"),
                help_row("--min-free-disk-mb N", "200", "Disk safety floor"),
                help_row("--max-output-mb N", "0", "Refuse outputs larger than this"),
            ];
            format!(
                "{banner}\n\n{title}\n  Synthesize text into one mastered audio file. Text can be arguments, --text,\n  --file, or stdin. Markdown is cleaned automatically; --raw keeps it.\n\n{options}\n{table}\n\n{examples}\n  logic-audio say \"Hello there.\" -o hello.wav\n  logic-audio say \"Hello.[pause 600] And welcome.\" --preset podcast --pitch -1\n  logic-audio say --file notes.md -o notes.mp3 --preset audiobook --srt\n  logic-audio say \"A whisper.\" --preset whisper --volume -2 --room small\n  logic-audio say \"Stream me.\" -o - | ffplay -autoexit -\n  logic-audio say \"Use the cloud.\" --engine elevenlabs --voice 21m00Tcm4TlvDq8ikWAM\n\n{markup}\n  [pause 500]  [rate 0.9]  [pitch -2]  [volume -3]  [voice alice]\n  [preset whisper]  [/rate] resets  [reset] clears all\n  SSML subset: <break time=\"400ms\"/>, <prosody rate=\"90%\" pitch=\"-2st\">,\n  <voice name=\"x\">, <emphasis level=\"strong\">, <say-as>, <sub>, <phoneme>.\n\n{aliases_head}\n  Put them in config.json:\n  \"voices\": {{ \"narrator\": {{ \"model\": \"en_US-lessac-medium\", \"rate\": 0.95 }} }}\n  Then: --voice narrator",
                banner = banner,
                title = ui::heading(c, "logic-audio say [text…]"),
                options = ui::heading(c, "Options"),
                table = ui::table(c, &["option", "default", "what it does"], &rows, "  "),
                examples = ui::heading(c, "Examples"),
                markup = ui::heading(c, "Markup"),
                aliases_head = ui::heading(c, "Voice aliases"),
            )
        }
        "script" => format!(
            "{banner}\n\n{title}\n  Render a multi-speaker script, audiobook or podcast with one call.\n  Speaker lines use \"name: text\" and voices come from @cast.\n\n{script_format}\n  @title The Long Night\n  @preset audiobook\n  @cast narrator=en_US-lessac-medium\n  @cast alice=espeak:en-gb\n\n  ## Chapter One\n  narrator: It was a cold night in the city.\n  alice: [style whisper] Did you hear that?\n  narrator: [pause 700] Nothing. Just the wind.\n\n  @voice NAME      default voice for uncast speakers\n  @preset NAME     default performance preset\n  @chapter TITLE   start a new chapter\n  @pause MS        insert silence\n  ## TITLE         start a new chapter\n  # text           ignored (single # is not a chapter)\n\n{options}\n  Same audio options as {say}, plus:\n  --split-chapters       Render each chapter to its own file\n  --chapter-dir DIR      Where chapter files go (default: chapters/)\n  --chapter-pause MS     Silence between chapters (default: 1200)\n  --m4b [PATH]           One chaptered audiobook (AAC .m4b/MP4)\n  --cast NAME=VOICE      Add a cast entry (repeatable)\n  --title TITLE          Override the script title\n\n{examples}\n  logic-audio script story.txt -o story.wav --srt\n  logic-audio script story.txt -o book.m4b --m4b\n  logic-audio script story.txt --split-chapters --chapter-dir out/\n  logic-audio script podcast.txt --cast host=en_US-lessac-medium --preset podcast",
            banner = banner,
            title = ui::heading(c, "logic-audio script <file>"),
            script_format = ui::heading(c, "Script format"),
            options = ui::heading(c, "Options"),
            say = c.cyan("say"),
            examples = ui::heading(c, "Examples"),
        ),
        "master" => format!(
            "{banner}\n\n{title}\n  Apply the same studio chain to any recording: cleanup, de-ess, EQ,\n  compression, EBU R128 loudness, limiter, export.\n\n{options}\n  -o, --out PATH         Output (default: <name>.mastered.wav)\n  -f, --format FMT       wav, mp3, ogg, opus, flac\n  --lufs N               Target loudness (default -16)\n  --true-peak N          Ceiling (default -1.5 dBTP)\n  --denoise              FFT denoise\n  --no-deess             Disable de-esser\n  --no-normalize         Skip loudness normalization\n  --room SIZE            Ambience: none, small, medium, large\n  --fade-in SEC          Fade in\n  --fade-out SEC         Fade out\n  --trim-silence         Trim leading/trailing silence\n  --concat               Join several inputs before mastering\n  --gap MS               Silence between concatenated inputs\n  --highpass HZ          Default 75\n  --lowpass HZ           Default off\n  --presence DB          Presence EQ around 3 kHz\n  --bass DB              Warmth around 180 Hz\n  --comp 0..1            Compression amount\n  --sample-rate HZ       Output sample rate
  --qa                   Fail if the PCM audit finds clipping/silence/NaN
  --cores all|big|little Pin the process to a core class
  --thermal auto|off     Cap threads when CPU/SOC zones are hot\n\n{examples}\n  logic-audio master take.wav -o clean.wav --lufs -16 --denoise\n  logic-audio master a.wav b.wav --concat --gap 400 -o joined.wav",
            banner = banner,
            title = ui::heading(c, "logic-audio master <file>"),
            options = ui::heading(c, "Options"),
            examples = ui::heading(c, "Examples"),
        ),
        "analyze" => format!(
            "{banner}\n\n{title}\n  Measure the actual file with EBU R128: integrated loudness, loudness range\n  and true peak. Use it to verify a master instead of trusting the request.\n\n  logic-audio analyze voice.wav\n  logic-audio analyze take.mp3 --json",
            banner = banner,
            title = ui::heading(c, "logic-audio analyze <file…>"),
        ),
        "inspect" => format!(
            "{banner}\n\n{title}\n  Stream-decode a file and report PCM health: integrated LUFS, LRA, true peak,\n  peak/RMS, crest factor, noise floor, sibilance (4-10 kHz relative energy),\n  DC offset, silence ratio, clipping and NaN/Inf samples. Ends with a QA verdict.\n\n  --sample-rate HZ   Decode at a specific rate (default: the file's rate)\n\n  logic-audio inspect voice.wav\n  logic-audio inspect take.wav --json\n  logic-audio inspect *.wav\n\n  Use --qa on say/script/master to fail a render that trips these checks.",
            banner = banner,
            title = ui::heading(c, "logic-audio inspect <file…>"),
        ),
        "bench" => format!(
            "{banner}\n\n{title}\n  Synthesize a sample with the real pipeline and report wall time, audio time,\n  real-time factor, chunk count, peak RSS and the projected time for one hour\n  of audio. Cache is off unless you pass --cache.\n\n  It accepts the same flags as say, so bench the exact configuration you plan\n  to use:\n\n  logic-audio bench --engine kokoro --voice am_michael --threads 4 --memory 800\n  logic-audio bench --file chapter1.txt --preset audiobook --format mp3\n  logic-audio bench --json\n\n  Keep the rendered sample with --keep-work to listen to it or inspect it.",
            banner = banner,
            title = ui::heading(c, "logic-audio bench [text…]"),
        ),
        "completions" => format!(
            "{banner}\n\n{title}\n  Print a completion script for your shell. Commands, common flags and some\n  value lists are included.\n\n  logic-audio completions bash > ~/.local/share/bash-completion/completions/logic-audio\n  logic-audio completions zsh  > ~/.zfunc/_logic-audio\n  logic-audio completions fish > ~/.config/fish/completions/logic-audio.fish\n  logic-audio completions powershell\n\n  Add --json to get the script as data.",
            banner = banner,
            title = ui::heading(c, "logic-audio completions <shell>"),
        ),
        "voices" => format!(
            "{banner}\n\n{title}\n  List installed Kokoro and Piper models, plus eSpeak fallback voices.\n\n  --install NAME      Download Kokoro (default) or a Piper voice\n  --dir DIR           Install into a specific directory\n  --force             Re-download an existing voice\n  --engine kokoro|piper|espeak\n  --all               List every eSpeak voice\n  --catalog           Show where voices come from\n\n  Install examples:\n  logic-audio voices --install kokoro            # 82M model + am_michael\n  logic-audio voices --install kokoro:af_bella\n  logic-audio voices --install kokoro\n  logic-audio voices --install en_US-lessac-medium\n\n  Models are found in PIPER_VOICE_PATH, ~/voices, ~/.local/share/piper,\n  ./voices and ./piper-voices. Kokoro lives in a kokoro/ subdirectory.",
            banner = banner,
            title = ui::heading(c, "logic-audio voices"),
        ),
        "doctor" => format!(
            "{banner}\n\n{title}\n  Checks the runtime, ffmpeg/ffprobe, the native ONNX runner, Kokoro, Piper,\n  eSpeak, playback and cache. Add --synth for a real synthesis test.",
            banner = banner,
            title = ui::heading(c, "logic-audio doctor"),
        ),
        "cache" => format!(
            "{banner}\n\n{title}\n  stats (default)   size, file and chunk counts\n  prune             delete oldest entries (--max 512, or --max-size 512MB)\n  clear             remove the whole cache\n  path              print the cache directory",
            banner = banner,
            title = ui::heading(c, "logic-audio cache"),
        ),
        "runs" => format!(
            "{banner}\n\n{title}\n  list (default)    saved run journals, newest first\n  show <id|last>    status, steps, artifacts and any error\n  clean             keep the newest 20 done runs (--keep N, --all, --failed)\n  path              print the run journal directory\n\n  A run journal is written atomically after every chunk or chapter, so a\n  crash, OOM kill or Ctrl-C can be resumed:\n    logic-audio say --file book.md -o book.wav --resume\n    logic-audio say --file book.md -o book.wav --resume=<id>\n    logic-audio script story.txt -o book.wav --resume\n    logic-audio master take.wav -o clean.wav --resume\n\n  --resume must repeat the same input and options; use --fresh to start over.\n  Failed and interrupted runs are never deleted by clean unless --failed.",
            banner = banner,
            title = ui::heading(c, "logic-audio runs"),
        ),
        "config" => format!(
            "{banner}\n\n{title}\n  show              resolved configuration (secrets redacted)\n  path              global config, local config, cache\n  init [--force]    write the default config file\n\n  Config is merged from:\n    ~/.config/logic-audio/config.json\n    ./logic-audio.json (or ./.logic-audio.json)\n    LOGIC_AUDIO_* environment variables",
            banner = banner,
            title = ui::heading(c, "logic-audio config"),
        ),
        _ => return None,
    })
}
