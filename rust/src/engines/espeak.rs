//! eSpeak-ng fallback engine.

use crate::config::{espeak_binary, nested_num, nested_str};
use crate::engines::SynthRequest;
use crate::util::{ensure_dir, fail, file_size, random_hex, safe_unlink, Result};
use std::fs;
use std::process::{Command, Stdio};

pub fn synth_espeak(req: &SynthRequest) -> Result<()> {
    let Some(bin) = espeak_binary(req.config) else {
        return fail("E_ENGINE", "espeak-ng is not installed", "pkg install espeak-ng");
    };
    ensure_dir(req.work_dir)?;
    let input_file = req
        .work_dir
        .join(format!("espeak-{}.txt", random_hex(4)));
    fs::write(&input_file, req.text)
        .map_err(|e| crate::util::io_err("cannot write espeak input", e))?;

    let name = if req.voice.name.is_empty() {
        nested_str(req.config, "espeak", "voice").unwrap_or_else(|| "en-us".into())
    } else {
        req.voice.name.clone()
    };
    let rate = nested_num(req.config, "espeak", "rateWpm", 172.0).round() as i64;
    let pitch = nested_num(req.config, "espeak", "pitch", 50.0).round() as i64;
    let amp = nested_num(req.config, "espeak", "amplitude", 110.0).round() as i64;

    let out = Command::new(&bin)
        .arg("-f")
        .arg(&input_file)
        .arg("-w")
        .arg(req.out_file)
        .arg("-v")
        .arg(&name)
        .arg("-s")
        .arg(rate.to_string())
        .arg("-p")
        .arg(pitch.to_string())
        .arg("-a")
        .arg(amp.to_string())
        .stdin(Stdio::null())
        .output();
    safe_unlink(&input_file);
    let out = match out {
        Ok(o) => o,
        Err(e) => {
            return fail(
                "E_ENGINE",
                format!("espeak could not start: {e}"),
                "pkg install espeak-ng",
            )
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let text = if stderr.trim().is_empty() { stdout } else { stderr };
        let tail: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = tail[tail.len().saturating_sub(4)..].join("\n");
        return fail(
            "E_ENGINE",
            format!("espeak failed (exit {})", out.status.code().unwrap_or(-1)),
            if tail.is_empty() {
                format!("check the voice name \"{name}\"")
            } else {
                tail
            },
        );
    }
    if file_size(req.out_file) == 0 {
        return fail("E_ENGINE", "espeak produced no audio", "");
    }
    Ok(())
}
