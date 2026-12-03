//! Performance and mastering presets.

use crate::json::Value;
use crate::util::{fail, nearest, Result};

#[derive(Clone, Debug)]
pub struct Preset {
    pub name: String,
    pub description: String,
    pub rate: f64,
    pub pitch: f64,
    pub volume: f64,
    pub gap: f64,
    pub paragraph_gap: f64,
    pub lufs: f64,
    pub presence: f64,
    pub bass: f64,
    pub comp: f64,
    pub deess: bool,
    pub room: String,
    pub lowpass: f64,
    pub custom: bool,
}

pub const PRESET_NAMES: &[&str] = &[
    "natural",
    "narration",
    "audiobook",
    "podcast",
    "news",
    "calm",
    "whisper",
    "excited",
    "sad",
    "angry",
    "warm",
    "announcer",
];

pub fn builtin(name: &str) -> Option<Preset> {
    let p = |name: &str,
             description: &str,
             rate: f64,
             pitch: f64,
             volume: f64,
             gap: f64,
             paragraph_gap: f64,
             lufs: f64,
             presence: f64,
             bass: f64,
             comp: f64,
             deess: bool,
             room: &str,
             lowpass: f64| Preset {
        name: name.to_string(),
        description: description.to_string(),
        rate,
        pitch,
        volume,
        gap,
        paragraph_gap,
        lufs,
        presence,
        bass,
        comp,
        deess,
        room: room.to_string(),
        lowpass,
        custom: false,
    };
    Some(match name {
        "natural" => p(
            "natural",
            "Clean, neutral speech. A good default for assistants.",
            1.0, 0.0, 0.0, 150.0, 450.0, -16.0, 1.0, 0.0, 0.35, true, "none", 0.0,
        ),
        "narration" => p(
            "narration",
            "Measured documentary narration with room to breathe.",
            0.94, -0.4, 0.0, 240.0, 700.0, -18.0, 1.2, 0.5, 0.4, true, "small", 0.0,
        ),
        "audiobook" => p(
            "audiobook",
            "Slow, warm, long-form reading. Chapters get extra air.",
            0.92, -0.5, 0.0, 300.0, 900.0, -18.0, 0.8, 1.0, 0.3, true, "small", 0.0,
        ),
        "podcast" => p(
            "podcast",
            "Punchy two-host sound, forward and consistent.",
            1.02, 0.0, 0.5, 160.0, 500.0, -16.0, 2.0, 0.5, 0.6, true, "none", 0.0,
        ),
        "news" => p(
            "news",
            "Crisp, brisk broadcast delivery.",
            1.07, 0.0, 0.5, 110.0, 380.0, -16.0, 2.2, 0.0, 0.6, true, "none", 0.0,
        ),
        "calm" => p(
            "calm",
            "Soft and unhurried, for meditation and sleep.",
            0.86, -1.0, -2.0, 340.0, 1000.0, -20.0, 0.4, 1.0, 0.15, false, "small", 12000.0,
        ),
        "whisper" => p(
            "whisper",
            "Close-mic whisper: airy, quiet, intimate.",
            0.9, -0.5, -6.0, 220.0, 600.0, -22.0, 1.8, -2.0, 0.2, false, "small", 9000.0,
        ),
        "excited" => p(
            "excited",
            "Upbeat, energetic delivery with shorter pauses.",
            1.1, 1.5, 1.0, 90.0, 300.0, -15.0, 3.0, 0.5, 0.65, true, "none", 0.0,
        ),
        "sad" => p(
            "sad",
            "Slow, low and reflective.",
            0.84, -2.0, -1.5, 360.0, 1100.0, -19.0, 0.2, 1.5, 0.2, false, "medium", 11000.0,
        ),
        "angry" => p(
            "angry",
            "Tense, loud and compressed.",
            1.05, 0.8, 2.0, 80.0, 260.0, -14.0, 3.5, 0.5, 0.85, true, "none", 0.0,
        ),
        "warm" => p(
            "warm",
            "Friendly, rounded and close.",
            0.97, -0.8, 0.0, 190.0, 520.0, -17.0, 0.7, 2.0, 0.35, true, "small", 0.0,
        ),
        "announcer" => p(
            "announcer",
            "Big, confident, stadium-ready voice.",
            1.0, -0.5, 1.0, 120.0, 400.0, -14.0, 3.0, 2.0, 0.8, true, "medium", 0.0,
        ),
        _ => return None,
    })
}

pub fn preset_names_with(config: &Value) -> Vec<String> {
    let mut list: Vec<String> = PRESET_NAMES.iter().map(|s| s.to_string()).collect();
    if let Some(obj) = config.get("presets").and_then(|v| v.as_object()) {
        for k in obj.keys() {
            if !list.contains(k) {
                list.push(k.clone());
            }
        }
    }
    list
}

pub fn get_preset(name: &str, config: &Value) -> Result<Preset> {
    let key = if name.is_empty() { "natural" } else { name }.to_lowercase();
    let custom = config
        .get("presets")
        .and_then(|v| v.get(&key))
        .filter(|v| v.is_object());
    if let Some(mut p) = builtin(&key) {
        if let Some(c) = custom {
            apply_custom(&mut p, c);
            p.custom = true;
        }
        return Ok(p);
    }
    if let Some(c) = custom {
        let mut p = builtin("natural").unwrap();
        p.name = key.clone();
        p.description = "Custom preset from config.".to_string();
        apply_custom(&mut p, c);
        p.custom = true;
        return Ok(p);
    }
    let names = preset_names_with(config);
    let near = nearest(&key, &names);
    let mut err = crate::util::LogicError::new(
        "E_USAGE",
        format!(
            "unknown preset \"{name}\"{}",
            near.as_ref().map(|n| format!(", did you mean \"{n}\"?")).unwrap_or_default()
        ),
        format!("presets: {}", names.join(", ")),
    );
    err.code = "E_USAGE".into();
    Err(err)
}

fn apply_custom(p: &mut Preset, c: &Value) {
    if let Some(v) = c.get("description").and_then(|v| v.as_str()) {
        if !v.is_empty() {
            p.description = v.to_string();
        }
    }
    if let Some(v) = c.get("rate").and_then(|v| v.as_f64()) {
        p.rate = v;
    }
    if let Some(v) = c.get("pitch").and_then(|v| v.as_f64()) {
        p.pitch = v;
    }
    if let Some(v) = c.get("volume").and_then(|v| v.as_f64()) {
        p.volume = v;
    }
    if let Some(v) = c.get("gap").and_then(|v| v.as_f64()) {
        p.gap = v;
    }
    if let Some(v) = c.get("paragraphGap").and_then(|v| v.as_f64()) {
        p.paragraph_gap = v;
    }
    if let Some(v) = c.get("lufs").and_then(|v| v.as_f64()) {
        p.lufs = v;
    }
    if let Some(v) = c.get("presence").and_then(|v| v.as_f64()) {
        p.presence = v;
    }
    if let Some(v) = c.get("bass").and_then(|v| v.as_f64()) {
        p.bass = v;
    }
    if let Some(v) = c.get("comp").and_then(|v| v.as_f64()) {
        p.comp = v;
    }
    if let Some(v) = c.get("deess").and_then(|v| v.as_bool()) {
        p.deess = v;
    }
    if let Some(v) = c.get("room").and_then(|v| v.as_str()) {
        p.room = v.to_string();
    }
    if let Some(v) = c.get("lowpass").and_then(|v| v.as_f64()) {
        p.lowpass = v;
    }
}

pub fn fail_unknown<T>(name: &str) -> Result<T> {
    fail("E_USAGE", format!("unknown preset \"{name}\""), "")
}
