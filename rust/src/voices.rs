//! Voice discovery, resolution and resumable model downloads.

use crate::config::{espeak_binary, voice_dirs};
use crate::json::{self, Value};
use crate::util::{
    atomic_write, ensure_dir, expand_home, fail, file_exists, hash_file, home_dir, nearest,
    random_hex, sha256, Result,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const KOKORO_BASE: &str = "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main";

#[derive(Clone, Debug, Default)]
pub struct Voice {
    pub engine: String,
    pub name: String,
    pub path: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub style_path: Option<PathBuf>,
    pub sample_rate: f64,
    pub language: String,
    pub language_name: String,
    pub quality: String,
    pub dataset: String,
    pub gender: String,
    pub age: String,
    pub label: String,
    pub file: String,
    pub alias: bool,
    pub target: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub rate: Option<f64>,
    pub pitch: Option<f64>,
    pub volume: Option<f64>,
    pub preset: Option<String>,
}

impl Voice {
    pub fn to_value(&self) -> Value {
        // The Node discovery code builds one object literal per engine; keep the
        // same key order for byte-identical `voices --json` output.
        if self.engine == "espeak" {
            return json::o(vec![
                ("engine", json::s(&self.engine)),
                ("name", json::s(&self.name)),
                ("language", json::s(&self.language)),
                ("gender", json::s(&self.gender)),
                ("age", json::s(&self.age)),
                ("label", json::s(&self.label)),
                ("file", json::s(&self.file)),
                ("quality", json::s(&self.quality)),
                ("sampleRate", json::n(self.sample_rate)),
            ]);
        }
        let mut obj = json::o(vec![
            ("engine", json::s(&self.engine)),
            ("name", json::s(&self.name)),
        ]);
        if let Some(p) = &self.path {
            obj.set("path", json::s(p.to_string_lossy().to_string()));
        }
        if let Some(p) = &self.config_path {
            obj.set("configPath", json::s(p.to_string_lossy().to_string()));
        }
        if let Some(p) = &self.style_path {
            obj.set("stylePath", json::s(p.to_string_lossy().to_string()));
        }
        obj.set("sampleRate", json::n(self.sample_rate));
        obj.set("language", json::s(&self.language));
        obj.set("quality", json::s(&self.quality));
        if self.alias {
            obj.set("alias", json::b(true));
            obj.set("target", json::s(&self.target));
        }
        if !self.gender.is_empty() {
            obj.set("gender", json::s(&self.gender));
        }
        if !self.age.is_empty() {
            obj.set("age", json::s(&self.age));
        }
        if !self.label.is_empty() {
            obj.set("label", json::s(&self.label));
        }
        if !self.file.is_empty() {
            obj.set("file", json::s(&self.file));
        }
        if let Some(p) = &self.provider {
            obj.set("provider", json::s(p));
        }
        obj
    }

    pub fn key(&self) -> String {
        // Match the Node implementation byte for byte so both runtimes share
        // chunk/final cache entries and can resume each other's journals.
        let mtime = self
            .path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format!("{}", d.as_nanos() as f64 / 1_000_000.0))
            .unwrap_or_else(|| "0".into());
        let style_mtime = self
            .style_path
            .as_ref()
            .and_then(|p| fs::metadata(p).ok())
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format!("{}", d.as_nanos() as f64 / 1_000_000.0))
            .unwrap_or_else(|| "0".into());
        sha256(
            format!(
                "{}{}{}{}{}{}{}{}{}",
                self.engine,
                self.name,
                self.model.clone().unwrap_or_default(),
                self.path.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
                self.style_path.as_ref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
                mtime,
                style_mtime,
                self.language,
                ""
            )
            .as_bytes(),
        )
    }
}

fn walk_onnx(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let p = entry.path();
        if p.is_dir() {
            walk_onnx(&p, depth + 1, out);
        } else if name.ends_with(".onnx") {
            out.push(p);
        }
    }
}

fn read_json_lenient(path: &Path) -> Option<Value> {
    let text = fs::read_to_string(path).ok()?;
    json::parse(&text).ok()
}

pub fn discover_piper(config: &Value) -> Vec<Voice> {
    let mut found: Vec<Voice> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for dir in voice_dirs(config) {
        let mut files = Vec::new();
        walk_onnx(&dir, 0, &mut files);
        for onnx in files {
            let base = onnx
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            if names.contains(&base) {
                continue;
            }
            let json_file = PathBuf::from(format!("{}.json", onnx.to_string_lossy()));
            let Some(meta) = read_json_lenient(&json_file) else { continue };
            names.push(base.clone());
            let lang_code = meta
                .get("language")
                .and_then(|v| v.get("code"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| base.split('-').next().unwrap_or("unknown").to_string());
            found.push(Voice {
                engine: "piper".into(),
                name: base.clone(),
                path: Some(onnx.clone()),
                config_path: Some(json_file),
                sample_rate: meta
                    .get("audio")
                    .and_then(|v| v.get("sample_rate"))
                    .and_then(|v| v.as_f64())
                    .unwrap_or(22050.0),
                language: lang_code,
                language_name: meta
                    .get("language")
                    .and_then(|v| v.get("name_english"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                quality: meta
                    .get("audio")
                    .and_then(|v| v.get("quality"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| base.split('-').last().unwrap_or("unknown").to_string()),
                dataset: meta
                    .get("dataset")
                    .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.compact()))
                    .unwrap_or_default(),
                ..Default::default()
            });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

fn kokoro_language(prefix: &str, config: &Value) -> String {
    match prefix {
        "af" | "am" => "en-us",
        "bf" | "bm" => "en-gb",
        "ef" | "em" => "es",
        "ff" => "fr",
        "hf" | "hm" => "hi",
        "if" | "im" => "it",
        "jf" | "jm" => "ja",
        "pf" | "pm" => "pt-br",
        "zf" | "zm" => "zh",
        _ => config
            .get("kokoro")
            .and_then(|v| v.get("language"))
            .and_then(|v| v.as_str())
            .unwrap_or("en-us"),
    }
    .to_string()
}

pub fn discover_kokoro(config: &Value) -> Vec<Voice> {
    let mut found: Vec<Voice> = Vec::new();
    let mut seen_models = Vec::new();
    for dir in voice_dirs(config) {
        for base in [dir.join("kokoro"), dir.clone()] {
            let Ok(entries) = fs::read_dir(&base) else { continue };
            let entries: Vec<_> = entries.flatten().collect();
            let models: Vec<PathBuf> = entries
                .iter()
                .filter(|e| e.path().is_file())
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_lowercase();
                    n.ends_with(".onnx") && (n.starts_with("model") || n.starts_with("kokoro"))
                })
                .map(|e| e.path())
                .collect();
            for model in models {
                if seen_models.contains(&model) {
                    continue;
                }
                seen_models.push(model.clone());
                let voices_dir = base.join("voices");
                let mut files: Vec<String> = fs::read_dir(&voices_dir)
                    .ok()
                    .map(|rd| {
                        rd.flatten()
                            .filter(|e| {
                                let n = e.file_name().to_string_lossy().to_lowercase();
                                n.ends_with(".bin") || n.ends_with(".pt")
                            })
                            .map(|e| voices_dir.join(e.file_name()).to_string_lossy().to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                if files.is_empty() {
                    files = entries
                        .iter()
                        .filter(|e| e.path().is_file())
                        .filter(|e| {
                            let n = e.file_name().to_string_lossy().to_lowercase();
                            n.ends_with(".bin") || n.ends_with(".pt")
                        })
                        .map(|e| base.join(e.file_name()).to_string_lossy().to_string())
                        .collect();
                }
                files.retain(|f| !Path::new(f).file_name().map(|n| n.to_string_lossy().to_lowercase().starts_with("model")).unwrap_or(false));
                files.sort();
                if files.is_empty() {
                    found.push(Voice {
                        engine: "kokoro".into(),
                        name: "default".into(),
                        path: Some(model.clone()),
                        style_path: None,
                        sample_rate: 24000.0,
                        language: config
                            .get("kokoro")
                            .and_then(|v| v.get("language"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("en-us")
                            .to_string(),
                        quality: "82M".into(),
                        ..Default::default()
                    });
                    continue;
                }
                for f in files {
                    let name = Path::new(&f)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let prefix = name.split('_').next().unwrap_or("");
                    found.push(Voice {
                        engine: "kokoro".into(),
                        name: name.clone(),
                        path: Some(model.clone()),
                        style_path: Some(PathBuf::from(&f)),
                        sample_rate: 24000.0,
                        language: kokoro_language(prefix, config),
                        quality: "82M".into(),
                        ..Default::default()
                    });
                }
            }
        }
    }
    // Prefer a configured graph, then full precision, then quantized.
    let preferred = config
        .get("kokoro")
        .and_then(|v| v.get("model"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    // Default to the INT8 graph. Higher precision is opt-in via
    // kokoro.precision = "fp16" | "fp32" (or an exact kokoro.model name).
    // This keeps the phone class target and the 350 MB RSS goal honest.
    let precision = config
        .get("kokoro")
        .and_then(|v| v.get("precision"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "int8".into());
    let rank = |file: &Path| -> i32 {
        let name = file.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !preferred.is_empty() && name == preferred {
            return -1;
        }
        let full = name == "model.onnx" || (name.contains("fp32") && !name.contains("quant"));
        let half = name.contains("fp16") && !name.contains("q8") && !name.contains("uint8") && !name.contains("quant");
        let q8 = name.contains("q8f16");
        let u8 = name.contains("uint8f16");
        let quant = name.contains("quant") || name.contains("uint8");
        let q4 = name.contains("q4");
        if precision == "fp32" {
            if full { 0 } else if half { 1 } else if q8 { 2 } else if u8 { 3 } else if quant { 4 } else if q4 { 5 } else { 6 }
        } else if precision == "fp16" {
            if half { 0 } else if q8 { 1 } else if full { 2 } else if u8 { 3 } else if quant { 4 } else if q4 { 5 } else { 6 }
        } else {
            if q8 { 0 } else if u8 { 1 } else if quant { 2 } else if full { 3 } else if half { 4 } else if q4 { 5 } else { 6 }
        }
    };
    let mut best: Vec<Voice> = Vec::new();
    for voice in found {
        if let Some(pos) = best.iter().position(|v| v.name == voice.name) {
            let old = best[pos].path.clone().unwrap_or_default();
            let new = voice.path.clone().unwrap_or_default();
            if rank(&new) < rank(&old) {
                best[pos] = voice;
            }
        } else {
            best.push(voice);
        }
    }
    best.sort_by(|a, b| a.name.cmp(&b.name));
    best
}

pub fn discover_espeak(config: &Value) -> Vec<Voice> {
    let Some(bin) = espeak_binary(config) else {
        return Vec::new();
    };
    let out = Command::new(bin)
        .arg("--voices")
        .stdin(Stdio::null())
        .output();
    let Ok(out) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut voices = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line
            .trim()
            .split("  ")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if cols.len() < 5 || !cols[0].chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let language = cols[1];
        let age_gender = cols[2];
        let mut parts = age_gender.split('/');
        let age = parts.next().unwrap_or("").to_string();
        let gender = parts.next().unwrap_or("").to_string();
        voices.push(Voice {
            engine: "espeak".into(),
            name: language.to_string(),
            language: language.to_string(),
            gender,
            age,
            label: cols[3].to_string(),
            file: cols[4].to_string(),
            quality: "synthetic".into(),
            sample_rate: 22050.0,
            ..Default::default()
        });
    }
    voices
}

pub fn list_voices(config: &Value, engine: Option<&str>) -> Vec<Voice> {
    let mut voices: Vec<Voice> = Vec::new();
    if let Some(aliases) = config.get("voices").and_then(|v| v.as_object()) {
        for (alias, value) in aliases {
            let spec = normalize_spec(value);
            voices.push(Voice {
                engine: spec.engine.clone().unwrap_or_else(|| "alias".into()),
                name: alias.clone(),
                alias: true,
                target: spec.model.clone().or(spec.voice.clone()).unwrap_or_else(|| value.compact()),
                language: spec.language.clone().unwrap_or_default(),
                quality: "alias".into(),
                ..Default::default()
            });
        }
    }
    voices.extend(discover_kokoro(config));
    voices.extend(discover_piper(config));
    voices.extend(discover_espeak(config));
    if let Some(engine) = engine {
        if engine != "alias" {
            voices.retain(|v| v.engine == engine || (engine == "native" && v.engine == "piper"));
        }
    }
    let order = |e: &str| match e {
        "kokoro" => 0,
        "piper" => 1,
        "espeak" => 2,
        _ => 3,
    };
    voices.sort_by(|a, b| {
        if a.alias != b.alias {
            return if a.alias { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
        }
        let ea = order(&a.engine);
        let eb = order(&b.engine);
        if ea != eb {
            return ea.cmp(&eb);
        }
        a.name.cmp(&b.name)
    });
    voices
}

#[derive(Default, Clone)]
struct Spec {
    engine: Option<String>,
    model: Option<String>,
    voice: Option<String>,
    name: Option<String>,
    path: Option<String>,
    language: Option<String>,
    rate: Option<f64>,
    pitch: Option<f64>,
    volume: Option<f64>,
    preset: Option<String>,
}

fn normalize_spec(spec: &Value) -> Spec {
    if let Some(s) = spec.as_str() {
        if let Some(v) = s.strip_prefix("espeak:") {
            return Spec {
                engine: Some("espeak".into()),
                voice: Some(v.into()),
                ..Default::default()
            };
        }
        if let Some(v) = s.strip_prefix("piper:") {
            return Spec {
                engine: Some("piper".into()),
                model: Some(v.into()),
                ..Default::default()
            };
        }
        return Spec {
            model: Some(s.to_string()),
            ..Default::default()
        };
    }
    let obj = spec.as_object();
    let getstr = |k: &str| obj.and_then(|o| o.get(k)).and_then(|v| v.as_str()).map(|s| s.to_string());
    let getnum = |k: &str| obj.and_then(|o| o.get(k)).and_then(|v| v.as_f64());
    Spec {
        engine: getstr("engine"),
        model: getstr("model"),
        voice: getstr("voice"),
        name: getstr("name"),
        path: getstr("path"),
        language: getstr("language"),
        rate: getnum("rate"),
        pitch: getnum("pitch"),
        volume: getnum("volume"),
        preset: getstr("preset"),
    }
}

fn piper_voice_from_path(p: &Path, extra: &Spec) -> Result<Voice> {
    let base = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let json_file = PathBuf::from(format!("{}.json", p.to_string_lossy()));
    let Some(meta) = read_json_lenient(&json_file) else {
        return fail(
            "E_NOT_FOUND",
            format!("piper model config not found: {}", json_file.display()),
            "keep the .onnx.json file next to the model",
        );
    };
    let mut voice = Voice {
        engine: "piper".into(),
        name: base.clone(),
        path: Some(p.to_path_buf()),
        config_path: Some(json_file),
        sample_rate: meta
            .get("audio")
            .and_then(|v| v.get("sample_rate"))
            .and_then(|v| v.as_f64())
            .unwrap_or(22050.0),
        language: meta
            .get("language")
            .and_then(|v| v.get("code"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| base.split('-').next().unwrap_or("").to_string()),
        quality: meta
            .get("audio")
            .and_then(|v| v.get("quality"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".into()),
        ..Default::default()
    };
    apply_overrides(&mut voice, extra);
    Ok(voice)
}

fn apply_overrides(voice: &mut Voice, spec: &Spec) {
    if spec.rate.is_some() {
        voice.rate = spec.rate;
    }
    if spec.pitch.is_some() {
        voice.pitch = spec.pitch;
    }
    if spec.volume.is_some() {
        voice.volume = spec.volume;
    }
    if spec.preset.is_some() {
        voice.preset = spec.preset.clone();
    }
    if let Some(engine) = &spec.engine {
        voice.engine = engine.clone();
    }
    if let Some(model) = &spec.model {
        voice.model = Some(model.clone());
    }
    if let Some(name) = &spec.voice {
        voice.name = name.clone();
    }
    if let Some(lang) = &spec.language {
        voice.language = lang.clone();
    }
}

fn is_kokoro_voice_name(name: &str) -> bool {
    let mut parts = name.splitn(2, '_');
    let prefix = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("");
    matches!(
        prefix,
        "af" | "am" | "bf" | "bm" | "ef" | "em" | "ff" | "hf" | "hm" | "if" | "im" | "jf" | "jm" | "pf" | "pm" | "zf" | "zm"
    ) && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_alphanumeric())
}

fn infer_engine(name: Option<&str>, piper: &[Voice], espeak: &[Voice], kokoro: &[Voice]) -> String {
    let Some(name) = name else {
        return if !kokoro.is_empty() {
            "kokoro".into()
        } else if !piper.is_empty() {
            "piper".into()
        } else {
            "espeak".into()
        };
    };
    if kokoro.iter().any(|v| v.name == name) {
        return "kokoro".into();
    }
    if piper.iter().any(|v| v.name == name) {
        return "piper".into();
    }
    if espeak.iter().any(|v| v.name == name) {
        return "espeak".into();
    }
    if name.len() == 2 && name.chars().all(|c| c.is_ascii_alphabetic())
        || (name.len() >= 5 && name.chars().nth(2) == Some('-'))
    {
        return "espeak".into();
    }
    if !piper.is_empty() {
        "piper".into()
    } else if !kokoro.is_empty() {
        "kokoro".into()
    } else {
        "espeak".into()
    }
}

pub fn resolve_voice(spec: Option<&Value>, config: &Value) -> Result<Voice> {
    let piper = discover_piper(config);
    let kokoro = discover_kokoro(config);
    let espeak = discover_espeak(config);
    let wanted = spec
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| config.get("voice").filter(|v| !v.is_null()).cloned());

    let Some(wanted) = wanted else {
        if !kokoro.is_empty() {
            let preferred_name = config
                .get("kokoro")
                .and_then(|v| v.get("voice"))
                .and_then(|v| v.as_str())
                .unwrap_or("am_michael");
            return Ok(kokoro
                .iter()
                .find(|v| v.name == preferred_name)
                .cloned()
                .unwrap_or_else(|| kokoro[0].clone()));
        }
        if !piper.is_empty() {
            return Ok(piper[0].clone());
        }
        if !espeak.is_empty() {
            let name = config
                .get("espeak")
                .and_then(|v| v.get("voice"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| espeak.iter().find(|v| v.name == "en").map(|v| v.name.clone()))
                .unwrap_or_else(|| espeak[0].name.clone());
            return Ok(Voice {
                engine: "espeak".into(),
                name: name.clone(),
                language: name,
                sample_rate: 22050.0,
                ..Default::default()
            });
        }
        return fail(
            "E_NO_VOICE",
            "no voices are installed",
            "install a piper voice: logic-audio voices --install en_US-lessac-medium",
        );
    };

    if wanted.is_object() {
        let s = normalize_spec(&wanted);
        if let Some(path) = &s.path {
            let p = expand_home(path);
            if !file_exists(&p) {
                return fail("E_NOT_FOUND", format!("voice model not found: {}", p.display()), "");
            }
            return piper_voice_from_path(&p, &s);
        }
        let engine = s
            .engine
            .clone()
            .unwrap_or_else(|| infer_engine(s.model.as_deref().or(s.voice.as_deref()).or(s.name.as_deref()), &piper, &espeak, &kokoro));
        if engine == "kokoro" {
            let wanted_name = s.model.clone().or(s.name.clone()).or(s.voice.clone());
            let found = wanted_name
                .as_ref()
                .and_then(|w| kokoro.iter().find(|v| &v.name == w))
                .cloned()
                .or_else(|| if wanted_name.is_none() { kokoro.first().cloned() } else { None });
            let Some(mut voice) = found else {
                return fail(
                    "E_NO_VOICE",
                    format!("Kokoro voice \"{}\" is not installed", wanted_name.unwrap_or_default()),
                    "run: logic-audio voices --install kokoro",
                );
            };
            apply_overrides(&mut voice, &s);
            return Ok(voice);
        }
        if engine == "piper" || engine == "native" {
            let wanted_name = s.model.clone().or(s.name.clone()).or(s.voice.clone());
            let found = wanted_name
                .as_ref()
                .and_then(|w| piper.iter().find(|v| &v.name == w || v.path.as_ref().map(|p| p.to_string_lossy().as_ref() == w).unwrap_or(false)))
                .cloned()
                .or_else(|| if wanted_name.is_none() { piper.first().cloned() } else { None });
            let Some(mut voice) = found else {
                return fail(
                    "E_NO_VOICE",
                    format!("piper voice \"{}\" is not installed", wanted_name.unwrap_or_default()),
                    "run: logic-audio voices --install <name>",
                );
            };
            apply_overrides(&mut voice, &s);
            return Ok(voice);
        }
        if engine == "espeak" {
            let name = s
                .voice
                .clone()
                .or(s.name.clone())
                .or_else(|| config.get("espeak").and_then(|v| v.get("voice")).and_then(|v| v.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| "en-us".into());
            let mut voice = Voice {
                engine: "espeak".into(),
                name: name.clone(),
                language: name,
                sample_rate: 22050.0,
                ..Default::default()
            };
            apply_overrides(&mut voice, &s);
            return Ok(voice);
        }
        return fail("E_USAGE", format!("cannot resolve voice object: {}", wanted.compact()), "");
    }

    let text = wanted.as_str().unwrap_or("").to_string();
    if let Some(alias) = config.get("voices").and_then(|v| v.get(&text)) {
        return resolve_voice(Some(alias), config);
    }
    if is_kokoro_voice_name(&text) && !kokoro.iter().any(|v| v.name == text) {
        if kokoro.is_empty() {
            return fail(
                "E_NO_VOICE",
                format!("Kokoro voice \"{text}\" needs the Kokoro-82M model"),
                "run: logic-audio voices --install kokoro",
            );
        }
        return fail(
            "E_NO_VOICE",
            format!("Kokoro voice \"{text}\" is not installed"),
            format!("run: logic-audio voices --install kokoro:{text}"),
        );
    }
    if let Some(name) = text.strip_prefix("piper:") {
        let found = piper.iter().find(|v| v.name == name).cloned();
        return found.ok_or_else(|| {
            crate::util::LogicError::new(
                "E_NO_VOICE",
                format!("piper voice \"{name}\" is not installed"),
                format!("run: logic-audio voices --install {name}"),
            )
        });
    }
    if let Some(name) = text.strip_prefix("kokoro:") {
        let found = kokoro
            .iter()
            .find(|v| v.name == name)
            .cloned()
            .or_else(|| if name.is_empty() { kokoro.first().cloned() } else { None });
        return found.ok_or_else(|| {
            crate::util::LogicError::new(
                "E_NO_VOICE",
                format!("Kokoro voice \"{name}\" is not installed"),
                "run: logic-audio voices --install kokoro",
            )
        });
    }
    if text == "kokoro" {
        if kokoro.is_empty() {
            return fail("E_NO_VOICE", "Kokoro is not installed", "run: logic-audio voices --install kokoro");
        }
        let preferred_name = config
            .get("kokoro")
            .and_then(|v| v.get("voice"))
            .and_then(|v| v.as_str())
            .unwrap_or("am_michael");
        return Ok(kokoro
            .iter()
            .find(|v| v.name == preferred_name)
            .cloned()
            .unwrap_or_else(|| kokoro[0].clone()));
    }
    if let Some(name) = text.strip_prefix("espeak:") {
        return Ok(Voice {
            engine: "espeak".into(),
            name: name.into(),
            language: name.into(),
            sample_rate: 22050.0,
            ..Default::default()
        });
    }
    if let Some(name) = text.strip_prefix("openai:") {
        return Ok(Voice { engine: "openai".into(), name: name.into(), provider: Some("openai".into()), ..Default::default() });
    }
    if let Some(name) = text.strip_prefix("elevenlabs:") {
        return Ok(Voice { engine: "elevenlabs".into(), name: name.into(), provider: Some("elevenlabs".into()), ..Default::default() });
    }
    if let Some(name) = text.strip_prefix("http:") {
        return Ok(Voice { engine: "http".into(), name: name.into(), provider: Some("openai".into()), ..Default::default() });
    }
    if text.ends_with(".onnx") || text.contains('/') {
        let p = expand_home(&text);
        if file_exists(&p) {
            return piper_voice_from_path(&p, &Spec::default());
        }
    }
    if let Some(v) = kokoro.iter().find(|v| v.name == text) {
        return Ok(v.clone());
    }
    if let Some(v) = piper.iter().find(|v| v.name == text) {
        return Ok(v.clone());
    }
    if let Some(v) = espeak.iter().find(|v| v.name.to_lowercase() == text.to_lowercase() || v.file.to_lowercase() == text.to_lowercase()) {
        return Ok(Voice {
            engine: "espeak".into(),
            name: v.name.clone(),
            language: v.name.clone(),
            sample_rate: 22050.0,
            ..Default::default()
        });
    }
    if ["openai", "elevenlabs", "http"].contains(&text.as_str()) {
        return Ok(Voice { engine: text.clone(), name: String::new(), ..Default::default() });
    }
    if (text.len() == 2 && text.chars().all(|c| c.is_ascii_alphabetic()))
        || (text.len() >= 5 && text.chars().nth(2) == Some('-'))
    {
        return Ok(Voice {
            engine: "espeak".into(),
            name: text.to_lowercase(),
            language: text.to_lowercase(),
            sample_rate: 22050.0,
            ..Default::default()
        });
    }
    let mut names: Vec<String> = kokoro.iter().map(|v| v.name.clone()).collect();
    names.extend(piper.iter().map(|v| v.name.clone()));
    names.extend(espeak.iter().map(|v| v.name.clone()));
    let near = nearest(&text, &names);
    fail(
        "E_NO_VOICE",
        format!(
            "voice \"{text}\" is not installed{}",
            near.as_ref().map(|n| format!(", did you mean \"{n}\"?")).unwrap_or_default()
        ),
        format!("run: logic-audio voices    (or: logic-audio voices --install {text})"),
    )
}

pub fn default_install_dir(config: &Value) -> PathBuf {
    let dirs = voice_dirs(config);
    if let Some(d) = dirs.first() {
        return d.clone();
    }
    if let Some(d) = config
        .get("voiceDirs")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
    {
        return expand_home(d);
    }
    home_dir().join("voices")
}

pub fn voice_url(name: &str) -> Option<String> {
    let parts: Vec<&str> = name.split('-').collect();
    if parts.len() < 3 {
        return None;
    }
    let locale = parts[0];
    let speaker = parts[1];
    let quality = parts.last()?;
    let lang = locale.split('_').next()?;
    Some(format!(
        "https://huggingface.co/rhasspy/piper-voices/resolve/main/{lang}/{locale}/{speaker}/{quality}/{name}.onnx?download=true"
    ))
}

pub fn download(url: &str, dest: &Path, attempts: u32) -> Result<Value> {
    if file_exists(dest) {
        return Ok(json::o(vec![
            ("bytes", json::n(fs::metadata(dest).map(|m| m.len()).unwrap_or(0) as f64)),
            ("sha256", Value::Null),
            ("verified", Value::Null),
            ("skipped", json::b(true)),
        ]));
    }
    if let Some(parent) = dest.parent() {
        ensure_dir(parent)?;
    }
    let part = PathBuf::from(format!("{}.part", dest.to_string_lossy()));
    let meta_file = PathBuf::from(format!("{}.json", part.to_string_lossy()));
    let lock_file = PathBuf::from(format!("{}.lock", dest.to_string_lossy()));
    let mut lock = fs::OpenOptions::new().write(true).create_new(true).open(&lock_file);
    if lock.is_err() {
        if let Ok(text) = fs::read_to_string(&lock_file) {
            if let Ok(data) = json::parse(&text) {
                if let Some(pid) = data.get("pid").and_then(|v| v.as_i64()) {
                    if pid > 0 && crate::util::pid_alive(pid as u32) {
                        return fail(
                            "E_BUSY",
                            format!("download target is already in use by pid {pid}: {}", dest.display()),
                            "wait for it to finish",
                        );
                    }
                }
            }
        }
        crate::util::safe_unlink(&lock_file);
        lock = fs::OpenOptions::new().write(true).create_new(true).open(&lock_file);
    }
    let lock_ok = lock.is_ok();
    if lock_ok {
        if let Ok(mut f) = fs::OpenOptions::new().write(true).truncate(true).open(&lock_file) {
            use std::io::Write;
            let _ = writeln!(f, "{}", json::o(vec![("pid", json::n(std::process::id() as f64))]).compact());
        }
    }

    let result = (|| -> Result<Value> {
        // Metadata from an earlier attempt.
        let mut meta = read_json_lenient(&meta_file).unwrap_or_else(|| json::o(vec![]));
        let mut have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if meta.get("url").and_then(|v| v.as_str()) != Some(url) {
            have = 0;
            crate::util::safe_unlink(&part);
            meta = json::o(vec![("url", json::s(url))]);
        }
        let mut last_err: Option<crate::util::LogicError> = None;
        for attempt in 0..attempts.max(1) {
            match download_attempt(url, dest, &part, &mut meta, have, &meta_file) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    if e.message.contains("404") || e.message.to_lowercase().contains("not found") {
                        last_err = Some(e);
                        break;
                    }
                    last_err = Some(e);
                    if attempt + 1 < attempts.max(1) {
                        std::thread::sleep(std::time::Duration::from_millis(1000 * (attempt as u64 + 1)));
                    }
                }
            }
            have = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        }
        Err(last_err.unwrap_or_else(|| crate::util::LogicError::new("E_NETWORK", format!("cannot download {url}"), "")))
    })();
    if lock_ok {
        crate::util::safe_unlink(&lock_file);
    }
    result
}

fn download_attempt(
    url: &str,
    dest: &Path,
    part: &Path,
    meta: &mut Value,
    have: u64,
    meta_file: &Path,
) -> Result<Value> {
    let mut head = Command::new("curl");
    head.args(["-sIL", "--max-time", "60", url]);
    let out = head.output().map_err(|e| crate::util::LogicError::new("E_NETWORK", format!("cannot run curl: {e}"), "install curl"))?;
    let headers = String::from_utf8_lossy(&out.stdout);
    let mut total: Option<u64> = None;
    let mut etag: Option<String> = None;
    let mut status: Option<(u32, String)> = None;
    for line in headers.lines() {
        let low = line.to_lowercase();
        if low.starts_with("http/") {
            // Track the final response after redirects: "HTTP/2 404" or
            // "HTTP/1.1 404 Not Found".
            let mut parts = line.splitn(3, ' ');
            let _version = parts.next();
            if let Some(code) = parts.next().and_then(|v| v.parse::<u32>().ok()) {
                let reason = parts.next().unwrap_or("").trim().to_string();
                status = Some((code, reason));
            }
        } else if low.starts_with("content-length:") {
            total = line.split(':').nth(1).and_then(|v| v.trim().parse().ok());
        } else if low.starts_with("etag:") || low.starts_with("x-linked-etag:") {
            let v = line.split(':').skip(1).collect::<Vec<_>>().join(":");
            let v = v.trim().trim_start_matches("W/").trim_matches('"').to_lowercase();
            if v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit()) {
                etag = Some(v);
            }
        }
    }
    if let Some((code, reason)) = &status {
        if *code >= 400 {
            return fail(
                "E_NETWORK",
                format!("download failed ({} {}): {url}", code, reason),
                if *code == 404 {
                    "check the voice id with: logic-audio voices --catalog".to_string()
                } else {
                    String::new()
                },
            );
        }
    }
    if let Some(t) = total {
        meta.set("total", json::n(t as f64));
    }
    if let Some(e) = &etag {
        meta.set("sha256", json::s(e));
    }
    let _ = atomic_write(meta_file, meta.pretty().as_bytes());

    let mut attempt_have = have;
    let mut args = vec!["-L".to_string(), "--fail".to_string(), "--silent".to_string(), "--show-error".to_string(), "--max-time".to_string(), "900".to_string()];
    if attempt_have > 0 {
        args.push("--continue-at".into());
        args.push("-".into());
    }
    args.push("--output".into());
    args.push(part.to_string_lossy().to_string());
    args.push(url.to_string());
    let out = Command::new("curl")
        .args(&args)
        .output()
        .map_err(|e| crate::util::LogicError::new("E_NETWORK", format!("cannot download {url}"), e.to_string()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).to_lowercase();
        // Server ignored Range: restart cleanly.
        if attempt_have > 0 && (stderr.contains("range") || stderr.contains("416")) {
            crate::util::safe_unlink(part);
            meta.remove("total");
            attempt_have = 0;
            let out = Command::new("curl")
                .args(["-L", "--fail", "--silent", "--show-error", "--max-time", "900", "--output"])
                .arg(part)
                .arg(url)
                .output()
                .map_err(|e| crate::util::LogicError::new("E_NETWORK", format!("cannot download {url}"), e.to_string()))?;
            if !out.status.success() {
                return fail(
                    "E_NETWORK",
                    format!("download failed ({}): {url}", out.status.code().unwrap_or(-1)),
                    String::from_utf8_lossy(&out.stderr).to_string(),
                );
            }
        } else {
            return fail(
                "E_NETWORK",
                format!("download failed ({}): {url}", out.status.code().unwrap_or(-1)),
                if stderr.contains("404") {
                    "check the voice id with: logic-audio voices --catalog".into()
                } else {
                    String::from_utf8_lossy(&out.stderr).to_string()
                },
            );
        }
    }
    let size = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if let Some(t) = meta.get("total").and_then(|v| v.as_i64()) {
        if t > 0 && size != t as u64 {
            return fail(
                "E_NETWORK",
                format!("incomplete download: {url} ({size} of {t} bytes)"),
                "run the command again to resume",
            );
        }
    }
    let sha = hash_file(part)?;
    if let Some(expected) = meta.get("sha256").and_then(|v| v.as_str()) {
        if !expected.is_empty() && expected != sha {
            crate::util::safe_unlink(part);
            crate::util::safe_unlink(meta_file);
            return fail(
                "E_NETWORK",
                format!("checksum mismatch for {}", dest.display()),
                format!("expected sha256 {expected}, got {sha}"),
            );
        }
    }
    fs::rename(part, dest).map_err(|e| crate::util::io_err("rename failed", e))?;
    crate::util::safe_unlink(meta_file);
    Ok(json::o(vec![
        ("bytes", json::n(size as f64)),
        ("sha256", json::s(sha)),
        ("verified", if meta.get("sha256").and_then(|v| v.as_str()).is_some() { json::b(true) } else { Value::Null }),
        ("resumed", json::b(attempt_have > 0)),
    ]))
}

pub fn install_kokoro_voice(name: &str, config: &Value, dir: Option<&str>, force: bool) -> Result<Value> {
    let raw = name;
    let voice = if raw.contains(':') {
        raw.split(':').nth(1).unwrap_or("am_michael").to_string()
    } else if is_kokoro_voice_name(raw) {
        raw.to_string()
    } else {
        config
            .get("kokoro")
            .and_then(|v| v.get("voice"))
            .and_then(|v| v.as_str())
            .unwrap_or("am_michael")
            .to_string()
    };
    let root = PathBuf::from(dir.map(|d| expand_home(d).to_string_lossy().to_string()).unwrap_or_else(|| default_install_dir(config).to_string_lossy().to_string()));
    let target_dir = root.join("kokoro");
    ensure_dir(&target_dir)?;
    ensure_dir(target_dir.join("voices"))?;
    let model_name = config
        .get("kokoro")
        .and_then(|v| v.get("model"))
        .and_then(|v| v.as_str())
        .map(|m| Path::new(m).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())
        .filter(|m| {
            let low = m.to_lowercase();
            low.starts_with("model") && low.ends_with(".onnx")
        })
        .unwrap_or_else(|| "model_q8f16.onnx".into());
    let targets = [
        (format!("{KOKORO_BASE}/onnx/{model_name}"), target_dir.join(&model_name)),
        (format!("{KOKORO_BASE}/tokenizer.json"), target_dir.join("tokenizer.json")),
        (format!("{KOKORO_BASE}/config.json"), target_dir.join("config.json")),
        (format!("{KOKORO_BASE}/voices/{voice}.bin"), target_dir.join("voices").join(format!("{voice}.bin"))),
    ];
    let mut files = Vec::new();
    let mut checksums = Vec::new();
    let mut skipped = true;
    for (url, dest) in targets {
        if file_exists(&dest) && !force {
            continue;
        }
        skipped = false;
        let info = download(&url, &dest, 4)?;
        files.push(json::s(dest.to_string_lossy().to_string()));
        checksums.push(info);
    }
    Ok(json::o(vec![
        ("name", json::s(&voice)),
        ("dir", json::s(target_dir.to_string_lossy().to_string())),
        ("files", json::a(vec![
            json::s(target_dir.join(&model_name).to_string_lossy().to_string()),
            json::s(target_dir.join("voices").join(format!("{voice}.bin")).to_string_lossy().to_string()),
        ])),
        ("checksums", json::a(checksums)),
        ("skipped", json::b(skipped)),
    ]))
}

pub fn install_voice(name: &str, config: &Value, dir: Option<&str>, force: bool) -> Result<Value> {
    if name == "kokoro" || name.starts_with("kokoro:") || is_kokoro_voice_name(name) {
        return install_kokoro_voice(name, config, dir, force);
    }
    let target_dir = PathBuf::from(dir.map(|d| expand_home(d).to_string_lossy().to_string()).unwrap_or_else(|| default_install_dir(config).to_string_lossy().to_string()));
    ensure_dir(&target_dir)?;
    let (onnx_url, base_name) = if name.starts_with("http://") || name.starts_with("https://") {
        let path = name.split('?').next().unwrap_or(name);
        let base = Path::new(path)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        (name.to_string(), base)
    } else {
        let Some(url) = voice_url(name) else {
            return fail(
                "E_USAGE",
                format!("voice name \"{name}\" is not a piper voice id"),
                "example: en_US-lessac-medium",
            );
        };
        (url, name.to_string())
    };
    let onnx_file = target_dir.join(format!("{base_name}.onnx"));
    let json_file = PathBuf::from(format!("{}.json", onnx_file.to_string_lossy()));
    if file_exists(&onnx_file) && file_exists(&json_file) && !force {
        return Ok(json::o(vec![
            ("name", json::s(&base_name)),
            ("dir", json::s(target_dir.to_string_lossy().to_string())),
            ("files", json::a(vec![
                json::s(onnx_file.to_string_lossy().to_string()),
                json::s(json_file.to_string_lossy().to_string()),
            ])),
            ("skipped", json::b(true)),
        ]));
    }
    let json_url = format!("{}.json?download=true", onnx_url.split('?').next().unwrap_or(&onnx_url));
    let mut checksums = Vec::new();
    checksums.push(download(&onnx_url, &onnx_file, 4)?);
    checksums.push(download(&json_url, &json_file, 4)?);
    Ok(json::o(vec![
        ("name", json::s(&base_name)),
        ("dir", json::s(target_dir.to_string_lossy().to_string())),
        ("files", json::a(vec![
            json::s(onnx_file.to_string_lossy().to_string()),
            json::s(json_file.to_string_lossy().to_string()),
        ])),
        ("checksums", json::a(checksums)),
        ("skipped", json::b(false)),
    ]))
}

pub fn voice_model_dirs() -> Vec<PathBuf> {
    vec![home_dir().join("voices"), home_dir().join(".local").join("share").join("piper")]
}

/// Validate that a voice JSON file exists and can be parsed (used by doctor).
pub fn voice_meta_ok(path: &Path) -> bool {
    read_json_lenient(path).is_some()
}

pub fn random_name(prefix: &str) -> String {
    format!("{prefix}-{}", random_hex(4))
}

pub fn sha256_text(text: &str) -> String {
    sha256(text.as_bytes())
}
