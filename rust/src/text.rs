//! Text cleanup, sentence splitting, lexicon and approximate word timings.

use crate::util::{fail, Result};

const ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "vs", "etc", "e.g", "i.e", "a.m", "p.m",
    "u.s", "u.k", "no", "fig", "approx", "dept", "est", "inc", "ltd", "co", "min", "max", "sec",
    "vol", "ch", "p", "pp", "ed", "rev", "gen", "gov", "sen", "rep", "capt", "lt", "col", "maj",
    "sgt", "hon", "pres", "supt",
];

const SENTINEL: char = '\u{0}';

pub fn strip_markdown(text: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        let mut l = line.to_string();
        // headings
        let mut idx = 0;
        let bytes = l.as_bytes();
        while idx < bytes.len() && idx < 3 && bytes[idx] == b' ' {
            idx += 1;
        }
        let mut hashes = 0;
        while idx + hashes < bytes.len() && bytes[idx + hashes] == b'#' && hashes < 6 {
            hashes += 1;
        }
        if hashes > 0 && idx + hashes < bytes.len() && bytes[idx + hashes] == b' ' {
            l = l[idx + hashes + 1..].to_string();
        } else {
            // blockquote
            let t = l.trim_start();
            if let Some(rest) = t.strip_prefix('>') {
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                l = rest.to_string();
            }
            // list marker
            let t = l.trim_start();
            let mut consumed = 0;
            if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") {
                consumed = 2;
            } else {
                let mut n = 0;
                for ch in t.chars() {
                    if ch.is_ascii_digit() {
                        n += 1;
                    } else {
                        break;
                    }
                }
                if n > 0 && n <= 3 {
                    let rest = &t[n..];
                    if rest.starts_with(". ") || rest.starts_with(") ") {
                        consumed = n + 2;
                    }
                }
            }
            if consumed > 0 {
                let lead = l.len() - l.trim_start().len();
                l = l[lead + consumed..].to_string();
            }
            // horizontal rule
            let t = l.trim();
            if t.len() >= 3
                && t.chars().all(|c| c == '-' || c == '*' || c == '_' || c == ' ')
                && t.chars().any(|c| c == '-' || c == '*' || c == '_')
            {
                continue;
            }
        }
        out.push_str(&l);
        out.push('\n');
    }
    let mut out = out;
    // images then links
    out = replace_markdown_links(&out, true);
    out = replace_markdown_links(&out, false);
    // code spans
    out = remove_delimited(&out, "`", "`");
    // bold / italic / strike
    out = remove_delimited(&out, "**", "**");
    out = remove_delimited(&out, "__", "__");
    out = remove_delimited(&out, "~~", "~~");
    out = remove_delimited(&out, "*", "*");
    out = remove_delimited(&out, "_", "_");
    // html tags / br
    out = replace_br(&out);
    out = remove_html_tags(&out);
    out = remove_urls(&out);
    let lines: Vec<String> = out
        .lines()
        .map(|line| line.trim_end_matches([' ', '\t']).to_string())
        .collect();
    let mut joined = lines.join("\n");
    while joined.contains("\n\n\n") {
        joined = joined.replace("\n\n\n", "\n\n");
    }
    joined.trim().to_string()
}

fn remove_delimited(s: &str, open: &str, close: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(open) {
        out.push_str(&rest[..i]);
        let after = &rest[i + open.len()..];
        if let Some(j) = after.find(close) {
            out.push_str(&after[..j]);
            rest = &after[j + close.len()..];
        } else {
            out.push_str(&rest[i..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn replace_markdown_links(s: &str, images: bool) -> String {
    let mut out = String::new();
    let mut rest = s;
    loop {
        let marker = if images { "![" } else { "[" };
        let Some(i) = rest.find(marker) else {
            out.push_str(rest);
            break;
        };
        if !images && i > 0 && rest.as_bytes()[i - 1] == b'!' {
            out.push_str(&rest[..i + 1]);
            rest = &rest[i + 1..];
            continue;
        }
        out.push_str(&rest[..i]);
        let after = &rest[i + marker.len()..];
        if let Some(close) = after.find(']') {
            let label = &after[..close];
            let tail = &after[close + 1..];
            if tail.starts_with('(') {
                if let Some(end) = tail.find(')') {
                    out.push_str(label);
                    rest = &tail[end + 1..];
                    continue;
                }
            }
        }
        out.push_str(marker);
        rest = after;
    }
    out
}

fn replace_br(s: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '<' {
            let rest: String = chars[i..].iter().take(5).collect();
            let low = rest.to_lowercase();
            if low.starts_with("<br>") {
                out.push('\n');
                i += 4;
                continue;
            }
            if low.starts_with("<br/") || low.starts_with("<br />") {
                let end = chars[i..].iter().position(|c| *c == '>');
                if let Some(e) = end {
                    out.push('\n');
                    i += e + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn remove_html_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in s.chars() {
        if ch == '<' {
            in_tag = true;
        } else if ch == '>' && in_tag {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out
}

fn remove_urls(s: &str) -> String {
    let mut out = String::new();
    for token in s.split_inclusive(char::is_whitespace) {
        let trimmed = token.trim();
        let lower = trimmed.to_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.") {
            out.push_str(if token.ends_with('\n') { "\n" } else { " " });
        } else {
            out.push_str(token);
        }
    }
    out
}

pub fn decode_entities(text: &str) -> String {
    let named = [
        ("amp", "&"),
        ("lt", "<"),
        ("gt", ">"),
        ("quot", "\""),
        ("apos", "'"),
        ("nbsp", " "),
        ("mdash", "—"),
        ("ndash", "–"),
        ("hellip", "…"),
        ("rsquo", "’"),
        ("lsquo", "‘"),
        ("ldquo", "“"),
        ("rdquo", "”"),
        ("copy", "©"),
        ("reg", "®"),
        ("trade", "™"),
    ];
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '&' {
            if let Some(end) = chars[i..].iter().position(|c| *c == ';') {
                let ent: String = chars[i + 1..i + end].iter().collect();
                let lower = ent.to_lowercase();
                let replacement = if let Some(hex) = lower.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = lower.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    named
                        .iter()
                        .find(|(n, _)| *n == lower)
                        .and_then(|(_, v)| v.chars().next())
                };
                if let Some(ch) = replacement {
                    out.push(ch);
                    i += end + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn normalize_whitespace(text: &str) -> String {
    let s = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    for line in s.split('\n') {
        let collapsed: String = {
            let mut t = String::new();
            let mut space = false;
            for ch in line.chars() {
                if ch == ' ' || ch == '\t' || ch == '\u{c}' || ch == '\u{b}' {
                    space = true;
                } else {
                    if space && !t.is_empty() {
                        t.push(' ');
                    }
                    space = false;
                    t.push(ch);
                }
            }
            t
        };
        out.push_str(collapsed.trim());
        out.push('\n');
    }
    let mut joined = out;
    while joined.contains("\n\n\n") {
        joined = joined.replace("\n\n\n", "\n\n");
    }
    joined.trim().to_string()
}

pub fn apply_lexicon(text: &str, lexicon: &crate::json::Value) -> String {
    let Some(map) = lexicon.as_object() else {
        return text.to_string();
    };
    let mut entries: Vec<(&String, &crate::json::Value)> = map
        .iter()
        .filter(|(k, _)| !k.trim().is_empty())
        .collect();
    entries.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));
    let mut out = text.to_string();
    for (from, to) in entries {
        let replacement = to.as_str().map(|s| s.to_string()).unwrap_or_else(|| to.compact());
        out = replace_whole_words(&out, from.trim(), &replacement);
    }
    out
}

fn replace_whole_words(text: &str, from: &str, to: &str) -> String {
    let pattern: Vec<&str> = from.split_whitespace().collect();
    if pattern.is_empty() {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().flat_map(|c| c.to_lowercase()).collect();
    let mut out = String::new();
    let mut i = 0;
    'outer: while i < chars.len() {
        if is_word_char(chars[i]) {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if !chars[i].is_whitespace() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        // Try to match a pattern starting at i (whitespace insensitive).
        let mut pos = i;
        for (pi, part) in pattern.iter().enumerate() {
            if pi > 0 {
                let mut saw = false;
                while pos < chars.len() && chars[pos].is_whitespace() {
                    pos += 1;
                    saw = true;
                }
                if !saw {
                    out.push(chars[i]);
                    i += 1;
                    continue 'outer;
                }
            }
            for ch in part.chars() {
                if pos >= chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    continue 'outer;
                }
                let a = chars[pos].to_lowercase().next().unwrap_or(chars[pos]);
                let b = ch.to_lowercase().next().unwrap_or(ch);
                if a != b {
                    out.push(chars[i]);
                    i += 1;
                    continue 'outer;
                }
                pos += 1;
            }
        }
        let before_ok = i == 0 || !is_word_char(chars[i - 1]);
        let after_ok = pos >= chars.len() || !is_word_char(chars[pos]);
        if before_ok && after_ok {
            out.push_str(to);
            i = pos;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub fn split_sentences(text: &str) -> Vec<String> {
    let mut s = text.to_string();
    for abbr in ABBREVIATIONS {
        s = replace_abbr(&s, abbr);
    }
    s = protect_decimals(&s);
    let chars: Vec<char> = s.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '.' | '!' | '?' | '…') {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j], '.' | '!' | '?' | '…') {
                j += 1;
            }
            let mut k = j;
            while k < chars.len() && matches!(chars[k], '"' | '\'' | '”' | '’' | ')' | ']') {
                k += 1;
            }
            let mut w = k;
            while w < chars.len() && chars[w].is_whitespace() {
                w += 1;
            }
            if w > k {
                parts.push(chars[start..w].iter().collect::<String>());
                start = w;
                i = w;
                continue;
            }
            i = k;
            continue;
        }
        i += 1;
    }
    if start < chars.len() {
        parts.push(chars[start..].iter().collect());
    }
    parts
        .into_iter()
        .map(|p| p.replace(SENTINEL, ".").trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn replace_abbr(s: &str, abbr: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = s.chars().collect();
    let pattern: Vec<char> = abbr.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let before_ok = i == 0 || !chars[i - 1].is_alphanumeric();
        if before_ok {
            let mut matches = true;
            for (j, pc) in pattern.iter().enumerate() {
                let idx = i + j;
                if idx >= chars.len()
                    || chars[idx].to_lowercase().next() != pc.to_lowercase().next()
                {
                    matches = false;
                    break;
                }
            }
            if matches && i + pattern.len() < chars.len() && chars[i + pattern.len()] == '.' {
                out.extend(&chars[i..i + pattern.len()]);
                out.push(SENTINEL);
                i += pattern.len() + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn protect_decimals(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit()
            && i + 2 < chars.len()
            && chars[i + 1] == '.'
            && chars[i + 2].is_ascii_digit()
        {
            out.push(chars[i]);
            out.push(SENTINEL);
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

pub fn split_long(sentence: &str, max_chars: usize) -> Vec<String> {
    let text = sentence.trim();
    if text.chars().count() <= max_chars {
        return if text.is_empty() { Vec::new() } else { vec![text.to_string()] };
    }
    let mut pieces: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut flush = |cur: &mut String, pieces: &mut Vec<String>| {
        let t = cur.trim();
        if !t.is_empty() {
            pieces.push(t.to_string());
        }
        cur.clear();
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let mut j = i;
        while j < chars.len() && !matches!(chars[j], ';' | ':' | '—' | '–' | ',') {
            j += 1;
        }
        if j < chars.len() {
            j += 1;
        }
        let part: String = chars[i..j].iter().collect();
        if current.chars().count() + part.chars().count() > max_chars && !current.is_empty() {
            flush(&mut current, &mut pieces);
        }
        current.push_str(&part);
        i = j;
    }
    flush(&mut current, &mut pieces);
    let mut out = Vec::new();
    for piece in pieces {
        if piece.chars().count() <= max_chars {
            out.push(piece);
            continue;
        }
        let mut line = String::new();
        for word in piece.split_whitespace() {
            if line.chars().count() + 1 + word.chars().count() > max_chars && !line.is_empty() {
                out.push(line.trim().to_string());
                line = word.to_string();
            } else {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
        }
        if !line.trim().is_empty() {
            out.push(line.trim().to_string());
        }
    }
    out
}

pub fn tokenize_words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphabetic() || ch.is_numeric() || ch == '\'' || ch == '’' || ch == '-' {
            cur.push(ch);
        } else if ch == '.' || ch == ',' {
            // Keep digits with decimal separators; a trailing dot ends the word.
            if cur.chars().last().map(|c| c.is_numeric()).unwrap_or(false)
                && text
                    .chars()
                    .skip_while(|c| *c != ch)
                    .nth(1)
                    .map(|c| c.is_numeric())
                    .unwrap_or(false)
            {
                cur.push(ch);
            } else if !cur.is_empty() {
                words.push(cur.clone());
                cur.clear();
            }
        } else if !cur.is_empty() {
            words.push(cur.clone());
            cur.clear();
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

pub fn word_timings(text: &str, start: f64, end: f64) -> Vec<crate::json::Value> {
    let words = tokenize_words(text);
    if words.is_empty() {
        return Vec::new();
    }
    let weights: Vec<f64> = words
        .iter()
        .map(|w| {
            let n = w.chars().filter(|c| c.is_alphanumeric()).count();
            2.0f64.max(n as f64)
        })
        .collect();
    let total: f64 = weights.iter().sum();
    let span = (end - start).max(0.0);
    let mut cursor = start;
    let mut out = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let dur = (weights[i] / total) * span;
        out.push(crate::json::o(vec![
            ("word", crate::json::s(word)),
            ("start", crate::json::n(round3(cursor))),
            ("end", crate::json::n(round3(cursor + dur))),
        ]));
        cursor += dur;
    }
    out
}

fn round3(n: f64) -> f64 {
    (n * 1000.0).round() / 1000.0
}

pub fn spell_out(text: &str) -> String {
    let digits = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
    ];
    text.split_whitespace()
        .map(|token| {
            token
                .chars()
                .filter_map(|ch| {
                    if let Some(d) = ch.to_digit(10) {
                        Some(digits[d as usize].to_string())
                    } else if ch.is_ascii_alphabetic() {
                        Some(ch.to_uppercase().to_string())
                    } else {
                        None
                    }
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn assert_text(text: &str) -> Result<String> {
    if text.trim().is_empty() {
        return fail(
            "E_NO_TEXT",
            "no text to speak",
            "pass text as arguments, with --text, --file, or on stdin",
        );
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences() {
        let s = split_sentences("Dr. Smith met me. It was 3.14 degrees! Fine?");
        assert_eq!(s.len(), 3);
    }

    #[test]
    fn markdown() {
        let m = strip_markdown("# Hi\n\n**bold** and [link](http://x)");
        assert!(m.contains("Hi"));
        assert!(m.contains("bold"));
        assert!(!m.contains("http"));
    }
}
