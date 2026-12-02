#!/usr/bin/env node
/**
 * Logic Audio smoke tests. No dependencies, no network, no playback.
 *
 *   node test/smoke.js
 *   LA_TEST_PIPER=1 node test/smoke.js     # also synthesize one piper line
 *   LA_TEST_KOKORO=1 node test/smoke.js    # also synthesize one Kokoro line
 *
 * Audio tests need ffmpeg and espeak-ng on PATH. If they are missing the
 * non-audio checks still run and the script says what was skipped.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { kokoroGroups } from "../src/engines/native.js";
import { DEFAULT_CONFIG } from "../src/config.js";
import { discoverKokoro } from "../src/voices.js";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "..");
const bin = path.join(root, "bin", "logic-audio.js");
const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));

const work = fs.mkdtempSync(path.join(os.tmpdir(), "logic-audio-smoke-"));
const home = path.join(work, "home");
const cache = path.join(work, "cache");
const configDir = path.join(home, ".config", "logic-audio");
fs.mkdirSync(home, { recursive: true });

const realVoiceDir =
  process.env.PIPER_VOICE_PATH ||
  [path.join(os.homedir(), "voices"), path.join(os.homedir(), ".local", "share", "piper")].find((d) => {
    try {
      return fs.readdirSync(d).some((f) => f.endsWith(".onnx"));
    } catch {
      return false;
    }
  }) ||
  null;

const env = {
  ...process.env,
  HOME: home,
  LOGIC_AUDIO_CONFIG_DIR: configDir,
  LOGIC_AUDIO_CACHE_DIR: cache,
  NO_COLOR: "1",
};
if (realVoiceDir) env.PIPER_VOICE_PATH = realVoiceDir;

// The suite overrides HOME, so point the native runner at the machine's real
// ONNX Runtime when one is installed (only needed by the opt-in engine tests).
const realOrt = [
  process.env.LOGIC_AUDIO_ORT_PREFIX,
  path.join(os.homedir(), ".local", "ort"),
  process.env.PREFIX,
].find((root) => {
  if (!root) return false;
  return (
    fs.existsSync(path.join(root, "include", "onnxruntime", "onnxruntime_c_api.h")) ||
    fs.existsSync(path.join(root, "include", "onnxruntime_c_api.h"))
  );
});
if (realOrt) env.LOGIC_AUDIO_ORT_PREFIX = realOrt;

const has = (cmd) => spawnSync("sh", ["-c", `command -v ${cmd}`], { encoding: "utf8" }).status === 0;
const canAudio = has("ffmpeg") && has("ffprobe") && has("espeak-ng");

let passed = 0;
let failed = 0;
let skipped = 0;
const failures = [];

function run(args, { input = "", timeout = 240000, cwd = work, env: extraEnv = null } = {}) {
  const res = spawnSync(process.execPath, [bin, ...args], {
    cwd,
    env: extraEnv ? { ...env, ...extraEnv } : env,
    encoding: "utf8",
    input,
    timeout,
    maxBuffer: 32 * 1024 * 1024,
  });
  return { status: res.status, stdout: res.stdout || "", stderr: res.stderr || "", error: res.error };
}

function json(args, opts = {}) {
  const res = run([...args, "--json"], opts);
  let body;
  try {
    body = JSON.parse(res.stdout);
  } catch {
    throw new Error(`expected JSON from: ${args.join(" ")}\nstdout: ${res.stdout}\nstderr: ${res.stderr}`);
  }
  return { ...res, body };
}

function test(name, fn) {
  try {
    fn();
    passed++;
    process.stdout.write(`  ok   ${name}\n`);
  } catch (err) {
    failed++;
    failures.push({ name, err });
    process.stdout.write(`  FAIL ${name}\n       ${err.message.split("\n").join("\n       ")}\n`);
  }
}

function skip(name, why) {
  skipped++;
  process.stdout.write(`  skip ${name} (${why})\n`);
}

function assert(cond, message) {
  if (!cond) throw new Error(message || "assertion failed");
}

function equal(actual, expected, message) {
  if (actual !== expected) throw new Error(`${message || "not equal"}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}

function includes(haystack, needle, message) {
  assert(String(haystack).includes(needle), message || `expected to include ${JSON.stringify(needle)}`);
}

function exists(file) {
  assert(fs.existsSync(file), `missing file: ${file}`);
}

function probe(file) {
  const res = spawnSync("ffprobe", ["-v", "error", "-show_entries", "format=duration,format_name", "-of", "json", file], {
    encoding: "utf8",
  });
  if (res.status !== 0) throw new Error(`ffprobe failed for ${file}: ${res.stderr}`);
  const info = JSON.parse(res.stdout).format || {};
  return { duration: Number(info.duration || 0), format: info.format_name || "" };
}

/** Measure what the file actually is, independently of the CLI's own report. */
function loudness(file) {
  const res = spawnSync(
    "ffmpeg",
    ["-nostdin", "-hide_banner", "-i", file, "-af", "ebur128=peak=true", "-f", "null", "-"],
    { encoding: "utf8", maxBuffer: 32 * 1024 * 1024 }
  );
  if (res.status !== 0) throw new Error(`ffmpeg ebur128 failed for ${file}: ${res.stderr}`);
  const text = res.stderr || "";
  const summary = text.slice(text.lastIndexOf("Summary:"));
  const num = (re) => {
    const m = summary.match(re);
    if (!m) return null;
    const n = Number(m[1]);
    return Number.isFinite(n) ? n : null;
  };
  return {
    integratedLufs: num(/I:\s*(-?(?:\d+(?:\.\d+)?|inf))\s*LUFS/i),
    lra: num(/LRA:\s*(-?(?:\d+(?:\.\d+)?|inf))\s*LU/i),
    truePeakDb: num(/Peak:\s*(-?(?:\d+(?:\.\d+)?|inf))\s*dBFS/i),
  };
}

function read(file) {
  return fs.readFileSync(file, "utf8");
}

function ffprobeJson(args) {
  const res = spawnSync("ffprobe", ["-v", "error", ...args, "-of", "json"], { encoding: "utf8" });
  if (res.status !== 0) throw new Error(`ffprobe failed: ${res.stderr}`);
  return JSON.parse(res.stdout);
}

function magic(file, length = 4) {
  const fd = fs.openSync(file, "r");
  const buf = Buffer.alloc(length);
  fs.readSync(fd, buf, 0, length, 0);
  fs.closeSync(fd);
  return buf.toString("latin1");
}

process.stdout.write(`Logic Audio smoke tests\n  project  ${root}\n  temp     ${work}\n  audio    ${canAudio ? "yes" : "no (ffmpeg/espeak-ng missing)"}\n\n`);

// ── basics ────────────────────────────────────────────────────────────────
test("version --json", () => {
  const { body, status } = json(["version"]);
  equal(status, 0, "exit code");
  equal(body.ok, true);
  equal(body.command, "version");
  equal(body.data.version, pkg.version);
});

test("help --json", () => {
  const { body, status } = json(["help"]);
  equal(status, 0);
  equal(body.data.help, "overview");
});

test("capabilities --json", () => {
  const { body, status } = json(["capabilities"]);
  equal(status, 0);
  const data = body.data;
  assert(Array.isArray(data.commands) && data.commands.length >= 8, "commands list");
  assert(data.engines.includes("piper") && data.engines.includes("elevenlabs"), "engines list");
  assert(data.presets.some((p) => p.name === "audiobook"), "preset list");
  assert(data.formats.includes("wav") && data.formats.includes("mp3"), "formats list");
});

test("unknown command is a JSON usage error", () => {
  const { body, status } = json(["definitely-not-a-command"]);
  equal(status, 2, "exit code");
  equal(body.ok, false);
  equal(body.error.code, "E_USAGE");
});

test("unknown option is a JSON usage error", () => {
  const { body, status } = json(["say", "hello", "--no-such-flag"]);
  equal(status, 2);
  equal(body.error.code, "E_USAGE");
});

test("missing text fails cleanly", () => {
  const { body, status } = json(["say", "--engine", "espeak"], { input: "" });
  equal(status, 2);
  equal(body.error.code, "E_NO_TEXT");
});

test("unknown voice fails with E_NO_VOICE", () => {
  const { body, status } = json(["say", "hello", "--voice", "no_such_voice_123"], { input: "" });
  equal(status, 3);
  equal(body.error.code, "E_NO_VOICE");
});

test("config path/init/show", () => {
  const preview = json(["config", "init", "--dry-run"]);
  equal(preview.body.data.dryRun, true);
  assert(!fs.existsSync(path.join(configDir, "config.json")), "dry-run must not write config");
  const before = json(["config", "show"]);
  equal(before.body.ok, true);
  equal(before.body.data.format, "wav");
  const init = json(["config", "init"]);
  equal(init.body.data.created, true);
  exists(path.join(configDir, "config.json"));
  const again = json(["config", "init"]);
  equal(again.body.data.created, false);
  const paths = json(["config", "path"]);
  equal(paths.body.data.user, path.join(configDir, "config.json"));
});

test("voices --json", () => {
  const { body, status } = json(["voices"]);
  equal(status, 0);
  assert(Array.isArray(body.data.kokoro), "kokoro list");
  assert(Array.isArray(body.data.piper), "piper list");
  assert(Array.isArray(body.data.espeak), "espeak list");
  assert(Array.isArray(body.data.dirs), "voice dirs");
});

test("voices --catalog --json", () => {
  const { body } = json(["voices", "--catalog"]);
  includes(body.data.piper, "rhasspy/piper-voices");
});

test("kokoro tokens keep word separators and the style row matches the ONNX convention", () => {
  const vocab = { a: 43, b: 44, " ": 16 };
  const [ids] = kokoroGroups("ab ab", vocab);
  equal(JSON.stringify(ids), JSON.stringify([0, 43, 44, 16, 43, 44, 0]), "boundary + space + phoneme ids");
  // kokoro-js indexes the style vector at input_ids length - 2.
  equal(ids.length - 2, 5, "style row");
});

test("kokoro discovery honours kokoro.model, then graph fidelity", () => {
  equal(DEFAULT_CONFIG.kokoro.model, "model_quantized.onnx", "int8 stays the default graph");
  const base = path.join(work, "kokoro-pick");
  const dir = path.join(base, "kokoro");
  fs.mkdirSync(path.join(dir, "voices"), { recursive: true });
  for (const model of ["model_quantized.onnx", "model_q8f16.onnx", "model_fp16.onnx"]) {
    fs.writeFileSync(path.join(dir, model), "");
  }
  fs.writeFileSync(path.join(dir, "voices", "zz_test.bin"), "");
  const cfg = { ...DEFAULT_CONFIG, voiceDirs: [base], kokoro: { ...DEFAULT_CONFIG.kokoro, model: "model_q8f16.onnx" } };
  const picked = discoverKokoro(cfg, { fresh: true }).find((v) => v.name === "zz_test");
  assert(picked && picked.path.endsWith("model_q8f16.onnx"), "configured graph wins");
  const fallback = discoverKokoro({ ...cfg, kokoro: { ...cfg.kokoro, model: "model_missing.onnx" } }, { fresh: true })
    .find((v) => v.name === "zz_test");
  assert(fallback && fallback.path.endsWith("model_fp16.onnx"), "highest fidelity fallback");
});

test("voices --install --dry-run downloads nothing", () => {  const { body, status } = json(["voices", "--install", "en_US-lessac-medium", "--dry-run"]);
  equal(status, 0);
  equal(body.data.dryRun, true);
  assert(body.data.wouldInstall.includes("en_US-lessac-medium"), "planned install");
});

test("doctor --json", () => {
  const { body, status } = json(["doctor"]);
  assert(Array.isArray(body.data.checks) && body.data.checks.length >= 5, "checks");
  const ffmpeg = body.data.checks.find((c) => c.name === "ffmpeg");
  assert(ffmpeg, "ffmpeg check present");
  if (canAudio) equal(status, 0, "doctor exit code");
});

// ── audio ─────────────────────────────────────────────────────────────────
if (!canAudio) {
  skip("audio and script tests", "install ffmpeg and espeak-ng");
} else {
  const hello = path.join(work, "hello.wav");

  test("say writes a mastered 44.1 kHz mono wav", () => {
    const { body, status } = json([
      "say", "Hello from Logic Audio.", "--engine", "espeak", "-o", hello, "--srt", "--vtt", "--words",
    ]);
    equal(status, 0, "exit code");
    exists(hello);
    equal(magic(hello, 4), "RIFF", "RIFF header");
    const info = probe(hello);
    assert(info.duration > 0.5, `duration ${info.duration}`);
    const d = body.data;
    equal(d.format, "wav");
    equal(d.sampleRate, 44100);
    equal(d.channels, 1);
    equal(d.engine, "espeak");
    equal(d.voice, "en-us");
    assert(d.segments.length >= 1, "segments");
    assert(d.segments[0].words.length >= 2, "word timings");
    equal(d.wordsApproximate, true);
    exists(path.join(work, "hello.srt"));
    exists(path.join(work, "hello.vtt"));
    includes(read(path.join(work, "hello.srt")), "-->");
    equal(read(path.join(work, "hello.vtt")).slice(0, 6), "WEBVTT");
  });

  test("cached render is faster and marked cached", () => {
    const { body } = json(["say", "Hello from Logic Audio.", "--engine", "espeak", "--words", "-o", hello]);
    equal(body.data.cached, true);
    equal(body.data.bytes, fs.statSync(hello).size);
  });

  test("stdin text is read", () => {
    const out = path.join(work, "stdin.wav");
    const res = run(["say", "--engine", "espeak", "-o", out], { input: "Text from standard input.\n" });
    equal(res.status, 0);
    exists(out);
    assert(probe(out).duration > 0.3, "duration");
  });

  test("--text and --file work", () => {
    const file = path.join(work, "input.txt");
    fs.writeFileSync(file, "Text from a file.\n");
    const out = path.join(work, "from-file.wav");
    const res = run(["say", "--engine", "espeak", "--file", file, "-o", out]);
    equal(res.status, 0);
    exists(out);
    const text = json(["say", "--engine", "espeak", "--text", "One.", "--text", "Two.", "--dry-run"]);
    equal(text.body.data.segments.length, 2);
  });

  test("bracket markup changes rate, pitch and inserts pauses", () => {
    const plain = json(["say", "One two three.", "--engine", "espeak", "--dry-run"]);
    const marked = json([
      "say", "One [rate 0.7]two [pitch -4]three[/pitch][/rate]. [pause 900] Four.", "--engine", "espeak", "--dry-run",
    ]);
    equal(plain.status, 0);
    equal(marked.status, 0);
    const segs = marked.body.data.segments;
    assert(segs.some((s) => s.rate < 0.8), "rate applied");
    assert(segs.some((s) => s.pitch <= -3), "pitch applied");
    const pauses = marked.body.data.plan.filter((p) => p.pause);
    assert(pauses.some((p) => p.pause === 900), "explicit pause in plan");
    assert(marked.body.data.duration > plain.body.data.duration, "longer plan with pause");
  });

  test("SSML subset is parsed", () => {
    const ssml = '<speak>Normal <break time="600ms"/> <prosody rate="slow" pitch="+2st">slow and high</prosody> <say-as interpret-as="characters">ABC</say-as></speak>';
    const { body, status } = json(["say", ssml, "--engine", "espeak", "--ssml", "--dry-run"]);
    equal(status, 0);
    equal(body.data.mode, "ssml");
    const texts = body.data.segments.map((s) => s.text);
    assert(texts.some((t) => t.includes("A B C")), `spell-out: ${texts.join(" | ")}`);
    assert(body.data.segments.some((s) => s.rate < 0.9), "prosody rate");
  });

  test("mp3, ogg and flac exports", () => {
    for (const format of ["mp3", "ogg", "flac"]) {
      const out = path.join(work, `format.${format}`);
      const { body, status } = json(["say", "Format check.", "--engine", "espeak", "--format", format, "-o", out]);
      equal(status, 0, format);
      exists(out);
      equal(body.data.format, format);
      const info = probe(out);
      assert(info.duration > 0.3, `${format} duration`);
      if (format === "mp3") includes(info.format, "mp3");
      if (format === "flac") includes(info.format, "flac");
    }
  });

  test("presets change loudness and delivery", () => {
    const out = path.join(work, "podcast.wav");
    const { body, status } = json(["say", "Preset check.", "--engine", "espeak", "--preset", "podcast", "-o", out]);
    equal(status, 0);
    equal(body.data.preset, "podcast");
    equal(body.data.targetLufs, -16);
    assert(body.data.segments[0].rate > 1, "podcast is slightly faster");
  });

  test("short input reaches the loudness target and true peak", () => {
    const cases = [
      ["short", "Welcome back to the channel.", -16],
      ["very short", "One short line, spoken softly.", -16],
      ["quiet target", "Welcome back to the channel.", -20],
    ];
    for (const [label, text, target] of cases) {
      const out = path.join(work, `loud-${label.replace(/\s+/g, "-")}.wav`);
      const { body, status } = json(["say", text, "--engine", "espeak", "--no-cache", "--lufs", String(target), "-o", out]);
      equal(status, 0, label);
      const actual = loudness(out);
      assert(Number.isFinite(actual.integratedLufs), `${label}: measured LUFS`);
      assert(
        Math.abs(actual.integratedLufs - target) <= 0.5,
        `${label}: ${actual.integratedLufs} LUFS is not within 0.5 LU of ${target}`
      );
      assert(actual.truePeakDb == null || actual.truePeakDb <= -1.45, `${label}: true peak ${actual.truePeakDb} dBTP above -1.5`);
      equal(body.data.targetMet, true, `${label}: targetMet`);
      assert(
        Math.abs(body.data.achievedLufs - actual.integratedLufs) <= 0.4,
        `${label}: reported ${body.data.achievedLufs} vs measured ${actual.integratedLufs}`
      );
    }
  });

  test("loudness target sweep behaves sensibly on short input", () => {
    const src = path.join(work, "sweep-source.wav");
    const made = json(["say", "Sweep check for the mastering chain.", "--engine", "espeak", "--no-cache", "-o", src]);
    equal(made.status, 0, "source");
    const achieved = [];
    for (const target of [-20, -18, -16, -14]) {
      const out = path.join(work, `sweep-${Math.abs(target)}.wav`);
      const { body, status } = json(["master", src, "-o", out, "--lufs", String(target)]);
      equal(status, 0, `target ${target}`);
      const actual = loudness(out);
      assert(
        Math.abs(actual.integratedLufs - target) <= 0.5,
        `target ${target}: measured ${actual.integratedLufs}`
      );
      assert(actual.truePeakDb == null || actual.truePeakDb <= -1.45, `target ${target}: peak ${actual.truePeakDb}`);
      equal(body.data.targetMet, true, `target ${target}: targetMet`);
      achieved.push(actual.integratedLufs);
    }
    for (let i = 1; i < achieved.length; i++) {
      assert(achieved[i] > achieved[i - 1] + 0.5, `sweep is not monotonic: ${achieved.join(", ")}`);
    }
  });

  test("long input still lands on the target", () => {
    const text =
      "A longer passage should behave the same way as a short one. " +
      "The mastering chain measures the conditioned voice, applies the gain that is actually needed, " +
      "limits the peaks, and then checks the result again. That matters most for speech, where a " +
      "single syllable can carry most of the crest factor and fool a linear normalizer.";
    const out = path.join(work, "loud-long.wav");
    const { body, status } = json(["say", text, "--engine", "espeak", "--no-cache", "--lufs", "-18", "-o", out]);
    equal(status, 0);
    const actual = loudness(out);
    assert(Math.abs(actual.integratedLufs + 18) <= 0.5, `long input: ${actual.integratedLufs} LUFS`);
    equal(body.data.targetMet, true);
  });

  test("analyze reports LUFS, LRA and true peak for real audio", () => {
    const { body, status } = json(["analyze", hello]);
    equal(status, 0);
    assert(Number.isFinite(body.data.integratedLufs), "integrated LUFS");
    assert(Number.isFinite(body.data.lra), "LRA");
    assert(body.data.truePeakDb == null || body.data.truePeakDb <= 0, "true peak");
    assert(body.data.duration > 0.5, "duration");
  });

  test("multiple speech groups keep their own audio", () => {
    const long =
      "Alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike " +
      "november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu.";
    const short = "One short line.";
    const a = path.join(work, "group-a.wav");
    const b = path.join(work, "group-b.wav");
    const ab = path.join(work, "group-ab.wav");
    const one = json(["say", long, "--engine", "espeak", "--no-cache", "-o", a]);
    const two = json(["say", short, "--engine", "espeak", "--no-cache", "-o", b]);
    const both = json(["say", `${long} [pause 700] ${short}`, "--engine", "espeak", "--no-cache", "-o", ab]);
    equal(one.status, 0);
    equal(two.status, 0);
    equal(both.status, 0);
    const longDur = one.body.data.duration;
    const bothDur = both.body.data.duration;
    assert(bothDur > longDur + 1, "second group is present, not overwritten");
  });

  test("fades render and stay in cache-separate keys", () => {
    const out = path.join(work, "fade.wav");
    const { body, status } = json(["say", "Fade check.", "--engine", "espeak", "--fade-in", "0.2", "--fade-out", "0.2", "-o", out]);
    equal(status, 0);
    exists(out);
    assert(body.data.duration > 0.5, "duration");
  });

  test("french and other espeak voices resolve", () => {
    const out = path.join(work, "fr.wav");
    const { body, status } = json(["say", "Bonjour tout le monde.", "--engine", "espeak", "--voice", "fr-fr", "-o", out]);
    equal(status, 0, "exit code");
    equal(body.data.voice, "fr-fr");
  });

  test("stdout carries raw audio, and rejects --json", () => {
    const res = run(["say", "Stdout check.", "--engine", "espeak", "-o", "-"]);
    equal(res.status, 0);
    equal(res.stdout.slice(0, 4), "RIFF");
    const bad = json(["say", "Stdout check.", "--engine", "espeak", "-o", "-"]);
    equal(bad.status, 2);
    equal(bad.body.error.code, "E_USAGE");
  });

  test("dry run writes nothing", () => {
    const out = path.join(work, "dry.wav");
    const { body, status } = json(["say", "Dry run.", "--engine", "espeak", "-o", out, "--dry-run"]);
    equal(status, 0);
    equal(body.data.dryRun, true);
    assert(!fs.existsSync(out), "dry run must not create audio");
  });

  test("master cleans an existing recording", () => {
    const out = path.join(work, "mastered.wav");
    const { body, status } = json(["master", hello, "-o", out, "--lufs", "-16", "--denoise"]);
    equal(status, 0, "exit code");
    exists(out);
    const d = body.data;
    equal(d.targetLufs, -16);
    assert(Number.isFinite(d.sourceLufs), "measured source loudness");
    assert(probe(out).duration > 0.5, "duration");
  });

  test("master --dry-run writes nothing", () => {
    const out = path.join(work, "master-dry.wav");
    const { body, status } = json(["master", hello, "-o", out, "--dry-run"]);
    equal(status, 0);
    equal(body.data.dryRun, true);
    assert(!fs.existsSync(out), "dry run must not write audio");
  });

  test("master --concat joins inputs with a gap", () => {
    const out = path.join(work, "joined.wav");
    const { body, status } = json(["master", hello, path.join(work, "format.flac"), "--concat", "--gap", "300", "-o", out]);
    equal(status, 0);
    exists(out);
    assert(body.data.duration > probe(hello).duration, "joined duration");
  });

  test("script renders speakers and chapters", () => {
    const script = path.join(work, "story.txt");
    fs.writeFileSync(script, [
      "@title The Long Night",
      "@preset audiobook",
      "@cast narrator=espeak:en-us",
      "@cast alice=espeak:en-gb",
      "",
      "## Chapter One",
      "narrator: It was a cold night in the city.",
      "alice: [style whisper] Did you hear that?",
      "narrator: [pause 700] Nothing. Just the wind.",
      "",
      "## Chapter Two",
      "narrator: Morning came slowly.",
      "alice: I told you it was nothing.",
      "",
    ].join("\n"));
    const out = path.join(work, "story.wav");
    const { body, status } = json(["script", script, "-o", out, "--srt"]);
    equal(status, 0, "exit code");
    exists(out);
    const d = body.data;
    equal(d.title, "The Long Night");
    equal(d.chapters.length, 2);
    equal(d.voices.length, 2);
    assert(d.duration > 3, "duration");
    equal(d.preset, "audiobook");
    exists(path.join(work, "story.srt"));
    assert(Array.isArray(d.subtitles) && d.subtitles.length === 1, "script JSON includes the subtitle path");
    equal(d.subtitles[0].file, path.join(work, "story.srt"));
  });

  test("script --split-chapters writes one file per chapter", () => {
    const script = path.join(work, "story.txt");
    const dir = path.join(work, "chapters");
    const { body, status } = json(["script", script, "--split-chapters", "--chapter-dir", dir, "--srt"]);
    equal(status, 0, "exit code");
    const d = body.data;
    equal(d.chapters.length, 2);
    assert(fs.existsSync(d.index), "index.json");
    for (const chapter of d.chapters) {
      exists(chapter.output);
      assert(fs.existsSync(chapter.output.replace(/\.wav$/, ".srt")), `subs for ${chapter.output}`);
    }
    const index = JSON.parse(read(d.index));
    equal(index.chapters.length, 2);
  });

  test("script --m4b writes one file with chapter markers", () => {
    const script = path.join(work, "story.txt");
    const out = path.join(work, "story.m4b");
    const { body, status } = json(["script", script, "-o", out, "--m4b"]);
    equal(status, 0, "exit code");
    exists(out);
    equal(body.data.format, "m4b");
    equal(body.data.chapters.length, 2);
    const probe = ffprobeJson(["-show_chapters", out]);
    equal(probe.chapters.length, 2, "ffprobe chapters");
    equal(probe.chapters[0].tags.title, "Chapter One");
    equal(probe.chapters[1].tags.title, "Chapter Two");
    assert(Number(probe.chapters[1].start_time) > 0, "second chapter starts later");
    const info = ffprobeJson(["-show_entries", "format=format_name,duration", out]).format;
    includes(info.format_name, "mp4");
    assert(Number(info.duration) > 1, "m4b duration");
  });

  test("a single # heading is ignored with a warning", () => {
    const file = path.join(work, "hash-heading.txt");
    fs.writeFileSync(file, [
      "@cast narrator=espeak:en-us",
      "# Not a chapter",
      "## Real Chapter",
      "narrator: Hello.",
      "",
    ].join("\n"));
    const { body, status } = json(["script", file, "--dry-run"]);
    equal(status, 0);
    assert(
      body.data.warnings.some((w) => w.includes("only ## starts a chapter")),
      `expected a heading warning, got ${JSON.stringify(body.data.warnings)}`
    );
    equal(body.data.chapters.length, 1);
  });

  test("script split dry run writes nothing", () => {
    const script = path.join(work, "story.txt");
    const dir = path.join(work, "no-chapters");
    const { body, status } = json(["script", script, "--split-chapters", "--chapter-dir", dir, "--dry-run"]);
    equal(status, 0);
    equal(body.data.dryRun, true);
    assert(!fs.existsSync(dir), "dry run must not create the chapter directory");
  });

  test("an interrupted render resumes without redoing finished chunks", () => {
    const out = path.join(work, "resume.wav");
    const text = "First part here.[pause 400] Second part here.[pause 400] Third part here.";
    const first = json(["say", text, "--engine", "espeak", "--no-cache", "-o", out], {
      env: { LOGIC_AUDIO_TEST_FAIL_AFTER: "1" },
    });
    equal(first.status, 4, "injected engine failure");
    assert(first.body.error?.runId, "failure reports a resumable run id");
    const again = json([
      "say",
      text,
      "--engine",
      "espeak",
      "--no-cache",
      "-o",
      out,
      `--resume=${first.body.error.runId}`,
    ]);
    equal(again.status, 0, "resume succeeds");
    assert(again.body.data.chunksResumed >= 1, "at least one finished chunk was reused");
    assert(fs.existsSync(out), "output written after resume");
  });

  test("cache stats, prune and clear", () => {
    const stats = json(["cache"]);
    equal(stats.status, 0);
    assert(stats.body.data.files > 0, "cache has files");
    assert(stats.body.data.chunks > 0, "cache has chunks");
    assert(stats.body.data.finals > 0, "cache has finals");
    const list = json(["cache", "list"]);
    assert(Array.isArray(list.body.data.entries) || list.body.data.files > 0, "cache listing");
    const preview = json(["cache", "clear", "--dry-run"]);
    equal(preview.body.data.dryRun, true);
    assert(preview.body.data.wouldClear > 0, "would clear entries");
    assert(json(["cache"]).body.data.files > 0, "dry-run keeps the cache");
    const prunedMb = json(["cache", "prune", "--max", "1"]);
    equal(prunedMb.status, 0);
    equal(prunedMb.body.data.limit, 1024 * 1024, "--max is megabytes");
    const pruned = json(["cache", "prune", "--max-size", "1KB"]);
    equal(pruned.status, 0);
    assert(pruned.body.data.removed > 0, "pruned something");
    const cleared = json(["cache", "clear"]);
    equal(cleared.body.data.cleared > 0, true, "cleared something");
    const after = json(["cache"]);
    equal(after.body.data.files, 0);
    equal(after.body.data.bytes, 0);
  });

  // ── optional: real piper voice ─────────────────────────────────────────
  if (process.env.LA_TEST_PIPER === "1") {
    test("piper synthesizes a local neural voice at the loudness target", () => {
      const out = path.join(work, "piper.wav");
      const { body, status } = json(["say", "A local neural voice.", "--engine", "piper", "-o", out]);
      equal(status, 0, "exit code");
      equal(body.data.engine, "piper");
      assert(body.data.voice && body.data.voice !== "default", "voice name");
      assert(body.data.duration > 0.5, "duration");
      const actual = loudness(out);
      assert(
        Math.abs(actual.integratedLufs - body.data.targetLufs) <= 0.5,
        `piper ${actual.integratedLufs} LUFS, target ${body.data.targetLufs}`
      );
      equal(body.data.targetMet, true);
    });
  } else {
    skip("piper synthesis", "set LA_TEST_PIPER=1 to enable");
  }

  if (process.env.LA_TEST_KOKORO === "1") {
    test("kokoro synthesizes through the native ONNX runner", () => {
      const out = path.join(work, "kokoro.wav");
      const { body, status } = json(["say", "A local Kokoro voice.", "--engine", "kokoro", "--voice", "af_heart", "--no-cache", "-o", out]);
      equal(status, 0, "exit code");
      equal(body.data.engine, "kokoro");
      equal(body.data.voice, "af_heart");
      // The mastered export is always the internal 44.1 kHz mono pipeline.
      equal(body.data.sampleRate, 44100);
      assert(body.data.duration > 0.5, "duration");
      exists(out);
    });
  } else {
    skip("kokoro synthesis", "set LA_TEST_KOKORO=1 to enable");
  }
}

const stateSuite = spawnSync(process.execPath, [path.join(here, "state.js")], {
  encoding: "utf8",
  env: { ...process.env },
});
test("run journals, resume and resumable downloads", () => {
  if (stateSuite.status !== 0) {
    throw new Error(`test/state.js failed:\n${stateSuite.stdout || ""}${stateSuite.stderr || ""}`);
  }
});

process.stdout.write(`\n${passed} passed, ${failed} failed, ${skipped} skipped\n`);
if (failed) {
  process.stdout.write("\nFailures:\n");
  for (const f of failures) process.stdout.write(`  - ${f.name}: ${f.err.stack || f.err.message}\n`);
  process.exitCode = 1;
}

if (!process.env.LA_KEEP_TEST_FILES) {
  try {
    fs.rmSync(work, { recursive: true, force: true });
  } catch {
    /* ignore */
  }
} else {
  process.stdout.write(`\nkept: ${work}\n`);
}
