//! Synthesis pipeline: plan, chunk cache, resume, mastering, segments.

use crate::audio::{
    concat_wavs, detect_silences, format_info, master, play_file, probe, process_chunk,
    write_silence, MasterOpts,
};
use crate::cache::Cache;
use crate::engines::{synthesize, SynthRequest};
use crate::json::{self, Value};
use crate::limits::{check_resources, enforce_output_size, Deadline, Limits};
use crate::markup::{looks_like_ssml, parse_markup, Block, Style};
use crate::presets::{get_preset, Preset};
use crate::state::Run;
use crate::text::{
    apply_lexicon, normalize_whitespace, split_long, split_sentences, strip_markdown,
    word_timings,
};
use crate::util::{
    clamp, ensure_dir, fail, file_size, random_hex, round_to, safe_rm, safe_unlink, sha256_parts,
    slugify, Result,
};
use crate::voices::{resolve_voice, Voice};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const INTERNAL_RATE: f64 = 44100.0;
const SYNTH_VERSION: i64 = 1;
const CLOUD_ENGINES: &[&str] = &["openai", "elevenlabs", "http"];

fn is_cloud(engine: &str) -> bool {
    CLOUD_ENGINES.contains(&engine)
}

/// NDJSON progress on stderr. One compact JSON object per line, so stdout
/// stays clean for `-o -` and for the final JSON envelope.
fn progress_event(opts: &Options, event: Value) {
    if !opts.progress_json {
        return;
    }
    let mut stderr = std::io::stderr();
    let _ = writeln!(stderr, "{}", event.compact());
    let _ = stderr.flush();
}

fn progress_done(opts: &Options, data: &Value, cached: bool) {
    progress_event(
        opts,
        json::o(vec![
            ("event", json::s("done")),
            ("output", data.get("output").cloned().unwrap_or(Value::Null)),
            ("duration", data.get("duration").cloned().unwrap_or(json::n(0))),
            ("bytes", data.get("bytes").cloned().unwrap_or(json::n(0))),
            ("chunks", data.get("chunkCount").cloned().unwrap_or(json::n(0))),
            ("cached", json::b(cached)),
        ]),
    );
}

#[derive(Clone, Debug)]
pub enum Item {
    Speech {
        text: String,
        style: Style,
        preset_name: String,
    },
    Pause {
        ms: f64,
        auto: bool,
        boundary: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub items: Vec<Item>,
    pub warnings: Vec<String>,
    pub mode: String,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub engine: Option<String>,
    pub voice: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub preset: Option<String>,
    pub rate: Option<f64>,
    pub pitch: Option<f64>,
    pub volume: Option<f64>,
    pub gap: Option<f64>,
    pub paragraph_gap: Option<f64>,
    pub format: String,
    pub sample_rate: Option<f64>,
    pub lufs: Option<f64>,
    pub true_peak: Option<f64>,
    pub room: Option<String>,
    pub presence: Option<f64>,
    pub bass: Option<f64>,
    pub comp: Option<f64>,
    pub highpass: Option<f64>,
    pub lowpass: Option<f64>,
    pub denoise: Option<bool>,
    pub deess: Option<bool>,
    pub normalize: bool,
    pub cache: bool,
    pub cache_dir: Option<String>,
    pub instructions: Option<String>,
    pub max_chunk_chars: Option<usize>,
    pub max_group_chars: Option<usize>,
    pub ssml: bool,
    pub clean: bool,
    pub words: bool,
    pub play: bool,
    pub wait: bool,
    pub keep_work: bool,
    pub silence_detect: bool,
    pub fade_in: f64,
    pub fade_out: f64,
    pub out: Option<String>,
    pub work_dir: Option<PathBuf>,
    pub dry_run: bool,
    pub json: bool,
    pub progress_json: bool,
    pub limits: Option<Limits>,
    pub deadline: Option<Deadline>,
    pub lexicon: Value,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            engine: None,
            voice: None,
            provider: None,
            model: None,
            preset: None,
            rate: None,
            pitch: None,
            volume: None,
            gap: None,
            paragraph_gap: None,
            format: "wav".into(),
            sample_rate: None,
            lufs: None,
            true_peak: None,
            room: None,
            presence: None,
            bass: None,
            comp: None,
            highpass: None,
            lowpass: None,
            denoise: None,
            deess: None,
            normalize: true,
            cache: true,
            cache_dir: None,
            instructions: None,
            max_chunk_chars: None,
            max_group_chars: None,
            ssml: false,
            clean: true,
            words: false,
            play: false,
            wait: false,
            keep_work: false,
            silence_detect: true,
            fade_in: 0.0,
            fade_out: 0.0,
            out: None,
            work_dir: None,
            dry_run: false,
            json: false,
            progress_json: false,
            limits: None,
            deadline: None,
            lexicon: json::o(vec![]),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Resolution {
    pub engine: String,
    pub explicit: bool,
    pub provider: Option<String>,
    pub voice: Voice,
}

fn cfg_str(config: &Value, key: &str) -> Option<String> {
    config.get(key).and_then(|v| v.as_str()).map(|s| s.to_string())
}

fn cfg_num(config: &Value, key: &str) -> Option<f64> {
    config.get(key).and_then(|v| v.as_f64())
}

/// Resolve the engine once. Cloud engines do not need a local voice model.
pub fn resolve_engine_voice(opts: &Options, config: &Value) -> Result<Resolution> {
    let explicit = opts
        .engine
        .clone()
        .filter(|e| !e.is_empty() && e != "auto");
    let configured = cfg_str(config, "engine").filter(|e| e != "auto");
    let provider_hint = opts
        .provider
        .clone()
        .filter(|p| is_cloud(p));
    let hint = explicit
        .clone()
        .or(provider_hint)
        .or(configured.clone());

    if let Some(hint) = hint.as_ref().filter(|h| is_cloud(h.as_str())) {
        let provider = opts.provider.clone().or_else(|| {
            if hint == "http" {
                let providers = config.get("providers");
                if providers
                    .and_then(|p| p.get("openai"))
                    .map(|v| !v.is_null())
                    .unwrap_or(false)
                {
                    Some("openai".into())
                } else {
                    providers
                        .and_then(|p| p.as_object())
                        .and_then(|m| m.keys().next().cloned())
                }
            } else {
                Some(hint.to_string())
            }
        });
        let name = opts
            .voice
            .clone()
            .or_else(|| if configured.is_some() { cfg_str(config, "voice") } else { None })
            .unwrap_or_default();
        return Ok(Resolution {
            engine: hint.to_string(),
            explicit: explicit.is_some(),
            provider: provider.clone(),
            voice: Voice {
                engine: hint.to_string(),
                provider,
                name,
                model: opts.model.clone(),
                ..Default::default()
            },
        });
    }

    let spec = opts
        .voice
        .clone()
        .map(Value::from)
        .or_else(|| config.get("voice").filter(|v| !v.is_null()).cloned());
    let mut voice = resolve_voice(spec.as_ref(), config)?;
    if is_cloud(&voice.engine) {
        return Ok(Resolution {
            engine: voice.engine.clone(),
            explicit: explicit.is_some(),
            provider: voice.provider.clone().or_else(|| Some(voice.engine.clone())),
            voice,
        });
    }

    let mut engine = hint.clone().unwrap_or_else(|| voice.engine.clone());
    if engine == "auto" {
        engine = voice.engine.clone();
    }
    if engine == "native" {
        engine = "piper".into();
    }

    if engine != voice.engine {
        if engine == "piper" {
            voice = resolve_voice(Some(&Value::from("piper")), config)?;
        } else if engine == "kokoro" {
            voice = resolve_voice(Some(&Value::from("kokoro")), config)?;
        } else if engine == "espeak" {
            let name = if voice.engine == "espeak" {
                voice.name.clone()
            } else {
                config
                    .get("espeak")
                    .and_then(|v| v.get("voice"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("en-us")
                    .to_string()
            };
            voice = Voice {
                engine: "espeak".into(),
                name: name.clone(),
                language: name,
                sample_rate: 22050.0,
                ..Default::default()
            };
        }
    }
    Ok(Resolution {
        engine,
        explicit: explicit.is_some(),
        provider: None,
        voice,
    })
}

pub fn build_plan(
    text: &str,
    opts: &Options,
    config: &Value,
    base_preset_name: &str,
) -> Result<Plan> {
    let ssml = opts.ssml || looks_like_ssml(text);
    let source = if !ssml && opts.clean {
        strip_markdown(text)
    } else {
        text.to_string()
    };
    let parsed = parse_markup(&source, ssml)?;
    let mut plan = plan_from_blocks(&parsed.blocks, opts, config, base_preset_name)?;
    let mut warnings = parsed.warnings;
    warnings.extend(plan.warnings);
    plan.warnings = warnings;
    plan.mode = if ssml { "ssml".into() } else { "markup".into() };
    Ok(plan)
}

fn split_paragraphs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            if !current.trim().is_empty() {
                out.push(current.trim_end().to_string());
            }
            current.clear();
        } else {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line);
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim_end().to_string());
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[derive(Clone)]
enum Boundary {
    Sentence,
    Paragraph,
}

impl Boundary {
    fn as_str(&self) -> &'static str {
        match self {
            Boundary::Sentence => "sentence",
            Boundary::Paragraph => "paragraph",
        }
    }
}

pub fn plan_from_blocks(
    blocks: &[Block],
    opts: &Options,
    config: &Value,
    base_preset_name: &str,
) -> Result<Plan> {
    let mut warnings: Vec<String> = Vec::new();

    enum Seq {
        Speech {
            text: String,
            style: Style,
            preset_name: String,
        },
        Pause(f64),
        Paragraph,
        Sentence,
    }

    let max_chunk = opts
        .max_chunk_chars
        .unwrap_or_else(|| cfg_num(config, "maxChunkChars").unwrap_or(320.0) as usize)
        .max(1);

    let mut seq: Vec<Seq> = Vec::new();
    for block in blocks {
        match block {
            Block::Text { text, style } => {
                let paragraphs = split_paragraphs(text);
                for (pi, para) in paragraphs.iter().enumerate() {
                    if pi > 0 {
                        seq.push(Seq::Paragraph);
                    }
                    let mut sentences: Vec<String> = Vec::new();
                    for s in split_sentences(para) {
                        sentences.extend(split_long(&s, max_chunk));
                    }
                    for (si, sentence) in sentences.iter().enumerate() {
                        if si > 0 {
                            seq.push(Seq::Sentence);
                        }
                        seq.push(Seq::Speech {
                            text: sentence.clone(),
                            style: style.clone(),
                            preset_name: style
                                .preset
                                .clone()
                                .unwrap_or_else(|| base_preset_name.to_string()),
                        });
                    }
                }
            }
            Block::Pause { ms } => seq.push(Seq::Pause(*ms)),
            Block::Paragraph => seq.push(Seq::Paragraph),
        }
    }

    // A style change can leave punctuation in its own block ("[/rate]."). Keep
    // it attached to the sentence it belongs to.
    let mut compact: Vec<Seq> = Vec::new();
    for node in seq {
        if let Seq::Speech { text, .. } = &node {
            if !text.chars().any(|c| c.is_alphanumeric()) {
                if let Some(Seq::Speech { text: prev, .. }) =
                    compact.iter_mut().rev().find(|n| matches!(n, Seq::Speech { .. }))
                {
                    prev.push_str(text);
                    continue;
                }
            }
        }
        compact.push(node);
    }

    // Resolve named presets now so a typo fails before any synthesis.
    for node in &compact {
        if let Seq::Speech { preset_name, .. } = node {
            get_preset(preset_name, config)?;
        }
    }

    let mut items: Vec<Item> = Vec::new();
    let mut boundary: Option<Boundary> = None;

    fn add_pause(items: &mut Vec<Item>, ms: f64, auto: bool, kind: Option<&Boundary>) {
        if ms <= 0.0 {
            return;
        }
        if let Some(Item::Pause {
            ms: last_ms,
            auto: last_auto,
            boundary: last_boundary,
        }) = items.last_mut()
        {
            if !auto && *last_auto {
                *last_ms = ms;
                *last_auto = false;
                *last_boundary = None;
            } else if auto && *last_auto {
                *last_ms = last_ms.max(ms);
                if let Some(kind) = kind {
                    if kind.as_str() == "paragraph" {
                        *last_boundary = Some("paragraph".into());
                    }
                }
            } else if !auto && !*last_auto {
                *last_ms += ms;
            }
        } else {
            items.push(Item::Pause {
                ms,
                auto,
                boundary: kind.map(|k| k.as_str().to_string()),
            });
        }
    }

    for node in compact {
        match node {
            Seq::Sentence => {
                if !matches!(boundary, Some(Boundary::Paragraph)) {
                    boundary = Some(Boundary::Sentence);
                }
            }
            Seq::Paragraph => boundary = Some(Boundary::Paragraph),
            Seq::Pause(ms) => {
                boundary = None;
                add_pause(&mut items, ms, false, None);
            }
            Seq::Speech {
                text,
                style,
                preset_name,
            } => {
                if !items.is_empty() {
                    let prev_preset = items.iter().rev().find_map(|it| match it {
                        Item::Speech { preset_name, .. } => Some(preset_name.clone()),
                        _ => None,
                    });
                    if let (Some(b), Some(prev)) = (&boundary, prev_preset) {
                        let preset = get_preset(&prev, config)?;
                        let gap = match b {
                            Boundary::Paragraph => opts
                                .paragraph_gap
                                .or_else(|| cfg_num(config, "paragraphGap"))
                                .unwrap_or(preset.paragraph_gap),
                            Boundary::Sentence => opts
                                .gap
                                .or_else(|| cfg_num(config, "gap"))
                                .unwrap_or(preset.gap),
                        };
                        add_pause(&mut items, gap, true, Some(b));
                    }
                }
                boundary = None;
                items.push(Item::Speech {
                    text,
                    style,
                    preset_name,
                });
            }
        }
    }

    if !items.iter().any(|it| matches!(it, Item::Speech { .. })) {
        return fail(
            "E_NO_TEXT",
            "no speakable text found",
            "pass some text, a file, or stdin",
        );
    }

    let _ = &mut warnings;
    Ok(Plan {
        items,
        warnings,
        mode: "markup".into(),
    })
}

fn fixed(value: f64, places: usize) -> String {
    format!("{:.*}", places, value)
}

fn provider_cache_spec(config: &Value, provider_name: Option<&str>) -> String {
    let Some(name) = provider_name else {
        return String::new();
    };
    let Some(mut p) = config.get("providers").and_then(|v| v.get(name)).cloned() else {
        return String::new();
    };
    p.remove("apiKey");
    if p.is_object() {
        p.compact()
    } else {
        String::new()
    }
}

struct Group {
    text: String,
    chars: usize,
    sentences: Vec<(usize, String)>,
    voice: Voice,
    engine: String,
    provider_name: Option<String>,
    preset_name: String,
    rate: f64,
    pitch: f64,
    volume: f64,
    lowpass: f64,
    key: String,
    signature: String,
}

fn base_value(
    explicit: Option<f64>,
    voice_value: Option<f64>,
    config: &Value,
    key: &str,
    preset_value: f64,
) -> f64 {
    explicit
        .or(voice_value)
        .or_else(|| cfg_num(config, key))
        .unwrap_or(preset_value)
}

struct Grouping<'a> {
    opts: &'a Options,
    config: &'a Value,
    resolution: &'a Resolution,
    lexicon: &'a Value,
    max_group: usize,
    groups: Vec<Group>,
    nodes: Vec<PlanNode>,
    current: Option<Group>,
    pending_gap: f64,
    next_id: usize,
}

#[derive(Clone)]
enum PlanNode {
    Speech(usize),
    Pause {
        ms: f64,
        auto: bool,
        boundary: Option<String>,
    },
}

impl<'a> Grouping<'a> {
    fn flush(&mut self) {
        let Some(mut group) = self.current.take() else {
            return;
        };
        let espeak_spec = if group.engine == "espeak" {
            json::o(vec![
                (
                    "wpm",
                    self.config
                        .get("espeak")
                        .and_then(|v| v.get("rateWpm"))
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "p",
                    self.config
                        .get("espeak")
                        .and_then(|v| v.get("pitch"))
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "a",
                    self.config
                        .get("espeak")
                        .and_then(|v| v.get("amplitude"))
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                ("v", json::s(&group.voice.name)),
            ])
            .compact()
        } else {
            String::new()
        };
        let provider_spec = if is_cloud(&group.engine) {
            provider_cache_spec(self.config, group.provider_name.as_deref())
        } else {
            String::new()
        };
        let key_parts = vec![
            "v2".to_string(),
            group.engine.clone(),
            group.voice.key(),
            group.text.clone(),
            fixed(group.rate, 5),
            fixed(group.pitch, 5),
            fixed(group.volume, 5),
            group.lowpass.to_string(),
            INTERNAL_RATE.to_string(),
            espeak_spec,
            provider_spec,
            self.opts.instructions.clone().unwrap_or_default(),
        ];
        group.key = sha256_parts(&key_parts);
        if std::env::var("LOGIC_AUDIO_DEBUG_KEY").is_ok() {
            eprintln!("RUSTKEY {:?}", key_parts);
        }
        self.nodes.push(PlanNode::Speech(self.groups.len()));
        self.groups.push(group);
    }

    fn start_group(&mut self, item_preset: &str, text: &str) -> Result<Group> {
        let preset = get_preset(item_preset, self.config)?;
        let mut voice = self.resolution.voice.clone();
        let mut engine = self.resolution.engine.clone();
        // style.voice is applied by the caller through `style` below.
        let base_rate = base_value(self.opts.rate, voice.rate, self.config, "rate", preset.rate);
        let base_pitch = base_value(
            self.opts.pitch,
            voice.pitch,
            self.config,
            "pitch",
            preset.pitch,
        );
        let base_volume = base_value(
            self.opts.volume,
            voice.volume,
            self.config,
            "volume",
            preset.volume,
        );
        if engine == "auto" || engine.is_empty() {
            engine = voice.engine.clone();
        }
        let _ = &mut voice;
        let preset_name = item_preset.to_string();
        let provider_name = voice
            .provider
            .clone()
            .or_else(|| self.opts.provider.clone())
            .or_else(|| if is_cloud(&engine) { Some(engine.clone()) } else { None });
        let rate = clamp(base_rate, 0.25, 4.0);
        let pitch = clamp(base_pitch, -12.0, 12.0);
        let volume = clamp(base_volume, -60.0, 12.0);
        let lowpass = preset.lowpass;
        let signature = json::a(vec![
            json::n(SYNTH_VERSION as f64),
            json::s(&engine),
            json::s(voice.key()),
            provider_name
                .as_ref()
                .map(|p| json::s(p))
                .unwrap_or(Value::Null),
            json::s(&preset_name),
            json::s(fixed(rate, 5)),
            json::s(fixed(pitch, 5)),
            json::s(fixed(volume, 5)),
            json::n(lowpass),
        ])
        .compact();
        Ok(Group {
            text: text.to_string(),
            chars: text.chars().count(),
            sentences: vec![(self.next_id + 1, text.to_string())],
            voice,
            engine,
            provider_name,
            preset_name,
            rate,
            pitch,
            volume,
            lowpass,
            key: String::new(),
            signature,
        })
    }
}

fn prepare_items(
    items: &[Item],
    opts: &Options,
    config: &Value,
    resolution: &Resolution,
    lexicon: &Value,
) -> Result<(Vec<Group>, Vec<PlanNode>)> {
    let max_group = opts
        .max_group_chars
        .unwrap_or_else(|| cfg_num(config, "maxGroupChars").unwrap_or(900.0) as usize);
    let mut g = Grouping {
        opts,
        config,
        resolution,
        lexicon,
        max_group,
        groups: Vec::new(),
        nodes: Vec::new(),
        current: None,
        pending_gap: 0.0,
        next_id: 0,
    };

    for item in items {
        if let Item::Pause { ms, auto, boundary } = item {
            if *auto && boundary.as_deref() == Some("sentence") && g.current.is_some() {
                g.pending_gap = g.pending_gap.max(*ms);
                continue;
            }
            g.flush();
            g.pending_gap = 0.0;
            g.nodes.push(PlanNode::Pause {
                ms: *ms,
                auto: *auto,
                boundary: boundary.clone(),
            });
            continue;
        }
        let Item::Speech {
            text: raw_text,
            style,
            preset_name,
        } = item
        else {
            continue;
        };
        let text = apply_lexicon(&normalize_whitespace(raw_text), lexicon);
        if text.trim().is_empty() {
            continue;
        }

        // A line can change voice through inline markup, so resolve the style
        // before deciding whether it joins the current group.
        let preset = get_preset(preset_name, config)?;
        let (style_voice, style_engine) = if let Some(spec) = &style.voice {
            let v = resolve_voice(Some(&Value::from(spec.as_str())), config)?;
            let e = v.engine.clone();
            (Some(v), Some(e))
        } else {
            (None, None)
        };

        if g.current.is_none() {
            let mut group = g.start_group(preset_name, &text)?;
            if let Some(v) = style_voice {
                group.engine = style_engine.clone().unwrap_or_else(|| v.engine.clone());
                group.voice = v;
            }
            let base_rate = base_value(
                opts.rate,
                group.voice.rate,
                config,
                "rate",
                preset.rate,
            );
            let base_pitch = base_value(
                opts.pitch,
                group.voice.pitch,
                config,
                "pitch",
                preset.pitch,
            );
            let base_volume = base_value(
                opts.volume,
                group.voice.volume,
                config,
                "volume",
                preset.volume,
            );
            group.rate = clamp(base_rate * style.rate, 0.25, 4.0);
            group.pitch = clamp(base_pitch + style.pitch, -12.0, 12.0);
            group.volume = clamp(base_volume + style.volume, -60.0, 12.0);
            group.provider_name = group
                .voice
                .provider
                .clone()
                .or_else(|| opts.provider.clone())
                .or_else(|| {
                    if is_cloud(&group.engine) {
                        Some(group.engine.clone())
                    } else {
                        None
                    }
                });
            group.signature = json::a(vec![
                json::n(SYNTH_VERSION as f64),
                json::s(&group.engine),
                json::s(group.voice.key()),
                group
                    .provider_name
                    .as_ref()
                    .map(|p| json::s(p))
                    .unwrap_or(Value::Null),
                json::s(&group.preset_name),
                json::s(fixed(group.rate, 5)),
                json::s(fixed(group.pitch, 5)),
                json::s(fixed(group.volume, 5)),
                json::n(group.lowpass),
            ])
            .compact();
            g.next_id += 1;
            g.current = Some(group);
            g.pending_gap = 0.0;
            continue;
        }

        let mut voice = g
            .current
            .as_ref()
            .map(|c| c.voice.clone())
            .unwrap_or_else(|| resolution.voice.clone());
        let mut engine = g
            .current
            .as_ref()
            .map(|c| c.engine.clone())
            .unwrap_or_else(|| resolution.engine.clone());
        if let Some(v) = style_voice {
            engine = style_engine.clone().unwrap_or_else(|| v.engine.clone());
            voice = v;
        }
        let base_rate = base_value(opts.rate, voice.rate, config, "rate", preset.rate);
        let base_pitch = base_value(opts.pitch, voice.pitch, config, "pitch", preset.pitch);
        let base_volume = base_value(opts.volume, voice.volume, config, "volume", preset.volume);
        let rate = clamp(base_rate * style.rate, 0.25, 4.0);
        let pitch = clamp(base_pitch + style.pitch, -12.0, 12.0);
        let volume = clamp(base_volume + style.volume, -60.0, 12.0);
        let lowpass = preset.lowpass;
        let provider_name = voice
            .provider
            .clone()
            .or_else(|| opts.provider.clone())
            .or_else(|| if is_cloud(&engine) { Some(engine.clone()) } else { None });
        let signature = json::a(vec![
            json::n(SYNTH_VERSION as f64),
            json::s(&engine),
            json::s(voice.key()),
            provider_name
                .as_ref()
                .map(|p| json::s(p))
                .unwrap_or(Value::Null),
            json::s(preset_name),
            json::s(fixed(rate, 5)),
            json::s(fixed(pitch, 5)),
            json::s(fixed(volume, 5)),
            json::n(lowpass),
        ])
        .compact();

        let join = g
            .current
            .as_ref()
            .map(|c| c.signature == signature && c.chars + text.chars().count() + 1 <= g.max_group)
            .unwrap_or(false);
        if join {
            if let Some(group) = g.current.as_mut() {
                group.text.push(' ');
                group.text.push_str(&text);
                group.chars += text.chars().count() + 1;
                g.next_id += 1;
                group.sentences.push((g.next_id, text));
                g.pending_gap = 0.0;
            }
        } else {
            g.flush();
            if g.pending_gap > 0.0 {
                let gap = g.pending_gap;
                g.nodes.push(PlanNode::Pause {
                    ms: gap,
                    auto: true,
                    boundary: Some("sentence".into()),
                });
            }
            g.pending_gap = 0.0;
            let mut group = g.start_group(preset_name, &text)?;
            group.engine = engine;
            group.voice = voice;
            group.rate = rate;
            group.pitch = pitch;
            group.volume = volume;
            group.lowpass = lowpass;
            group.provider_name = provider_name;
            group.signature = signature;
            g.next_id += 1;
            g.current = Some(group);
        }
    }
    g.flush();
    let Grouping {
        groups, mut nodes, ..
    } = g;
    // Drop speech nodes that never got a group (defensive).
    nodes.retain(|n| match n {
        PlanNode::Speech(index) => *index < groups.len(),
        _ => true,
    });
    Ok((groups, nodes))
}

pub struct SpeechResult {
    pub data: Value,
    pub buffer: Option<Vec<u8>>,
}

/// Cloud voices have no display name in Node (`name: null`); JSON consumers
/// see null rather than an empty string.
fn voice_name_val(name: &str) -> Value {
    if name.is_empty() {
        Value::Null
    } else {
        json::s(name)
    }
}

fn round3(n: f64) -> f64 {
    round_to(n, 3)
}

fn round2(n: f64) -> f64 {
    round_to(n, 2)
}

fn round1(n: f64) -> f64 {
    round_to(n, 1)
}

fn preview(text: &str) -> String {
    let s = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 80 {
        s.chars().take(77).collect::<String>() + "…"
    } else {
        s
    }
}

fn usable_audio(file: &Path) -> bool {
    let Ok(meta) = fs::metadata(file) else {
        return false;
    };
    if !meta.is_file() || meta.len() <= 44 {
        return false;
    }
    match probe(file) {
        Ok(info) => info.has_audio && info.duration > 0.0,
        Err(_) => false,
    }
}

fn relaxed_config(config: &Value) -> Value {
    let mut out = config.clone();
    let native_threads = out
        .get("native")
        .and_then(|v| v.get("threads"))
        .and_then(|v| v.as_f64())
        .unwrap_or(2.0);
    let kokoro_threads = out
        .get("kokoro")
        .and_then(|v| v.get("threads"))
        .and_then(|v| v.as_f64())
        .unwrap_or(4.0);
    if !out.get("native").map(|v| v.is_object()).unwrap_or(false) {
        out.set("native", json::o(vec![]));
    }
    if !out.get("kokoro").map(|v| v.is_object()).unwrap_or(false) {
        out.set("kokoro", json::o(vec![]));
    }
    if let Some(n) = out.get_mut("native") {
        n.set("threads", json::n((native_threads / 2.0).floor().max(1.0)));
        n.set("lowMemory", json::b(true));
    }
    if let Some(k) = out.get_mut("kokoro") {
        k.set("threads", json::n((kokoro_threads / 2.0).floor().max(1.0)));
        k.set("lowMemory", json::b(true));
    }
    out
}

fn sentence_timings(group: &Group, duration: f64, file: &Path, refine: bool) -> Vec<(f64, f64)> {
    let n = group.sentences.len();
    if n <= 1 || duration <= 0.0 {
        return vec![(0.0, duration)];
    }
    let weights: Vec<f64> = group
        .sentences
        .iter()
        .map(|(_, s)| {
            let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
            (collapsed.chars().count() as f64).max(6.0)
        })
        .collect();
    let total: f64 = weights.iter().sum::<f64>().max(1.0);
    let mut expected = Vec::new();
    let mut acc = 0.0;
    for weight in weights.iter().take(n - 1) {
        acc += weight;
        expected.push((acc / total) * duration);
    }
    let mids: Vec<f64> = if refine {
        detect_silences(file, -35.0, 0.12)
            .into_iter()
            .map(|(s, e)| (s + e) / 2.0)
            .filter(|m| *m > 0.08 && *m < duration - 0.08)
            .collect()
    } else {
        Vec::new()
    };
    let mut used = vec![false; mids.len()];
    let mut bounds = vec![0.0f64];
    for want in expected {
        let mut best: Option<usize> = None;
        let mut best_dist = f64::INFINITY;
        let last = *bounds.last().unwrap_or(&0.0);
        for (j, m) in mids.iter().enumerate() {
            if used[j] || *m <= last + 0.04 {
                continue;
            }
            let dist = (m - want).abs();
            if dist < best_dist {
                best_dist = dist;
                best = Some(j);
            }
        }
        let tolerance = (duration * 0.08).max(0.28);
        if let Some(b) = best.filter(|_| best_dist <= tolerance) {
            used[b] = true;
            bounds.push(mids[b]);
        } else {
            bounds.push((last + 0.04).max(want));
        }
    }
    bounds.push(duration);
    for i in 1..bounds.len() {
        if bounds[i] < bounds[i - 1] {
            bounds[i] = bounds[i - 1];
        }
    }
    (0..n)
        .map(|i| (bounds[i], bounds[i + 1]))
        .collect()
}

fn scale_segments(segments: &mut [Value], from: f64, to: f64) {
    if from <= 0.0 || to <= 0.0 || (from - to).abs() < 0.02 {
        return;
    }
    let k = to / from;
    for seg in segments {
        for key in ["start", "end"] {
            if let Some(v) = seg.get(key).and_then(|v| v.as_f64()) {
                seg.set(key, json::n(round3(v * k)));
            }
        }
        if let (Some(start), Some(end)) = (
            seg.get("start").and_then(|v| v.as_f64()),
            seg.get("end").and_then(|v| v.as_f64()),
        ) {
            seg.set("duration", json::n(round3(end - start)));
        }
        if let Some(words) = seg.get("words").and_then(|v| v.as_array()).cloned() {
            let mut scaled = Vec::new();
            for mut w in words {
                for key in ["start", "end"] {
                    if let Some(v) = w.get(key).and_then(|v| v.as_f64()) {
                        w.set(key, json::n(round3(v * k)));
                    }
                }
                scaled.push(w);
            }
            seg.set("words", json::a(scaled));
        }
    }
}

fn finish_from_cache(
    hit: crate::cache::CacheHit,
    out_path: &str,
    to_stdout: bool,
    format: &str,
    sample_rate: f64,
    cache: &Cache,
    preset_name: &str,
    mode: &str,
    warnings: &[String],
) -> Result<SpeechResult> {
    let mut data = hit.meta.unwrap_or_else(|| json::o(vec![]));
    if !data.is_object() {
        data = json::o(vec![]);
    }
    data.set("output", json::s(if to_stdout { "-" } else { out_path }));
    data.set("format", json::s(format));
    data.set("sampleRate", json::n(sample_rate));
    let preset = data
        .get("preset")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json::s(preset_name));
    data.set("preset", preset);
    let cached_mode = data
        .get("mode")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json::s(mode));
    data.set("mode", cached_mode);
    data.set("cached", json::b(true));
    let list = if !warnings.is_empty() {
        warnings.iter().map(|w| json::s(w)).collect()
    } else {
        data.get("warnings")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    };
    data.set("warnings", json::a(list));
    let mut buffer = None;
    if to_stdout {
        let bytes = fs::read(&hit.file)
            .map_err(|e| crate::util::io_err("cannot read cached audio", e))?;
        data.set("bytes", json::n(bytes.len() as f64));
        buffer = Some(bytes);
    } else {
        cache.copy_atomic(&hit.file, Path::new(out_path))?;
        data.set("bytes", json::n(file_size(out_path) as f64));
    }
    Ok(SpeechResult { data, buffer })
}

fn default_master_opts(
    opts: &Options,
    config: &Value,
    preset: &Preset,
    format: &str,
    sample_rate: f64,
) -> MasterOpts {
    let lufs = opts.lufs.or_else(|| cfg_num(config, "lufs")).unwrap_or(preset.lufs);
    let true_peak = opts
        .true_peak
        .or_else(|| cfg_num(config, "truePeak"))
        .unwrap_or(-1.5);
    let room = opts
        .room
        .clone()
        .or_else(|| cfg_str(config, "room"))
        .unwrap_or_else(|| preset.room.clone());
    let denoise = opts.denoise.or_else(|| config.get("denoise").and_then(|v| v.as_bool()));
    MasterOpts {
        format: format.to_string(),
        sample_rate,
        lufs,
        true_peak,
        normalize: opts.normalize && config.get("normalize").and_then(|v| v.as_bool()).unwrap_or(true),
        presence: opts.presence.unwrap_or(preset.presence),
        bass: opts.bass.unwrap_or(preset.bass),
        comp: opts.comp.unwrap_or(preset.comp),
        deess: opts.deess.unwrap_or(preset.deess),
        denoise: denoise.unwrap_or(false),
        room,
        lowpass: opts.lowpass.unwrap_or(0.0),
        highpass: opts.highpass.unwrap_or(75.0),
        fade_in: opts.fade_in,
        fade_out: opts.fade_out,
        total_duration: 0.0,
        work_dir: None,
    }
}

pub fn resolve_out_path(out: Option<&str>, format: &str) -> String {
    let ext = format_info(format).map(|f| f.ext).unwrap_or("wav");
    let cwd = crate::util::cwd();
    let Some(out) = out else {
        return cwd.join(format!("speech.{ext}")).to_string_lossy().to_string();
    };
    if out == "-" {
        return "-".into();
    }
    let abs = if Path::new(out).is_absolute() {
        PathBuf::from(out)
    } else {
        cwd.join(out)
    };
    let trailing_sep = out.ends_with('/') || out.ends_with('\\');
    if trailing_sep || abs.is_dir() {
        return abs.join(format!("speech.{ext}")).to_string_lossy().to_string();
    }
    if Path::new(out).extension().is_none() {
        return format!("{}.{}", abs.to_string_lossy(), ext);
    }
    abs.to_string_lossy().to_string()
}

pub fn default_output_name(text: &str, format: &str) -> String {
    let ext = format_info(format).map(|f| f.ext).unwrap_or("wav");
    let slug = slugify(if text.is_empty() { "speech" } else { text }, "speech");
    let slug: String = slug.chars().take(40).collect();
    format!("{slug}.{ext}")
}

fn step_id_for(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}{name}")
    }
}

pub fn synthesize_speech(
    text: Option<&str>,
    items: Option<&[Item]>,
    opts: &Options,
    config: &Value,
    mut run: Option<&mut Run>,
    run_prefix: &str,
) -> Result<SpeechResult> {
    let preset_name = opts
        .preset
        .clone()
        .unwrap_or_else(|| cfg_str(config, "preset").unwrap_or_else(|| "natural".into()));
    let base_preset = get_preset(&preset_name, config)?;
    let lexicon = &opts.lexicon;

    let (plan_items, warnings, mode) = if let Some(items) = items {
        (items.to_vec(), Vec::new(), "markup".to_string())
    } else {
        let plan = build_plan(
            text.unwrap_or(""),
            opts,
            config,
            &preset_name,
        )?;
        (plan.items, plan.warnings, plan.mode)
    };

    let resolution = resolve_engine_voice(opts, config)?;
    let (groups, nodes) = prepare_items(&plan_items, opts, config, &resolution, lexicon)?;
    if groups.is_empty() {
        return fail(
            "E_NO_TEXT",
            "no speakable text after processing",
            "check the input text and lexicon",
        );
    }

    let format = opts.format.clone();
    let Some(fmt_info) = format_info(&format) else {
        return fail(
            "E_USAGE",
            format!("unsupported format \"{format}\""),
            "use wav, mp3, ogg, opus or flac",
        );
    };
    let output_rate = opts
        .sample_rate
        .filter(|r| *r > 0.0)
        .or_else(|| cfg_num(config, "sampleRate").filter(|r| *r > 0.0))
        .unwrap_or(INTERNAL_RATE);
    let out_path = opts
        .out
        .clone()
        .unwrap_or_else(|| resolve_out_path(None, &format));
    let to_stdout = out_path == "-";

    if let (Some(limits), false) = (&opts.limits, opts.dry_run) {
        let engine = groups
            .first()
            .map(|g| g.engine.as_str())
            .unwrap_or("piper");
        let chars = groups.iter().map(|g| g.chars).sum::<usize>();
        let threads = config
            .get("native")
            .and_then(|v| v.get("threads"))
            .and_then(|v| v.as_f64())
            .unwrap_or(2.0) as i64;
        check_resources(
            limits,
            engine,
            chars,
            groups.len(),
            threads,
            if to_stdout { None } else { Some(Path::new(&out_path)) },
        )?;
    }

    let cache = Cache::new(opts.cache_dir.as_deref(), opts.cache)?;
    let prefix_clean: String = run_prefix
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let prefix_clean = prefix_clean.trim_end_matches('-').to_string();
    let work_dir = if let Some(r) = run.as_deref() {
        r.work_dir.join(&prefix_clean)
    } else if let Some(wd) = &opts.work_dir {
        wd.clone()
    } else {
        cache
            .root
            .join("tmp")
            .join(format!("run-{}-{}", std::process::id(), random_hex(4)))
    };
    ensure_dir(&work_dir)?;
    let cleanup = run.is_none() && !opts.keep_work && opts.work_dir.is_none();

    let master_opts = default_master_opts(
        opts,
        config,
        &base_preset,
        &format,
        output_rate,
    );
    let lufs = master_opts.lufs;
    let true_peak = master_opts.true_peak;

    if opts.dry_run {
        let seconds: f64 = groups
            .iter()
            .map(|g| (0.4f64).max(g.text.chars().count() as f64 / (14.0 * g.rate)))
            .sum::<f64>()
            + nodes
                .iter()
                .filter_map(|n| match n {
                    PlanNode::Pause { ms, .. } => Some(ms),
                    _ => None,
                })
                .sum::<f64>()
                / 1000.0;
        let mut segments = Vec::new();
        for group in &groups {
            for (id, text) in &group.sentences {
                segments.push(json::o(vec![
                    ("id", json::n(*id as f64)),
                    ("text", json::s(text)),
                    ("voice", voice_name_val(&group.voice.name)),
                    ("engine", json::s(&group.engine)),
                    ("rate", json::n(round3(group.rate))),
                    ("pitch", json::n(round3(group.pitch))),
                    ("volume", json::n(round1(group.volume))),
                ]));
            }
        }
        let plan_json = nodes
            .iter()
            .map(|n| match n {
                PlanNode::Pause { ms, .. } => json::o(vec![("pause", json::n(*ms))]),
                PlanNode::Speech(index) => {
                    let g = &groups[*index];
                    json::o(vec![
                        ("text", json::s(&g.text)),
                        ("voice", voice_name_val(&g.voice.name)),
                        ("engine", json::s(&g.engine)),
                    ])
                }
            })
            .collect();
        let data = json::o(vec![
            ("dryRun", json::b(true)),
            ("output", json::s(if to_stdout { "-" } else { &out_path })),
            ("format", json::s(&format)),
            ("duration", json::n(round2(seconds))),
            ("engine", json::s(&resolution.engine)),
            ("voice", json::s(&resolution.voice.name)),
            ("preset", json::s(&preset_name)),
            ("mode", json::s(&mode)),
            ("segments", json::a(segments)),
            ("plan", json::a(plan_json)),
            (
                "warnings",
                json::a(warnings.iter().map(|w| json::s(w)).collect()),
            ),
        ]);
        return Ok(SpeechResult {
            data,
            buffer: None,
        });
    }

    if to_stdout && opts.json {
        return fail("E_USAGE", "cannot combine --json with -o -", "");
    }

    progress_event(
        opts,
        json::o(vec![
            ("event", json::s("start")),
            ("output", json::s(if to_stdout { "-" } else { &out_path })),
            ("format", json::s(&format)),
            ("chunks", json::n(groups.len() as f64)),
            ("engine", json::s(&resolution.engine)),
            ("voice", json::s(&resolution.voice.name)),
            ("preset", json::s(&preset_name)),
        ]),
    );

    let mut final_parts: Vec<String> = vec!["final-v4".into()];
    final_parts.push(groups.iter().map(|g| g.key.clone()).collect::<Vec<_>>().join(","));
    final_parts.push(master_opts_json(&master_opts));
    final_parts.push(format.clone());
    final_parts.push(output_rate.to_string());
    final_parts.push(if opts.words { "words".into() } else { String::new() });
    final_parts.push(opts.fade_in.to_string());
    final_parts.push(opts.fade_out.to_string());
    let final_key = sha256_parts(&final_parts);
    let ext = fmt_info.ext;
    let early_cache = opts.fade_in == 0.0 && opts.fade_out == 0.0;

    if early_cache {
        if let Some(hit) = cache.get_final(&final_key, ext) {
            let bytes = hit
                .meta
                .as_ref()
                .and_then(|m| m.get("bytes"))
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|| file_size(&hit.file) as f64);
            if let Some(r) = run.as_deref_mut() {
                let _ = r.complete_step(
                    &step_id_for(&prefix_clean, "early-cache"),
                    vec![
                        ("finalKey", json::s(&final_key)),
                        ("file", json::s(hit.file.to_string_lossy().to_string())),
                        ("source", json::s("cache")),
                    ],
                );
                let _ = r.set_progress(vec![
                    ("completed", json::n(groups.len() as f64)),
                    ("total", json::n(groups.len() as f64)),
                    ("unit", json::s("chunk")),
                ]);
                r.add_artifact(json::o(vec![
                    ("kind", json::s("output")),
                    ("path", json::s(if to_stdout { "-" } else { &out_path })),
                    ("bytes", json::n(bytes)),
                ]));
            }
            let mut result = finish_from_cache(
                hit,
                &out_path,
                to_stdout,
                &format,
                output_rate,
                &cache,
                &preset_name,
                &mode,
                &warnings,
            )?;
            if opts.play && !to_stdout {
                let file = result
                    .data
                    .get("output")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                play_file(Path::new(&file), config, opts.wait)?;
            }
            if cleanup {
                safe_rm(&work_dir);
            }
            result.data.set("cached", json::b(true));
            progress_done(opts, &result.data, true);
            return Ok(result);
        }
    }

    // Test hook: deterministic mid-render crash without killing the process.
    let fail_after = std::env::var("LOGIC_AUDIO_TEST_FAIL_AFTER")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);

    if let Some(r) = run.as_deref_mut() {
        let _ = r.set_progress(vec![
            ("completed", json::n(0)),
            ("total", json::n(groups.len() as f64)),
            ("unit", json::s("chunk")),
        ]);
    }

    let outcome = (|| -> Result<SpeechResult> {
        let mut speech_seen = 0usize;
        let total_speech = groups.len();
        let mut cached_chunks = 0usize;
        let mut resumed_chunks = 0usize;
        let mut files: Vec<PathBuf> = Vec::new();
        let mut durations: Vec<f64> = Vec::new();

        for node in &nodes {
            match node {
                PlanNode::Pause { ms, .. } => {
                    let file = work_dir.join(format!("silence-{}.wav", json::number_text(*ms)));
                    if !file.exists() {
                        let tmp = work_dir.join(format!(
                            "silence-{}.tmp-{}.wav",
                            json::number_text(*ms),
                            std::process::id()
                        ));
                        write_silence(*ms, &tmp, INTERNAL_RATE)?;
                        fs::rename(&tmp, &file)
                            .map_err(|e| crate::util::io_err("rename failed", e))?;
                    }
                    files.push(file);
                    durations.push(ms / 1000.0);
                    continue;
                }
                PlanNode::Speech(index) => {
                    let prep = &groups[*index];
                    speech_seen += 1;
                    let step_id = step_id_for(&prefix_clean, &format!("chunk:{}", prep.key));
                    let processed = work_dir.join(format!("chunk-{}.wav", prep.key));
                    let mut file: Option<PathBuf> = cache.get_chunk(&prep.key);
                    let mut from = "cache";

                    if file.is_none() {
                        if let Some(r) = run.as_deref() {
                            if r.reusable(&step_id) {
                                if let Some(f) = r
                                    .step(&step_id)
                                    .and_then(|s| s.get("file").and_then(|v| v.as_str()).map(PathBuf::from))
                                {
                                    if usable_audio(&f) {
                                        file = Some(f);
                                        from = "resume";
                                    }
                                }
                            }
                        }
                    }
                    if file.is_none() && run.is_none() && usable_audio(&processed) {
                        file = Some(processed.clone());
                        from = "work";
                    }

                    if let Some(existing) = file {
                        if from == "cache" {
                            cached_chunks += 1;
                        } else {
                            resumed_chunks += 1;
                        }
                        if let Some(r) = run.as_deref_mut() {
                            if !r.reusable(&step_id) {
                                let dur = probe(&existing).map(|i| i.duration).unwrap_or(0.0);
                                let _ = r.complete_step(
                                    &step_id,
                                    vec![
                                        ("chunkKey", json::s(&prep.key)),
                                        ("file", json::s(existing.to_string_lossy().to_string())),
                                        ("source", json::s(from)),
                                        ("duration", json::n(round3(dur))),
                                    ],
                                );
                            }
                        }
                        if from != "cache" {
                            let _ = cache.put_chunk(&prep.key, &existing);
                        }
                        let info = probe(&existing)?;
                        if !info.has_audio || info.duration <= 0.0 {
                            return fail(
                                "E_ENGINE",
                                format!("no audio produced for: {}", preview(&prep.text)),
                                "try a different voice or engine",
                            );
                        }
                        files.push(existing);
                        durations.push(info.duration);
                    } else {
                        if let Some(dl) = &opts.deadline {
                            dl.check("render")?;
                        }
                        if let Some(r) = run.as_deref_mut() {
                            let _ = r.begin_step(
                                &step_id,
                                vec![
                                    ("chunkKey", json::s(&prep.key)),
                                    ("chars", json::n(prep.chars as f64)),
                                    ("text", json::s(preview(&prep.text))),
                                    ("engine", json::s(&prep.engine)),
                                ],
                            );
                        }
                        let short: String = prep.key.chars().take(16).collect();
                        let raw = work_dir.join(format!(
                            "raw-{}-{}.wav",
                            short,
                            std::process::id()
                        ));
                        let processed_tmp = work_dir.join(format!(
                            "chunk-{}.tmp-{}.wav",
                            prep.key,
                            std::process::id()
                        ));
                        let attempts = opts.limits.as_ref().map(|l| l.retries).unwrap_or(0);
                        let backoff = opts.limits.as_ref().map(|l| l.backoff_ms).unwrap_or(1200);
                        let mut last_error: Option<crate::util::LogicError> = None;
                        for attempt in 0..=attempts.max(0) {
                            if let Some(dl) = &opts.deadline {
                                if let Err(e) = dl.check("render") {
                                    last_error = Some(e);
                                    break;
                                }
                            }
                            let synth_config = if attempt > 0 {
                                relaxed_config(config)
                            } else {
                                config.clone()
                            };
                            if attempt > 0 {
                                if let Some(r) = run.as_deref_mut() {
                                    r.event(
                                        "retry",
                                        &json::o(vec![
                                            ("step", json::s(&step_id)),
                                            ("attempt", json::n(attempt as f64)),
                                            (
                                                "threads",
                                                synth_config
                                                    .get("native")
                                                    .and_then(|v| v.get("threads"))
                                                    .cloned()
                                                    .unwrap_or(Value::Null),
                                            ),
                                            (
                                                "kokoroThreads",
                                                synth_config
                                                    .get("kokoro")
                                                    .and_then(|v| v.get("threads"))
                                                    .cloned()
                                                    .unwrap_or(Value::Null),
                                            ),
                                        ]),
                                    );
                                }
                            }
                            let request = SynthRequest {
                                engine: &prep.engine,
                                text: &prep.text,
                                voice: &prep.voice,
                                config: &synth_config,
                                out_file: &raw,
                                work_dir: &work_dir,
                                instructions: opts.instructions.as_deref(),
                                provider: prep.provider_name.as_deref(),
                            };
                            match synthesize(&request) {
                                Ok(()) => {
                                    last_error = None;
                                    break;
                                }
                                Err(e) => {
                                    let code = e.code.clone();
                                    let message = e.message.clone();
                                    last_error = Some(e);
                                    if attempt < attempts {
                                        if let Some(r) = run.as_deref_mut() {
                                            r.event(
                                                "retry-scheduled",
                                                &json::o(vec![
                                                    ("step", json::s(&step_id)),
                                                    ("attempt", json::n((attempt + 1) as f64)),
                                                    ("code", json::s(&code)),
                                                    ("message", json::s(&message)),
                                                ]),
                                            );
                                        }
                                        std::thread::sleep(std::time::Duration::from_millis(
                                            (backoff * (attempt + 1)).max(0) as u64,
                                        ));
                                    }
                                }
                            }
                        }
                        if let Some(err) = last_error {
                            if let Some(r) = run.as_deref_mut() {
                                let _ = r.fail_step(
                                    &step_id,
                                    &err,
                                    vec![
                                        ("chunkKey", json::s(&prep.key)),
                                        ("text", json::s(preview(&prep.text))),
                                    ],
                                );
                            }
                            safe_unlink(&raw);
                            safe_unlink(&processed_tmp);
                            return Err(err);
                        }
                        if let Err(e) = process_chunk(
                            &raw,
                            &processed_tmp,
                            prep.rate,
                            prep.pitch,
                            prep.volume,
                            prep.lowpass,
                            INTERNAL_RATE,
                        ) {
                            if let Some(r) = run.as_deref_mut() {
                                let _ = r.fail_step(
                                    &step_id,
                                    &e,
                                    vec![("chunkKey", json::s(&prep.key))],
                                );
                            }
                            safe_unlink(&raw);
                            safe_unlink(&processed_tmp);
                            return Err(e);
                        }
                        fs::rename(&processed_tmp, &processed)
                            .map_err(|e| crate::util::io_err("rename failed", e))?;
                        safe_unlink(&raw);
                        let _ = cache.put_chunk(&prep.key, &processed);
                        let info = probe(&processed)?;
                        if let Some(r) = run.as_deref_mut() {
                            let _ = r.complete_step(
                                &step_id,
                                vec![
                                    ("chunkKey", json::s(&prep.key)),
                                    ("file", json::s(processed.to_string_lossy().to_string())),
                                    ("source", json::s("synthesized")),
                                    ("duration", json::n(round3(info.duration))),
                                ],
                            );
                        }
                        if !info.has_audio || info.duration <= 0.0 {
                            if let Some(r) = run.as_deref_mut() {
                                let err = crate::util::LogicError::new(
                                    "E_ENGINE",
                                    "no audio produced",
                                    "",
                                );
                                let _ = r.fail_step(&step_id, &err, vec![("chunkKey", json::s(&prep.key))]);
                            }
                            return fail(
                                "E_ENGINE",
                                format!("no audio produced for: {}", preview(&prep.text)),
                                "try a different voice or engine",
                            );
                        }
                        files.push(processed);
                        durations.push(info.duration);
                    }

                    if let Some(r) = run.as_deref_mut() {
                        let _ = r.set_progress(vec![
                            ("completed", json::n(speech_seen as f64)),
                            ("total", json::n(total_speech as f64)),
                            ("unit", json::s("chunk")),
                            ("cached", json::n(cached_chunks as f64)),
                            ("resumed", json::n(resumed_chunks as f64)),
                        ]);
                    }
                    progress_event(
                        opts,
                        json::o(vec![
                            ("event", json::s("chunk")),
                            ("done", json::n(speech_seen as f64)),
                            ("total", json::n(total_speech as f64)),
                            ("cached", json::n(cached_chunks as f64)),
                            ("resumed", json::n(resumed_chunks as f64)),
                            ("chars", json::n(prep.chars as f64)),
                            ("engine", json::s(&prep.engine)),
                            ("voice", json::s(&prep.voice.name)),
                        ]),
                    );
                    if fail_after > 0 && speech_seen >= fail_after {
                        return fail(
                            "E_ENGINE",
                            format!("injected test failure after chunk {speech_seen}"),
                            "unset LOGIC_AUDIO_TEST_FAIL_AFTER",
                        );
                    }
                }
            }
        }

        let joined = work_dir.join("joined.wav");
        concat_wavs(&files, &joined, INTERNAL_RATE)?;
        let joined_info = probe(&joined)?;
        let joined_duration = joined_info.duration;

        // Build measured segments from the actual concatenated timeline.
        let mut cursor = 0.0f64;
        let mut segments: Vec<Value> = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let duration = durations.get(i).copied().unwrap_or(0.0);
            if let PlanNode::Speech(index) = node {
                let p = &groups[*index];
                let timings =
                    sentence_timings(p, duration, &files[i], opts.silence_detect);
                for (si, (id, sentence)) in p.sentences.iter().enumerate() {
                    let (rel_start, rel_end) = timings.get(si).copied().unwrap_or((0.0, duration));
                    let start = cursor + rel_start;
                    let end = cursor + rel_end;
                    let mut seg = json::o(vec![
                        ("id", json::n(*id as f64)),
                        ("text", json::s(sentence)),
                        ("start", json::n(round3(start))),
                        ("end", json::n(round3(end))),
                        ("duration", json::n(round3(end - start))),
                        ("voice", voice_name_val(&p.voice.name)),
                        ("engine", json::s(&p.engine)),
                        ("rate", json::n(round3(p.rate))),
                        ("pitch", json::n(round3(p.pitch))),
                        ("volume", json::n(round1(p.volume))),
                    ]);
                    if opts.words {
                        let words = word_timings(sentence, start, end);
                        seg.set("words", json::a(words));
                    }
                    segments.push(seg);
                }
            }
            cursor += duration;
        }
        if joined_duration > 0.0 && (joined_duration - cursor).abs() > 0.05 && cursor > 0.0 {
            let scale = joined_duration / cursor;
            for seg in &mut segments {
                for key in ["start", "end"] {
                    if let Some(v) = seg.get(key).and_then(|v| v.as_f64()) {
                        seg.set(key, json::n(round3(v * scale)));
                    }
                }
                if let (Some(start), Some(end)) = (
                    seg.get("start").and_then(|v| v.as_f64()),
                    seg.get("end").and_then(|v| v.as_f64()),
                ) {
                    seg.set("duration", json::n(round3(end - start)));
                }
            }
        }

        let mut engine_list: Vec<String> = Vec::new();
        for g in &groups {
            if !engine_list.contains(&g.engine) {
                engine_list.push(g.engine.clone());
            }
        }
        let mut voice_list: Vec<String> = Vec::new();
        for g in &groups {
            if !g.voice.name.is_empty() && !voice_list.contains(&g.voice.name) {
                voice_list.push(g.voice.name.clone());
            }
        }

        let mut base = json::o(vec![
            ("output", json::s(if to_stdout { "-" } else { &out_path })),
            ("format", json::s(&format)),
            ("duration", json::n(round3(joined_duration))),
            ("sampleRate", json::n(output_rate)),
            ("channels", json::n(1)),
            (
                "engine",
                json::s(groups.first().map(|g| g.engine.as_str()).unwrap_or(&resolution.engine)),
            ),
            (
                "engines",
                json::a(engine_list.into_iter().map(json::s).collect()),
            ),
            (
                "voice",
                json::s(
                    groups
                        .first()
                        .map(|g| g.voice.name.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(if resolution.voice.name.is_empty() {
                            "default"
                        } else {
                            &resolution.voice.name
                        }),
                ),
            ),
            (
                "voices",
                json::a(voice_list.into_iter().map(json::s).collect()),
            ),
            ("preset", json::s(&preset_name)),
            ("mode", json::s(&mode)),
            ("segments", json::a(segments.clone())),
            ("targetLufs", json::n(lufs)),
            ("truePeak", json::n(true_peak)),
            ("sourceLufs", Value::Null),
            ("cached", json::b(false)),
            ("chunksCached", json::n(cached_chunks as f64)),
            ("chunksResumed", json::n(resumed_chunks as f64)),
            ("chunkCount", json::n(total_speech as f64)),
            (
                "warnings",
                json::a(warnings.iter().map(|w| json::s(w)).collect()),
            ),
        ]);
        if opts.words {
            base.set("wordsApproximate", json::b(true));
        }

        if early_cache {
            if let Some(hit) = cache.get_final(&final_key, ext) {
                if let Some(r) = run.as_deref_mut() {
                    let _ = r.complete_step(
                        &step_id_for(&prefix_clean, "early-cache"),
                        vec![
                            ("finalKey", json::s(&final_key)),
                            ("file", json::s(hit.file.to_string_lossy().to_string())),
                            ("source", json::s("cache")),
                        ],
                    );
                }
                let mut result = finish_from_cache(
                    hit,
                    &out_path,
                    to_stdout,
                    &format,
                    output_rate,
                    &cache,
                    &preset_name,
                    &mode,
                    &warnings,
                )?;
                if opts.play && !to_stdout {
                    play_file(Path::new(&out_path), config, opts.wait)?;
                }
                progress_done(opts, &result.data, true);
                return Ok(result);
            }
        }

        let final_tmp = work_dir.join(format!("final.{}", ext));
        let final_step_id = step_id_for(&prefix_clean, "final");
        let reused = run
            .as_deref()
            .map(|r| r.reusable(&final_step_id))
            .unwrap_or(false);
        let final_step = run
            .as_deref()
            .and_then(|r| r.step(&final_step_id));
        let mut final_file;
        let mastered: Value;
        let mut warnings = warnings.clone();
        if reused {
            if let Some(step) = final_step.clone() {
                if let (Some(file), Some(master_result)) = (
                    step.get("file").and_then(|v| v.as_str()).map(PathBuf::from),
                    step.get("masterResult").cloned(),
                ) {
                    if usable_audio(&file) {
                        final_file = file;
                        mastered = master_result;
                        if let Some(r) = run.as_deref_mut() {
                            r.event(
                                "final-reuse",
                                &json::o(vec![
                                    ("file", json::s(final_file.to_string_lossy().to_string())),
                                    ("finalKey", json::s(&final_key)),
                                ]),
                            );
                        }
                    } else {
                        final_file = final_tmp.clone();
                        mastered = Value::Null;
                    }
                } else {
                    final_file = final_tmp.clone();
                    mastered = Value::Null;
                }
            } else {
                final_file = final_tmp.clone();
                mastered = Value::Null;
            }
        } else {
            final_file = final_tmp.clone();
            mastered = Value::Null;
        }

        let mastered = if mastered.is_null() {
            if let Some(r) = run.as_deref_mut() {
                let _ = r.begin_step(
                    &final_step_id,
                    vec![
                        ("finalKey", json::s(&final_key)),
                        ("format", json::s(&format)),
                        ("file", json::s(final_tmp.to_string_lossy().to_string())),
                    ],
                );
            }
            if let Some(dl) = &opts.deadline {
                dl.check("master")?;
            }
            let mut mo = master_opts.clone();
            mo.total_duration = joined_duration;
            mo.work_dir = Some(work_dir.clone());
            let rendered = master(&joined, &final_tmp.to_string_lossy(), &mo)?;
            final_file = final_tmp.clone();
            let master_result = json::o(vec![
                (
                    "duration",
                    json::n(round3(if rendered.file.exists() {
                        probe(&rendered.file).map(|i| i.duration).unwrap_or(joined_duration)
                    } else {
                        joined_duration
                    })),
                ),
                (
                    "sourceLufs",
                    rendered
                        .measured
                        .integrated_lufs
                        .filter(|v| v.is_finite())
                        .map(round1)
                        .map(json::n)
                        .unwrap_or(Value::Null),
                ),
                (
                    "achievedLufs",
                    rendered
                        .achieved_lufs
                        .filter(|v| v.is_finite())
                        .map(round1)
                        .map(json::n)
                        .unwrap_or(Value::Null),
                ),
                (
                    "truePeakDb",
                    rendered
                        .true_peak_db
                        .filter(|v| v.is_finite())
                        .map(round1)
                        .map(json::n)
                        .unwrap_or(Value::Null),
                ),
                ("targetMet", json::b(rendered.target_met)),
                (
                    "warning",
                    rendered.warning.clone().map(json::s).unwrap_or(Value::Null),
                ),
            ]);
            if let Some(r) = run.as_deref_mut() {
                let _ = r.complete_step(
                    &final_step_id,
                    vec![
                        ("file", json::s(final_file.to_string_lossy().to_string())),
                        ("finalKey", json::s(&final_key)),
                        ("masterResult", master_result.clone()),
                    ],
                );
            }
            master_result
        } else {
            mastered
        };

        let final_duration = mastered
            .get("duration")
            .and_then(|v| v.as_f64())
            .unwrap_or_else(|| round3(probe(&final_file).map(|i| i.duration).unwrap_or(joined_duration)));
        if let Some(segments_mut) = base.get_mut("segments").and_then(|v| v.as_array_mut()) {
            scale_segments(segments_mut, joined_duration, final_duration);
        }

        let source_lufs = mastered.get("sourceLufs").cloned().unwrap_or(Value::Null);
        let achieved_lufs = mastered.get("achievedLufs").cloned().unwrap_or(Value::Null);
        let true_peak_db = mastered.get("truePeakDb").cloned().unwrap_or(Value::Null);
        if let Some(w) = mastered.get("warning").and_then(|v| v.as_str()) {
            if !w.is_empty() {
                warnings.push(w.to_string());
            }
        }

        base.set("duration", json::n(final_duration));
        base.set("sourceLufs", source_lufs);
        base.set("achievedLufs", achieved_lufs);
        base.set("truePeakDb", true_peak_db);
        base.set(
            "targetMet",
            mastered.get("targetMet").cloned().unwrap_or(json::b(true)),
        );
        base.set(
            "warnings",
            json::a(warnings.iter().map(|w| json::s(w)).collect()),
        );

        let mut meta = base.clone();
        meta.set("segments", json::a(segments));
        meta.set("channelCount", json::n(1));
        meta.set("cachedAt", json::s(crate::util::now_iso()));

        let mut buffer = None;
        if to_stdout {
            base.set("output", json::s("-"));
            let bytes = fs::read(&final_file)
                .map_err(|e| crate::util::io_err("cannot read final audio", e))?;
            base.set("bytes", json::n(bytes.len() as f64));
            buffer = Some(bytes);
            let _ = cache.put_final(&final_key, &final_file, &meta, ext);
        } else {
            if let Some(parent) = Path::new(&out_path).parent() {
                ensure_dir(parent)?;
            }
            cache.copy_atomic(&final_file, Path::new(&out_path))?;
            if cache.enabled {
                let _ = cache.put_final(&final_key, &final_file, &meta, ext);
            }
            let bytes = file_size(&out_path);
            base.set("bytes", json::n(bytes as f64));
            if let Some(limits) = &opts.limits {
                enforce_output_size(limits, Path::new(&out_path))?;
            }
        }
        if let Some(r) = run.as_deref_mut() {
            r.add_artifact(json::o(vec![
                ("kind", json::s("output")),
                ("path", json::s(if to_stdout { "-" } else { &out_path })),
                (
                    "bytes",
                    base.get("bytes").cloned().unwrap_or(json::n(0)),
                ),
                ("duration", json::n(final_duration)),
            ]));
        }

        let cache_max = cfg_num(config, "cacheMaxBytes").unwrap_or(512.0 * 1024.0 * 1024.0) as u64;
        if cache.enabled {
            let stats = cache.stats();
            if stats.get("bytes").and_then(|v| v.as_f64()).unwrap_or(0.0) > cache_max as f64 {
                let _ = cache.prune(cache_max);
            }
        }
        if cleanup {
            safe_rm(&work_dir);
        }
        if opts.play && !to_stdout {
            play_file(Path::new(&out_path), config, opts.wait)?;
        }
        progress_done(opts, &base, false);
        Ok(SpeechResult {
            data: base,
            buffer,
        })
    })();

    if let Err(err) = &outcome {
        progress_event(
            opts,
            json::o(vec![
                ("event", json::s("error")),
                ("code", json::s(&err.code)),
                ("message", json::s(&err.message)),
            ]),
        );
    }
    if outcome.is_err() && cleanup {
        safe_rm(&work_dir);
    }
    outcome
}

fn master_opts_json(opts: &MasterOpts) -> String {
    // Same key order as the Node implementation: this string is part of the
    // final cache key, so ordering affects cache reuse across runtimes.
    json::o(vec![
        ("lufs", json::n(opts.lufs)),
        ("truePeak", json::n(opts.true_peak)),
        ("presence", json::n(opts.presence)),
        ("bass", json::n(opts.bass)),
        ("comp", json::n(opts.comp)),
        ("deess", json::b(opts.deess)),
        ("denoise", json::b(opts.denoise)),
        ("room", json::s(&opts.room)),
        ("lowpass", json::n(opts.lowpass)),
        ("highpass", json::n(opts.highpass)),
        ("normalize", json::b(opts.normalize)),
        ("format", json::s(&opts.format)),
        ("sampleRate", json::n(opts.sample_rate)),
        ("fadeIn", json::n(opts.fade_in)),
        ("fadeOut", json::n(opts.fade_out)),
    ])
    .compact()
}

#[allow(dead_code)]
fn _keep(_: &BTreeSet<String>) {}
