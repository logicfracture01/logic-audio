//! Synthesis engine dispatch.

pub mod espeak;
pub mod http;
pub mod native;

use crate::json::Value;
use crate::util::Result;
use crate::voices::Voice;
use std::path::Path;

pub struct SynthRequest<'a> {
    pub engine: &'a str,
    pub text: &'a str,
    pub voice: &'a Voice,
    pub config: &'a Value,
    pub out_file: &'a Path,
    pub work_dir: &'a Path,
    pub instructions: Option<&'a str>,
    pub provider: Option<&'a str>,
}

pub fn synthesize(req: &SynthRequest) -> Result<()> {
    match req.engine {
        "piper" | "native" => native::synth_vits(req),
        "kokoro" => native::synth_kokoro(req),
        "espeak" => espeak::synth_espeak(req),
        "openai" | "elevenlabs" | "http" => http::synth_http(req),
        other => crate::util::fail(
            "E_ENGINE",
            format!("unknown engine \"{other}\""),
            "use auto, kokoro, piper, espeak, openai or elevenlabs",
        ),
    }
}

pub const ENGINES: &[&str] = &[
    "auto", "kokoro", "piper", "native", "espeak", "openai", "elevenlabs",
];

#[allow(dead_code)]
fn _keep(_: &Value) {}
