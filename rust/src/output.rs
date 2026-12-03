//! JSON and human output, exit-code-aware error rendering.

use crate::json::{self, Value};
use crate::util::{now_iso, VERSION};
use std::io::Write;
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct Out {
    pub json: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub started: Instant,
    pub loaded_at: Instant,
}

impl Default for Out {
    fn default() -> Self {
        Out {
            json: false,
            quiet: false,
            verbose: false,
            started: Instant::now(),
            loaded_at: Instant::now(),
        }
    }
}

impl Out {
    pub fn configure(json: bool, quiet: bool, verbose: bool) {
        let _ = (json, quiet, verbose, now_iso());
    }

    pub fn human(&self, line: &str) {
        if self.json || self.quiet {
            return;
        }
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "{}", line);
    }

    pub fn debug_line(&self, line: &str) {
        if !self.verbose || self.json || self.quiet {
            return;
        }
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "{}", line);
    }

    pub fn elapsed_ms(&self) -> i64 {
        self.started.elapsed().as_millis() as i64
    }

    pub fn emit(&self, command: &str, data: &Value, warnings: &[String]) {
        if self.json {
            let mut env = Value::Obj(Default::default());
            env.set("ok", Value::Bool(true));
            env.set("command", Value::Str(command.to_string()));
            env.set("version", Value::Str(VERSION.to_string()));
            env.set("elapsedMs", Value::Num(self.elapsed_ms() as f64));
            if !warnings.is_empty() {
                env.set(
                    "warnings",
                    Value::Arr(warnings.iter().map(|w| Value::Str(w.clone())).collect()),
                );
            }
            env.set("data", data.clone());
            let mut stdout = std::io::stdout();
            let _ = writeln!(stdout, "{}", env.pretty());
        } else if !warnings.is_empty() && !self.quiet {
            for w in warnings {
                let mut stderr = std::io::stderr();
                let _ = writeln!(stderr, "  warn: {}", w);
            }
        }
    }

    pub fn emit_error(&self, command: &str, err: &crate::util::LogicError) {
        if self.json {
            let mut envelope = Value::Obj(Default::default());
            envelope.set("ok", Value::Bool(false));
            envelope.set("command", Value::Str(command.to_string()));
            envelope.set("version", Value::Str(VERSION.to_string()));
            envelope.set(
                "elapsedMs",
                Value::Num(self.loaded_at.elapsed().as_millis() as f64),
            );
            let mut obj = Value::Obj(Default::default());
            obj.set("code", Value::Str(err.code.clone()));
            obj.set("message", Value::Str(err.message.clone()));
            if !err.hint.is_empty() {
                obj.set("hint", Value::Str(err.hint.clone()));
            }
            if let Some(id) = &err.run_id {
                obj.set("runId", Value::Str(id.clone()));
            }
            if let Some(dir) = &err.state_dir {
                obj.set("stateDir", Value::Str(dir.clone()));
            }
            envelope.set("error", obj);
            let mut stdout = std::io::stdout();
            let _ = writeln!(stdout, "{}", envelope.pretty());
            return;
        }
        if self.quiet {
            return;
        }
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "\n  [{}] {}", err.code, err.message);
        if !err.hint.is_empty() {
            let _ = writeln!(stderr, "  hint: {}", err.hint);
        }
        if std::env::var("LOGIC_AUDIO_DEBUG").is_ok() {
            let _ = writeln!(stderr, "\n{}", err);
        }
    }
}

/// Convenience for direct JSON prints (used by `version` in JSON mode).
pub fn write_json(value: &Value) {
    let mut stdout = std::io::stdout();
    let _ = writeln!(stdout, "{}", value.pretty());
}

pub fn json_from_pairs(pairs: Vec<(&str, Value)>) -> Value {
    json::o(pairs)
}
