//! Cloud TTS providers (OpenAI-compatible and ElevenLabs) via curl.

use crate::engines::SynthRequest;
use crate::json::{self, Value};
use crate::util::{ensure_dir, fail, random_hex, safe_unlink, Result};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

fn default_base_url(kind: &str) -> &'static str {
    if kind == "elevenlabs" {
        "https://api.elevenlabs.io/v1"
    } else {
        "https://api.openai.com/v1"
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn provider_spec<'a>(config: &'a Value, name: &str) -> Option<Value> {
    config.get("providers").and_then(|v| v.get(name)).cloned()
}

pub fn synth_http(req: &SynthRequest) -> Result<()> {
    let name = req
        .provider
        .map(|s| s.to_string())
        .or_else(|| req.voice.provider.clone())
        .unwrap_or_else(|| req.voice.engine.clone());
    let provider = provider_spec(req.config, &name);
    let Some(provider) = provider else {
        return fail(
            "E_CONFIG",
            format!("no provider configured for \"{name}\""),
            "add it under providers in ~/.config/logic-audio/config.json",
        );
    };
    let key_env = provider
        .get("apiKeyEnv")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let api_key = std::env::var(key_env)
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            provider
                .get("apiKey")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        });
    let Some(api_key) = api_key else {
        return fail(
            "E_ENGINE",
            format!("{name} needs an API key"),
            format!(
                "export {} before running",
                if key_env.is_empty() {
                    "the provider API key env var"
                } else {
                    key_env
                }
            ),
        );
    };

    let kind = provider
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or(&name)
        .to_lowercase();
    let base_url = provider
        .get("baseURL")
        .and_then(|v| v.as_str())
        .unwrap_or(default_base_url(&kind))
        .trim_end_matches('/')
        .to_string();
    let timeout_ms = provider
        .get("timeoutMs")
        .and_then(|v| v.as_i64())
        .unwrap_or(120000);
    ensure_dir(req.work_dir)?;

    if kind == "openai" {
        let model = req
            .voice
            .model
            .clone()
            .or_else(|| provider.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| "tts-1".into());
        let voice_name = if req.voice.name.is_empty() {
            provider
                .get("voice")
                .and_then(|v| v.as_str())
                .unwrap_or("alloy")
                .to_string()
        } else {
            req.voice.name.clone()
        };
        let mut body = json::o(vec![
            ("model", json::s(&model)),
            ("input", json::s(req.text)),
            ("voice", json::s(&voice_name)),
            ("response_format", json::s("wav")),
        ]);
        let instructions = req
            .instructions
            .map(|s| s.to_string())
            .or_else(|| provider.get("instructions").and_then(|v| v.as_str()).map(|s| s.to_string()));
        if let Some(i) = instructions {
            body.set("instructions", json::s(i));
        }
        if let Some(speed) = provider.get("speed").and_then(|v| v.as_f64()) {
            body.set("speed", json::n(speed));
        }
        let url = format!("{base_url}/audio/speech");
        let headers = vec![("Authorization".to_string(), format!("Bearer {api_key}"))];
        let data = post_json(&url, &body, &headers, timeout_ms)?;
        fs::write(req.out_file, &data)
            .map_err(|e| crate::util::io_err("cannot write provider audio", e))?;
        return Ok(());
    }

    if kind == "elevenlabs" {
        let voice_id = if req.voice.name.is_empty() {
            provider
                .get("voice")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        } else {
            Some(req.voice.name.clone())
        };
        let Some(voice_id) = voice_id else {
            return fail(
                "E_USAGE",
                "elevenlabs needs a voice id",
                "pass --voice <id> or set providers.elevenlabs.voice",
            );
        };
        let model = req
            .voice
            .model
            .clone()
            .or_else(|| provider.get("model").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .unwrap_or_else(|| "eleven_multilingual_v2".into());
        let mut body = json::o(vec![
            ("text", json::s(req.text)),
            ("model_id", json::s(&model)),
        ]);
        if let Some(settings) = provider.get("settings") {
            if settings.is_object() {
                body.set("voice_settings", settings.clone());
            }
        }
        let output_format = provider
            .get("outputFormat")
            .and_then(|v| v.as_str())
            .unwrap_or("mp3_44100_128");
        if output_format.starts_with("pcm") {
            return fail(
                "E_CONFIG",
                "raw PCM ElevenLabs output is not supported",
                "use mp3_44100_128 or wav_44100 as outputFormat",
            );
        }
        let url = format!(
            "{base_url}/text-to-speech/{}?output_format={}",
            percent_encode(&voice_id),
            percent_encode(output_format)
        );
        let headers = vec![("xi-api-key".to_string(), api_key)];
        let data = post_json(&url, &body, &headers, timeout_ms)?;
        fs::write(req.out_file, &data)
            .map_err(|e| crate::util::io_err("cannot write provider audio", e))?;
        return Ok(());
    }

    fail(
        "E_CONFIG",
        format!("provider \"{name}\" has unsupported type \"{kind}\""),
        "supported types: openai, elevenlabs",
    )
}

fn post_json(url: &str, body: &Value, headers: &[(String, String)], timeout_ms: i64) -> Result<Vec<u8>> {
    let tmp = std::env::temp_dir().join(format!(
        "logic-audio-http-{}-{}.bin",
        std::process::id(),
        random_hex(4)
    ));
    let mut last_error = String::new();
    for attempt in 0..3 {
        let mut cmd = Command::new("curl");
        cmd.arg("-sS")
            .arg("-L")
            .arg("--max-time")
            .arg(((timeout_ms.max(1000)) / 1000).to_string())
            .arg("-X")
            .arg("POST")
            .arg("-H")
            .arg("Content-Type: application/json");
        for (k, v) in headers {
            cmd.arg("-H").arg(format!("{k}: {v}"));
        }
        cmd.arg("--data-binary")
            .arg("@-")
            .arg("-o")
            .arg(&tmp)
            .arg("-w")
            .arg("%{http_code}")
            .arg(url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                safe_unlink(&tmp);
                return fail("E_NETWORK", format!("cannot run curl: {e}"), "install curl");
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let data = body.compact();
            let _ = stdin.write_all(data.as_bytes());
        }
        let out = match child.wait_with_output() {
            Ok(o) => o,
            Err(e) => {
                safe_unlink(&tmp);
                return fail("E_NETWORK", format!("provider request failed: {e}"), "");
            }
        };
        let status_text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let status: i64 = status_text.parse().unwrap_or(0);
        if !out.status.success() {
            last_error = String::from_utf8_lossy(&out.stderr).to_string();
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(600 * (attempt as u64 + 1)));
                continue;
            }
            safe_unlink(&tmp);
            // Node reports the host (with port), not the full request URL.
            return fail("E_NETWORK", format!("cannot reach {}", url_host(url)), last_error);
        }
        if (200..300).contains(&status) {
            let data = fs::read(&tmp).unwrap_or_default();
            safe_unlink(&tmp);
            return Ok(data);
        }
        let detail = fs::read_to_string(&tmp).unwrap_or_default();
        let detail = error_detail(&detail);
        if (status == 429 || status >= 500) && attempt < 2 {
            last_error = format!("{status} {detail}");
            std::thread::sleep(Duration::from_millis(1200 * (attempt as u64 + 1)));
            continue;
        }
        safe_unlink(&tmp);
        return fail(
            "E_NETWORK",
            format!("TTS provider error ({status} {})", http_status_text(status)),
            if detail.is_empty() {
                "check the provider settings and API key".into()
            } else {
                detail.chars().take(400).collect::<String>()
            },
        );
    }
    safe_unlink(&tmp);
    fail(
        "E_NETWORK",
        "TTS provider request failed",
        if last_error.is_empty() {
            "unknown error".into()
        } else {
            last_error
        },
    )
}

fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(rest).to_string()
}

/// curl only reports the numeric status; Node gets the canonical reason phrase
/// from its HTTP client. Map the common ones so error messages stay identical.
fn http_status_text(status: i64) -> &'static str {
    match status {
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

fn error_detail(text: &str) -> String {
    if let Ok(v) = json::parse(text) {
        if let Some(msg) = v
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return msg.to_string();
        }
        if let Some(msg) = v
            .get("detail")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return msg.to_string();
        }
        if let Some(msg) = v.get("message").and_then(|m| m.as_str()) {
            return msg.to_string();
        }
        return v.compact().chars().take(400).collect();
    }
    text.chars().take(400).collect()
}
