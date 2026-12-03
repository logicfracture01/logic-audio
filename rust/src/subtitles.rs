//! SRT and WebVTT subtitle output.

use crate::json::{self, Value};
use crate::util::{ensure_dir, format_timestamp, Result};
use std::fs;
use std::path::Path;

const MAX_LINE: usize = 42;

/// Split a long caption into <=2 line cues, keeping timings proportional.
pub fn split_cues(segment: &Value) -> Vec<Value> {
    let text = segment
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = text.split(' ').collect();
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in words {
        let candidate = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if candidate.trim().chars().count() > MAX_LINE && !line.is_empty() {
            lines.push(line.trim().to_string());
            line = word.to_string();
        } else {
            line = candidate;
        }
    }
    if !line.trim().is_empty() {
        lines.push(line.trim().to_string());
    }

    let mut cues: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let end = (i + 2).min(lines.len());
        cues.push(lines[i..end].join("\n"));
        i += 2;
    }
    let start = segment.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let end = segment.get("end").and_then(|v| v.as_f64()).unwrap_or(start);
    if cues.len() <= 1 {
        return vec![json::o(vec![
            ("start", json::n(start)),
            ("end", json::n(end)),
            (
                "text",
                json::s(cues.first().cloned().unwrap_or_else(|| text.clone())),
            ),
        ])];
    }
    let weights: Vec<usize> = cues
        .iter()
        .map(|c| c.replace('\n', " ").chars().count())
        .collect();
    let total = weights.iter().sum::<usize>().max(1);
    let span = (end - start).max(0.1);
    let mut cursor = start;
    let mut out = Vec::new();
    for (index, cue) in cues.iter().enumerate() {
        let dur = (weights[index] as f64 / total as f64) * span;
        let cue_end = if index == cues.len() - 1 {
            end
        } else {
            cursor + dur
        };
        out.push(json::o(vec![
            ("start", json::n(cursor)),
            ("end", json::n(cue_end)),
            ("text", json::s(cue)),
        ]));
        cursor += dur;
    }
    out
}

pub fn build_srt(segments: &[Value]) -> String {
    let cues: Vec<Value> = segments.iter().flat_map(split_cues).collect();
    let mut out = String::new();
    for (i, cue) in cues.iter().enumerate() {
        let start = cue.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let end = cue.get("end").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let text = cue.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n",
            i + 1,
            format_timestamp(start, true),
            format_timestamp(end, true),
            text
        ));
    }
    out
}

pub fn build_vtt(segments: &[Value]) -> String {
    let cues: Vec<Value> = segments.iter().flat_map(split_cues).collect();
    let mut out = String::from("WEBVTT\n\n");
    for (i, cue) in cues.iter().enumerate() {
        let start = cue.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let end = cue.get("end").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let text = cue.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n",
            i + 1,
            format_timestamp(start, false),
            format_timestamp(end, false),
            text
        ));
    }
    out
}

pub fn write_subtitles(file: &str, segments: &[Value], format: Option<&str>) -> Result<Value> {
    let fmt = format
        .map(|f| f.to_string())
        .unwrap_or_else(|| {
            if file.ends_with(".vtt") {
                "vtt".into()
            } else {
                "srt".into()
            }
        });
    let body = if fmt == "vtt" {
        build_vtt(segments)
    } else {
        build_srt(segments)
    };
    let path = Path::new(file);
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    fs::write(path, body).map_err(|e| crate::util::io_err("cannot write subtitles", e))?;
    Ok(json::o(vec![
        ("file", json::s(file)),
        ("format", json::s(&fmt)),
        (
            "cues",
            json::n(segments.iter().flat_map(split_cues).count() as f64),
        ),
    ]))
}
