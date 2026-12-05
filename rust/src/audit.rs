//! PCM analysis: loudness audit and the QA gate.
//!
//! `inspect` and `bench --qa` need numbers that ffmpeg's ebur128 output does
//! not give: crest factor, noise floor, clipping, NaN/Inf and sibilance.  This
//! module streams decoded f32 samples from ffmpeg so a long file never has to
//! sit in memory at once.

use crate::audio::{analyze_loudness, ffmpeg_bin, probe};
use crate::json::{self, Value};
use crate::util::{fail, Result};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

/// Approximate silence threshold: -50 dBFS.
const SILENCE_ABS: f32 = 0.0031623;
/// A sample at or above this magnitude is treated as clipped.
const CLIP_ABS: f32 = 0.999;

#[derive(Clone, Debug, Default)]
pub struct PcmStats {
    pub duration: f64,
    pub sample_rate: f64,
    pub frames: u64,
    pub rms: f64,
    pub peak_db: Option<f64>,
    pub rms_db: Option<f64>,
    pub crest_db: Option<f64>,
    pub dc_offset: f64,
    pub noise_floor_db: Option<f64>,
    pub silence_ratio: f64,
    pub clipped: u64,
    pub clipped_ratio: f64,
    pub non_finite: u64,
    pub zero_crossing_rate: f64,
    /// Energy in the 4–10 kHz band relative to full band, in dB.
    pub sibilance_db: Option<f64>,
}

fn db(value: f64) -> Option<f64> {
    if value > 0.0 && value.is_finite() {
        Some(20.0 * value.log10())
    } else {
        None
    }
}

struct Accumulator {
    sample_rate: f64,
    peak: f32,
    sum_sq: f64,
    count: u64,
    dc_sum: f64,
    silence: u64,
    clipped: u64,
    non_finite: u64,
    zero_crossings: u64,
    prev: f32,
    have_prev: bool,
    window_frames: u64,
    window_sum_sq: f64,
    window_count: u64,
    windows: Vec<f64>,
}

impl Accumulator {
    fn new(sample_rate: f64) -> Self {
        let window_frames = (sample_rate / 20.0).max(1.0) as u64; // 50 ms
        Accumulator {
            sample_rate,
            peak: 0.0,
            sum_sq: 0.0,
            count: 0,
            dc_sum: 0.0,
            silence: 0,
            clipped: 0,
            non_finite: 0,
            zero_crossings: 0,
            prev: 0.0,
            have_prev: false,
            window_frames,
            window_sum_sq: 0.0,
            window_count: 0,
            windows: Vec::new(),
        }
    }

    fn push(&mut self, sample: f32) {
        if !sample.is_finite() {
            self.non_finite += 1;
            return;
        }
        let abs = sample.abs();
        if abs > self.peak {
            self.peak = abs;
        }
        if abs >= CLIP_ABS {
            self.clipped += 1;
        }
        if abs < SILENCE_ABS {
            self.silence += 1;
        }
        if self.have_prev && ((self.prev < 0.0) != (sample < 0.0)) {
            self.zero_crossings += 1;
        }
        self.prev = sample;
        self.have_prev = true;

        let v = sample as f64;
        self.sum_sq += v * v;
        self.dc_sum += v;
        self.count += 1;
        self.window_sum_sq += v * v;
        self.window_count += 1;
        if self.window_count >= self.window_frames {
            self.windows
                .push((self.window_sum_sq / self.window_count as f64).sqrt());
            self.window_sum_sq = 0.0;
            self.window_count = 0;
        }
    }

    fn finish(mut self) -> PcmStats {
        if self.window_count > 0 {
            self.windows
                .push((self.window_sum_sq / self.window_count as f64).sqrt());
        }
        let count = self.count.max(1) as f64;
        let rms = (self.sum_sq / count).sqrt();
        let peak = self.peak as f64;
        let peak_db = db(peak);
        let rms_db = db(rms);
        let crest_db = match (peak_db, rms_db) {
            (Some(p), Some(r)) => Some(p - r),
            _ => None,
        };
        // 10th-percentile frame RMS is a cheap, robust noise-floor estimate.
        let noise_floor_db = if self.windows.is_empty() {
            None
        } else {
            let mut sorted = self.windows.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let idx = ((sorted.len() as f64 - 1.0) * 0.10).round() as usize;
            db(sorted[idx])
        };
        let duration = self.count as f64 / self.sample_rate.max(1.0);
        PcmStats {
            duration,
            sample_rate: self.sample_rate,
            frames: self.count,
            rms,
            peak_db,
            rms_db,
            crest_db,
            dc_offset: self.dc_sum / count,
            noise_floor_db,
            silence_ratio: self.silence as f64 / count,
            clipped: self.clipped,
            clipped_ratio: self.clipped as f64 / count,
            non_finite: self.non_finite,
            zero_crossing_rate: self.zero_crossings as f64 / duration.max(0.001),
            sibilance_db: None,
        }
    }
}

fn decode(path: &Path, sample_rate: f64, filter: Option<&str>) -> Option<Accumulator> {
    let mut cmd = Command::new(ffmpeg_bin());
    cmd.arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(path);
    if let Some(filter) = filter {
        cmd.arg("-af").arg(filter);
    }
    cmd.arg("-vn")
        .arg("-ac")
        .arg("1")
        .arg("-ar")
        .arg(format!("{}", sample_rate as i64))
        .arg("-f")
        .arg("f32le")
        .arg("-acodec")
        .arg("pcm_f32le")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let mut acc = Accumulator::new(sample_rate);
    let mut buf = [0u8; 64 * 1024];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        let n = match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => break,
        };
        carry.extend_from_slice(&buf[..n]);
        let usable = carry.len() - (carry.len() % 4);
        for frame in carry[..usable].chunks_exact(4) {
            let sample = f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
            acc.push(sample);
        }
        carry.drain(..usable);
    }
    let status = child.wait().ok()?;
    if !status.success() && acc.count == 0 {
        return None;
    }
    Some(acc)
}

/// Full PCM audit of a file. Returns `None` when ffmpeg cannot decode it.
pub fn inspect_file(path: &Path, sample_rate: Option<f64>) -> Option<PcmStats> {
    let info = probe(path).ok()?;
    let rate = sample_rate
        .filter(|r| *r > 0.0)
        .unwrap_or(if info.sample_rate > 0.0 { info.sample_rate } else { 48000.0 });
    let full = decode(path, rate, None)?.finish();
    let band = decode(path, rate, Some("highpass=f=4000,lowpass=f=10000"));
    let mut stats = full;
    if let Some(band) = band {
        let band = band.finish();
        if band.rms > 0.0 && stats.rms > 0.0 {
            stats.sibilance_db = Some(20.0 * (band.rms / stats.rms).log10());
        }
    }
    if stats.duration <= 0.0 && info.duration > 0.0 {
        stats.duration = info.duration;
    }
    Some(stats)
}

pub fn stats_json(path: &Path, stats: &PcmStats, info: &crate::audio::MediaInfo, loud: Option<&crate::audio::Loudness>) -> Value {
    let val = |v: Option<f64>, scale: f64| {
        v.filter(|x| x.is_finite())
            .map(|x| json::n((x * scale).round() / scale))
            .unwrap_or(Value::Null)
    };
    let issues = qa_issues(stats, loud.and_then(|l| l.integrated_lufs));
    json::o(vec![
        ("file", json::s(path.to_string_lossy().to_string())),
        ("duration", json::n((stats.duration * 1000.0).round() / 1000.0)),
        ("sampleRate", json::n(stats.sample_rate)),
        ("channels", json::n(info.channels)),
        ("codec", json::s(&info.codec)),
        ("frames", json::n(stats.frames as f64)),
        ("peakDb", val(stats.peak_db, 100.0)),
        ("rmsDb", val(stats.rms_db, 100.0)),
        ("crestDb", val(stats.crest_db, 100.0)),
        ("noiseFloorDb", val(stats.noise_floor_db, 100.0)),
        ("sibilanceDb", val(stats.sibilance_db, 100.0)),
        ("dcOffset", json::n((stats.dc_offset * 100000.0).round() / 100000.0)),
        ("silenceRatio", json::n((stats.silence_ratio * 10000.0).round() / 10000.0)),
        ("clippedSamples", json::n(stats.clipped as f64)),
        ("clippedRatio", json::n((stats.clipped_ratio * 1e6).round() / 1e6)),
        ("nonFiniteSamples", json::n(stats.non_finite as f64)),
        ("zeroCrossingRate", json::n((stats.zero_crossing_rate * 10.0).round() / 10.0)),
        ("integratedLufs", val(loud.and_then(|l| l.integrated_lufs), 100.0)),
        ("lra", val(loud.and_then(|l| l.lra), 100.0)),
        ("truePeakDb", val(loud.and_then(|l| l.true_peak_db), 100.0)),
        ("qa", json::o(vec![
            ("ok", json::b(issues.is_empty())),
            ("issues", json::a(issues.into_iter().map(|(code, msg)| json::o(vec![
                ("code", json::s(code)),
                ("message", json::s(msg)),
            ])).collect())),
        ])),
    ])
}

/// Problems that make a render unusable. Deliberately strict but not so strict
/// that normal speech with a couple of inter-sample overs trips it.
pub fn qa_issues(stats: &PcmStats, integrated_lufs: Option<f64>) -> Vec<(&'static str, String)> {
    let mut issues: Vec<(&'static str, String)> = Vec::new();
    if stats.non_finite > 0 {
        issues.push((
            "non_finite",
            format!("{} non-finite samples (NaN/Inf)", stats.non_finite),
        ));
    }
    if stats.clipped_ratio > 0.001 {
        issues.push((
            "clipping",
            format!(
                "{} clipped samples ({:.3}% of the file)",
                stats.clipped,
                stats.clipped_ratio * 100.0
            ),
        ));
    }
    if stats.duration > 0.0 && stats.silence_ratio > 0.95 {
        issues.push((
            "silence",
            format!(
                "{:.1}% of the file is below -50 dBFS",
                stats.silence_ratio * 100.0
            ),
        ));
    }
    if stats.peak_db.map(|p| p < -60.0).unwrap_or(true) {
        issues.push(("silent", "peak level is below -60 dBFS".into()));
    }
    if stats.dc_offset.abs() > 0.01 {
        issues.push((
            "dc_offset",
            format!("DC offset {:.4} (above 0.01)", stats.dc_offset),
        ));
    }
    if let Some(lufs) = integrated_lufs {
        if lufs > -5.0 {
            issues.push((
                "too_loud",
                format!("integrated loudness {:.1} LUFS is above -5 LUFS", lufs),
            ));
        }
    }
    issues
}

/// QA gate used by `--qa`. Fails with exit code 12 (`E_QA`) on any issue.
pub fn qa_gate(path: &Path) -> Result<()> {
    let info = probe(path)?;
    let Some(stats) = inspect_file(path, None) else {
        return fail(
            "E_QA",
            format!("cannot decode {} for QA", path.display()),
            "check that ffmpeg can read the rendered file",
        );
    };
    let loud = analyze_loudness(path);
    let issues = qa_issues(&stats, loud.and_then(|l| l.integrated_lufs));
    if issues.is_empty() {
        return Ok(());
    }
    let detail = issues
        .iter()
        .map(|(code, msg)| format!("{code}: {msg}"))
        .collect::<Vec<_>>()
        .join("; ");
    let _ = info;
    fail(
        "E_QA",
        format!("QA gate failed for {}: {detail}", path.display()),
        "fix the source/levels or rerun without --qa",
    )
}

