#!/usr/bin/env node
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import {
  VERSION,
  EXIT,
  fail,
  parsePause,
  parseNumber,
  formatDuration,
  bytes,
  ensureDir,
  fileSize,
  expandHome,
  slugify,
  readStdin,
  nearest,
  hash,
  atomicWriteFile,
} from "./util.js";
import {
  loadConfig,
  userConfigPath,
  localConfigPaths,
  writeDefaultConfig,
  loadLexicon,
  voiceDirs,
} from "./config.js";
import { PRESETS, PRESET_NAMES, getPreset } from "./presets.js";
import { listVoices, installVoice, discoverPiper, discoverKokoro } from "./voices.js";
import { nativeStatus } from "./engines/native.js";
import { synthesizeSpeech } from "./speech.js";
import { parseScript, mergeChapterItems } from "./script.js";
import {
  hasFfmpeg,
  hasFfprobe,
  hasPlayer,
  FORMATS,
  master,
  analyzeLoudness,
  concatWavs,
  convertToWav,
  writeSilence,
  probe,
  duration,
  runFfmpeg,
} from "./audio.js";
import { Cache } from "./cache.js";
import { writeSubtitles } from "./subtitles.js";
import { Run, findRun, listRuns, cleanRuns, runsDir } from "./state.js";
import {
  resolveLimits,
  limitConfig,
  resolveDevice,
  applyNice,
  limitsSummary,
  Deadline,
  enforceOutputSize,
} from "./limits.js";
import * as out from "./output.js";
import { c, banner, heading, table, kv, speechResult, progress } from "./ui.js";

const ctx = {
  command: "",
  json: false,
  quiet: false,
  dryRun: false,
  verbose: false,
  startedAt: Date.now(),
  config: null,
};

// ─────────────────────────── entry ───────────────────────────

export async function main(argv) {
  const { rest, globals } = splitGlobals(argv);
  ctx.json = globals.json;
  ctx.quiet = globals.quiet;
  ctx.dryRun = globals["dry-run"];
  ctx.verbose = globals.verbose;
  ctx.startedAt = Date.now();
  out.configure({ json: ctx.json, quiet: ctx.quiet, verbose: ctx.verbose });

  const [rawCommand, ...args] = rest;
  const command = normalizeCommand(rawCommand || "help");
  ctx.command = command;

  if (command === "help" || command === "--help") {
    const data = helpText(args);
    if (ctx.json) out.emit("help", data, [], ctx.startedAt);
    return data;
  }
  if (command === "version") {
    const data = { version: VERSION, name: "logic-audio" };
    if (ctx.json) out.emit("version", data, [], ctx.startedAt);
    else process.stdout.write(VERSION + "\n");
    return data;
  }

  const cmd = COMMANDS[command];
  if (!cmd) {
    const near = nearest(rawCommand, Object.keys(COMMANDS));
    fail("E_USAGE", `unknown command "${rawCommand}"${near ? `, did you mean "${near}"?` : ""}`, "run: logic-audio help");
  }

  if (args.includes("--help") || args.includes("-h")) {
    const data = helpText([command]);
    if (ctx.json) out.emit("help", data, [], ctx.startedAt);
    return data;
  }

  let data;
  try {
    data = await cmd.run(args);
  } catch (err) {
    err.command = err.command || command;
    throw err;
  }
  out.emit(command, data, data?.warnings || [], ctx.startedAt);
  return data;
}

function splitGlobals(argv) {
  const globals = { json: false, quiet: false, "dry-run": false, verbose: false };
  const rest = [];
  let literal = false;
  for (const a of argv) {
    if (literal) {
      rest.push(a);
      continue;
    }
    if (a === "--") {
      literal = true;
      rest.push(a);
    } else if (a === "--json" || a === "-j") globals.json = true;
    else if (a === "--quiet" || a === "-q") globals.quiet = true;
    else if (a === "--dry-run") globals["dry-run"] = true;
    else if (a === "--verbose") globals.verbose = true;
    else rest.push(a);
  }
  return { rest, globals };
}

function normalizeCommand(name) {
  const aliases = {
    tts: "say",
    speak: "say",
    voice: "voices",
    "list-voices": "voices",
    doctor: "doctor",
    check: "doctor",
    capabilities: "capabilities",
    caps: "capabilities",
    help: "help",
    "--help": "help",
    "-h": "help",
    "--version": "version",
    "-V": "version",
  };
  return aliases[name] || name;
}

function config() {
  if (!ctx.config) ctx.config = loadConfig(process.cwd());
  return ctx.config;
}

/** Human output, suppressed by --json and --quiet. */
function log(...args) {
  if (ctx.json || ctx.quiet) return;
  console.log(...args);
}

// ─────────────────────────── argv ───────────────────────────

function parseArgs(argv, spec = {}) {
  const opts = {};
  const positional = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--") {
      positional.push(...argv.slice(i + 1));
      break;
    }
    if (!a.startsWith("-") || a === "-" || /^-\d/.test(a)) {
      positional.push(a);
      continue;
    }
    if (a.startsWith("--")) {
      let key = a.slice(2);
      let value;
      const eq = key.indexOf("=");
      if (eq !== -1) {
        value = key.slice(eq + 1);
        key = key.slice(0, eq);
      }
      const no = key.startsWith("no-");
      const base = no ? key.slice(3) : key;
      const def = spec[base];
      if (!def) fail("E_USAGE", `unknown option --${key}`, `run: logic-audio help ${ctx.command}`);
      if (no) {
        if (def.type !== "boolean" && def.type !== "optional") fail("E_USAGE", `--no-${base} is not a flag`);
        opts[base] = false;
        continue;
      }
      if (value !== undefined) {
        opts[base] = def.multi ? [...(opts[base] || []), value] : value;
        continue;
      }
      if (def.type === "boolean") {
        opts[base] = true;
      } else if (def.type === "optional") {
        const next = argv[i + 1];
        if (next !== undefined && !next.startsWith("-")) {
          opts[base] = def.multi ? [...(opts[base] || []), next] : next;
          i++;
        } else opts[base] = true;
      } else {
        const next = argv[i + 1];
        if (next === undefined || (next.startsWith("-") && !/^-\d/.test(next))) {
          fail("E_USAGE", `option --${base} needs a value`);
        }
        opts[base] = def.multi ? [...(opts[base] || []), next] : next;
        i++;
      }
      continue;
    }
    // short options (-o value, -j)
    const short = a.slice(1);
    const match = Object.entries(spec).find(([, d]) => d.alias === short);
    if (!match) fail("E_USAGE", `unknown option -${short}`, `run: logic-audio help ${ctx.command}`);
    const [key, def] = match;
    if (def.type === "boolean") {
      opts[key] = true;
    } else {
      const next = argv[i + 1];
      if (next === undefined) fail("E_USAGE", `option -${short} needs a value`);
      opts[key] = def.multi ? [...(opts[key] || []), next] : next;
      i++;
    }
  }
  return { opts, positional };
}

// ─────────────────────────── shared options ───────────────────────────

const RUN_SPEC = {
  resume: { type: "boolean" }, // --resume (last) or --resume=<id> or --resume=/path
  state: { type: "optional" }, // --state PATH, or --no-state
  fresh: { type: "boolean" }, // always start a new run
};

const LIMIT_SPEC = {
  threads: { type: "string" },
  "max-threads": { type: "string" },
  memory: { type: "string" },
  gpu: { type: "optional" },
  "gpu-device": { type: "string" },
  timeout: { type: "string" },
  "engine-timeout": { type: "string" },
  nice: { type: "string" },
  retries: { type: "string" },
  "max-chunks": { type: "string" },
  "min-free-mb": { type: "string" },
  "min-free-disk-mb": { type: "string" },
  "max-output-mb": { type: "string" },
};

const OUTPUT_SPEC = {
  ...RUN_SPEC,
  ...LIMIT_SPEC,
  out: { alias: "o", type: "string" },
  voice: { type: "string" },
  engine: { type: "string" },
  provider: { type: "string" },
  model: { type: "string" },
  preset: { type: "string" },
  emotion: { type: "string" },
  style: { type: "string" },
  rate: { type: "string" },
  speed: { type: "string" },
  pitch: { type: "string" },
  volume: { type: "string" },
  format: { alias: "f", type: "string" },
  "sample-rate": { type: "string" },
  gap: { type: "string" },
  "paragraph-gap": { type: "string" },
  lufs: { type: "string" },
  "true-peak": { type: "string" },
  room: { type: "string" },
  presence: { type: "string" },
  bass: { type: "string" },
  comp: { type: "string" },
  highpass: { type: "string" },
  lowpass: { type: "string" },
  lexicon: { type: "string" },
  instructions: { type: "string" },
  "max-chars": { type: "string" },
  "cache-dir": { type: "string" },
  text: { alias: "t", type: "string", multi: true },
  file: { type: "string" },
  subtitles: { type: "optional", multi: true },
  srt: { type: "optional" },
  vtt: { type: "optional" },
  ssml: { type: "boolean" },
  raw: { type: "boolean" },
  words: { type: "boolean" },
  play: { type: "boolean" },
  wait: { type: "boolean" },
  cache: { type: "boolean" },
  normalize: { type: "boolean" },
  denoise: { type: "boolean" },
  deess: { type: "boolean" },
  "keep-work": { type: "boolean" },
  "fade-in": { type: "string" },
  "fade-out": { type: "string" },
};

function commonAudioOpts(opts, config) {
  const format = (opts.format || inferFormatFromOut(opts.out) || config.format || "wav").toLowerCase();
  if (!FORMATS[format]) fail("E_USAGE", `unsupported format "${format}"`, `use: ${Object.keys(FORMATS).join(", ")}`);
  if (opts.room && !["none", "small", "medium", "large"].includes(String(opts.room).toLowerCase())) {
    fail("E_USAGE", `room must be none, small, medium or large, got "${opts.room}"`);
  }
  if (opts.engine) {
    const engines = ["auto", "piper", "native", "kokoro", "espeak", "openai", "elevenlabs", "http"];
    if (!engines.includes(opts.engine)) fail("E_USAGE", `unknown engine "${opts.engine}"`, `use: ${engines.join(", ")}`);
  }
  const presetName = opts.preset || opts.emotion || opts.style || null;
  if (presetName) getPreset(presetName, config);
  const rateValue = opts.rate === undefined ? opts.speed : opts.rate;
  return {
    engine: opts.engine || null,
    voice: opts.voice || null,
    provider: opts.provider || null,
    model: opts.model || null,
    preset: presetName,
    rate: rateValue === undefined ? null : checkRange(parseNumber(rateValue, "rate"), 0.25, 4, "rate"),
    pitch: opts.pitch === undefined ? null : checkRange(parseNumber(opts.pitch, "pitch"), -12, 12, "pitch"),
    volume: opts.volume === undefined ? null : checkRange(parseNumber(opts.volume, "volume"), -60, 12, "volume"),
    gap: opts.gap === undefined ? null : Math.max(0, parsePause(opts.gap, "gap")),
    paragraphGap: opts["paragraph-gap"] === undefined ? null : Math.max(0, parsePause(opts["paragraph-gap"], "paragraph gap")),
    format,
    sampleRate: opts["sample-rate"] === undefined ? null : parseNumber(opts["sample-rate"], "sample rate"),
    lufs: opts.lufs === undefined ? null : checkRange(parseNumber(opts.lufs, "lufs"), -40, -5, "lufs"),
    truePeak: opts["true-peak"] === undefined ? null : checkRange(parseNumber(opts["true-peak"], "true peak"), -20, 0, "true peak"),
    room: opts.room ? String(opts.room).toLowerCase() : null,
    presence: opts.presence === undefined ? null : checkRange(parseNumber(opts.presence, "presence"), -24, 24, "presence"),
    bass: opts.bass === undefined ? null : checkRange(parseNumber(opts.bass, "bass"), -24, 24, "bass"),
    comp: opts.comp === undefined ? null : checkRange(parseNumber(opts.comp, "comp"), 0, 1, "comp"),
    highpass: opts.highpass === undefined ? null : checkRange(parseNumber(opts.highpass, "highpass"), 0, 400, "highpass"),
    lowpass: opts.lowpass === undefined ? null : checkRange(parseNumber(opts.lowpass, "lowpass"), 0, 20000, "lowpass"),
    denoise: opts.denoise === false ? false : opts.denoise === true ? true : undefined,
    deess: opts.deess === false ? false : opts.deess === true ? true : undefined,
    normalize: opts.normalize === false ? false : true,
    cache: opts.cache === false ? false : true,
    cacheDir: opts["cache-dir"] || null,
    instructions: opts.instructions || null,
    maxChunkChars: opts["max-chars"] === undefined ? null : checkRange(parseNumber(opts["max-chars"], "max chars"), 40, 2000, "max chars"),
    ssml: !!opts.ssml,
    clean: !opts.raw,
    words: !!opts.words,
    play: !!opts.play,
    wait: !!opts.wait,
    keepWork: !!opts["keep-work"],
    fadeIn: opts["fade-in"] === undefined ? 0 : Math.max(0, parseNumber(opts["fade-in"], "fade in")),
    fadeOut: opts["fade-out"] === undefined ? 0 : Math.max(0, parseNumber(opts["fade-out"], "fade out")),
    out: null,
  };
}

function checkRange(n, min, max, name) {
  if (n < min || n > max) fail("E_USAGE", `${name} must be between ${min} and ${max}, got ${n}`);
  return n;
}

function inferFormatFromOut(outPath) {
  if (!outPath || outPath === "-") return null;
  const ext = path.extname(outPath).slice(1).toLowerCase();
  return FORMATS[ext] ? ext : null;
}

function resolveOutPath(outPath, format) {
  const ext = FORMATS[format].ext;
  if (!outPath) return path.resolve(`speech.${ext}`);
  if (outPath === "-") return "-";
  const abs = path.resolve(outPath);
  if (/[\\/]$/.test(outPath) || (fs.existsSync(abs) && fs.statSync(abs).isDirectory())) {
    return path.join(abs, `speech.${ext}`);
  }
  if (!path.extname(abs)) return `${abs}.${ext}`;
  return abs;
}

function collectText(opts, positional) {
  const parts = [];
  if (opts.text?.length) parts.push(...opts.text);
  if (positional.length) parts.push(positional.join(" "));
  if (positional.length === 1 && positional[0] === "-") {
    if (opts.text?.length || opts.file) fail("E_USAGE", "give either stdin or text, not both");
    return readStdin();
  }
  if (opts.file) {
    if (parts.length) fail("E_USAGE", "give either text or --file, not both");
    if (opts.file === "-") return readStdin();
    const file = path.resolve(expandHome(opts.file));
    try {
      return fs.readFileSync(file, "utf8");
    } catch (err) {
      fail("E_NOT_FOUND", `cannot read text file: ${file}`, err.message);
    }
  }
  if (parts.length) return parts.join("\n");
  return readStdin().then((stdin) => stdin.trim());
}

function loadLexiconFor(opts, config) {
  if (opts.lexicon) return loadLexicon(config, opts.lexicon);
  return loadLexicon(config, null);
}

/** Resolve limits, apply the compute policy and start the run deadline. */
function prepareRuntime(opts, cfg) {
  const limits = resolveLimits(opts, cfg);
  const config = limitConfig(cfg, limits);
  const device = resolveDevice(limits, config);
  config.native = {
    ...(config.native || {}),
    device: device.device,
    deviceId: device.deviceId,
    provider: device.provider,
  };
  const nice = applyNice(limits);
  const deadline = new Deadline(limits.timeoutMs);
  return { limits, config, device, nice, deadline };
}

function stateRequested(opts, cfg) {
  if (opts.state === false) return false;
  return cfg.state?.enabled !== false;
}

function beginRun(command, opts, cfg, { input = {}, options = {}, parts = null } = {}) {
  if (!stateRequested(opts, cfg)) return null;
  const run = Run.create({
    command,
    input,
    options,
    parts,
    resume: opts.resume || null,
    statePath: typeof opts.state === "string" ? opts.state : null,
    fresh: !!opts.fresh,
  });
  if (!run.data.resumeCount) {
    try {
      cleanRuns({ keep: cfg.state?.keep ?? 20 });
    } catch {
      /* housekeeping must never break a render */
    }
  }
  return run;
}

function failRun(run, command, err) {
  if (!run) return err;
  try {
    run.fail(err);
  } catch {
    /* already failing */
  }
  const id = run.data.id;
  err.runId = id;
  err.stateDir = run.dir;
  const resume = `--resume=${id}`;
  err.hint = [err.hint, `resume with the same command plus ${resume}`, `state: ${run.dir}`].filter(Boolean).join("; ");
  return err;
}

function finishRun(run, result) {
  if (!run) return result;
  try {
    run.done(result);
  } catch {
    /* a completed render is more important than its journal */
  }
  return result;
}

function runNote(run, opts) {
  if (!run || opts?.json || !ctx.verbose) return;
  process.stderr.write(`  state ${run.dir}\n  resume --resume=${run.data.id}\n`);
}

function atomicJson(file, value) {
  ensureDir(path.dirname(file));
  atomicWriteFile(file, JSON.stringify(value, null, 2) + "\n");
}

/** Remove runtime-only keys before storing CLI options in a run fingerprint. */
function stableOptions(opts) {
  const skip = new Set([
    "resume", "state", "fresh", "dryRun", "keepWork", "cacheDir", "play", "wait", "json", "quiet", "verbose",
    "memory", "gpu", "gpu-device", "concurrency", "timeout", "engine-timeout", "nice", "retries", "max-chunks",
    "min-free-mb", "min-free-disk-mb", "max-output-mb", "max-threads", "threads",
  ]);
  const out = {};
  for (const [k, v] of Object.entries(opts)) if (!skip.has(k) && v !== undefined) out[k] = v;
  return out;
}

function printWarnings(warnings) {
  if (ctx.json || ctx.quiet) return;
  for (const w of warnings || []) process.stderr.write(`  ${c.yellow("!")} ${w}\n`);
}

async function makeSpeech(text, opts, config, { onProgress = null, run = null, limits = null, deadline = null, runPrefix = "" } = {}) {
  const audioOpts = commonAudioOpts(opts, config);
  audioOpts.out = resolveOutPath(opts.out, audioOpts.format);
  audioOpts.lexicon = loadLexiconFor(opts, config);
  audioOpts.dryRun = ctx.dryRun;
  if (limits) audioOpts.limits = limits;
  if (deadline) audioOpts.deadline = deadline;
  if (audioOpts.out === "-" && ctx.json) fail("E_USAGE", "cannot combine --json with -o -");
  const result = await synthesizeSpeech({ text, opts: audioOpts, config, onProgress, run, runPrefix });
  return { result, audioOpts };
}

function subtitleTargets(opts, result) {
  const targets = [];
  if (opts.srt) {
    const p = typeof opts.srt === "string" ? opts.srt : result.output === "-" ? "speech.srt" : result.output.replace(/\.[^.]+$/, "") + ".srt";
    targets.push({ file: path.resolve(p), format: "srt" });
  }
  if (opts.vtt) {
    const p = typeof opts.vtt === "string" ? opts.vtt : result.output === "-" ? "speech.vtt" : result.output.replace(/\.[^.]+$/, "") + ".vtt";
    targets.push({ file: path.resolve(p), format: "vtt" });
  }
  for (const item of opts.subtitles || []) {
    if (typeof item !== "string") {
      const base = result.output === "-" ? "speech" : result.output.replace(/\.[^.]+$/, "");
      targets.push({ file: `${base}.srt`, format: "srt" });
      continue;
    }
    const file = path.resolve(item);
    targets.push({ file, format: file.toLowerCase().endsWith(".vtt") ? "vtt" : "srt" });
  }
  return targets;
}

function addSubtitles(opts, result) {
  if (result.dryRun) return result;
  const targets = subtitleTargets(opts, result);
  if (!targets.length) return result;
  const written = targets.map((t) => writeSubtitles(t.file, result.segments, { format: t.format }));
  result.subtitles = written.map((w) => ({ file: w.file, format: w.format, cues: w.cues }));
  return result;
}

function printSpeech(result, opts, { title = null } = {}) {
  if (ctx.json) return;
  if (result.dryRun) {
    log(`  ${c.bold("dry run")} ${c.gray("no audio written")}`);
    log(kv([
      ["output", result.output],
      ["format", result.format],
      ["engine", result.engine],
      ["voice", result.voice],
      ["preset", result.preset],
      ["segments", String(result.segments.length)],
      ["est. duration", formatDuration(result.duration)],
    ]));
    for (const seg of result.segments) {
      log(`  ${c.gray(String(seg.id).padStart(3))}  ${c.cyan(seg.voice || "default")}  ${seg.text}`);
    }
    return;
  }
  if (result.stdout) {
    if (ctx.verbose) process.stderr.write(speechResult(result) + "\n");
    return;
  }
  log(speechResult(result));
  if (ctx.verbose) {
    const rows = result.segments.map((s) => [s.id, formatDuration(s.start), formatDuration(s.end), s.engine, s.voice || "", s.text.length > 56 ? s.text.slice(0, 53) + "…" : s.text]);
    log(table(["#", "start", "end", "engine", "voice", "text"], rows));
  } else {
    log(`  ${c.gray(`${result.segments.length} segments · ${formatDuration(result.duration)} · ${result.targetLufs || "?"} LUFS target`)}`);
  }
  if (result.subtitles?.length) {
    for (const s of result.subtitles) log(`  ${c.gray("subs")} ${s.file} (${s.cues} cues)`);
  }
  if (title) log(`  ${c.gray("title")} ${title}`);
}

// ─────────────────────────── commands ───────────────────────────

const COMMANDS = {};

COMMANDS.say = {
  summary: "Synthesize text into a mastered audio file",
  async run(args) {
    const { opts, positional } = parseArgs(args, OUTPUT_SPEC);
    const cfg = config();
    const text = await collectText(opts, positional);
    if (!text || !String(text).trim()) {
      fail("E_NO_TEXT", "no text to speak", "pass text, --text, --file, or pipe it on stdin");
    }
    const rt = prepareRuntime(opts, cfg);
    const run = ctx.dryRun
      ? null
      : beginRun("say", opts, cfg, {
          input: { output: opts.out || null, format: opts.format || cfg.format, chars: String(text).length },
          options: stableOptions(opts),
          parts: { text: hash(text), cwd: process.cwd() },
        });
    try {
      const { result } = await makeSpeech(text, opts, rt.config, {
        run,
        limits: rt.limits,
        deadline: rt.deadline,
        onProgress: (i, total, prep) => {
          if (!ctx.json && !ctx.quiet) progress(i, total, prep.engine === "piper" ? `piper · ${prep.voice.name}` : prep.engine);
        },
      });
      addSubtitles(opts, result);
      if (result.buffer) {
        result.stdout = true;
        process.stdout.write(result.buffer);
        delete result.buffer;
        if (!ctx.json) printSpeech(result, opts);
        return finishRun(run, result);
      }
      printSpeech(result, opts);
      printWarnings(result.warnings);
      runNote(run, opts);
      return finishRun(run, result);
    } catch (err) {
      throw failRun(run, "say", err);
    }
  },
};

COMMANDS.script = {
  summary: "Render a multi-speaker script or audiobook",
  async run(args) {
    const spec = {
      ...OUTPUT_SPEC,
      cast: { type: "string", multi: true },
      title: { type: "string" },
      "chapter-dir": { type: "string" },
      "chapter-pause": { type: "string" },
      "split-chapters": { type: "boolean" },
      m4b: { type: "optional" },
    };
    const { opts, positional } = parseArgs(args, spec);
    const cfg = config();
    if (!positional[0] && !opts.file) fail("E_USAGE", "script needs a file", "logic-audio script story.txt -o story.wav");
    const sourcePath = opts.file || positional[0];
    if (!sourcePath) fail("E_USAGE", "script needs a file", "logic-audio script story.txt -o story.wav");
    let source;
    if (sourcePath === "-") {
      source = await readStdin();
    } else {
      const file = path.resolve(expandHome(sourcePath));
      try {
        source = fs.readFileSync(file, "utf8");
      } catch (err) {
        fail("E_NOT_FOUND", `cannot read script: ${file}`, err.message);
      }
    }
    if (!source.trim()) fail("E_NO_TEXT", "the script is empty");
    const rt = prepareRuntime(opts, cfg);
    const run = ctx.dryRun
      ? null
      : beginRun("script", opts, cfg, {
          input: { source: sourcePath === "-" ? "stdin" : path.resolve(expandHome(sourcePath)), chars: source.length, title: opts.title || null },
          options: stableOptions(opts),
          parts: { source: hash(source), cwd: process.cwd() },
        });
    try {
    const audioOpts = commonAudioOpts(opts, rt.config);
    audioOpts.limits = rt.limits;
    audioOpts.deadline = rt.deadline;
    audioOpts.lexicon = loadLexiconFor(opts, rt.config);
    audioOpts.dryRun = ctx.dryRun;
    const parsed = parseScript(source, audioOpts, cfg, {
      cast: opts.cast || [],
      name: opts.title || null,
    });
    const baseName = sourcePath && sourcePath !== "-" ? path.basename(sourcePath, path.extname(sourcePath)) : "script";
    const title = parsed.title || baseName;
    const chapterPause = opts["chapter-pause"] ? parsePause(opts["chapter-pause"]) : 1200;
    // @preset in the script governs the overall master as well as each line.
    audioOpts.preset = parsed.defaultPreset;

    if (opts.m4b && opts["split-chapters"]) {
      fail("E_USAGE", "--m4b and --split-chapters are mutually exclusive", "pick one chaptered output");
    }

    if (opts.m4b) {
      const requested =
        typeof opts.m4b === "string"
          ? opts.m4b
          : opts.out && opts.out !== "-"
            ? /\.(m4b|mp4|m4a)$/i.test(opts.out)
              ? opts.out
              : `${opts.out.replace(/\.(wav|mp3|ogg|opus|flac)$/i, "")}.m4b`
            : `${slugify(title || "audiobook", "audiobook")}.m4b`;
      const target = path.resolve(expandHome(requested));
      const m4bDone = run?.step("m4b");
      if (run?.reusable("m4b") && m4bDone?.file && fs.existsSync(m4bDone.file) && m4bDone.result) {
        if (!ctx.json) log(`  ${c.green("✓")} ${c.bold(m4bDone.file)} ${c.gray("(resumed)")}`);
        return finishRun(run, { ...m4bDone.result, output: m4bDone.file });
      }
      const work = run ? path.join(run.workDir, "m4b") : fs.mkdtempSync(path.join(os.tmpdir(), "logic-audio-m4b-"));
      ensureDir(work);
      try {
        const wavs = [];
        const chapters = [];
        let cursor = 0;
        for (let i = 0; i < parsed.chapters.length; i++) {
          const chapter = parsed.chapters[i];
          const wav = path.join(work, `chapter-${String(i + 1).padStart(2, "0")}.wav`);
          const r = await synthesizeSpeech({
            items: chapter.items,
            opts: { ...audioOpts, out: wav, format: "wav", dryRun: ctx.dryRun },
            config: rt.config,
            run,
            runPrefix: `chapter-${String(i + 1).padStart(2, "0")}:`,
            onProgress: (current, totalCount, prep) => {
              if (!ctx.json && !ctx.quiet) progress(current, totalCount, `chapter ${i + 1} · ${prep.engine}`);
            },
          });
          const start = cursor;
          const end = start + r.duration;
          chapters.push({
            index: i + 1,
            title: chapter.title,
            start: Number(start.toFixed(3)),
            end: Number(end.toFixed(3)),
            duration: Number(r.duration.toFixed(3)),
          });
          cursor = end;
          wavs.push(wav);
          if (!ctx.dryRun && !ctx.json && !ctx.quiet) log(`  ${c.green("✓")} ${chapter.title}  ${formatDuration(r.duration)}`);
        }

        if (ctx.dryRun) {
          const result = {
            dryRun: true,
            output: target,
            format: "m4b",
            title,
            chapters,
            totalDuration: Number(cursor.toFixed(3)),
            warnings: parsed.warnings,
          };
          if (!ctx.json) log(`  ${c.bold("dry run")} would write ${target} with ${chapters.length} chapters`);
          printWarnings(result.warnings);
          return finishRun(run, result);
        }

        const joined = path.join(work, "book.wav");
        concatWavs(wavs, joined);
        const metaFile = path.join(work, "chapters.txt");
        fs.writeFileSync(metaFile, buildFfmetadata({ title, chapters }));
        ensureDir(path.dirname(target));
        if (run) run.beginStep("m4b", { target, chapters: chapters.length });
        const tmp = path.join(path.dirname(target), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}.m4b`);
        runFfmpeg(
          [
            "-i", joined,
            "-i", metaFile,
            "-map", "0:a",
            "-map_metadata", "1",
            "-map_chapters", "1",
            "-c:a", "aac",
            "-b:a", "128k",
            "-ac", "1",
            "-movflags", "+faststart",
            "-f", "mp4",
            tmp,
          ],
          { timeout: 900000 }
        );
        fs.renameSync(tmp, target);
        const info = probe(target);
        const result = {
          output: target,
          format: "m4b",
          title,
          duration: Number(info.duration.toFixed(3)),
          totalDuration: Number(cursor.toFixed(3)),
          bytes: fileSize(target),
          chapters,
          warnings: parsed.warnings,
        };
        if (!ctx.json) {
          log(`  ${c.green("✓")} ${c.bold(target)}  ${formatDuration(result.duration)}  ${bytes(result.bytes)}  ${c.gray(`${chapters.length} chapters`)}`);
          for (const ch of chapters) log(`  ${c.gray(String(ch.index).padStart(2))}  ${formatDuration(ch.start)}  ${ch.title}`);
          printWarnings(result.warnings);
        }
        if (run) run.completeStep("m4b", { file: target, result });
        return finishRun(run, result);
      } finally {
        if (!run && !opts["keep-work"]) fs.rmSync(work, { recursive: true, force: true });
      }
    }

    if (opts["split-chapters"]) {
      const dir = path.resolve(
        opts["chapter-dir"] ||
          (opts.out && !path.extname(opts.out) && opts.out !== "-" ? opts.out : "chapters")
      );
      if (!ctx.dryRun) ensureDir(dir);
      // In split mode an explicit subtitle path cannot apply to every chapter,
      // so let each chapter derive a sibling .srt/.vtt from its audio name.
      const subOpts = {
        ...opts,
        srt: typeof opts.srt === "string" ? true : opts.srt,
        vtt: typeof opts.vtt === "string" ? true : opts.vtt,
        subtitles: [],
      };
      const chapters = [];
      let total = 0;
      for (let i = 0; i < parsed.chapters.length; i++) {
        const chapter = parsed.chapters[i];
        const name = `${String(i + 1).padStart(2, "0")}-${slugify(chapter.title, "chapter")}.${FORMATS[audioOpts.format].ext}`;
        const outPath = path.join(dir, name);
        const r = await synthesizeSpeech({
          items: chapter.items,
          opts: { ...audioOpts, out: outPath, dryRun: ctx.dryRun },
          config: rt.config,
          run,
          runPrefix: `chapter-${String(i + 1).padStart(2, "0")}:`,
          onProgress: (current, totalCount, prep) => {
            if (!ctx.json && !ctx.quiet) progress(current, totalCount, `chapter ${i + 1} · ${prep.engine}`);
          },
        });
        addSubtitles(subOpts, r);
        chapters.push({
          index: i + 1,
          title: chapter.title,
          output: r.output,
          duration: r.duration,
          bytes: r.bytes,
          segments: r.segments.length,
          subtitles: r.subtitles || undefined,
        });
        total += r.duration;
        if (!ctx.json && !ctx.quiet) log(`  ${c.green(r.dryRun ? "·" : "✓")} ${r.output}  ${formatDuration(r.duration)}  ${c.gray(chapter.title)}`);
      }
      let indexFile = null;
      if (!ctx.dryRun) {
        indexFile = path.join(dir, "index.json");
        atomicJson(indexFile, { title, chapters, totalDuration: Number(total.toFixed(3)) });
      }
      const result = {
        title,
        output: dir,
        chapters,
        totalDuration: Number(total.toFixed(3)),
        index: indexFile || undefined,
        dryRun: ctx.dryRun || undefined,
        warnings: parsed.warnings,
      };
      if (!ctx.json) {
        log(`\n  ${c.bold(title || "Script")} · ${parsed.chapters.length} chapters · ${formatDuration(total)}${ctx.dryRun ? c.gray("  (dry run)") : ""}`);
        if (indexFile) log(`  ${c.gray(indexFile)}`);
        printWarnings(parsed.warnings);
      }
      return finishRun(run, result);
    }

    const items = mergeChapterItems(parsed.chapters, { chapterPause });
    const outPath = resolveOutPath(opts.out || `${slugify(title || "script", "script")}.${FORMATS[audioOpts.format].ext}`, audioOpts.format);
    if (outPath === "-" && ctx.json) fail("E_USAGE", "cannot combine --json with -o -");
    const result = await synthesizeSpeech({
      items,
      opts: { ...audioOpts, out: outPath, dryRun: ctx.dryRun },
      config: rt.config,
      run,
      onProgress: (i, total, prep) => {
        if (!ctx.json && !ctx.quiet) progress(i, total, prep.engine === "piper" ? `piper · ${prep.voice.name}` : prep.engine);
      },
    });
    addSubtitles(opts, result);
    result.title = title;
    result.chapters = parsed.chapters.map((ch, i) => ({ index: i + 1, title: ch.title }));
    result.warnings = [...new Set([...(parsed.warnings || []), ...(result.warnings || [])])];
    if (result.buffer) {
      result.stdout = true;
      process.stdout.write(result.buffer);
      delete result.buffer;
      return finishRun(run, result);
    }
    printSpeech(result, opts, { title });
    printWarnings(result.warnings);
    runNote(run, opts);
    return finishRun(run, result);
    } catch (err) {
      throw failRun(run, "script", err);
    }
  },
};

COMMANDS.master = {
  summary: "Clean, loudness-normalize and export an existing recording",
  async run(args) {
    const spec = {
      ...RUN_SPEC,
      ...LIMIT_SPEC,
      out: { alias: "o", type: "string" },
      format: { alias: "f", type: "string" },
      "sample-rate": { type: "string" },
      lufs: { type: "string" },
      "true-peak": { type: "string" },
      room: { type: "string" },
      denoise: { type: "boolean" },
      deess: { type: "boolean" },
      normalize: { type: "boolean" },
      "fade-in": { type: "string" },
      "fade-out": { type: "string" },
      "trim-silence": { type: "boolean" },
      highpass: { type: "string" },
      lowpass: { type: "string" },
      presence: { type: "string" },
      bass: { type: "string" },
      comp: { type: "string" },
      concat: { type: "boolean" },
      gap: { type: "string" },
      "keep-work": { type: "boolean" },
    };
    const { opts, positional } = parseArgs(args, spec);
    if (!positional.length) fail("E_USAGE", "master needs an audio file", "logic-audio master voice.wav -o mastered.wav");
    if (opts.out === "-" && ctx.json) fail("E_USAGE", "cannot combine --json with -o -");
    const cfg = config();
    const rt = prepareRuntime(opts, cfg);
    const format = (opts.format || inferFormatFromOut(opts.out) || "wav").toLowerCase();
    if (!FORMATS[format]) fail("E_USAGE", `unsupported format "${format}"`);
    const inputs = positional.map((p) => path.resolve(expandHome(p)));
    for (const file of inputs) if (!fs.existsSync(file)) fail("E_NOT_FOUND", `audio file not found: ${file}`);

    if (opts.room && !["none", "small", "medium", "large"].includes(String(opts.room).toLowerCase())) {
      fail("E_USAGE", `room must be none, small, medium or large, got "${opts.room}"`);
    }
    const targetOut = resolveOutPath(
      opts.out || `${path.basename(inputs[0], path.extname(inputs[0]))}.mastered.${FORMATS[format].ext}`,
      format
    );
    if (ctx.dryRun) {
      const plan = {
        dryRun: true,
        inputs,
        output: targetOut,
        format,
        lufs: opts.lufs ? checkRange(parseNumber(opts.lufs, "lufs"), -40, -5, "lufs") : cfg.lufs ?? -16,
        truePeak: opts["true-peak"] ? checkRange(parseNumber(opts["true-peak"], "true peak"), -20, 0, "true peak") : cfg.truePeak ?? -1.5,
        sampleRate: opts["sample-rate"] ? parseNumber(opts["sample-rate"], "sample rate") : cfg.sampleRate || 44100,
        concat: !!opts.concat,
        gap: opts.gap === undefined ? 0 : parsePause(opts.gap),
        room: opts.room ? String(opts.room).toLowerCase() : cfg.room || "none",
      };
      log(`  ${c.bold("dry run")} ${c.gray("no audio written")}`);
      log(kv([
        ["output", plan.output],
        ["format", plan.format],
        ["inputs", String(inputs.length)],
        ["lufs", String(plan.lufs)],
        ["room", plan.room],
      ]));
      return plan;
    }

    const inputPrint = inputs.map((f) => {
      try {
        const st = fs.statSync(f);
        return `${f}:${st.size}:${Math.round(st.mtimeMs)}`;
      } catch {
        return f;
      }
    });
    const run = beginRun("master", opts, cfg, {
      input: { inputs, output: targetOut, format },
      options: stableOptions(opts),
      parts: { inputs: hash(inputPrint.join("|")), cwd: process.cwd() },
    });
    try {
    const done = run?.step("master");
    if (run?.reusable("master") && done?.file && done.file !== "-" && fs.existsSync(done.file) && done.result) {
      if (!ctx.json) log(`  ${c.green("✓")} ${c.bold(done.file)} ${c.gray("(resumed)")}`);
      return finishRun(run, { ...done.result, output: done.file });
    }
    const work = run ? path.join(run.workDir, "master") : fs.mkdtempSync(path.join(os.tmpdir(), "logic-audio-master-"));
    ensureDir(work);
    let source = inputs[0];
    try {
      if (opts["trim-silence"] || opts.concat) {
        const wavs = [];
        for (let i = 0; i < inputs.length; i++) {
          if (!opts.concat && i > 0) break;
          const stepId = `convert:${i}`;
          const wav = path.join(work, `in-${i}-${hash(inputPrint[i]).slice(0, 8)}.wav`);
          if (run?.reusable(stepId) && run.step(stepId).file && fs.existsSync(run.step(stepId).file)) {
            wavs.push(run.step(stepId).file);
            continue;
          }
          if (run) run.beginStep(stepId, { input: inputs[i], file: wav });
          convertToWav(inputs[i], wav, { trimSilence: !!opts["trim-silence"] });
          if (run) run.completeStep(stepId, { input: inputs[i], file: wav, bytes: fileSize(wav) });
          wavs.push(wav);
        }
        if (!opts.concat) source = wavs[0];
        else {
          const gapMs = opts.gap === undefined ? 0 : parsePause(opts.gap);
          const joinedFile = path.join(work, "joined.wav");
          if (run?.reusable("join") && fs.existsSync(run.step("join").file || "")) {
            source = run.step("join").file;
          } else {
          if (run) run.beginStep("join", { file: joinedFile, inputs: wavs.length, gapMs });
          if (gapMs > 0) {
            const silence = path.join(work, "gap.wav");
            if (!fs.existsSync(silence)) writeSilence(gapMs, silence);
            const joined = [];
            wavs.forEach((w, i) => {
              if (i > 0) joined.push(silence);
              joined.push(w);
            });
            source = joinedFile;
            concatWavs(joined, source);
          } else {
            source = joinedFile;
            concatWavs(wavs, source);
          }
          if (run) run.completeStep("join", { file: source, inputs: wavs.length, gapMs });
          }
        }
      }
      if (opts.room && !["none", "small", "medium", "large"].includes(String(opts.room).toLowerCase())) {
        fail("E_USAGE", `room must be none, small, medium or large, got "${opts.room}"`);
      }
      const outPath = targetOut;
      const optsMaster = {
        format,
        sampleRate: opts["sample-rate"] ? parseNumber(opts["sample-rate"], "sample rate") : cfg.sampleRate || 44100,
        lufs: opts.lufs ? checkRange(parseNumber(opts.lufs, "lufs"), -40, -5, "lufs") : cfg.lufs ?? -16,
        truePeak: opts["true-peak"] ? checkRange(parseNumber(opts["true-peak"], "true peak"), -20, 0, "true peak") : cfg.truePeak ?? -1.5,
        room: opts.room ? String(opts.room).toLowerCase() : cfg.room || "none",
        denoise: opts.denoise === false ? false : opts.denoise === true ? true : !!cfg.denoise,
        deess: opts.deess === false ? false : true,
        normalize: opts.normalize !== false && cfg.normalize !== false,
        fadeIn: opts["fade-in"] ? parseNumber(opts["fade-in"], "fade in") : 0,
        fadeOut: opts["fade-out"] ? parseNumber(opts["fade-out"], "fade out") : 0,
        highpass: opts.highpass ? parseNumber(opts.highpass, "highpass") : 75,
        lowpass: opts.lowpass ? parseNumber(opts.lowpass, "lowpass") : 0,
        presence: opts.presence ? parseNumber(opts.presence, "presence") : 1,
        bass: opts.bass ? parseNumber(opts.bass, "bass") : 0,
        comp: opts.comp ? checkRange(parseNumber(opts.comp, "comp"), 0, 1, "comp") : 0.4,
        totalDuration: duration(source),
        workDir: work,
      };
      const mastered = (() => {
        if (run) run.beginStep("master", { source, output: outPath, format });
        const m = master(source, outPath === "-" ? path.join(work, `mastered.${FORMATS[format].ext}`) : outPath, optsMaster);
        enforceOutputSize(rt.limits, m.file);
        return m;
      })();
      const info = probe(mastered.file);
      const result = {
        output: outPath === "-" ? "-" : outPath,
        format,
        duration: Number(info.duration.toFixed(3)),
        bytes: fileSize(mastered.file),
        sampleRate: optsMaster.sampleRate,
        channels: 1,
        targetLufs: optsMaster.lufs,
        sourceLufs:
          mastered.measured && Number.isFinite(mastered.measured.integratedLufs)
            ? Number(mastered.measured.integratedLufs.toFixed(2))
            : null,
        achievedLufs: Number.isFinite(mastered.achievedLufs) ? Number(mastered.achievedLufs.toFixed(2)) : null,
        truePeakDb: Number.isFinite(mastered.truePeakDb) ? Number(mastered.truePeakDb.toFixed(2)) : null,
        targetMet: mastered.targetMet,
        normalize: optsMaster.normalize,
        warnings: mastered.warning ? [mastered.warning] : [],
      };
      if (run) run.completeStep("master", { file: outPath === "-" ? null : outPath, result });
      if (outPath === "-") {
        result.buffer = fs.readFileSync(mastered.file);
        process.stdout.write(result.buffer);
        delete result.buffer;
        result.stdout = true;
      } else if (!ctx.json) {
        log(`  ${c.green("✓")} ${c.bold(outPath)}  ${formatDuration(result.duration)}  ${bytes(result.bytes)}  ${c.gray(`${result.sourceLufs ?? "?"} → ${result.achievedLufs ?? "?"} LUFS (target ${result.targetLufs})`)}`);
        printWarnings(result.warnings);
      }
      runNote(run, opts);
      return finishRun(run, result);
    } finally {
      if (!run && !opts["keep-work"]) fs.rmSync(work, { recursive: true, force: true });
    }
    } catch (err) {
      throw failRun(run, "master", err);
    }
  },
};

COMMANDS.analyze = {
  summary: "Measure integrated loudness, loudness range and true peak",
  async run(args) {
    const { positional } = parseArgs(args, {});
    if (!positional.length) fail("E_USAGE", "analyze needs an audio file", "logic-audio analyze voice.wav");
    const files = [];
    for (const p of positional) {
      const file = path.resolve(expandHome(p));
      if (!fs.existsSync(file)) fail("E_NOT_FOUND", `audio file not found: ${file}`);
      const info = probe(file);
      const a = analyzeLoudness(file);
      if (!a) fail("E_FFMPEG", `cannot measure ${file}`, "check that ffmpeg can decode it");
      files.push({
        file,
        duration: Number(info.duration.toFixed(3)),
        sampleRate: info.sampleRate,
        channels: info.channels,
        codec: info.codec,
        integratedLufs: a.integratedLufs == null ? null : Number(a.integratedLufs.toFixed(2)),
        lra: a.lra == null ? null : Number(a.lra.toFixed(2)),
        truePeakDb: a.truePeakDb == null ? null : Number(a.truePeakDb.toFixed(2)),
      });
    }
    if (!ctx.json) {
      log(table(
        ["file", "duration", "LUFS", "LRA", "dBTP"],
        files.map((f) => [path.basename(f.file), formatDuration(f.duration), f.integratedLufs ?? "?", f.lra ?? "?", f.truePeakDb ?? "?"])
      ));
    }
    return files.length === 1 ? files[0] : { files };
  },
};

COMMANDS.voices = {
  summary: "List installed voices, or install Kokoro/Piper models",
  async run(args) {
    const spec = {
      ...RUN_SPEC,
      engine: { type: "string" },
      install: { type: "string", multi: true },
      dir: { type: "string" },
      force: { type: "boolean" },
      all: { type: "boolean" },
      catalog: { type: "boolean" },
    };
    const { opts, positional } = parseArgs(args, spec);
    const cfg = config();
    if (opts.engine && !["auto", "piper", "native", "kokoro", "espeak"].includes(opts.engine)) {
      fail("E_USAGE", `unknown voice engine "${opts.engine}"`, "use: kokoro, piper or espeak");
    }
    if (opts.install?.length && positional.length) opts.install.push(...positional);
    if (opts.catalog) {
      const data = {
        kokoro: "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX",
        piper: "https://huggingface.co/rhasspy/piper-voices",
        note: "install with: logic-audio voices --install kokoro",
        examples: [
          "kokoro",
          "kokoro:am_michael",
          "en_US-lessac-medium",
          "en_US-amy-medium",
          "en_GB-alba-medium",
          "de_DE-thorsten-medium",
          "fr_FR-siwis-medium",
        ],
      };
      if (!ctx.json) {
        log(kv([
          ["kokoro catalog", data.kokoro],
          ["piper catalog", data.piper],
          ["install kokoro", "logic-audio voices --install kokoro"],
        ]));
      }
      return data;
    }
    if (opts.install?.length) {
      if (ctx.dryRun) {
        const plan = { dryRun: true, wouldInstall: [...opts.install], dir: opts.dir || null };
        log(`  ${c.bold("dry run")} ${c.gray("nothing downloaded")}`);
        log(kv([["voices", plan.wouldInstall.join(", ")], ["dir", plan.dir || "auto"]]));
        return plan;
      }
      const run = beginRun("voices", opts, cfg, {
        input: { install: opts.install, dir: opts.dir || null },
        options: stableOptions(opts),
        parts: null,
      });
      const installed = [];
      try {
        for (const name of opts.install) {
          const stepId = `install:${name}`;
          const prev = run?.step(stepId);
          if (run?.reusable(stepId) && prev?.result && (prev.result.files || []).every((f) => fs.existsSync(f))) {
            installed.push({ ...prev.result, skipped: true, resumed: true });
            if (!ctx.json && !ctx.quiet) process.stderr.write(`\r  ${c.green("✓")} ${prev.result.name} ${c.gray("(resumed)")}\n`);
            continue;
          }
          if (!ctx.json && !ctx.quiet) process.stderr.write(`  downloading ${name}…\n`);
          if (run) run.beginStep(stepId, { name });
          const r = await installVoice(name, cfg, {
            dir: opts.dir || null,
            force: !!opts.force,
            onProgress: ({ received, total, percent, resumed }) => {
              if (!ctx.json && !ctx.quiet && total) {
                process.stderr.write(
                  `\r  ${name}  ${String(Math.floor(percent ?? 0)).padStart(3)}%  ` +
                    `${(received / 1048576).toFixed(1)} / ${(total / 1048576).toFixed(1)} MB${resumed ? " (resumed)" : ""}   `
                );
              }
            },
          });
          if (run) run.completeStep(stepId, { name, result: r, files: r.files });
          if (!ctx.json && !ctx.quiet) process.stderr.write(`\r  ${c.green("✓")} ${r.name} ${c.gray(r.skipped ? "(already installed)" : "")}\n`);
          installed.push(r);
        }
        return finishRun(run, { installed });
      } catch (err) {
        throw failRun(run, "voices", err);
      }
    }
    const voices = listVoices(cfg, { engine: opts.engine || null });
    const kokoro = voices.filter((v) => v.engine === "kokoro");
    const piper = voices.filter((v) => v.engine === "piper");
    const espeak = voices.filter((v) => v.engine === "espeak");
    const aliases = voices.filter((v) => v.alias);
    if (!ctx.json) {
      if (kokoro.length) {
        log(heading("Kokoro voices (neural, 82M)"));
        log(table(["name", "language", "model"], kokoro.map((v) => [v.name, v.language, path.basename(v.path)])));
      } else {
        log(`  ${c.yellow("Kokoro is not installed")}  ${c.gray("install it: logic-audio voices --install kokoro")}`);
      }
      if (piper.length) {
        log(heading("Piper voices (neural, offline)"));
        log(table(["name", "language", "quality", "sample rate"], piper.map((v) => [v.name, v.language, v.quality, `${v.sampleRate} Hz`])));
      } else {
        log(`  ${c.yellow("no piper voices installed")}  ${c.gray("install one: logic-audio voices --install en_US-lessac-medium")}`);
      }
      if (aliases.length) {
        log(heading("Aliases"));
        log(table(["alias", "target"], aliases.map((v) => [v.name, v.target || ""])));
      }
      if (opts.engine === "espeak" || opts.all) {
        log(heading(`eSpeak voices (${espeak.length})`));
        const rows = espeak.map((v) => [v.name, v.language, v.gender, v.label]);
        log(table(["name", "code", "gender", "label"], opts.all ? rows : rows.slice(0, 40)));
        if (!opts.all && rows.length > 40) log(`  ${c.gray(`… ${rows.length - 40} more; use --all`)}`);
      } else if (espeak.length) {
        log(`  ${c.gray(`${espeak.length} eSpeak voices available (fallback); use --engine espeak --all to list`)}`);
      }
    }
    return {
      kokoro,
      piper,
      espeak: opts.engine === "espeak" || opts.all ? espeak : espeak.map((v) => ({ name: v.name, language: v.language })),
      aliases,
      dirs: voiceDirs(cfg),
    };
  },
};

COMMANDS.doctor = {
  summary: "Check ffmpeg, engines, voices, playback and cache",
  async run(args) {
    const spec = { synth: { type: "boolean" }, json: { type: "boolean" } };
    const { opts } = parseArgs(args, spec);
    const cfg = config();
    const checks = [];
    const add = (name, okFlag, detail, hint = "") => checks.push({ name, ok: !!okFlag, detail, hint });

    add("node", Number(process.versions.node.split(".")[0]) >= 18, process.version, "Node 18 or newer is required");
    const ff = hasFfmpeg();
    add("ffmpeg", !!ff, ff || "not found", "pkg install ffmpeg");
    const fp = hasFfprobe();
    add("ffprobe", !!fp, fp || "not found", "pkg install ffmpeg");
    const piperVoices = discoverPiper(cfg);
    const kokoroVoices = discoverKokoro(cfg);
    const native = nativeStatus(cfg);
    add("native engine", native.ok, native.ok ? `ONNX Runtime at ${native.ort.root}` : native.reason, native.hint || "");
    add("kokoro", kokoroVoices.length > 0, kokoroVoices.length ? `${kokoroVoices.length} voice(s)` : "no model installed", "logic-audio voices --install kokoro");
    add("piper", piperVoices.length > 0, piperVoices.length ? `${piperVoices.length} voice(s)` : "no voices installed", "logic-audio voices --install en_US-lessac-medium");
    const espeak = listVoices(cfg, { engine: "espeak" });
    add("espeak", espeak.length > 0, `${espeak.length} voice(s)`, "pkg install espeak-ng");
    add("local voices", piperVoices.length + kokoroVoices.length + espeak.length > 0, `${kokoroVoices.length} kokoro, ${piperVoices.length} piper, ${espeak.length} espeak`, "install a local voice or espeak-ng");
    add("playback", hasPlayer(cfg), cfg.playback?.command || "termux-media-player", "pkg install termux-api");
    add("cache", true, new Cache({ enabled: true }).root);
    add("config", fs.existsSync(userConfigPath()), userConfigPath(), "logic-audio config init");
    const limits = resolveLimits({}, cfg);
    const resources = limitsSummary(limits, cfg);
    const gpu = resources.effective.gpuAvailable;
    add("gpu", true, gpu ? `ONNX Runtime GPU provider available (${limits.gpu})` : `CPU only (${limits.gpu})`, "install an ONNX Runtime CUDA/ROCm build to use --gpu on");
    add(
      "free memory",
      resources.system.memory.freeMB >= limits.minFreeMB,
      `${resources.system.memory.freeMB} MB free / ${resources.system.memory.totalMB} MB`,
      "close other apps; the floor is limits.minFreeMB"
    );
    const diskFree = resources.system.disk.cwdFreeMB;
    add(
      "free disk",
      diskFree == null || diskFree >= limits.minFreeDiskMB,
      diskFree == null ? "unknown" : `${diskFree} MB free`,
      "clear the cache or old runs; the floor is limits.minFreeDiskMB"
    );
    add("saved runs", true, String(listRuns({ limit: 1000 }).length), "logic-audio runs clean --keep 20");

    if (opts.synth) {
      const work = fs.mkdtempSync(path.join(os.tmpdir(), "logic-audio-doctor-"));
      try {
        const kokoroPick = kokoroVoices.find((v) => v.name === cfg.kokoro?.voice) || kokoroVoices[0];
        const pick = kokoroPick
          ? { engine: "kokoro", voice: kokoroPick.name }
          : piperVoices[0]
            ? { engine: "piper", voice: piperVoices[0].name }
            : { engine: "espeak", voice: "en-us" };
        const r = await synthesizeSpeech({
          text: "Logic Audio is ready.",
          opts: {
            out: path.join(work, "check.wav"),
            format: "wav",
            cache: false,
            voice: pick.voice,
            engine: pick.engine,
            play: false,
          },
          config: cfg,
        });
        add("speech test", r.duration > 0.3, `${r.duration}s via ${r.engine} · ${r.voice}`, "");
      } catch (err) {
        add("speech test", false, err.message, err.hint || "");
      } finally {
        fs.rmSync(work, { recursive: true, force: true });
      }
    }

    const failed = checks.filter((x) => !x.ok && ["ffmpeg", "ffprobe", "speech test"].includes(x.name));
    if (failed.length) process.exitCode = EXIT.ENGINE;
    if (!ctx.json) {
      for (const ch of checks) log(`${ch.ok ? c.green("✓") : c.yellow("!")} ${ch.name.padEnd(12)} ${c.gray(ch.detail || "")}${ch.ok ? "" : ch.hint ? `\n  ${c.gray("→ " + ch.hint)}` : ""}`);
      log(`\n  ${failed.length ? c.yellow("some checks need attention") : c.green("everything needed for speech is ready")}`);
    }
    return { checks, ok: failed.length === 0, resources, limits };
  },
};

COMMANDS.cache = {
  summary: "Inspect or clean the synthesis cache",
  async run(args) {
    const spec = { "max-size": { type: "string" }, max: { type: "string" } };
    const { opts, positional } = parseArgs(args, spec);
    const cache = new Cache({ enabled: true });
    const action = positional[0] || "stats";
    if (action === "path") {
      if (!ctx.json) log(cache.root);
      return { dir: cache.root };
    }
    if (action === "clear") {
      if (ctx.dryRun) {
        const stats = cache.stats();
        log(`  ${c.bold("dry run")} would clear ${stats.files} files (${stats.human})`);
        return { dryRun: true, wouldClear: stats.files, bytes: stats.bytes, dir: cache.root };
      }
      const before = cache.clear();
      if (!ctx.json) log(`  ${c.green("✓")} cleared ${before.files} files (${before.human})`);
      return { cleared: before.files, bytes: before.bytes, dir: cache.root };
    }
    if (action === "prune") {
      // `--max 200` means 200 MB; `--max 200MB` also works.
      const bare = opts.max !== undefined && /^\d+(?:\.\d+)?$/.test(String(opts.max).trim());
      const max = bare ? Number(opts.max) * 1024 ** 2 : parseBytes(opts.max !== undefined ? opts.max : opts["max-size"] || "512MB");
      if (ctx.dryRun) {
        const stats = cache.stats();
        log(`  ${c.bold("dry run")} would prune to ${bytes(max)} (now ${stats.human})`);
        return { dryRun: true, files: stats.files, bytes: stats.bytes, limit: max, dir: cache.root };
      }
      const r = cache.prune(max);
      if (!ctx.json) log(`  ${c.green("✓")} removed ${r.removed} files · ${r.human} remaining (limit ${bytes(max)})`);
      return { ...r, limit: max };
    }
    if (action !== "stats" && action !== "list") fail("E_USAGE", `unknown cache action "${action}"`, "use: stats, prune, clear, path");
    const stats = cache.stats();
    if (!ctx.json) {
      log(kv([
        ["dir", stats.dir],
        ["files", String(stats.files)],
        ["size", stats.human],
        ["chunks", String(stats.chunks)],
        ["finals", String(stats.finals)],
      ]));
    }
    return stats;
  },
};

COMMANDS.config = {
  summary: "Show paths and configuration",
  async run(args) {
    const { opts, positional } = parseArgs(args, { force: { type: "boolean" } });
    const action = positional[0] || "show";
    if (action === "path") {
      const result = { user: userConfigPath(), local: localConfigPaths().filter((p) => fs.existsSync(p)), cache: new Cache({ enabled: true }).root };
      if (!ctx.json) log(kv(Object.entries(result).map(([k, v]) => [k, Array.isArray(v) ? v.join(", ") || "—" : v])));
      return result;
    }
    if (action === "init") {
      if (ctx.dryRun) {
        const file = userConfigPath();
        const exists = fs.existsSync(file);
        log(`  ${c.bold("dry run")} ${exists ? "config already exists" : "would write"} ${file}`);
        return { file, created: false, dryRun: true, exists };
      }
      const r = writeDefaultConfig(!!opts.force);
      if (!ctx.json) log(`  ${c.green("✓")} ${r.created ? "wrote" : "already exists"} ${r.file}`);
      return r;
    }
    if (action !== "show") fail("E_USAGE", `unknown config action "${action}"`, "use: show, path, init");
    const cfg = config();
    const redacted = JSON.parse(JSON.stringify(cfg, (k, v) => (/apikey|api_key|token|secret/i.test(k) ? "***" : v)));
    if (!ctx.json) log(JSON.stringify(redacted, null, 2));
    return redacted;
  },
};

COMMANDS.runs = {
  summary: "List, inspect and clean crash-recovery run journals",
  async run(args) {
    const spec = {
      keep: { type: "string" },
      all: { type: "boolean" },
      failed: { type: "boolean" },
      status: { type: "string" },
      command: { type: "string" },
      limit: { type: "string" },
    };
    const { opts, positional } = parseArgs(args, spec);
    const action = positional[0] || "list";
    if (action === "path") {
      if (!ctx.json) log(runsDir());
      return { dir: runsDir() };
    }
    if (action === "show" || action === "last") {
      const ref = action === "last" ? "last" : positional[1] || "last";
      const dir = findRun(ref, { command: opts.command || null });
      if (!dir) fail("E_STATE", `run "${ref}" was not found`, "list them with: logic-audio runs");
      let data;
      try {
        data = JSON.parse(fs.readFileSync(path.join(dir, "state.json"), "utf8"));
      } catch (err) {
        fail("E_STATE", `cannot read run state at ${dir}`, err.message);
      }
      if (!ctx.json) {
        log(kv([
          ["id", data.id],
          ["status", data.status],
          ["command", data.command],
          ["created", data.createdAt],
          ["updated", data.updatedAt],
          ["progress", `${data.progress?.completed ?? 0}/${data.progress?.total ?? "?"} ${data.progress?.unit || ""}`],
          ["steps", String(Object.keys(data.steps || {}).length)],
          ["resumes", String(data.resumeCount || 0)],
          ["dir", dir],
        ]));
        for (const art of data.artifacts || []) log(`  ${c.gray("artifact")} ${art.path}`);
        if (data.error) log(`  ${c.red(data.error.code)} ${data.error.message}`);
      }
      return { ...data, dir };
    }
    if (action === "clean" || action === "prune") {
      const keep = opts.keep === undefined ? 20 : Math.max(0, Math.round(parseNumber(opts.keep, "keep")));
      const r = cleanRuns({ keep, all: !!opts.all, failed: !!opts.failed, dryRun: ctx.dryRun });
      if (!ctx.json) log(`  ${c.green(ctx.dryRun ? "·" : "✓")} ${r.removed.length} run(s) ${ctx.dryRun ? "would be" : ""} removed · ${bytes(r.bytes)} · ${r.kept} kept`);
      return { ...r, dryRun: ctx.dryRun || undefined };
    }
    if (action !== "list") fail("E_USAGE", `unknown runs action "${action}"`, "use: list, show, last, clean, path");
    const limit = opts.limit === undefined ? null : Math.max(0, Math.round(parseNumber(opts.limit, "limit")));
    const list = listRuns({ command: opts.command || null, status: opts.status || null, limit });
    if (!ctx.json) {
      if (!list.length) log(`  ${c.gray("no saved runs")}`);
      else {
        log(table(
          ["id", "status", "what", "progress", "output", "updated"],
          list.map((r) => [
            r.id,
            r.status,
            r.command,
            `${r.doneSteps}/${r.steps}`,
            r.output ? path.basename(r.output) : "—",
            r.updatedAt ? r.updatedAt.replace("T", " ").slice(0, 19) : "",
          ])
        ));
      }
    }
    return { runs: list, dir: runsDir() };
  },
};

COMMANDS.capabilities = {
  summary: "Machine-readable feature list for agents",
  async run() {
    const cfg = config();
    const presetNames = [...new Set([...PRESET_NAMES, ...Object.keys(cfg.presets || {})])];
    const data = {
      name: "logic-audio",
      version: VERSION,
      description: "Studio-grade TTS for AI agents: local voices, expressive markup, mastering, subtitles.",
      commands: Object.entries(COMMANDS).map(([name, cmd]) => ({ name, summary: cmd.summary })),
      engines: ["auto", "kokoro", "piper", "native", "espeak", "openai", "elevenlabs"],
      presets: presetNames.map((name) => {
        const p = getPreset(name, cfg);
        return { name, description: p.description, custom: !PRESETS[name] };
      }),
      formats: Object.keys(FORMATS),
      recovery: {
        state: "atomic run journal under <cache>/runs/<id> (state.json + journal.ndjson + work/)",
        schema: 1,
        resume: "--resume for the last interrupted run, --resume=<id> for a specific one; same input/options required",
        statePath: "--state PATH (or --no-state)",
        crashSafety: "atomic state writes, stale-lock recovery, per-chunk and per-chapter idempotent steps",
        commands: ["runs list", "runs show <id>", "runs clean"],
        downloads: "HTTP Range resume from <file>.part with sha256 verification and retries",
      },
      limits: limitsSummary(resolveLimits({}, cfg), cfg),
      errors: {
        E_USAGE: "bad arguments",
        E_NO_TEXT: "no speakable text",
        E_NOT_FOUND: "file or voice missing",
        E_NO_VOICE: "voice/model not installed",
        E_ENGINE: "engine, compile or GPU failure",
        E_IO: "filesystem failure",
        E_FFMPEG: "ffmpeg/ffprobe failure",
        E_NETWORK: "download failure",
        E_RESOURCE: "RAM or disk below the safety floor",
        E_STATE: "run state missing, corrupted or for different input",
        E_BUSY: "run or download is locked by another process",
        E_LIMIT: "timeout, chunk or output-size limit reached",
        E_INTERNAL: "unexpected failure",
      },
      exitCodes: EXIT,
      docs: {
        human: "https://raw.githubusercontent.com/logicfracture01/logic-audio/master/README.md",
        agent: "https://raw.githubusercontent.com/logicfracture01/logic-audio/master/AGENT.md",
        localAgent: "AGENT.md",
      },
      markup: [
        "[pause 500] or [break 500ms]",
        "[rate 0.9] / [pitch -2] (semitones) / [volume -3] (dB) / [voice name]",
        "[preset whisper] / [style excited]",
        "SSML: <speak>, <break>, <prosody>, <voice>, <emphasis>, <say-as>, <sub>, <phoneme>",
      ],
      env: ["LOGIC_AUDIO_VOICE", "LOGIC_AUDIO_ENGINE", "LOGIC_AUDIO_PRESET", "LOGIC_AUDIO_FORMAT", "PIPER_VOICE_PATH", "OPENAI_API_KEY", "ELEVENLABS_API_KEY"],
      json: "Every command accepts --json and returns {ok, command, data}.",
      examples: [
        "logic-audio say \"Hello.\" -o hello.wav",
        "echo \"Long text\" | logic-audio say -o read.mp3 --preset audiobook --words --srt",
        "logic-audio script story.txt --split-chapters -o chapters/",
        "logic-audio script story.txt -o book.m4b --m4b",
        "logic-audio analyze voice.wav",
        "logic-audio say \"[voice narrator] [pause 400] Chapter one.\" --engine kokoro",
        "logic-audio say \"A local neural voice.\" --engine piper",
        "logic-audio say --file book.md -o book.wav --preset audiobook --resume",
        "logic-audio say --file book.md -o book.wav --threads 1 --memory 900 --resume=<id>",
        "logic-audio runs",
        "logic-audio runs show last",
        "logic-audio doctor --json",
      ],
    };
    if (!ctx.json) {
      log(banner());
      log(`\n  Logic Audio ${VERSION}`);
      log(table(["command", "what it does"], data.commands.map((cmd) => [cmd.name, cmd.summary])));
      log(`\n  presets: ${PRESET_NAMES.join(", ")}`);
      log(`  formats: ${data.formats.join(", ")}`);
    }
    return data;
  },
};

function ffmetadataEscape(value) {
  return String(value ?? "")
    .replace(/\\/g, "\\\\")
    .replace(/=/g, "\\=")
    .replace(/;/g, "\\;")
    .replace(/#/g, "\\#")
    .replace(/\r?\n/g, "\\\n");
}

function buildFfmetadata({ title = null, chapters = [] } = {}) {
  const lines = [";FFMETADATA1"];
  if (title) lines.push(`title=${ffmetadataEscape(title)}`);
  for (const ch of chapters) {
    lines.push(
      "",
      "[CHAPTER]",
      "TIMEBASE=1/1000",
      `START=${Math.round(ch.start * 1000)}`,
      `END=${Math.max(Math.round(ch.end * 1000), Math.round(ch.start * 1000) + 1)}`,
      `title=${ffmetadataEscape(ch.title)}`
    );
  }
  return lines.join("\n") + "\n";
}

function parseBytes(value) {
  const m = String(value).trim().match(/^([0-9]*\.?[0-9]+)\s*(b|kb|mb|gb)?$/i);
  if (!m) fail("E_USAGE", `invalid size "${value}"`, "example: 512MB");
  const n = Number(m[1]);
  const unit = (m[2] || "b").toLowerCase();
  return unit === "gb" ? n * 1024 ** 3 : unit === "mb" ? n * 1024 ** 2 : unit === "kb" ? n * 1024 : n;
}

// ─────────────────────────── help ───────────────────────────

function helpText(args) {
  const topic = args[0];
  if (topic && HELP[topic]) {
    if (!ctx.json) log(HELP[topic]);
    return { help: topic };
  }
  if (ctx.json) return { help: "overview" };
  log(banner());
  log(`
  Studio-grade text-to-speech for AI agents and the terminal.
  Local neural voices through Logic Audio's own ONNX runner: Kokoro-82M and
  Piper/VITS, with eSpeak as a fallback and cloud voices when you want them.
  Every utterance is cleaned, de-essed, EQ'd, compressed and loudness-mastered.

${heading("Commands")}
${table(["command", "what it does"], [
  ["say [text…]", "Synthesize text to wav/mp3/ogg/flac (the main command)"],
  ["script <file>", "Multi-speaker script / audiobook, optional chapter split"],
  ["master <file>", "Fix and master an existing recording"],
  ["analyze <file>", "Measure integrated LUFS, LRA and true peak"],
  ["voices", "List voices, install Kokoro/Piper models (--install NAME)"],
  ["doctor", "Check ffmpeg, engines, voices and playback"],
  ["cache", "Stats / prune / clear the synthesis cache"],
  ["runs", "List / inspect / clean resumable run journals"],
  ["config", "Show paths and settings, or create a config"],
  ["capabilities", "Machine-readable feature list (use --json)"],
  ["help [command]", "This help, or detailed help for one command"],
  ["version", "Print the version"],
])}

${heading("Examples")}
  logic-audio say "Welcome to Logic Audio." -o hello.wav
  echo "A long article…" | logic-audio say -o article.mp3 --preset audiobook --srt
  logic-audio say "One.[pause 600] Two." --voice en_US-lessac-medium --words
  logic-audio script story.txt -o story.wav --cast alice=en_US-amy-medium
  logic-audio voices --install kokoro
  logic-audio voices --install en_US-lessac-medium
  logic-audio master raw.wav -o clean.wav --lufs -16 --denoise
  logic-audio say --file book.md -o book.wav --resume
  logic-audio runs

${heading("Crash recovery")}
  Every long command writes a durable run journal under the cache and can be
  resumed after a crash, OOM kill or Ctrl-C without redoing finished chunks:
    --resume              resume the newest unfinished run of this command
    --resume=<id>         resume a specific run
    --state PATH          keep the journal somewhere else
    --fresh               start a new run even if one is unfinished
    --no-state            disable journals for this call
  It refuses to mix different input/options into one run. List saved runs with
  ${c.cyan("logic-audio runs")}; inspect one with ${c.cyan("logic-audio runs show <id>")}.

${heading("Resource limits")}
  --threads N           native graph threads (0 = engine default)
  --memory MB           engine memory budget (admission + low-memory mode)
  --gpu auto|off|on     use an installed ONNX Runtime GPU provider, or fail
  --timeout SEC         whole-run deadline
  --nice N              process priority 0..19
  --retries N           extra attempts after a transient engine/OOM failure
  --max-chunks N        refuse runaway plans
  --min-free-mb N       RAM safety floor (default 64)
  --max-output-mb N     refuse oversized output

${heading("Global flags")}
  --json, -j     JSON output (schema: {ok, command, data})
  --quiet, -q    No human output
  --dry-run      Plan only, synthesize nothing
  --verbose      Per-segment details

${heading("Make it sound real")}
  Presets: ${PRESET_NAMES.join(", ")}
  Markup:  [pause 500] [rate 0.9] [pitch -2] [volume -3] [voice name]
           [preset whisper] plus practical SSML (<break>, <prosody>, <voice>…)
  Subtitles: --srt / --vtt / --words for agent-aligned captions.

  Run ${c.cyan("logic-audio help say")} for every option.
  Voices live in: ${voiceDirsSafe().map((d) => d).join(", ") || "~/voices"}
`);
  return { help: "overview" };
}

function voiceDirsSafe() {
  try {
    return voiceDirs(config());
  } catch {
    return [];
  }
}

const HELP = {
  say: `${banner()}

${heading("logic-audio say [text…]")}
  Synthesize text into one mastered audio file. Text can be arguments, --text,
  --file, or stdin. Markdown is cleaned automatically; --raw keeps it.

${heading("Options")}
${table(["option", "default", "what it does"], [
  ["-o, --out PATH", "speech.wav", "Output file, directory, or - for stdout"],
  ["-f, --format FMT", "wav", "wav, mp3, ogg, opus, flac"],
  ["-t, --text TEXT", "—", "Text to speak (repeatable)"],
  ["--file PATH", "stdin", "Read text from a file (- for stdin)"],
  ["--voice NAME", "first local", "Kokoro/Piper model, espeak voice, alias, or cloud voice"],
  ["--engine NAME", "auto", "auto, kokoro, piper, native, espeak, openai, elevenlabs"],
  ["--provider NAME", "—", "Cloud provider key from config"],
  ["--model NAME", "—", "Cloud model id"],
  ["--preset NAME", "natural", "Performance + mastering preset"],
  ["--emotion NAME", "—", "Alias for --preset (e.g. calm, excited)"],
  ["--style NAME", "—", "Alias for --preset"],
  ["--rate N", "preset", "Speed multiplier 0.25–4 (pitch preserved)"],
  ["--speed N", "—", "Alias for --rate"],
  ["--pitch N", "preset", "Pitch shift in semitones -12…12"],
  ["--volume N", "preset", "Level in dB -60…12"],
  ["--gap MS", "preset", "Pause between sentences"],
  ["--paragraph-gap MS", "preset", "Pause between paragraphs"],
  ["--lufs N", "preset", "Loudness target (e.g. -16)"],
  ["--true-peak N", "-1.5", "True peak ceiling in dBTP"],
  ["--room SIZE", "preset", "none, small, medium, large"],
  ["--presence DB", "preset", "Intelligibility EQ around 3 kHz"],
  ["--bass DB", "preset", "Warmth around 180 Hz"],
  ["--comp 0..1", "preset", "Bus compression amount"],
  ["--highpass HZ", "75", "Remove rumble below HZ"],
  ["--lowpass HZ", "0", "Darken the master (0 = off)"],
  ["--denoise", "off", "FFT denoise before mastering"],
  ["--no-deess / --deess", "preset", "Toggle de-esser"],
  ["--no-normalize", "on", "Disable EBU R128 loudness"],
  ["--ssml", "auto", "Parse SSML instead of bracket markup"],
  ["--raw", "off", "Do not strip Markdown"],
  ["--words", "off", "Word timings (approximate) in JSON"],
  ["--srt [PATH]", "—", "Write SRT subtitles from segment timings"],
  ["--vtt [PATH]", "—", "Write WebVTT subtitles"],
  ["--subtitles PATH", "—", "Either .srt or .vtt, inferred by extension"],
  ["--play", "off", "Play the result (termux-media-player)"],
  ["--wait", "off", "Wait for playback to finish"],
  ["--no-cache", "on", "Bypass the chunk/final cache"],
  ["--cache-dir PATH", "auto", "Override cache location"],
  ["--max-chars N", "320", "Longest chunk sent to the engine"],
  ["--threads N", "config", "Native model threads (1–16); lower on a memory-tight phone"],
  ["--lexicon PATH", "auto", "JSON pronunciation dictionary"],
  ["--instructions TEXT", "—", "Steer cloud voices (e.g. 'warm, close mic')"],
  ["--fade-in SEC", "0", "Fade the final master in"],
  ["--fade-out SEC", "0", "Fade the final master out"],
  ["--dry-run", "off", "Print the plan and timings, write nothing"],
  ["--resume[=ID]", "off", "Resume the last unfinished run (or ID)"],
  ["--state PATH", "auto", "Store the run journal at PATH"],
  ["--fresh", "off", "Start a new run even if one is unfinished"],
  ["--no-state", "off", "Disable the run journal for this call"],
  ["--max-threads N", "CPU count", "Hard ceiling for native threads"],
  ["--memory MB", "auto", "Engine memory budget; low-memory mode below 2 GB"],
  ["--gpu auto|off|on", "auto", "Use an ONNX Runtime GPU provider"],
  ["--gpu-device N", "0", "GPU device id"],
  ["--timeout SEC", "0", "Whole-run deadline"],
  ["--engine-timeout SEC", "engine", "Per-engine-call deadline"],
  ["--nice N", "0", "Lower process priority (0..19)"],
  ["--retries N", "1", "Extra attempts after a transient failure"],
  ["--max-chunks N", "4000", "Refuse plans longer than this"],
  ["--min-free-mb N", "64", "RAM safety floor"],
  ["--min-free-disk-mb N", "200", "Disk safety floor"],
  ["--max-output-mb N", "0", "Refuse outputs larger than this"],
])}

${heading("Examples")}
  logic-audio say "Hello there." -o hello.wav
  logic-audio say "Hello.[pause 600] And welcome." --preset podcast --pitch -1
  logic-audio say --file notes.md -o notes.mp3 --preset audiobook --srt
  logic-audio say "A whisper." --preset whisper --volume -2 --room small
  logic-audio say "Stream me." -o - | ffplay -autoexit -
  logic-audio say "Use the cloud." --engine elevenlabs --voice 21m00Tcm4TlvDq8ikWAM

${heading("Markup")}
  [pause 500]  [rate 0.9]  [pitch -2]  [volume -3]  [voice alice]
  [preset whisper]  [/rate] resets  [reset] clears all
  SSML subset: <break time="400ms"/>, <prosody rate="90%" pitch="-2st">,
  <voice name="x">, <emphasis level="strong">, <say-as>, <sub>, <phoneme>.

${heading("Voice aliases")}
  Put them in config.json:
  "voices": { "narrator": { "model": "en_US-lessac-medium", "rate": 0.95 } }
  Then: --voice narrator`,

  script: `${banner()}

${heading("logic-audio script <file>")}
  Render a multi-speaker script, audiobook or podcast with one call.
  Speaker lines use "name: text" and voices come from @cast.

${heading("Script format")}
  @title The Long Night
  @preset audiobook
  @cast narrator=en_US-lessac-medium
  @cast alice=espeak:en-gb

  ## Chapter One
  narrator: It was a cold night in the city.
  alice: [style whisper] Did you hear that?
  narrator: [pause 700] Nothing. Just the wind.

  @voice NAME      default voice for uncast speakers
  @preset NAME     default performance preset
  @chapter TITLE   start a new chapter
  @pause MS        insert silence
  ## TITLE         start a new chapter
  # text           ignored (single # is not a chapter)

${heading("Options")}
  Same audio options as ${c.cyan("say")}, plus:
  --split-chapters       Render each chapter to its own file
  --chapter-dir DIR      Where chapter files go (default: chapters/)
  --chapter-pause MS     Silence between chapters (default: 1200)
  --m4b [PATH]           One chaptered audiobook (AAC .m4b/MP4)
  --cast NAME=VOICE      Add a cast entry (repeatable)
  --title TITLE          Override the script title

${heading("Examples")}
  logic-audio script story.txt -o story.wav --srt
  logic-audio script story.txt -o book.m4b --m4b
  logic-audio script story.txt --split-chapters --chapter-dir out/
  logic-audio script podcast.txt --cast host=en_US-lessac-medium --preset podcast`,

  master: `${banner()}

${heading("logic-audio master <file>")}
  Apply the same studio chain to any recording: cleanup, de-ess, EQ,
  compression, EBU R128 loudness, limiter, export.

${heading("Options")}
  -o, --out PATH         Output (default: <name>.mastered.wav)
  -f, --format FMT       wav, mp3, ogg, opus, flac
  --lufs N               Target loudness (default -16)
  --true-peak N          Ceiling (default -1.5 dBTP)
  --denoise              FFT denoise
  --no-deess             Disable de-esser
  --no-normalize         Skip loudness normalization
  --room SIZE            Ambience: none, small, medium, large
  --fade-in SEC          Fade in
  --fade-out SEC         Fade out
  --trim-silence         Trim leading/trailing silence
  --concat               Join several inputs before mastering
  --gap MS               Silence between concatenated inputs
  --highpass HZ          Default 75
  --lowpass HZ           Default off
  --presence DB          Presence EQ around 3 kHz
  --bass DB              Warmth around 180 Hz
  --comp 0..1            Compression amount
  --sample-rate HZ       Output sample rate

${heading("Examples")}
  logic-audio master take.wav -o clean.wav --lufs -16 --denoise
  logic-audio master a.wav b.wav --concat --gap 400 -o joined.wav`,

  analyze: `${banner()}

${heading("logic-audio analyze <file…>")}
  Measure the actual file with EBU R128: integrated loudness, loudness range
  and true peak. Use it to verify a master instead of trusting the request.

  logic-audio analyze voice.wav
  logic-audio analyze take.mp3 --json`,

  voices: `${banner()}

${heading("logic-audio voices")}
  List installed Kokoro and Piper models, plus eSpeak fallback voices.

  --install NAME      Download Kokoro (default) or a Piper voice
  --dir DIR           Install into a specific directory
  --force             Re-download an existing voice
  --engine kokoro|piper|espeak
  --all               List every eSpeak voice
  --catalog           Show where voices come from

  Install examples:
  logic-audio voices --install kokoro            # 82M model + am_michael
  logic-audio voices --install kokoro:af_bella
  logic-audio voices --install kokoro
  logic-audio voices --install en_US-lessac-medium

  Models are found in PIPER_VOICE_PATH, ~/voices, ~/.local/share/piper,
  ./voices and ./piper-voices. Kokoro lives in a kokoro/ subdirectory.`,

  doctor: `${banner()}

${heading("logic-audio doctor")}
  Checks Node, ffmpeg/ffprobe, the native ONNX runner, Kokoro, Piper,
  eSpeak, playback and cache. Add --synth for a real synthesis test.`,

  cache: `${banner()}

${heading("logic-audio cache")}
  stats (default)   size, file and chunk counts
  prune             delete oldest entries (--max 512, or --max-size 512MB)
  clear             remove the whole cache
  path              print the cache directory`,

  runs: `${banner()}

${heading("logic-audio runs")}
  list (default)    saved run journals, newest first
  show <id|last>    status, steps, artifacts and any error
  clean             keep the newest 20 done runs (--keep N, --all, --failed)
  path              print the run journal directory

  A run journal is written atomically after every chunk or chapter, so a
  crash, OOM kill or Ctrl-C can be resumed:
    logic-audio say --file book.md -o book.wav --resume
    logic-audio say --file book.md -o book.wav --resume=<id>
    logic-audio script story.txt -o book.wav --resume
    logic-audio master take.wav -o clean.wav --resume

  --resume must repeat the same input and options; use --fresh to start over.
  Failed and interrupted runs are never deleted by clean unless --failed.`,

  config: `${banner()}

${heading("logic-audio config")}
  show              resolved configuration (secrets redacted)
  path              global config, local config, cache
  init [--force]    write the default config file

  Config is merged from:
    ~/.config/logic-audio/config.json
    ./logic-audio.json (or ./.logic-audio.json)
    LOGIC_AUDIO_* environment variables`,
};

export { COMMANDS };
