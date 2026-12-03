//! Terminal presentation. Colors only when stdout is a TTY and NO_COLOR is unset.

use crate::util::{bytes, format_duration};
use std::io::IsTerminal;

#[derive(Clone, Copy)]
pub struct Colors {
    pub enabled: bool,
}

impl Colors {
    pub fn new() -> Self {
        let enabled = std::env::var_os("NO_COLOR").is_none() && std::io::stdout().is_terminal();
        Colors { enabled }
    }

    fn wrap(self, open: &str, close: &str, s: &str) -> String {
        if self.enabled {
            format!("\x1b[{}m{}\x1b[{}m", open, s, close)
        } else {
            s.to_string()
        }
    }

    pub fn bold(self, s: &str) -> String {
        self.wrap("1", "22", s)
    }
    pub fn dim(self, s: &str) -> String {
        self.wrap("2", "22", s)
    }
    pub fn red(self, s: &str) -> String {
        self.wrap("31", "39", s)
    }
    pub fn green(self, s: &str) -> String {
        self.wrap("32", "39", s)
    }
    pub fn yellow(self, s: &str) -> String {
        self.wrap("33", "39", s)
    }
    pub fn blue(self, s: &str) -> String {
        self.wrap("34", "39", s)
    }
    pub fn cyan(self, s: &str) -> String {
        self.wrap("36", "39", s)
    }
    pub fn gray(self, s: &str) -> String {
        self.wrap("90", "39", s)
    }
}

pub const BANNER: &str = "  ┌─────────────────────────────────────┐\n  │  L O G I C   A U D I O              │\n  │  speech, mastered · local-first     │\n  └─────────────────────────────────────┘";

pub fn heading(c: Colors, text: &str) -> String {
    format!("\n  {}", c.bold(text))
}

pub fn ok(c: Colors, text: &str) -> String {
    format!("  {} {}", c.green("✓"), text)
}

pub fn info(c: Colors, text: &str) -> String {
    format!("  {} {}", c.blue("•"), text)
}

pub fn warn(c: Colors, text: &str) -> String {
    format!("  {} {}", c.yellow("!"), text)
}

pub fn bad(c: Colors, text: &str) -> String {
    format!("  {} {}", c.red("✗"), text)
}

pub fn kv(c: Colors, pairs: &[(String, String)], indent: &str) -> String {
    let width = pairs.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    pairs
        .iter()
        .map(|(k, v)| format!("{}{}  {}", indent, c.gray(&format!("{:<width$}", k, width = width)), v))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn table(c: Colors, headers: &[&str], rows: &[Vec<String>], indent: &str) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
    }
    let line = |cells: Vec<&str>, color: bool| -> String {
        let mut out = String::from(indent);
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            let padded = format!("{:<width$}", cell, width = widths.get(i).copied().unwrap_or(0));
            if color {
                out.push_str(&c.gray(&padded));
            } else {
                out.push_str(&padded);
            }
        }
        out
    };
    let mut out = vec![line(headers.to_vec(), true)];
    let sep: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
    out.push(line(sep.iter().map(|s| s.as_str()).collect(), true));
    for row in rows {
        out.push(line(row.iter().map(|s| s.as_str()).collect(), false));
    }
    out.join("\n")
}

pub fn speech_result(c: Colors, data: &crate::json::Value) -> String {
    let output = data.get("output").and_then(|v| v.as_str()).unwrap_or("?");
    let duration = data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let engine = data.get("engine").and_then(|v| v.as_str()).unwrap_or("?");
    let voice = data.get("voice").and_then(|v| v.as_str()).unwrap_or("?");
    let size = data.get("bytes").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let cached = data.get("cached").and_then(|v| v.as_bool()).unwrap_or(false);
    let mut bits = vec![
        c.green("✓"),
        c.bold(output),
        format_duration(duration),
        format!("{engine} · {voice}"),
    ];
    if size > 0.0 {
        bits.push(bytes(size));
    }
    if cached {
        bits.push(c.gray("cached"));
    }
    format!("  {}", bits.join(&c.gray("  ·  ")))
}

pub fn progress(current: usize, total: usize, label: &str, c: Colors) {
    if !c.enabled {
        return;
    }
    let width = 18usize;
    let filled = ((current as f64 / total.max(1) as f64) * width as f64).round() as usize;
    let bar = "█".repeat(filled.min(width)) + &"░".repeat(width.saturating_sub(filled));
    let mut stderr = std::io::stderr();
    use std::io::Write;
    let _ = write!(
        stderr,
        "\r  {} {}/{} {}   ",
        c.cyan(&bar),
        current,
        total,
        c.gray(label)
    );
    if current >= total {
        let _ = writeln!(stderr);
    }
}
