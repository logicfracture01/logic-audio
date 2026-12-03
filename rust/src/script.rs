//! Performance scripts: multi-speaker lines and chapter structure.

use crate::json::{self, Value};
use crate::markup::{parse_markup, Block};
use crate::speech::{plan_from_blocks, Item, Options};
use crate::util::{fail, parse_pause, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug)]
pub struct Chapter {
    pub title: String,
    pub items: Vec<Item>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Script {
    pub title: Option<String>,
    pub chapters: Vec<Chapter>,
    pub cast: Value,
    pub default_voice: Option<String>,
    pub default_preset: String,
    pub warnings: Vec<String>,
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}

pub fn parse_script(
    source: &str,
    opts: &Options,
    config: &Value,
    cli_cast: &[String],
    name: Option<&str>,
) -> Result<Script> {
    let mut warnings: Vec<String> = Vec::new();
    let mut cast: BTreeMap<String, Option<String>> = BTreeMap::new();
    if let Some(obj) = config.get("cast").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            cast.insert(
                k.to_lowercase(),
                v.as_str().map(|s| s.to_string()),
            );
        }
    }
    let mut default_voice = opts
        .voice
        .clone()
        .or_else(|| config.get("voice").and_then(|v| v.as_str()).map(|s| s.to_string()));
    let mut default_preset = opts
        .preset
        .clone()
        .or_else(|| config.get("preset").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "natural".into());
    let mut title = name.map(|s| s.to_string());

    let apply_cast = |value: &str,
                      cast: &mut BTreeMap<String, Option<String>>,
                      warnings: &mut Vec<String>| {
        for pair in value.split([',', ';']) {
            let Some(idx) = pair.find('=') else {
                warnings.push(format!(
                    "ignored cast entry \"{}\" (expected name=voice)",
                    pair.trim()
                ));
                continue;
            };
            let key = pair[..idx].trim().to_lowercase();
            let voice = pair[idx + 1..].trim().to_string();
            if !key.is_empty() && !voice.is_empty() {
                cast.insert(key, Some(voice));
            }
        }
    };
    for entry in cli_cast {
        apply_cast(entry, &mut cast, &mut warnings);
    }

    let mut chapters: Vec<Chapter> = Vec::new();
    let mut current_title = "Main".to_string();
    let mut current_blocks: Vec<Block> = Vec::new();
    let mut current_speaker: Option<String> = None;
    let mut unknown_speakers: BTreeSet<String> = BTreeSet::new();

    fn finish_chapter(
        chapters: &mut Vec<Chapter>,
        title: &str,
        blocks: &mut Vec<Block>,
        opts: &Options,
        config: &Value,
        default_preset: &str,
    ) -> Result<()> {
        let has_text = blocks.iter().any(|b| match b {
            Block::Text { text, .. } => !text.trim().is_empty(),
            _ => false,
        });
        if !has_text {
            return Ok(());
        }
        let plan = match plan_from_blocks(blocks, opts, config, default_preset) {
            Ok(plan) => plan,
            Err(e) if e.code == "E_NO_TEXT" => return Ok(()),
            Err(e) => return Err(e),
        };
        chapters.push(Chapter {
            title: title.to_string(),
            items: plan.items,
            warnings: plan.warnings,
        });
        Ok(())
    }

    fn start_chapter(
        chapters: &mut Vec<Chapter>,
        current_title: &mut String,
        current_blocks: &mut Vec<Block>,
        current_speaker: &mut Option<String>,
        new_title: Option<String>,
        opts: &Options,
        config: &Value,
        default_preset: &str,
    ) -> Result<()> {
        finish_chapter(
            chapters,
            current_title,
            current_blocks,
            opts,
            config,
            default_preset,
        )?;
        *current_title = new_title.unwrap_or_else(|| format!("Chapter {}", chapters.len() + 1));
        current_blocks.clear();
        *current_speaker = None;
        Ok(())
    }

    fn add_line(
        line: &str,
        speaker: Option<&str>,
        current_blocks: &mut Vec<Block>,
        warnings: &mut Vec<String>,
        cast: &BTreeMap<String, Option<String>>,
        default_preset: &str,
    ) -> Result<()> {
        let parsed = parse_markup(line, false)?;
        for warning in parsed.warnings {
            push_unique(warnings, &warning);
        }
        for block in parsed.blocks {
            match block {
                Block::Text { text, mut style } => {
                    if style.voice.is_none() {
                        if let Some(key) = speaker {
                            style.voice = cast.get(key).cloned().flatten();
                        }
                    }
                    if style.preset.is_none() {
                        style.preset = Some(default_preset.to_string());
                    }
                    current_blocks.push(Block::Text { text, style });
                }
                other => current_blocks.push(other),
            }
        }
        Ok(())
    }

    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    for raw_line in normalized.split('\n') {
        let line = raw_line.replace('\u{FEFF}', "");
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !matches!(current_blocks.last(), Some(Block::Paragraph)) {
                current_blocks.push(Block::Paragraph);
            }
            continue;
        }
        if trimmed.starts_with("//") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('@') {
            let mut parts = rest.splitn(2, char::is_whitespace);
            let key = parts.next().unwrap_or("").trim().to_lowercase();
            let Some(value_raw) = parts.next() else {
                continue;
            };
            if key.is_empty()
                || !key
                    .chars()
                    .all(|c| c.is_ascii_alphabetic() || c == '_' || c == '-')
            {
                continue;
            }
            let value = value_raw
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_string();
            match key.as_str() {
                "title" => title = Some(value),
                "voice" => default_voice = Some(value),
                "preset" | "style" => default_preset = value.to_lowercase(),
                "cast" => apply_cast(&value, &mut cast, &mut warnings),
                "chapter" => {
                    let next_title = format!("Chapter {}", chapters.len() + 1);
                    start_chapter(
                        &mut chapters,
                        &mut current_title,
                        &mut current_blocks,
                        &mut current_speaker,
                        Some(if value.is_empty() { next_title } else { value }),
                        opts,
                        config,
                        &default_preset,
                    )?;
                }
                "pause" | "break" => {
                    let ms = parse_pause(&value, &key)?;
                    current_blocks.push(Block::Pause { ms });
                }
                _ => warnings.push(format!("unknown script directive @{key}")),
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("##") {
            if rest.starts_with(char::is_whitespace) || rest.is_empty() {
                let chapter_title = rest.trim().to_string();
                let next_title = format!("Chapter {}", chapters.len() + 1);
                start_chapter(
                    &mut chapters,
                    &mut current_title,
                    &mut current_blocks,
                    &mut current_speaker,
                    Some(if chapter_title.is_empty() { next_title } else { chapter_title }),
                    opts,
                    config,
                    &default_preset,
                )?;
                continue;
            }
        }
        if trimmed == "---" {
            let next_title = format!("Chapter {}", chapters.len() + 1);
            start_chapter(
                &mut chapters,
                &mut current_title,
                &mut current_blocks,
                &mut current_speaker,
                Some(next_title),
                opts,
                config,
                &default_preset,
            )?;
            continue;
        }
        if trimmed.starts_with('#') {
            if let Some(rest) = trimmed.strip_prefix("# ") {
                if !rest.trim().is_empty() {
                    warnings.push(format!(
                        "ignored heading \"{}\": only ## starts a chapter",
                        rest.trim()
                    ));
                }
            }
            continue;
        }

        // "speaker: line" — a short name at the start of the line.
        let mut speaker = current_speaker.clone();
        let mut text = trimmed.to_string();
        if let Some(colon) = trimmed.find(':') {
            let raw_name = trimmed[..colon].trim();
            let rest = &trimmed[colon + 1..];
            let allowed = !raw_name.is_empty()
                && raw_name.len() <= 31
                && raw_name.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
                && raw_name.chars().all(|c| {
                    c.is_alphanumeric()
                        || matches!(c, ' ' | '_' | '.' | '\'' | '’' | '-')
                });
            if allowed
                && (rest.starts_with(char::is_whitespace) && !rest.trim().is_empty())
            {
                let key = raw_name.to_lowercase();
                let known = cast.contains_key(&key);
                let looks_like_name = !raw_name.contains(' ') || raw_name == raw_name.to_uppercase();
                if known || looks_like_name {
                    speaker = Some(key.clone());
                    text = rest.trim_start().to_string();
                    if !known {
                        if unknown_speakers.insert(key.clone()) {
                            warnings.push(format!(
                                "speaker \"{raw_name}\" has no cast entry; using the default voice"
                            ));
                        }
                        cast.insert(key.clone(), default_voice.clone());
                    }
                    current_speaker = Some(key);
                }
            }
        }
        add_line(&text, speaker.as_deref(), &mut current_blocks, &mut warnings, &cast, &default_preset)?;
    }

    finish_chapter(
        &mut chapters,
        &current_title,
        &mut current_blocks,
        opts,
        config,
        &default_preset,
    )?;

    if chapters.is_empty() {
        return fail(
            "E_NO_TEXT",
            "the script has no speakable lines",
            "write lines like: narrator: Hello there.",
        );
    }

    let mut cast_value = json::o(vec![]);
    for (k, v) in cast {
        if let Some(v) = v {
            cast_value.set(&k, json::s(v));
        }
    }

    Ok(Script {
        title,
        chapters,
        cast: cast_value,
        default_voice,
        default_preset,
        warnings,
    })
}

pub fn merge_chapter_items(chapters: &[Chapter], chapter_pause: f64) -> Vec<Item> {
    let mut items = Vec::new();
    for (i, chapter) in chapters.iter().enumerate() {
        if i > 0 && chapter_pause > 0.0 {
            items.push(Item::Pause {
                ms: chapter_pause,
                auto: false,
                boundary: None,
            });
        }
        items.extend(chapter.items.iter().cloned());
    }
    items
}
