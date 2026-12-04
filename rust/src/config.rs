//! Configuration loading, validation and well-known paths.

use crate::json::{self, b, i, n, o, s, Value};
use crate::util::{
    cache_dir, config_dir, ensure_dir, expand_home, fail, file_exists, home_dir, io_err, which,
    Result,
};
use std::fs;
use std::path::{Path, PathBuf};

pub fn default_config() -> Value {
    o(vec![
        ("engine", s("auto")),
        ("voice", Value::Null),
        ("preset", s("natural")),
        ("format", s("wav")),
        ("sampleRate", n(0)),
        ("cache", b(true)),
        ("cacheMaxBytes", n(512.0 * 1024.0 * 1024.0)),
        ("normalize", b(true)),
        ("lufs", Value::Null),
        ("truePeak", n(-1.5)),
        ("room", Value::Null),
        ("denoise", b(false)),
        ("deess", Value::Null),
        ("rate", Value::Null),
        ("pitch", Value::Null),
        ("volume", Value::Null),
        ("gap", Value::Null),
        ("paragraphGap", Value::Null),
        ("internalRate", n(44100)),
        ("maxChunkChars", n(320)),
        (
            "voiceDirs",
            Value::Arr(vec![
                s("~/voices"),
                s("~/.local/share/piper"),
                s("./voices"),
                s("./piper-voices"),
            ]),
        ),
        (
            "state",
            o(vec![
                ("enabled", b(true)),
                ("keep", n(20)),
                ("keepWork", b(true)),
            ]),
        ),
        (
            "limits",
            o(vec![
                ("threads", n(0)),
                ("maxThreads", n(0)),
                ("memoryMB", n(0)),
                ("minFreeMB", n(64)),
                ("concurrency", n(1)),
                ("timeoutMs", n(0)),
                ("engineTimeoutMs", n(0)),
                ("gpu", s("auto")),
                ("gpuDevice", n(0)),
                ("nice", n(0)),
                ("retries", n(1)),
                ("backoffMs", n(1200)),
                ("maxChunks", n(4000)),
                ("minFreeDiskMB", n(200)),
                ("maxOutputMB", n(0)),
            ]),
        ),
        (
            "native",
            o(vec![
                ("ortPrefix", Value::Null),
                ("threads", n(2)),
                ("timeoutMs", n(300000)),
            ]),
        ),
        (
            "kokoro",
            o(vec![
                ("threads", n(4)),
                ("model", s("model_quantized.onnx")),
                ("voice", s("am_michael")),
                ("language", s("en-us")),
                ("timeoutMs", n(600000)),
            ]),
        ),
        (
            "piper",
            o(vec![("binary", s("piper")), ("timeoutMs", n(180000))]),
        ),
        (
            "espeak",
            o(vec![
                ("binary", s("espeak-ng")),
                ("voice", s("en-us")),
                ("rateWpm", n(172)),
                ("pitch", n(50)),
                ("amplitude", n(110)),
                ("timeoutMs", n(120000)),
            ]),
        ),
        (
            "providers",
            o(vec![
                (
                    "openai",
                    o(vec![
                        ("type", s("openai")),
                        ("baseURL", s("https://api.openai.com/v1")),
                        ("model", s("gpt-4o-mini-tts")),
                        ("voice", s("alloy")),
                        ("apiKeyEnv", s("OPENAI_API_KEY")),
                        ("timeoutMs", n(120000)),
                    ]),
                ),
                (
                    "elevenlabs",
                    o(vec![
                        ("type", s("elevenlabs")),
                        ("baseURL", s("https://api.elevenlabs.io/v1")),
                        ("model", s("eleven_multilingual_v2")),
                        ("voice", s("21m00Tcm4TlvDq8ikWAM")),
                        ("apiKeyEnv", s("ELEVENLABS_API_KEY")),
                        ("timeoutMs", n(180000)),
                        (
                            "settings",
                            o(vec![
                                ("stability", n(0.45)),
                                ("similarity_boost", n(0.8)),
                                ("style", n(0.15)),
                                ("use_speaker_boost", b(true)),
                            ]),
                        ),
                    ]),
                ),
            ]),
        ),
        (
            "playback",
            o(vec![("command", s("termux-media-player")), ("wait", b(false))]),
        ),
        ("lexicon", o(vec![])),
        ("cast", o(vec![])),
        ("voices", o(vec![])),
    ])
}

pub fn user_config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn local_config_paths(cwd: &Path) -> Vec<PathBuf> {
    vec![
        cwd.join("logic-audio.json"),
        cwd.join(".logic-audio.json"),
    ]
}

pub fn is_plain_object(v: &Value) -> bool {
    v.is_object()
}

pub fn deep_merge(base: Value, extra: &Value) -> Value {
    if !extra.is_object() {
        return base;
    }
    let mut out = match base {
        Value::Obj(m) => m,
        _ => crate::json::ObjMap::new(),
    };
    if let Value::Obj(extra_map) = extra {
        for (k, v) in extra_map {
            if v.is_object() && out.get(k).map(|x| x.is_object()).unwrap_or(false) {
                // Replace in place: Node's deep merge keeps the base key order,
                // and config output order must stay stable for parity.
                if let Some(slot) = out.get_mut(k) {
                    let prev = std::mem::replace(slot, Value::Null);
                    *slot = deep_merge(prev, v);
                }
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Obj(out)
}

pub fn read_json(file: &Path, label: &str) -> Result<Value> {
    let raw = fs::read_to_string(file)
        .map_err(|e| io_err(&format!("cannot read {label}: {}", file.display()), e))?;
    json::parse(&raw).map_err(|e| {
        crate::util::LogicError::new(
            "E_CONFIG",
            format!("{label} is not valid JSON: {}", file.display()),
            e,
        )
    })
}

pub fn load_config(cwd: &Path) -> Result<Value> {
    let mut config = default_config();
    let global = user_config_path();
    if file_exists(&global) {
        config = deep_merge(config, &read_json(&global, "config")?);
    }
    for file in local_config_paths(cwd) {
        if file_exists(&file) {
            config = deep_merge(config, &read_json(&file, "project config")?);
            break;
        }
    }
    for (env, key) in [
        ("LOGIC_AUDIO_ENGINE", "engine"),
        ("LOGIC_AUDIO_VOICE", "voice"),
        ("LOGIC_AUDIO_PRESET", "preset"),
        ("LOGIC_AUDIO_FORMAT", "format"),
    ] {
        if let Ok(v) = std::env::var(env) {
            if !v.is_empty() {
                config.set(key, Value::Str(v));
            }
        }
    }
    if let Ok(v) = std::env::var("LOGIC_AUDIO_LEXICON") {
        if !v.is_empty() {
            config.set("lexiconPath", Value::Str(v));
        }
    }
    if let Ok(v) = std::env::var("LOGIC_AUDIO_STATE") {
        let enabled = !matches!(v.to_lowercase().as_str(), "0" | "off" | "false" | "no");
        let mut state = config.get("state").cloned().unwrap_or_else(|| o(vec![]));
        state.set("enabled", Value::Bool(enabled));
        config.set("state", state);
    }
    if let Ok(v) = std::env::var("LOGIC_AUDIO_STATE_KEEP") {
        if let Ok(num) = v.parse::<f64>() {
            let mut state = config.get("state").cloned().unwrap_or_else(|| o(vec![]));
            state.set("keep", Value::Num(num));
            config.set("state", state);
        }
    }
    if let Ok(v) = std::env::var("LOGIC_AUDIO_CACHE_MAX") {
        if let Ok(num) = v.parse::<f64>() {
            config.set("cacheMaxBytes", Value::Num(num));
        }
    }
    validate_config(&config)?;
    Ok(config)
}

pub fn validate_config(config: &Value) -> Result<()> {
    let formats = ["wav", "mp3", "ogg", "opus", "flac"];
    let format = config.get("format").and_then(|v| v.as_str()).unwrap_or("wav");
    if !formats.contains(&format) {
        return fail(
            "E_CONFIG",
            format!("format \"{format}\" is not supported"),
            format!("choose one of: {}", formats.join(", ")),
        );
    }
    let engines = [
        "auto", "piper", "native", "kokoro", "espeak", "openai", "elevenlabs", "http",
    ];
    let engine = config.get("engine").and_then(|v| v.as_str()).unwrap_or("auto");
    if !engines.contains(&engine) {
        return fail(
            "E_CONFIG",
            format!("engine \"{engine}\" is not known"),
            "use: auto, kokoro, piper, espeak, openai, elevenlabs, http",
        );
    }
    Ok(())
}

pub fn write_default_config(force: bool) -> Result<(PathBuf, bool)> {
    let file = user_config_path();
    if file_exists(&file) && !force {
        return Ok((file, false));
    }
    if let Some(parent) = file.parent() {
        ensure_dir(parent)?;
    }
    let text = default_config().pretty() + "\n";
    crate::util::atomic_write(&file, text.as_bytes())?;
    Ok((file, true))
}

pub fn load_lexicon(config: &Value, extra_path: Option<&str>) -> Result<Value> {
    let mut lexicon = o(vec![]);
    let source = extra_path
        .map(|s| s.to_string())
        .or_else(|| config.get("lexiconPath").and_then(|v| v.as_str()).map(|s| s.to_string()));
    if let Some(source) = source {
        let file = expand_home(&source);
        if !file_exists(&file) {
            return fail("E_NOT_FOUND", format!("lexicon file not found: {}", file.display()), "");
        }
        lexicon = deep_merge(lexicon, &read_json(&file, "lexicon")?);
    }
    let auto = config_dir().join("lexicon.json");
    if file_exists(&auto) {
        lexicon = deep_merge(lexicon, &read_json(&auto, "lexicon")?);
    }
    if let Some(extra) = config.get("lexicon") {
        lexicon = deep_merge(lexicon, extra);
    }
    Ok(lexicon)
}

pub fn voice_dirs(config: &Value) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(paths) = std::env::var("PIPER_VOICE_PATH") {
        for p in paths.split(':') {
            if !p.is_empty() {
                dirs.push(expand_home(p));
            }
        }
    }
    if let Some(list) = config.get("voiceDirs").and_then(|v| v.as_array()) {
        for item in list {
            if let Some(p) = item.as_str() {
                dirs.push(expand_home(p));
            }
        }
    }
    dirs.push(home_dir().join("voices"));
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        let abs = if d.is_absolute() {
            d
        } else {
            crate::util::cwd().join(d)
        };
        if abs.is_dir() && !out.contains(&abs) {
            out.push(abs);
        }
    }
    out
}

pub fn piper_binary(config: &Value) -> Option<PathBuf> {
    let bin = config
        .get("piper")
        .and_then(|v| v.get("binary"))
        .and_then(|v| v.as_str())
        .unwrap_or("piper");
    which(bin)
}

pub fn espeak_binary(config: &Value) -> Option<PathBuf> {
    let bin = config
        .get("espeak")
        .and_then(|v| v.get("binary"))
        .and_then(|v| v.as_str())
        .unwrap_or("espeak-ng");
    which(bin)
}

pub fn get_str<'a>(config: &'a Value, key: &str) -> Option<&'a str> {
    config.get(key).and_then(|v| v.as_str())
}

pub fn get_num(config: &Value, key: &str, default: f64) -> f64 {
    config.get(key).and_then(|v| v.as_f64()).unwrap_or(default)
}

pub fn get_bool(config: &Value, key: &str, default: bool) -> bool {
    config.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub fn nested_num(config: &Value, section: &str, key: &str, default: f64) -> f64 {
    config
        .get(section)
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_f64())
        .unwrap_or(default)
}

pub fn nested_bool(config: &Value, section: &str, key: &str, default: bool) -> bool {
    config
        .get(section)
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

pub fn nested_str(config: &Value, section: &str, key: &str) -> Option<String> {
    config
        .get(section)
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

pub fn cache_path() -> PathBuf {
    cache_dir()
}

/// Redact API keys for `config show` / `--json`.
pub fn redact(value: &Value) -> Value {
    match value {
        Value::Obj(map) => {
            let mut out = crate::json::ObjMap::new();
            for (k, v) in map {
                if k.to_lowercase().contains("apikey")
                    || k.to_lowercase().contains("api_key")
                    || k.to_lowercase().contains("token")
                    || k.to_lowercase().contains("secret")
                {
                    out.insert(k.clone(), s("***"));
                } else {
                    out.insert(k.clone(), redact(v));
                }
            }
            Value::Obj(out)
        }
        Value::Arr(items) => Value::Arr(items.iter().map(redact).collect()),
        other => other.clone(),
    }
}

pub fn preset_custom_names(config: &Value) -> Vec<String> {
    config
        .get("presets")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

/// Read a whole file or stdin, matching the JS CLI's text input rules.
pub fn read_text_file(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map_err(|e| io_err(&format!("cannot read {}", path.display()), e))
}
