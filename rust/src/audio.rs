//! ffmpeg/ffprobe audio pipeline: probing, processing, mastering, playback.

use crate::json::{self, Value};
use crate::util::{
    bytes, clamp, ensure_dir, fail, file_exists, file_size, random_hex, Result,
};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn ffmpeg_bin() -> String {
    std::env::var("LOGIC_AUDIO_FFMPEG").unwrap_or_else(|_| "ffmpeg".into())
}

pub fn ffprobe_bin() -> String {
    std::env::var("LOGIC_AUDIO_FFPROBE").unwrap_or_else(|_| "ffprobe".into())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub ext: &'static str,
    pub mime: &'static str,
    pub lossy: bool,
}

pub fn format_info(name: &str) -> Option<Format> {
    Some(match name {
        "wav" => Format { ext: "wav", mime: "audio/wav", lossy: false },
        "mp3" => Format { ext: "mp3", mime: "audio/mpeg", lossy: true },
        "ogg" => Format { ext: "ogg", mime: "audio/ogg", lossy: true },
        "opus" => Format { ext: "opus", mime: "audio/opus", lossy: true },
        "flac" => Format { ext: "flac", mime: "audio/flac", lossy: false },
        _ => return None,
    })
}

pub fn format_names() -> Vec<&'static str> {
    vec!["wav", "mp3", "ogg", "opus", "flac"]
}

#[derive(Default, Debug, Clone)]
pub struct MediaInfo {
    pub duration: f64,
    pub size: f64,
    pub format: String,
    pub sample_rate: f64,
    pub channels: f64,
    pub codec: String,
    pub bit_rate: f64,
    pub has_audio: bool,
}

pub struct CmdOutput {
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub timed_out: bool,
    pub error: Option<String>,
}

pub fn run_cmd(
    bin: &str,
    args: &[String],
    input: Option<&[u8]>,
    timeout_ms: u64,
    env: Option<&[(String, String)]>,
) -> CmdOutput {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(extra) = env {
        for (k, v) in extra {
            cmd.env(k, v);
        }
    }
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return CmdOutput {
                status: None,
                stdout: Vec::new(),
                stderr: String::new(),
                timed_out: false,
                error: Some(e.to_string()),
            }
        }
    };
    // Write stdin in a thread to avoid deadlock on large inputs.
    let mut child = child;
    let stdin_handle = if let Some(data) = input {
        if let Some(mut si) = child.stdin.take() {
            let owned = data.to_vec();
            Some(std::thread::spawn(move || {
                let _ = si.write_all(&owned);
            }))
        } else {
            None
        }
    } else {
        None
    };
    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if timeout_ms > 0 && start.elapsed() >= Duration::from_millis(timeout_ms) {
                    let _ = child.kill();
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                return CmdOutput {
                    status: None,
                    stdout: Vec::new(),
                    stderr: String::new(),
                    timed_out,
                    error: Some(e.to_string()),
                }
            }
        }
    }
    let out = child.wait_with_output();
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    match out {
        Ok(o) => CmdOutput {
            status: o.status.code(),
            stdout: o.stdout,
            stderr: String::from_utf8_lossy(&o.stderr).to_string(),
            timed_out,
            error: None,
        },
        Err(e) => CmdOutput {
            status: None,
            stdout: Vec::new(),
            stderr: String::new(),
            timed_out,
            error: Some(e.to_string()),
        },
    }
}

pub fn has_ffmpeg() -> Option<String> {
    let out = run_cmd(&ffmpeg_bin(), &["-version".into()], None, 15000, None);
    if out.status == Some(0) {
        out.stdout
            .split(|b| *b == b'\n')
            .next()
            .map(|s| String::from_utf8_lossy(s).to_string())
    } else {
        None
    }
}

pub fn has_ffprobe() -> Option<String> {
    let out = run_cmd(&ffprobe_bin(), &["-version".into()], None, 15000, None);
    if out.status == Some(0) {
        out.stdout
            .split(|b| *b == b'\n')
            .next()
            .map(|s| String::from_utf8_lossy(s).to_string())
    } else {
        None
    }
}

pub fn run_ffmpeg(args: &[String], timeout_ms: u64) -> Result<CmdOutput> {
    let mut full = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];
    full.extend(args.iter().cloned());
    let out = run_cmd(&ffmpeg_bin(), &full, None, timeout_ms, None);
    if let Some(err) = &out.error {
        return fail(
            "E_FFMPEG",
            format!("could not run ffmpeg: {err}"),
            "install ffmpeg (pkg install ffmpeg)",
        );
    }
    if out.timed_out {
        return fail("E_FFMPEG", "ffmpeg timed out", "raise --timeout or split the job");
    }
    if out.status != Some(0) {
        let tail = tail_lines(&out.stderr, 6);
        return fail(
            "E_FFMPEG",
            format!("ffmpeg failed (exit {})", out.status.unwrap_or(-1)),
            if tail.is_empty() {
                "run with LOGIC_AUDIO_DEBUG=1 for details".into()
            } else {
                tail
            },
        );
    }
    Ok(out)
}

fn tail_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

pub fn probe(file: &Path) -> Result<MediaInfo> {
    let args = vec![
        "-v".into(),
        "error".into(),
        "-show_entries".into(),
        "stream=index,codec_type,codec_name,sample_rate,channels,bit_rate:format=duration,size,format_name,bit_rate".into(),
        "-of".into(),
        "json".into(),
        file.to_string_lossy().to_string(),
    ];
    let out = run_cmd(&ffprobe_bin(), &args, None, 30000, None);
    if out.status != Some(0) {
        return fail(
            "E_FFMPEG",
            format!("cannot probe {}", file.display()),
            tail_lines(&out.stderr, 3),
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let data = json::parse(&text).map_err(|e| {
        crate::util::LogicError::new(
            "E_FFMPEG",
            format!("cannot parse ffprobe output for {}", file.display()),
            e,
        )
    })?;
    let fmt = data.get("format").cloned().unwrap_or_else(|| json::o(vec![]));
    let streams = data.get("streams").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let audio = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|v| v.as_str()) == Some("audio"));
    Ok(MediaInfo {
        duration: fmt.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
        size: fmt.get("size").and_then(|v| v.as_f64()).unwrap_or(0.0),
        format: fmt.get("format_name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        sample_rate: audio.and_then(|a| a.get("sample_rate").and_then(|v| v.as_f64())).unwrap_or(0.0),
        channels: audio.and_then(|a| a.get("channels").and_then(|v| v.as_f64())).unwrap_or(0.0),
        codec: audio.and_then(|a| a.get("codec_name").and_then(|v| v.as_str())).unwrap_or("").to_string(),
        bit_rate: audio
            .and_then(|a| a.get("bit_rate").and_then(|v| v.as_f64()))
            .or_else(|| fmt.get("bit_rate").and_then(|v| v.as_f64()))
            .unwrap_or(0.0),
        has_audio: audio.is_some(),
    })
}

pub fn duration(file: &Path) -> f64 {
    probe(file).map(|i| i.duration).unwrap_or(0.0)
}

pub fn temp_dir(prefix: &str) -> PathBuf {
    let base = std::env::var("TMPDIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::util::cache_dir().join("tmp"));
    let dir = base.join(format!("{prefix}-{}-{}", std::process::id(), random_hex(4)));
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn convert_to_wav(input: &Path, output: &Path, sample_rate: f64, trim_silence: bool, highpass: f64) -> Result<()> {
    let mut filters: Vec<String> = Vec::new();
    if trim_silence {
        filters.push("silenceremove=start_periods=1:start_duration=0:start_threshold=-55dB:start_silence=0.02".into());
        filters.push("areverse".into());
        filters.push("silenceremove=start_periods=1:start_duration=0:start_threshold=-55dB:start_silence=0.02".into());
        filters.push("areverse".into());
    }
    if highpass > 0.0 {
        filters.push(format!("highpass=f={}", highpass as i64));
    }
    filters.push(format!("aresample={}", sample_rate as i64));
    filters.push("aformat=sample_fmts=s16:channel_layouts=mono".into());
    run_ffmpeg(
        &[
            "-i".into(),
            input.to_string_lossy().into(),
            "-vn".into(),
            "-af".into(),
            filters.join(","),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            format!("{}", sample_rate as i64),
            "-c:a".into(),
            "pcm_s16le".into(),
            output.to_string_lossy().into(),
        ],
        900000,
    )?;
    Ok(())
}

pub fn process_chunk(input: &Path, output: &Path, rate: f64, pitch: f64, volume: f64, lowpass: f64, sample_rate: f64) -> Result<()> {
    let mut filters: Vec<String> = Vec::new();
    filters.push("silenceremove=start_periods=1:start_duration=0:start_threshold=-50dB:start_silence=0.03".into());
    filters.push("areverse".into());
    filters.push("silenceremove=start_periods=1:start_duration=0:start_threshold=-50dB:start_silence=0.03".into());
    filters.push("areverse".into());
    filters.push("highpass=f=70".into());
    if (rate - 1.0).abs() > f64::EPSILON || pitch.abs() > f64::EPSILON {
        let pitch_factor = 2f64.powf(clamp(pitch, -12.0, 12.0) / 12.0);
        filters.push(format!(
            "rubberband=tempo={:.5}:pitch={:.6}:transients=crisp:detector=compound:channels=together",
            clamp(rate, 0.25, 4.0),
            pitch_factor
        ));
    }
    if volume.abs() > f64::EPSILON {
        filters.push(format!("volume={:.2}dB", clamp(volume, -60.0, 12.0)));
    }
    if lowpass > 0.0 {
        filters.push(format!("lowpass=f={}", lowpass as i64));
    }
    filters.push(format!("aresample={}", sample_rate as i64));
    filters.push("aformat=sample_fmts=s16:channel_layouts=mono".into());
    run_ffmpeg(
        &[
            "-i".into(),
            input.to_string_lossy().into(),
            "-af".into(),
            filters.join(","),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            format!("{}", sample_rate as i64),
            "-c:a".into(),
            "pcm_s16le".into(),
            output.to_string_lossy().into(),
        ],
        900000,
    )?;
    Ok(())
}

pub fn detect_silences(file: &Path, noise: f64, min_duration: f64) -> Vec<(f64, f64)> {
    let args = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "info".into(),
        "-y".into(),
        "-i".into(),
        file.to_string_lossy().into(),
        "-af".into(),
        format!("silencedetect=noise={}dB:d={}", noise, min_duration),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let out = run_cmd(&ffmpeg_bin(), &args, None, 120000, None);
    if out.status != Some(0) {
        return Vec::new();
    }
    let mut silences = Vec::new();
    let mut open: Option<f64> = None;
    for line in out.stderr.lines() {
        if let Some(pos) = line.find("silence_start:") {
            let rest = &line[pos + "silence_start:".len()..];
            if let Some(tok) = rest.split_whitespace().next() {
                open = tok.trim().parse().ok();
            }
        } else if let Some(pos) = line.find("silence_end:") {
            let rest = &line[pos + "silence_end:".len()..];
            if let Some(tok) = rest.split_whitespace().next() {
                if let (Some(start), Ok(end)) = (open.take(), tok.trim().parse::<f64>()) {
                    silences.push((start, end));
                }
            }
        }
    }
    silences
}

pub fn write_silence(ms: f64, output: &Path, sample_rate: f64) -> Result<()> {
    let sec = (ms / 1000.0).max(0.001);
    run_ffmpeg(
        &[
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            format!("anullsrc=r={}:cl=mono", sample_rate as i64),
            "-t".into(),
            format!("{:.3}", sec),
            "-c:a".into(),
            "pcm_s16le".into(),
            "-ar".into(),
            format!("{}", sample_rate as i64),
            output.to_string_lossy().into(),
        ],
        300000,
    )?;
    Ok(())
}

pub fn concat_wavs(files: &[PathBuf], output: &Path, sample_rate: f64) -> Result<()> {
    if files.is_empty() {
        return fail("E_INTERNAL", "nothing to concatenate", "");
    }
    if files.len() == 1 {
        fs::copy(&files[0], output).map_err(|e| crate::util::io_err("copy failed", e))?;
        return Ok(());
    }
    let mut args: Vec<String> = Vec::new();
    for f in files {
        args.push("-i".into());
        args.push(f.to_string_lossy().into());
    }
    let graph = (0..files.len())
        .map(|i| format!("[{i}:a]"))
        .collect::<String>()
        + &format!("concat=n={}:v=0:a=1[out]", files.len());
    args.extend([
        "-filter_complex".into(),
        graph,
        "-map".into(),
        "[out]".into(),
        "-ac".into(),
        "1".into(),
        "-ar".into(),
        format!("{}", sample_rate as i64),
        "-c:a".into(),
        "pcm_s16le".into(),
        output.to_string_lossy().into(),
    ]);
    run_ffmpeg(&args, 900000)?;
    Ok(())
}

fn format_args(format: &str, sample_rate: f64) -> Result<(Vec<String>, &'static str)> {
    let info = format_info(format).ok_or_else(|| {
        crate::util::LogicError::new(
            "E_USAGE",
            format!("unsupported format \"{format}\""),
            "use wav, mp3, ogg, opus, flac",
        )
    })?;
    let codec = match format {
        "mp3" => vec!["-c:a".into(), "libmp3lame".into(), "-b:a".into(), "192k".into(), "-ar".into(), "44100".into()],
        "ogg" | "opus" => vec!["-c:a".into(), "libopus".into(), "-b:a".into(), "112k".into(), "-ar".into(), "48000".into()],
        "flac" => vec!["-c:a".into(), "flac".into(), "-compression_level".into(), "8".into(), "-ar".into(), format!("{}", sample_rate as i64)],
        _ => vec!["-c:a".into(), "pcm_s16le".into(), "-ar".into(), format!("{}", sample_rate as i64)],
    };
    Ok((codec, info.ext))
}

pub fn build_prefilter(opts: &MasterOpts) -> Vec<String> {
    let mut filters: Vec<String> = Vec::new();
    if opts.highpass > 0.0 {
        filters.push(format!("highpass=f={}", opts.highpass as i64));
    }
    if opts.denoise {
        filters.push("afftdn=nf=-25".into());
    }
    if opts.lowpass > 0.0 {
        filters.push(format!("lowpass=f={}", opts.lowpass as i64));
    }
    if opts.deess {
        filters.push("deesser=i=0.35:m=0.5:f=0.5".into());
    }
    if opts.bass.abs() > f64::EPSILON {
        filters.push(format!("bass=g={:.2}:f=180:w=0.7", opts.bass));
    }
    filters.push("equalizer=f=240:t=q:w=1:g=-1.2".into());
    if opts.presence.abs() > f64::EPSILON {
        filters.push(format!(
            "equalizer=f=3000:t=q:w=1.2:g={:.2}",
            opts.presence
        ));
    }
    let comp = clamp(opts.comp, 0.0, 1.0);
    if comp > 0.0 {
        filters.push(format!(
            "acompressor=threshold={:.1}dB:ratio={:.1}:attack=8:release=120:makeup={:.1}dB",
            -12.0 - comp * 12.0,
            1.5 + comp * 3.0,
            comp * 2.0
        ));
    }
    if opts.room != "none" {
        if let Some(echo) = room_filter(&opts.room) {
            filters.push(echo.to_string());
        }
    }
    if opts.fade_in > 0.0 {
        filters.push(format!("afade=t=in:st=0:d={:.2}", opts.fade_in));
    }
    if opts.fade_out > 0.0 {
        let start = (opts.total_duration - opts.fade_out).max(0.0);
        filters.push(format!("afade=t=out:st={:.3}:d={:.2}", start, opts.fade_out));
    }
    filters
}

pub fn room_filter(room: &str) -> Option<&'static str> {
    match room {
        "small" => Some("aecho=0.7:0.8:11|19:0.10|0.06"),
        "medium" => Some("aecho=0.7:0.8:23|41:0.16|0.11"),
        "large" => Some("aecho=0.7:0.82:43|71:0.24|0.16"),
        _ => None,
    }
}

#[derive(Default, Debug, Clone)]
pub struct Loudness {
    pub integrated_lufs: Option<f64>,
    pub lra: Option<f64>,
    pub true_peak_db: Option<f64>,
}

pub fn analyze_loudness(input: &Path) -> Option<Loudness> {
    let args = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "info".into(),
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().into(),
        "-af".into(),
        "ebur128=peak=true".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ];
    let out = run_cmd(&ffmpeg_bin(), &args, None, 900000, None);
    if out.status != Some(0) {
        return None;
    }
    Some(parse_ebur128(&out.stderr))
}

pub fn parse_ebur128(text: &str) -> Loudness {
    let idx = text.rfind("Summary:").map(|i| i).unwrap_or(0);
    let summary = &text[idx..];
    Loudness {
        integrated_lufs: find_metric(summary, "I:", "LUFS"),
        lra: find_metric(summary, "LRA:", "LU"),
        true_peak_db: find_metric(summary, "Peak:", "dBFS"),
    }
}

fn find_metric(text: &str, label: &str, unit: &str) -> Option<f64> {
    let pos = text.find(label)?;
    let after = &text[pos + label.len()..];
    let token = after.split_whitespace().next()?;
    let value = token.trim();
    inff(value).and_then(|v| {
        let rest = after.trim_start();
        if rest.to_lowercase().contains(&unit.to_lowercase()) {
            Some(v)
        } else {
            Some(v)
        }
    })
}

fn inff(s: &str) -> Option<f64> {
    if s.contains("inf") || s.contains("INF") {
        return Some(if s.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY });
    }
    s.trim().parse::<f64>().ok()
}

#[derive(Clone, Debug)]
pub struct MasterOpts {
    pub format: String,
    pub sample_rate: f64,
    pub lufs: f64,
    pub true_peak: f64,
    pub normalize: bool,
    pub presence: f64,
    pub bass: f64,
    pub comp: f64,
    pub deess: bool,
    pub denoise: bool,
    pub room: String,
    pub lowpass: f64,
    pub highpass: f64,
    pub fade_in: f64,
    pub fade_out: f64,
    pub total_duration: f64,
    pub work_dir: Option<PathBuf>,
}

impl Default for MasterOpts {
    fn default() -> Self {
        MasterOpts {
            format: "wav".into(),
            sample_rate: 44100.0,
            lufs: -16.0,
            true_peak: -1.5,
            normalize: true,
            presence: 1.0,
            bass: 0.0,
            comp: 0.4,
            deess: true,
            denoise: false,
            room: "none".into(),
            lowpass: 0.0,
            highpass: 75.0,
            fade_in: 0.0,
            fade_out: 0.0,
            total_duration: 0.0,
            work_dir: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MasterResult {
    pub file: PathBuf,
    pub target_lufs: f64,
    pub measured: Loudness,
    pub achieved_lufs: Option<f64>,
    pub true_peak_db: Option<f64>,
    pub target_met: bool,
    pub normalize: bool,
    pub warning: Option<String>,
}

pub fn master(input: &Path, output: &str, opts: &MasterOpts) -> Result<MasterResult> {
    let info = format_info(&opts.format).ok_or_else(|| {
        crate::util::LogicError::new("E_USAGE", format!("unsupported format \"{}\"", opts.format), "")
    })?;
    let (codec, ext) = format_args(&opts.format, opts.sample_rate)?;
    let total_duration = if opts.total_duration > 0.0 {
        opts.total_duration
    } else {
        duration(input)
    };
    let mut pre = opts.clone();
    pre.total_duration = total_duration;
    let prefilter = build_prefilter(&pre);

    let lossy = info.lossy;
    let ceiling = opts.true_peak - if lossy { 1.4 } else { 1.2 };
    let limit = clamp(10f64.powf(-ceiling.abs() / 20.0), 0.5, 0.99);

    let owned_work = opts.work_dir.is_none();
    let work_dir = opts
        .work_dir
        .clone()
        .unwrap_or_else(|| temp_dir("logic-audio-master"));
    ensure_dir(&work_dir)?;
    let dest = if output == "-" {
        work_dir.join(format!("stdout-{}.{}", random_hex(4), ext))
    } else {
        PathBuf::from(output)
    };
    if let Some(parent) = dest.parent() {
        ensure_dir(parent)?;
    }
    let tmp = if output == "-" {
        dest.clone()
    } else {
        dest.with_file_name(format!(
            ".tmp-{}-{}.{}",
            std::process::id(),
            random_hex(4),
            ext
        ))
    };

    let clean = work_dir.join(format!("clean-{}.wav", random_hex(4)));
    let result = (|| -> Result<MasterResult> {
        run_ffmpeg(
            &[
                "-i".into(),
                input.to_string_lossy().into(),
                "-vn".into(),
                "-af".into(),
                if prefilter.is_empty() { "anull".into() } else { prefilter.join(",") },
                "-ac".into(),
                "1".into(),
                "-ar".into(),
                format!("{}", opts.sample_rate as i64),
                "-c:a".into(),
                "pcm_s16le".into(),
                clean.to_string_lossy().into(),
            ],
            900000,
        )?;
        let measured = analyze_loudness(&clean).unwrap_or_default();
        let mut tuned_file = clean.clone();
        let mut tuned = measured.clone();

        let render = |gain_db: f64, file: &Path| -> Result<Loudness> {
            let mut chain: Vec<String> = Vec::new();
            if gain_db.abs() > 0.001 {
                chain.push(format!("volume={:.3}dB", gain_db));
            }
            chain.push(format!(
                "alimiter=limit={:.4}:attack=5:release=50:level=false",
                limit
            ));
            run_ffmpeg(
                &[
                    "-i".into(),
                    clean.to_string_lossy().into(),
                    "-vn".into(),
                    "-af".into(),
                    chain.join(","),
                    "-ac".into(),
                    "1".into(),
                    "-ar".into(),
                    format!("{}", opts.sample_rate as i64),
                    "-c:a".into(),
                    "pcm_s16le".into(),
                    file.to_string_lossy().into(),
                ],
                900000,
            )?;
            Ok(analyze_loudness(file).unwrap_or_default())
        };

        if opts.normalize {
            if let Some(initial) = measured.integrated_lufs {
                if initial.is_finite() {
                    let mut gain_db = opts.lufs - initial;
                    let mut best: Option<(PathBuf, Loudness, f64)> = None;
                    for attempt in 0..7 {
                        let candidate = work_dir.join(format!("loud-{attempt}.wav"));
                        let analysis = render(gain_db, &candidate)?;
                        let Some(analysis_lufs) = analysis.integrated_lufs else { break };
                        if !analysis_lufs.is_finite() {
                            break;
                        }
                        let delta = opts.lufs - analysis_lufs;
                        if best.as_ref().map(|b| delta.abs() < b.2).unwrap_or(true) {
                            best = Some((candidate, analysis, delta.abs()));
                        }
                        if delta.abs() <= 0.15 {
                            break;
                        }
                        gain_db = clamp(gain_db + delta, -60.0, 60.0);
                    }
                    if let Some((file, analysis, _)) = best {
                        tuned_file = file;
                        tuned = analysis;
                    }
                }
            }
        } else {
            let candidate = work_dir.join("loud-0.wav");
            tuned = render(0.0, &candidate).unwrap_or(measured.clone());
            tuned_file = candidate;
        }
        if opts.format == "wav" {
            fs::copy(&tuned_file, &tmp).map_err(|e| crate::util::io_err("copy failed", e))?;
        } else {
            let mut args = vec![
                "-i".into(),
                tuned_file.to_string_lossy().into(),
                "-vn".into(),
            ];
            args.extend(codec.iter().cloned());
            args.extend([
                "-map_metadata".into(),
                "-1".into(),
                "-map_chapters".into(),
                "-1".into(),
                tmp.to_string_lossy().into(),
            ]);
            run_ffmpeg(&args, 900000)?;
        }
        if output != "-" {
            fs::rename(&tmp, &dest).map_err(|e| crate::util::io_err("rename failed", e))?;
        }

        let achieved = analyze_loudness(&dest).unwrap_or_else(|| tuned.clone());
        let achieved_lufs = achieved.integrated_lufs.filter(|v| v.is_finite());
        let true_peak_db = achieved.true_peak_db.filter(|v| v.is_finite());
        let target_met = match achieved_lufs {
            Some(v) => {
                (v - opts.lufs).abs() <= 0.5
                    && true_peak_db.map(|tp| tp <= opts.true_peak + 0.05).unwrap_or(true)
            }
            None => false,
        };
        let too_quiet = achieved_lufs.map(|v| v < opts.lufs).unwrap_or(false);
        let warning = if !opts.normalize || target_met {
            None
        } else {
            Some(format!(
                "loudness target {} LUFS not met: achieved {} LUFS{}{}",
                opts.lufs,
                achieved_lufs.map(|v| format!("{:.1}", v)).unwrap_or_else(|| "?".into()),
                true_peak_db
                    .map(|v| format!(" at {:.1} dBTP", v))
                    .unwrap_or_default(),
                if too_quiet { " (true-peak limiting prevents more gain)" } else { "" }
            ))
        };
        Ok(MasterResult {
            file: dest.clone(),
            target_lufs: opts.lufs,
            measured,
            achieved_lufs,
            true_peak_db,
            target_met,
            normalize: opts.normalize,
            warning,
        })
    })();
    if owned_work && output != "-" {
        crate::util::safe_rm(&work_dir);
    }
    result
}

pub fn export_audio(input: &Path, output: &Path, format: &str, sample_rate: f64) -> Result<PathBuf> {
    let (codec, ext) = format_args(format, sample_rate)?;
    if let Some(parent) = output.parent() {
        ensure_dir(parent)?;
    }
    let tmp = output.with_file_name(format!(".tmp-{}-{}.{}", std::process::id(), random_hex(4), ext));
    let mut args = vec!["-i".into(), input.to_string_lossy().into(), "-vn".into()];
    args.extend(codec.iter().cloned());
    args.extend([
        "-map_metadata".into(),
        "-1".into(),
        tmp.to_string_lossy().into(),
    ]);
    run_ffmpeg(&args, 900000)?;
    fs::rename(&tmp, output).map_err(|e| crate::util::io_err("rename failed", e))?;
    Ok(output.to_path_buf())
}

pub fn has_player(config: &Value) -> bool {
    let command = config
        .get("playback")
        .and_then(|v| v.get("command"))
        .and_then(|v| v.as_str())
        .unwrap_or("termux-media-player");
    let base = command.split_whitespace().next().unwrap_or("termux-media-player");
    crate::util::which(base).is_some()
}

pub fn play_file(file: &Path, config: &Value, wait: bool) -> Result<bool> {
    if !file_exists(file) {
        return fail("E_NOT_FOUND", format!("cannot play missing file: {}", file.display()), "");
    }
    let command = config
        .get("playback")
        .and_then(|v| v.get("command"))
        .and_then(|v| v.as_str())
        .unwrap_or("termux-media-player");
    let base = command.split_whitespace().next().unwrap_or("termux-media-player");
    if crate::util::which(base).is_none() {
        return fail(
            "E_ENGINE",
            format!("playback command not found: {command}"),
            "install termux-api, or pass --no-play",
        );
    }
    let quoted = shell_quote(&file.to_string_lossy());
    let script = format!("{command} play {quoted}");
    let _ = Command::new("sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if wait {
        let ms = ((duration(file) + 0.6) * 1000.0).max(0.0) as u64;
        std::thread::sleep(Duration::from_millis(ms));
    }
    Ok(true)
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A small WAV byte helper used by tests and stdout streaming.
pub fn read_file_bytes(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).map_err(|e| crate::util::io_err(&format!("cannot read {}", path.display()), e))
}

pub fn human_bytes(n: f64) -> String {
    bytes(n)
}

pub fn output_size(path: &Path) -> u64 {
    file_size(path)
}

pub fn probe_json(path: &Path) -> Value {
    match probe(path) {
        Ok(info) => json::o(vec![
            ("duration", json::n(info.duration)),
            ("sampleRate", json::n(info.sample_rate)),
            ("channels", json::n(info.channels)),
            ("codec", json::s(info.codec)),
            ("hasAudio", json::b(info.has_audio)),
        ]),
        Err(_) => json::o(vec![]),
    }
}

/// Make sure the output filename's parent exists before ffmpeg writes it.
pub fn prepare_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_dir(parent)?;
        }
    }
    Ok(())
}
