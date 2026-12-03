//! Lightweight performance markup and a practical SSML subset.

use crate::text::{decode_entities, spell_out};
use crate::util::{clamp, fail, parse_pause, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub rate: f64,
    pub pitch: f64,
    pub volume: f64,
    pub voice: Option<String>,
    pub preset: Option<String>,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            rate: 1.0,
            pitch: 0.0,
            volume: 0.0,
            voice: None,
            preset: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Block {
    Text { text: String, style: Style },
    Pause { ms: f64 },
    Paragraph,
}

#[derive(Clone, Debug)]
pub struct Parsed {
    pub blocks: Vec<Block>,
    pub warnings: Vec<String>,
    pub mode: String,
}

pub fn looks_like_ssml(text: &str) -> bool {
    let low = text.to_lowercase();
    low.contains("<speak")
        || low.contains("<prosody")
        || low.contains("<break")
        || low.contains("<voice")
        || low.contains("<emphasis")
        || low.contains("<say-as")
        || low.contains("<phoneme")
        || low.contains("<sub")
}

pub fn parse_markup(input: &str, ssml: bool) -> Result<Parsed> {
    if ssml || looks_like_ssml(input) {
        parse_ssml(input)
    } else {
        parse_brackets(input)
    }
}

fn same_style(a: &Style, b: &Style) -> bool {
    a.rate == b.rate && a.pitch == b.pitch && a.volume == b.volume && a.voice == b.voice && a.preset == b.preset
}

struct Frames {
    style: Style,
    frames: Vec<(String, Style)>,
}

impl Frames {
    fn push(&mut self, tag: &str, rate: Option<f64>, pitch: Option<f64>, volume: Option<f64>, voice: Option<Option<String>>, preset: Option<Option<String>>) {
        let prev = self.style.clone();
        if let Some(v) = rate {
            self.style.rate = v;
        }
        if let Some(v) = pitch {
            self.style.pitch = v;
        }
        if let Some(v) = volume {
            self.style.volume = v;
        }
        if let Some(v) = voice {
            self.style.voice = v;
        }
        if let Some(v) = preset {
            self.style.preset = v;
        }
        self.frames.push((tag.to_string(), prev));
    }

    fn pop(&mut self, tag: &str) {
        if let Some(idx) = self.frames.iter().rposition(|(t, _)| t == tag) {
            self.style = self.frames.remove(idx).1;
        }
    }
}

fn parse_brackets(input: &str) -> Result<Parsed> {
    let mut warnings = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    let mut state = Frames {
        style: Style::default(),
        frames: Vec::new(),
    };
    let chars: Vec<char> = input.chars().collect();
    let mut add_text = |raw: &str, blocks: &mut Vec<Block>, style: &Style| {
        if raw.is_empty() {
            return;
        }
        if raw.trim().is_empty() && !raw.contains('\n') {
            return;
        }
        if let Some(Block::Text { text, style: last }) = blocks.last_mut() {
            if same_style(last, style) {
                text.push_str(raw);
                return;
            }
        }
        blocks.push(Block::Text {
            text: raw.to_string(),
            style: style.clone(),
        });
    };
    let mut last = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] != '[' {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        while j < chars.len() && chars[j] != ']' && chars[j] != '\n' {
            j += 1;
        }
        if j >= chars.len() || chars[j] != ']' {
            i += 1;
            continue;
        }
        let inner: String = chars[i + 1..j].iter().collect();
        let mut parts = inner.splitn(2, char::is_whitespace);
        let tag_raw = parts.next().unwrap_or("");
        let value_raw = parts.next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'');
        let closing = tag_raw.starts_with('/');
        let tag = tag_raw.trim_start_matches('/').to_lowercase();
        if tag.is_empty() || !tag.chars().next().map(|c| c.is_alphabetic()).unwrap_or(false) {
            i = j + 1;
            continue;
        }
        let known = matches!(
            tag.as_str(),
            "pause" | "break" | "silence" | "paragraph" | "p" | "rate" | "speed" | "pitch"
                | "volume" | "vol" | "voice" | "preset" | "style" | "reset" | "phoneme"
        );
        if !known {
            add_text(&chars[start..=j].iter().collect::<String>(), &mut blocks, &state.style);
            i = j + 1;
            last = i;
            continue;
        }
        add_text(&chars[last..start].iter().collect::<String>(), &mut blocks, &state.style);
        last = j + 1;
        i = j + 1;
        if closing {
            state.pop(&tag);
            continue;
        }
        match tag.as_str() {
            "pause" | "break" | "silence" => {
                let ms = if value_raw.is_empty() {
                    300.0
                } else {
                    parse_pause(value_raw, &format!("[{tag}]"))?
                };
                blocks.push(Block::Pause { ms });
            }
            "paragraph" | "p" => blocks.push(Block::Paragraph),
            "rate" | "speed" => {
                let v = if value_raw.is_empty() { 1.0 } else { parse_rate(value_raw)? };
                state.push(&tag, Some(v), None, None, None, None);
            }
            "pitch" => {
                let v = if value_raw.is_empty() { 0.0 } else { parse_pitch(value_raw)? };
                state.push(&tag, None, Some(v), None, None, None);
            }
            "volume" | "vol" => {
                let v = if value_raw.is_empty() { 0.0 } else { parse_volume(value_raw)? };
                state.push(&tag, None, None, Some(v), None, None);
            }
            "voice" => {
                state.push(&tag, None, None, None, Some(if value_raw.is_empty() { None } else { Some(value_raw.to_string()) }), None);
            }
            "preset" | "style" => {
                if value_raw.is_empty() {
                    state.push(&tag, None, None, None, None, Some(None));
                } else {
                    state.push(&tag, None, None, None, None, Some(Some(value_raw.to_lowercase())));
                }
            }
            "reset" => {
                state.style = Style::default();
                state.frames.clear();
            }
            "phoneme" => warnings.push("[phoneme] needs a value; use SSML <phoneme ph=\"...\">".into()),
            _ => {}
        }
    }
    add_text(&chars[last..].iter().collect::<String>(), &mut blocks, &state.style);
    Ok(finalize(blocks, warnings, "markup"))
}

fn parse_ssml(input: &str) -> Result<Parsed> {
    let mut warnings: Vec<String> = Vec::new();
    let mut text = strip_xml_comments(input);
    text = replace_sub_tags(&text);
    text = replace_say_as(&text);
    text = replace_phoneme(&text);
    for audio in find_tags(&text, "audio") {
        let _ = audio;
        if !warnings.iter().any(|w| w.contains("<audio>")) {
            warnings.push("<audio> is not supported; its content was skipped".into());
        }
    }
    text = remove_element(&text, "audio");

    let mut state = Frames {
        style: Style::default(),
        frames: Vec::new(),
    };
    let mut blocks: Vec<Block> = Vec::new();
    let mut add_text = |raw: &str, blocks: &mut Vec<Block>, style: &Style| {
        if raw.is_empty() {
            return;
        }
        if raw.trim().is_empty() && !raw.contains('\n') {
            return;
        }
        if let Some(Block::Text { text, style: last }) = blocks.last_mut() {
            if same_style(last, style) {
                text.push_str(raw);
                return;
            }
        }
        blocks.push(Block::Text {
            text: raw.to_string(),
            style: style.clone(),
        });
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut text_start = 0;
    while i < chars.len() {
        if chars[i] != '<' {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = i + 1;
        while j < chars.len() && chars[j] != '>' {
            j += 1;
        }
        if j >= chars.len() {
            break;
        }
        add_text(&chars[text_start..start].iter().collect::<String>(), &mut blocks, &state.style);
        let token: String = chars[start..=j].iter().collect();
        text_start = j + 1;
        i = j + 1;
        let closing = token.starts_with("</");
        let name = tag_name(&token);
        if name.is_empty() {
            continue;
        }
        if closing {
            if name == "p" {
                blocks.push(Block::Paragraph);
            }
            state.pop(&name);
            continue;
        }
        let attrs = parse_attrs(&token);
        let self_closing = token.trim_end().ends_with("/>");
        match name.as_str() {
            "speak" | "s" | "mark" | "w" => {}
            "break" => {
                let time = attrs.get("time").cloned();
                let strength = attrs
                    .get("strength")
                    .cloned()
                    .unwrap_or_else(|| "medium".into())
                    .to_lowercase();
                if let Some(time) = time {
                    blocks.push(Block::Pause {
                        ms: parse_pause(&time, "<break>")?,
                    });
                } else {
                    let ms = match strength.as_str() {
                        "none" => 0.0,
                        "weak" | "x-weak" => 200.0,
                        "strong" | "x-strong" => 900.0,
                        _ => 500.0,
                    };
                    blocks.push(Block::Pause { ms });
                }
            }
            "p" => {
                if self_closing {
                    blocks.push(Block::Paragraph);
                }
            }
            "prosody" => {
                let rate = attrs.get("rate").map(|v| parse_rate(v)).transpose()?;
                let pitch = attrs.get("pitch").map(|v| parse_pitch(v)).transpose()?;
                let volume = attrs.get("volume").map(|v| parse_volume(v)).transpose()?;
                if rate.is_some() || pitch.is_some() || volume.is_some() {
                    state.push("prosody", rate, pitch, volume, None, None);
                }
            }
            "voice" => {
                let v = attrs.get("name").cloned();
                state.push("voice", None, None, None, Some(v), None);
            }
            "emphasis" => {
                let level = attrs
                    .get("level")
                    .cloned()
                    .unwrap_or_else(|| "moderate".into())
                    .to_lowercase();
                let (volume, rate) = if level == "strong" {
                    (2.0, 0.96)
                } else if level == "reduced" {
                    (-2.0, 1.02)
                } else {
                    (1.0, 0.99)
                };
                state.push("emphasis", Some(rate), None, Some(volume), None, None);
            }
            other => {
                let marker = format!("<{other}>");
                if !warnings.iter().any(|w| w.contains(&marker)) {
                    warnings.push(format!("{marker} is not supported and was ignored"));
                }
            }
        }
    }
    add_text(&chars[text_start..].iter().collect::<String>(), &mut blocks, &state.style);
    Ok(finalize(blocks, warnings, "ssml"))
}

fn finalize(blocks: Vec<Block>, warnings: Vec<String>, mode: &str) -> Parsed {
    let mut out: Vec<Block> = Vec::new();
    for mut block in blocks {
        match &mut block {
            Block::Text { text, .. } => {
                *text = collapse_text(text);
                if text.trim().is_empty() {
                    continue;
                }
                out.push(block);
            }
            Block::Pause { ms } => {
                if *ms <= 0.0 {
                    continue;
                }
                if let Some(Block::Pause { ms: prev }) = out.last_mut() {
                    *prev += *ms;
                } else {
                    out.push(block);
                }
            }
            Block::Paragraph => out.push(block),
        }
    }
    Parsed {
        blocks: out,
        warnings,
        mode: mode.to_string(),
    }
}

fn collapse_text(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch == ' ' || ch == '\t' {
            pending_space = true;
        } else if ch == '\n' {
            while out.ends_with(' ') {
                out.pop();
            }
            out.push('\n');
            pending_space = false;
        } else {
            if pending_space && !out.is_empty() && !out.ends_with('\n') {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

pub fn parse_rate(value: &str) -> Result<f64> {
    let v = value.trim().to_lowercase();
    let named = match v.as_str() {
        "x-slow" => Some(0.7),
        "slow" => Some(0.85),
        "medium" | "normal" => Some(1.0),
        "fast" => Some(1.15),
        "x-fast" => Some(1.3),
        _ => None,
    };
    if let Some(n) = named {
        return Ok(n);
    }
    if let Some(pct) = v.strip_suffix('%') {
        let n: f64 = pct
            .parse()
            .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("rate must be 0.5-2, 90% or slow/fast, got \"{value}\""), ""))?;
        return Ok(clamp(n / 100.0, 0.25, 4.0));
    }
    let n: f64 = v
        .parse()
        .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("rate must be 0.5-2, 90% or slow/fast, got \"{value}\""), ""))?;
    Ok(clamp(n, 0.25, 4.0))
}

pub fn parse_pitch(value: &str) -> Result<f64> {
    let v = value.trim().to_lowercase();
    let named = match v.as_str() {
        "x-low" => Some(-4.0),
        "low" => Some(-2.0),
        "medium" | "normal" => Some(0.0),
        "high" => Some(2.0),
        "x-high" => Some(4.0),
        _ => None,
    };
    if let Some(n) = named {
        return Ok(n);
    }
    if let Some(st) = v.strip_suffix("st") {
        let n: f64 = st
            .parse()
            .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("pitch must be semitones like +2st, got \"{value}\""), ""))?;
        return Ok(clamp(n, -12.0, 12.0));
    }
    if let Some(pct) = v.strip_suffix('%') {
        let n: f64 = pct
            .parse()
            .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("pitch percentage must be positive, got \"{value}\""), ""))?;
        if n <= 0.0 {
            return fail("E_USAGE", format!("pitch percentage must be positive, got \"{value}\""), "");
        }
        return Ok(clamp(12.0 * (n / 100.0).log2(), -12.0, 12.0));
    }
    let n: f64 = v
        .parse()
        .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("pitch must be semitones like -2 or +2st, got \"{value}\""), ""))?;
    Ok(clamp(n, -12.0, 12.0))
}

pub fn parse_volume(value: &str) -> Result<f64> {
    let v = value.trim().to_lowercase();
    let named = match v.as_str() {
        "silent" => Some(-60.0),
        "x-soft" => Some(-12.0),
        "soft" => Some(-6.0),
        "medium" | "normal" => Some(0.0),
        "loud" => Some(6.0),
        "x-loud" => Some(12.0),
        _ => None,
    };
    if let Some(n) = named {
        return Ok(n);
    }
    if let Some(db) = v.strip_suffix("db") {
        let n: f64 = db
            .parse()
            .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("volume must be dB like -3dB, got \"{value}\""), ""))?;
        return Ok(clamp(n, -60.0, 12.0));
    }
    if let Some(pct) = v.strip_suffix('%') {
        let n: f64 = pct
            .parse()
            .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("volume must be a percentage or dB, got \"{value}\""), ""))?;
        if n <= 0.0 {
            return Ok(-60.0);
        }
        return Ok(clamp(20.0 * (n / 100.0).log10(), -60.0, 12.0));
    }
    let n: f64 = v
        .parse()
        .map_err(|_| crate::util::LogicError::new("E_USAGE", format!("volume must be dB like -3, got \"{value}\""), ""))?;
    Ok(clamp(n, -60.0, 12.0))
}

fn tag_name(token: &str) -> String {
    let inner = token.trim_start_matches('<').trim_start_matches('/').trim_start();
    let name: String = inner
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == ':' || *c == '.' || *c == '-')
        .collect();
    name.to_lowercase().split(':').last().unwrap_or("").to_string()
}

fn parse_attrs(tag: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let chars: Vec<char> = tag.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !(chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == ':' || chars[i] == '-') {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == ':' || chars[i] == '-') {
            i += 1;
        }
        let key: String = chars[start..i].iter().collect::<String>().to_lowercase();
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i < chars.len() && chars[i] == '=' {
            i += 1;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            if i < chars.len() && (chars[i] == '"' || chars[i] == '\'') {
                let quote = chars[i];
                i += 1;
                let vstart = i;
                while i < chars.len() && chars[i] != quote {
                    i += 1;
                }
                let value: String = chars[vstart..i].iter().collect();
                out.insert(key, value);
                i += 1;
            }
        }
    }
    out
}

fn strip_xml_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("<!--") {
        out.push_str(&rest[..i]);
        if let Some(j) = rest[i + 4..].find("-->") {
            rest = &rest[i + 4 + j + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    // processing instructions
    let mut result = String::new();
    let mut r = out.as_str();
    while let Some(i) = r.find("<?") {
        result.push_str(&r[..i]);
        if let Some(j) = r[i + 2..].find("?>") {
            r = &r[i + 2 + j + 2..];
        } else {
            return result;
        }
    }
    result.push_str(r);
    result
}

fn replace_sub_tags(s: &str) -> String {
    replace_element_with(s, "sub", |tag| {
        let attrs = parse_attrs(tag);
        attrs.get("alias").cloned().unwrap_or_default()
    })
}

fn replace_say_as(s: &str) -> String {
    replace_element_with(s, "say-as", |tag| {
        let attrs = parse_attrs(tag);
        attrs
            .get("interpret-as")
            .map(|v| v.to_lowercase())
            .filter(|v| v == "characters" || v == "spell-out")
            .map(|_| "__SPELL__".to_string())
            .unwrap_or_default()
    })
}

fn replace_phoneme(s: &str) -> String {
    replace_element_with(s, "phoneme", |tag| {
        let attrs = parse_attrs(tag);
        attrs
            .get("ph")
            .map(|v| format!("[[{v}]]"))
            .unwrap_or_default()
    })
}

/// Replace `<name ...>inner</name>` using a handler for the opening tag and
/// inner text (when the handler returns `__SPELL__` the inner text is spelled).
fn replace_element_with<F: Fn(&str) -> String>(s: &str, name: &str, handler: F) -> String {
    let open_pat = format!("<{name}");
    let close_pat = format!("</{name}>");
    let mut out = String::new();
    let mut rest = s;
    loop {
        let Some(i) = rest.to_lowercase().find(&open_pat) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let Some(gt) = after.find('>') else {
            out.push_str(after);
            break;
        };
        let tag = &after[..=gt];
        let tail = &after[gt + 1..];
        let Some(end) = tail.to_lowercase().find(&close_pat) else {
            out.push_str(tag);
            out.push_str(tail);
            break;
        };
        let inner = &tail[..end];
        let repl = handler(tag);
        if repl == "__SPELL__" {
            out.push_str(&spell_out(&decode_entities(inner)));
        } else if !repl.is_empty() {
            out.push_str(&repl);
        }
        rest = &tail[end + close_pat.len()..];
    }
    out
}

fn find_tags(s: &str, name: &str) -> Vec<String> {
    let pat = format!("<{name}");
    let mut out = Vec::new();
    let low = s.to_lowercase();
    let mut i = 0;
    while let Some(j) = low[i..].find(&pat) {
        let start = i + j;
        if let Some(end) = s[start..].find('>') {
            out.push(s[start..start + end + 1].to_string());
            i = start + end + 1;
        } else {
            break;
        }
    }
    out
}

fn remove_element(s: &str, name: &str) -> String {
    let open_pat = format!("<{name}");
    let close_pat = format!("</{name}>");
    let mut out = String::new();
    let mut rest = s;
    loop {
        let Some(i) = rest.to_lowercase().find(&open_pat) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..i]);
        let after = &rest[i..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let tail = &after[gt + 1..];
        if let Some(end) = tail.to_lowercase().find(&close_pat) {
            rest = &tail[end + close_pat.len()..];
        } else {
            rest = tail;
        }
    }
    out
}
