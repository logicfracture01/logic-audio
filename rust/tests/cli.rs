//! Black-box CLI contract tests.
//!
//! These exercise the JSON envelope, exit codes and the commands that do not
//! need a model or audio tool. Heavier rendering is covered by the parity
//! script in `test/`.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> TempDir {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "logic-audio-rust-{label}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(home: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_logic-audio"))
        .args(args)
        .current_dir(&home.0)
        .env("HOME", &home.0)
        .env("LOGIC_AUDIO_CACHE_DIR", home.0.join("cache"))
        .env("LOGIC_AUDIO_CONFIG_DIR", home.0.join("config"))
        .env("NO_COLOR", "1")
        .output()
        .expect("failed to start logic-audio")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[test]
fn version_is_plain_and_json() {
    let home = TempDir::new("version");
    let plain = run(&home, &["--version"]);
    assert!(plain.status.success());
    assert_eq!(stdout(&plain).trim(), "0.4.0");

    let json = run(&home, &["version", "--json"]);
    assert!(json.status.success());
    let text = stdout(&json);
    assert!(text.contains("\"ok\": true"), "{text}");
    assert!(text.contains("\"version\": \"0.4.0\""), "{text}");
}

#[test]
fn capabilities_exposes_the_stable_schema() {
    let home = TempDir::new("caps");
    let out = run(&home, &["capabilities", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    for key in [
        "commands",
        "engines",
        "errors",
        "exitCodes",
        "formats",
        "limits",
        "markup",
        "presets",
        "recovery",
        "version",
    ] {
        assert!(text.contains(&format!("\"{key}\"")), "missing {key} in {text}");
    }
    assert!(text.contains("\"name\": \"logic-audio\""));
}

#[test]
fn unknown_option_is_a_usage_error() {
    let home = TempDir::new("usage");
    let out = run(&home, &["say", "hello", "--nope", "--json"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("\"ok\": false"), "{text}");
    assert!(text.contains("E_USAGE"), "{text}");
}

#[test]
fn missing_arguments_exit_with_usage() {
    let home = TempDir::new("missing");
    let out = run(&home, &["script", "--json"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stdout(&out).contains("E_USAGE"));
}

#[test]
fn dry_run_plans_without_writing_audio() {
    let home = TempDir::new("dry");
    let out = run(
        &home,
        &[
            "say",
            "Hello from the test suite.",
            "--dry-run",
            "--json",
            "--engine",
            "espeak",
            "--voice",
            "en-us",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("\"dryRun\": true"), "{text}");
    assert!(text.contains("\"segments\""), "{text}");
    assert!(!home.0.join("speech.wav").exists());
}

#[test]
fn cache_and_runs_paths_live_under_the_override() {
    let home = TempDir::new("paths");
    let cache = run(&home, &["cache", "path", "--json"]);
    assert!(cache.status.success(), "{}", stderr(&cache));
    assert!(stdout(&cache).contains(&home.0.join("cache").to_string_lossy().to_string()));

    let runs = run(&home, &["runs", "path", "--json"]);
    assert!(runs.status.success(), "{}", stderr(&runs));
    assert!(stdout(&runs).contains("runs"));
}

#[test]
fn help_topic_lists_options() {
    let home = TempDir::new("help");
    let out = run(&home, &["help", "say"]);
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("logic-audio say"));
    assert!(text.contains("--resume"));
    assert!(text.contains("--true-peak"));
}

#[test]
fn config_init_writes_a_reusable_file() {
    let home = TempDir::new("config");
    let init = run(&home, &["config", "init", "--json"]);
    assert!(init.status.success(), "{}", stderr(&init));
    let user = home.0.join("config").join("config.json");
    assert!(user.exists(), "config init did not write {}", user.display());
    let shown = run(&home, &["config", "show", "--json"]);
    assert!(shown.status.success(), "{}", stderr(&shown));
    assert!(stdout(&shown).contains("\"ok\": true"));
}

#[test]
fn completions_cover_each_shell() {
    let home = TempDir::new("completions");
    for shell in ["bash", "zsh", "fish", "powershell"] {
        let out = run(&home, &["completions", shell]);
        assert!(out.status.success(), "{}: {}", shell, stderr(&out));
        let text = stdout(&out);
        assert!(text.contains("logic-audio"), "{shell}: {text}");
        assert!(text.contains("say"), "{shell}: {text}");
    }
    let json = run(&home, &["completions", "bash", "--json"]);
    assert!(json.status.success(), "{}", stderr(&json));
    assert!(stdout(&json).contains("\"script\""));
}

#[test]
fn inspect_rejects_missing_files() {
    let home = TempDir::new("inspect-missing");
    let out = run(&home, &["inspect", "nope.wav", "--json"]);
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stdout(&out).contains("E_NOT_FOUND"));
}

#[test]
fn capabilities_lists_the_new_commands_and_qa_exit() {
    let home = TempDir::new("caps-new");
    let out = run(&home, &["capabilities", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    for name in ["inspect", "bench", "completions"] {
        assert!(text.contains(&format!("\"{name}\"")), "missing {name} in {text}");
    }
    assert!(text.contains("E_QA"));
    assert!(text.contains("\"QA\": 12"));
}

#[test]
fn invalid_core_and_thermal_modes_are_usage_errors() {
    let home = TempDir::new("cores");
    for (flag, value) in [("--cores", "medium"), ("--thermal", "always")] {
        let out = run(
            &home,
            &["say", "hello", flag, value, "--json", "--engine", "espeak"],
        );
        assert_eq!(out.status.code(), Some(2), "{}: {}", flag, stderr(&out));
        assert!(stdout(&out).contains("E_USAGE"), "{flag}: {}", stdout(&out));
    }
}
