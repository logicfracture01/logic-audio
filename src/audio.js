import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { spawn, spawnSync } from "node:child_process";
import { fail, ensureDir, fileExists, clamp } from "./util.js";

export const FFMPEG = process.env.LOGIC_AUDIO_FFMPEG || "ffmpeg";
export const FFPROBE = process.env.LOGIC_AUDIO_FFPROBE || "ffprobe";

export const FORMATS = {
  wav: { ext: "wav", mime: "audio/wav", lossy: false },
  mp3: { ext: "mp3", mime: "audio/mpeg", lossy: true },
  ogg: { ext: "ogg", mime: "audio/ogg", lossy: true },
  opus: { ext: "opus", mime: "audio/opus", lossy: true },
  flac: { ext: "flac", mime: "audio/flac", lossy: false },
};

export function ffmpegPath() {
  return FFMPEG;
}

export function hasFfmpeg() {
  const res = spawnSync(FFMPEG, ["-version"], { encoding: "utf8", timeout: 15000 });
  return res.status === 0 ? String(res.stdout).split("\n")[0] : null;
}

export function hasFfprobe() {
  const res = spawnSync(FFPROBE, ["-version"], { encoding: "utf8", timeout: 15000 });
  return res.status === 0 ? String(res.stdout).split("\n")[0] : null;
}

export function runFfmpeg(args, { timeout = 600000, allowFail = false, loglevel = "error", input = undefined } = {}) {
  const res = spawnSync(FFMPEG, ["-nostdin", "-hide_banner", "-loglevel", loglevel, "-y", ...args], {
    encoding: "utf8",
    maxBuffer: 256 * 1024 * 1024,
    timeout,
    input,
  });
  if (res.error) {
    if (allowFail) return res;
    fail("E_FFMPEG", `could not run ffmpeg: ${res.error.message}`, "install ffmpeg (pkg install ffmpeg)");
  }
  if (res.status !== 0 && !allowFail) {
    const tail = String(res.stderr || "").trim().split("\n").slice(-6).join("\n");
    fail("E_FFMPEG", `ffmpeg failed (exit ${res.status})`, tail || "run with LOGIC_AUDIO_DEBUG=1 for details");
  }
  return res;
}

export function probe(file) {
  const res = spawnSync(
    FFPROBE,
    [
      "-v", "error",
      "-show_entries", "stream=index,codec_type,codec_name,sample_rate,channels,bit_rate:format=duration,size,format_name,bit_rate",
      "-of", "json",
      file,
    ],
    { encoding: "utf8", maxBuffer: 16 * 1024 * 1024, timeout: 30000 }
  );
  if (res.status !== 0) {
    fail("E_FFMPEG", `cannot probe ${file}`, String(res.stderr || "").trim().split("\n").slice(-3).join("\n"));
  }
  let info;
  try {
    info = JSON.parse(res.stdout);
  } catch (err) {
    fail("E_FFMPEG", `cannot parse ffprobe output for ${file}`, err.message);
  }
  const audio = (info.streams || []).find((s) => s.codec_type === "audio");
  return {
    duration: Number(info.format?.duration || 0),
    size: Number(info.format?.size || 0),
    format: info.format?.format_name || "",
    sampleRate: audio ? Number(audio.sample_rate) : 0,
    channels: audio ? Number(audio.channels) : 0,
    codec: audio?.codec_name || "",
    bitRate: Number(audio?.bit_rate || info.format?.bit_rate || 0),
    hasAudio: !!audio,
  };
}

export function duration(file) {
  try {
    return probe(file).duration;
  } catch {
    return 0;
  }
}

export function convertToWav(input, output, { sampleRate = 44100, trimSilence = false, highpass = 0 } = {}) {
  const filters = [];
  if (trimSilence) {
    filters.push("silenceremove=start_periods=1:start_duration=0:start_threshold=-55dB:start_silence=0.02");
    filters.push("areverse");
    filters.push("silenceremove=start_periods=1:start_duration=0:start_threshold=-55dB:start_silence=0.02");
    filters.push("areverse");
  }
  if (highpass > 0) filters.push(`highpass=f=${highpass}`);
  filters.push(`aresample=${sampleRate}`);
  filters.push("aformat=sample_fmts=s16:channel_layouts=mono");
  runFfmpeg(["-i", input, "-vn", "-af", filters.join(","), "-ac", "1", "-ar", String(sampleRate), "-c:a", "pcm_s16le", output]);
  return output;
}

export function processChunk(
  input,
  output,
  { rate = 1, pitch = 0, volume = 0, lowpass = 0, sampleRate = 44100, trimSilence = true, trimThreshold = -50 } = {}
) {
  const filters = [];
  if (trimSilence) {
    filters.push(`silenceremove=start_periods=1:start_duration=0:start_threshold=${trimThreshold}dB:start_silence=0.03`);
    filters.push("areverse");
    filters.push(`silenceremove=start_periods=1:start_duration=0:start_threshold=${trimThreshold}dB:start_silence=0.03`);
    filters.push("areverse");
  }
  filters.push("highpass=f=70");
  if (rate !== 1 || pitch !== 0) {
    const pitchFactor = 2 ** (clamp(pitch, -12, 12) / 12);
    filters.push(`rubberband=tempo=${clamp(rate, 0.25, 4).toFixed(5)}:pitch=${pitchFactor.toFixed(6)}:transients=crisp:detector=compound:channels=together`);
  }
  if (volume !== 0) filters.push(`volume=${clamp(volume, -60, 12).toFixed(2)}dB`);
  if (lowpass > 0) filters.push(`lowpass=f=${lowpass}`);
  filters.push(`aresample=${sampleRate}`);
  filters.push("aformat=sample_fmts=s16:channel_layouts=mono");
  runFfmpeg(["-i", input, "-af", filters.join(","), "-ac", "1", "-ar", String(sampleRate), "-c:a", "pcm_s16le", output]);
  return output;
}

export function detectSilences(file, { noise = -35, minDuration = 0.12 } = {}) {
  const res = spawnSync(
    FFMPEG,
    [
      "-nostdin", "-hide_banner", "-loglevel", "info", "-y",
      "-i", file,
      "-af", `silencedetect=noise=${noise}dB:d=${minDuration}`,
      "-f", "null", "-",
    ],
    { encoding: "utf8", maxBuffer: 32 * 1024 * 1024, timeout: 120000 }
  );
  if (res.status !== 0) return [];
  const silences = [];
  let open = null;
  for (const line of String(res.stderr || "").split("\n")) {
    const start = line.match(/silence_start:\s*([0-9.]+)/);
    if (start) {
      open = Number(start[1]);
      continue;
    }
    const end = line.match(/silence_end:\s*([0-9.]+)/);
    if (end && open != null) {
      silences.push({ start: open, end: Number(end[1]) });
      open = null;
    }
  }
  return silences;
}

export function writeSilence(ms, output, sampleRate = 44100) {
  const sec = Math.max(0.001, ms / 1000);
  runFfmpeg([
    "-f", "lavfi",
    "-i", `anullsrc=r=${sampleRate}:cl=mono`,
    "-t", sec.toFixed(3),
    "-c:a", "pcm_s16le",
    "-ar", String(sampleRate),
    output,
  ]);
  return output;
}

export function concatWavs(files, output, { sampleRate = 44100 } = {}) {
  if (!files.length) fail("E_INTERNAL", "nothing to concatenate");
  if (files.length === 1) {
    fs.copyFileSync(files[0], output);
    return output;
  }
  const inputs = files.flatMap((f) => ["-i", f]);
  const graph = files.map((_, i) => `[${i}:a]`).join("") + `concat=n=${files.length}:v=0:a=1[out]`;
  runFfmpeg([...inputs, "-filter_complex", graph, "-map", "[out]", "-ac", "1", "-ar", String(sampleRate), "-c:a", "pcm_s16le", output]);
  return output;
}

function formatArgs(format, sampleRate) {
  const fmt = FORMATS[format];
  if (!fmt) fail("E_USAGE", `unsupported format "${format}"`, "use: wav, mp3, ogg, opus, flac");
  switch (format) {
    case "mp3":
      return { codec: ["-c:a", "libmp3lame", "-b:a", "192k", "-ar", "44100"], ext: "mp3" };
    case "ogg":
      return { codec: ["-c:a", "libopus", "-b:a", "112k", "-ar", "48000"], ext: "ogg" };
    case "opus":
      return { codec: ["-c:a", "libopus", "-b:a", "112k", "-ar", "48000"], ext: "opus" };
    case "flac":
      return { codec: ["-c:a", "flac", "-compression_level", "8", "-ar", String(sampleRate)], ext: "flac" };
    case "wav":
    default:
      return { codec: ["-c:a", "pcm_s16le", "-ar", String(sampleRate)], ext: "wav" };
  }
}

export function buildPrefilter(opts = {}) {
  const filters = [];
  const highpass = opts.highpass ?? 75;
  if (highpass > 0) filters.push(`highpass=f=${highpass}`);
  if (opts.denoise) filters.push("afftdn=nf=-25");
  if (opts.lowpass > 0) filters.push(`lowpass=f=${opts.lowpass}`);
  if (opts.deess) filters.push("deesser=i=0.35:m=0.5:f=0.5");
  const bass = opts.bass || 0;
  if (bass) filters.push(`bass=g=${Number(bass).toFixed(2)}:f=180:w=0.7`);
  filters.push("equalizer=f=240:t=q:w=1:g=-1.2");
  const presence = opts.presence || 0;
  if (presence) filters.push(`equalizer=f=3000:t=q:w=1.2:g=${Number(presence).toFixed(2)}`);
  const comp = clamp(opts.comp ?? 0.4, 0, 1);
  if (comp > 0) {
    const threshold = (-12 - comp * 12).toFixed(1);
    const ratio = (1.5 + comp * 3).toFixed(1);
    const makeup = (comp * 2).toFixed(1);
    filters.push(`acompressor=threshold=${threshold}dB:ratio=${ratio}:attack=8:release=120:makeup=${makeup}dB`);
  }
  const room = opts.room && opts.room !== "none" ? ROOMS[opts.room] : null;
  if (room) filters.push(room);
  if (opts.fadeIn > 0) filters.push(`afade=t=in:st=0:d=${Number(opts.fadeIn).toFixed(2)}`);
  if (opts.fadeOut > 0) {
    const dur = opts.totalDuration || 0;
    const start = Math.max(0, dur - opts.fadeOut);
    filters.push(`afade=t=out:st=${start.toFixed(3)}:d=${Number(opts.fadeOut).toFixed(2)}`);
  }
  return filters;
}

export const ROOMS = {
  small: "aecho=0.7:0.8:11|19:0.10|0.06",
  medium: "aecho=0.7:0.8:23|41:0.16|0.11",
  large: "aecho=0.7:0.82:43|71:0.24|0.16",
};

export function measureLoudness(input, prefilter, { lufs = -16, truePeak = -1.5, lra = 11 } = {}) {
  const chain = [...prefilter, `loudnorm=I=${lufs}:TP=${truePeak}:LRA=${lra}:print_format=json`].join(",");
  const res = spawnSync(
    FFMPEG,
    ["-nostdin", "-hide_banner", "-loglevel", "info", "-y", "-i", input, "-af", chain, "-f", "null", "-"],
    { encoding: "utf8", maxBuffer: 64 * 1024 * 1024, timeout: 600000 }
  );
  if (res.status !== 0) return null;
  return parseLoudnormJson(res.stderr);
}

export function parseLoudnormJson(text) {
  const src = String(text || "");
  const idx = src.lastIndexOf('"input_i"');
  if (idx === -1) return null;
  const open = src.lastIndexOf("{", idx);
  const close = src.indexOf("}", idx);
  if (open === -1 || close === -1) return null;
  try {
    const data = JSON.parse(src.slice(open, close + 1));
    return {
      input_i: Number(data.input_i),
      input_tp: Number(data.input_tp),
      input_lra: Number(data.input_lra),
      input_thresh: Number(data.input_thresh),
      target_offset: Number(data.target_offset),
    };
  } catch {
    return null;
  }
}

/**
 * Measure an audio file with EBU R128 (ffmpeg's ebur128 filter). This reports
 * the integrated loudness, loudness range and true peak of the actual output,
 * which is what mastering decisions and `analyze` should trust.
 */
export function analyzeLoudness(input) {
  const res = spawnSync(
    FFMPEG,
    ["-nostdin", "-hide_banner", "-loglevel", "info", "-y", "-i", input, "-af", "ebur128=peak=true", "-f", "null", "-"],
    { encoding: "utf8", maxBuffer: 64 * 1024 * 1024, timeout: 900000 }
  );
  if (res.status !== 0) return null;
  return parseEbur128(res.stderr);
}

export function parseEbur128(text) {
  const src = String(text || "");
  const idx = src.lastIndexOf("Summary:");
  const summary = idx === -1 ? src : src.slice(idx);
  const num = (re) => {
    const m = summary.match(re);
    if (!m) return null;
    const value = Number(m[1]);
    return Number.isFinite(value) ? value : null;
  };
  return {
    integratedLufs: num(/I:\s*(-?(?:\d+(?:\.\d+)?|inf))\s*LUFS/i),
    lra: num(/LRA:\s*(-?(?:\d+(?:\.\d+)?|inf))\s*LU/i),
    truePeakDb: num(/Peak:\s*(-?(?:\d+(?:\.\d+)?|inf))\s*dBFS/i),
  };
}

/**
 * Master a joined voice track: cleanup, tone, compression, loudness, limiter.
 *
 * loudnorm's linear mode is deliberately not used: it caps the gain to protect
 * true peak, so short high-crest speech silently lands several LU below the
 * requested target. Instead we measure the conditioned track, apply that gain,
 * limit to the true-peak ceiling, measure again and correct until the target is
 * within tolerance (or the limiter makes it impossible).
 */
export function master(input, output, opts = {}) {
  const format = opts.format || "wav";
  const sampleRate = opts.sampleRate || 44100;
  const fmt = formatArgs(format, sampleRate);
  const targetLufs = opts.lufs ?? -16;
  const truePeak = opts.truePeak ?? -1.5;
  const normalize = opts.normalize !== false;
  const prefilter = buildPrefilter({ ...opts, totalDuration: opts.totalDuration ?? duration(input) });

  // `alimiter` caps sample peaks; EBU true peak also sees inter-sample peaks,
  // and lossy encoders add a little more. Leave headroom so both stay under
  // the requested ceiling.
  const lossy = !!FORMATS[format]?.lossy;
  const ceiling = truePeak - (lossy ? 1.4 : 1.2);
  const limit = clamp(10 ** (-Math.abs(ceiling) / 20), 0.5, 0.99).toFixed(4);

  const ownedWork = !opts.workDir;
  const workDir = opts.workDir || fs.mkdtempSync(path.join(os.tmpdir(), "logic-audio-master-"));
  ensureDir(workDir);
  const dest = output === "-" ? path.join(workDir, `stdout-${crypto.randomBytes(4).toString("hex")}.${fmt.ext}`) : output;
  ensureDir(path.dirname(dest));
  const tmp = output === "-" ? dest : path.join(path.dirname(dest), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}.${fmt.ext}`);

  try {
    // Condition once, then only adjust gain and limiting on this clean copy.
    const clean = path.join(workDir, `clean-${crypto.randomBytes(4).toString("hex")}.wav`);
    runFfmpeg(
      ["-i", input, "-vn", "-af", prefilter.join(",") || "anull", "-ac", "1", "-ar", String(sampleRate), "-c:a", "pcm_s16le", clean],
      { timeout: 900000 }
    );

    const measured = analyzeLoudness(clean) || { integratedLufs: null, lra: null, truePeakDb: null };
    let tunedFile = clean;
    let tuned = measured;

    const render = (gainDb, file) => {
      const chain = [];
      if (Math.abs(gainDb) > 0.001) chain.push(`volume=${gainDb.toFixed(3)}dB`);
      chain.push(`alimiter=limit=${limit}:attack=5:release=50:level=false`);
      runFfmpeg(
        ["-i", clean, "-vn", "-af", chain.join(","), "-ac", "1", "-ar", String(sampleRate), "-c:a", "pcm_s16le", file],
        { timeout: 900000 }
      );
      return analyzeLoudness(file);
    };

    if (normalize && Number.isFinite(measured.integratedLufs)) {
      let gainDb = targetLufs - measured.integratedLufs;
      let best = null;
      for (let attempt = 0; attempt < 7; attempt++) {
        const candidate = path.join(workDir, `loud-${attempt}.wav`);
        const analysis = render(gainDb, candidate);
        if (!analysis || !Number.isFinite(analysis.integratedLufs)) break;
        const delta = targetLufs - analysis.integratedLufs;
        if (!best || Math.abs(delta) < best.distance) {
          best = { file: candidate, analysis, distance: Math.abs(delta) };
        }
        if (Math.abs(delta) <= 0.15) break;
        gainDb = clamp(gainDb + delta, -60, 60);
      }
      if (best) {
        tunedFile = best.file;
        tuned = best.analysis;
      }
    } else {
      // Normalization off (or too short to measure): still respect true peak.
      const candidate = path.join(workDir, "loud-0.wav");
      tuned = render(0, candidate) || measured;
      tunedFile = candidate;
    }

    if (format === "wav") {
      fs.copyFileSync(tunedFile, tmp);
    } else {
      runFfmpeg(["-i", tunedFile, "-vn", ...fmt.codec, "-map_metadata", "-1", "-map_chapters", "-1", tmp], {
        timeout: 900000,
      });
    }
    if (output !== "-") fs.renameSync(tmp, dest);

    // Report what the listener actually gets (the encoded file when possible).
    const achieved = analyzeLoudness(dest) || tuned;
    const achievedLufs = Number.isFinite(achieved.integratedLufs) ? achieved.integratedLufs : null;
    const truePeakDb = Number.isFinite(achieved.truePeakDb) ? achieved.truePeakDb : null;
    const targetMet =
      achievedLufs == null ? false : Math.abs(achievedLufs - targetLufs) <= 0.5 && (truePeakDb == null || truePeakDb <= truePeak + 0.05);
    const tooQuiet = achievedLufs != null && achievedLufs < targetLufs;
    const warning =
      !normalize || targetMet
        ? null
        : `loudness target ${targetLufs} LUFS not met: achieved ${achievedLufs == null ? "?" : achievedLufs.toFixed(1)} LUFS` +
          (truePeakDb == null ? "" : ` at ${truePeakDb.toFixed(1)} dBTP`) +
          (tooQuiet ? " (true-peak limiting prevents more gain)" : "");

    return {
      file: dest,
      lufs: targetLufs,
      targetLufs,
      measured,
      achievedLufs,
      truePeakDb,
      targetMet,
      normalize,
      format,
      ext: fmt.ext,
      warning,
    };
  } finally {
    if (ownedWork && output !== "-") {
      try {
        fs.rmSync(workDir, { recursive: true, force: true });
      } catch {
        /* ignore */
      }
    }
  }
}

export function exportAudio(input, output, { format = "wav", sampleRate = 44100 } = {}) {
  const fmt = formatArgs(format, sampleRate);
  const dest = output;
  ensureDir(path.dirname(dest));
  const tmp = path.join(path.dirname(dest), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}.${fmt.ext}`);
  runFfmpeg(["-i", input, "-vn", ...fmt.codec, "-map_metadata", "-1", tmp]);
  fs.renameSync(tmp, dest);
  return dest;
}

export function playFile(file, config, { wait = false } = {}) {
  const command = config?.playback?.command || "termux-media-player";
  if (!fileExists(file)) fail("E_NOT_FOUND", `cannot play missing file: ${file}`);
  const base = command.split(/\s+/)[0];
  const exists = spawnSync("sh", ["-c", `command -v ${shellQuote(base)}`], { encoding: "utf8" }).status === 0;
  if (!exists) {
    fail("E_ENGINE", `playback command not found: ${command}`, "install termux-api, or pass --no-play");
  }
  const child = spawn("sh", ["-c", `${command} play ${shellQuote(file)}`], { detached: true, stdio: "ignore" });
  child.unref();
  if (wait) {
    const ms = Math.ceil((duration(file) + 0.6) * 1000);
    return new Promise((resolve) => setTimeout(() => resolve(true), ms));
  }
  return Promise.resolve(true);
}

function shellQuote(s) {
  return `'${String(s).replace(/'/g, `'\\''`)}'`;
}

export function stitchPath(dir, name) {
  return path.join(dir, name);
}

export function hasPlayer(config) {
  const command = config?.playback?.command || "termux-media-player";
  const base = command.split(/\s+/)[0];
  return spawnSync("sh", ["-c", `command -v ${shellQuote(base)}`], { encoding: "utf8" }).status === 0;
}
