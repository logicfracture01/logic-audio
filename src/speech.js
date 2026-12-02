import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import {
  hash,
  clamp,
  fail,
  ensureDir,
  safeRm,
  safeUnlink,
  fileSize,
  slugify,
} from "./util.js";
import { getPreset } from "./presets.js";
import { parseMarkup, looksLikeSsml } from "./markup.js";
import {
  stripMarkdown,
  normalizeWhitespace,
  splitSentences,
  splitLong,
  applyLexicon,
  wordTimings,
} from "./text.js";
import { resolveVoice, voiceKey } from "./voices.js";
import { Cache } from "./cache.js";
import { synthesize } from "./engines/index.js";
import { checkResources, enforceOutputSize, withRetry } from "./limits.js";
import {
  processChunk,
  writeSilence,
  concatWavs,
  master,
  probe,
  playFile,
  detectSilences,
  FORMATS,
} from "./audio.js";

const INTERNAL_RATE = 44100;
// Bump when phonemization/tokenization changes so cached chunks are re-synthesized.
const SYNTH_VERSION = 1;

/**
 * Resolve the engine once. Cloud engines do not need a local voice model.
 */
export function resolveEngineVoice(opts, config) {
  const explicit = opts.engine && opts.engine !== "auto" ? opts.engine : null;
  const configured = config.engine && config.engine !== "auto" ? config.engine : null;
  const providerHint = opts.provider && ["openai", "elevenlabs", "http"].includes(opts.provider) ? opts.provider : null;
  const hint = explicit || providerHint || configured;
  const cloud = ["openai", "elevenlabs", "http"];

  if (hint && cloud.includes(hint)) {
    const provider = opts.provider || (hint === "http" ? (config.providers?.openai ? "openai" : Object.keys(config.providers || {})[0]) : hint);
    return {
      engine: hint,
      explicit: !!explicit,
      provider,
      voice: {
        engine: hint,
        provider,
        name: opts.voice ?? (configured ? config.voice : null) ?? null,
        model: opts.model ?? null,
      },
    };
  }

  let voice = resolveVoice(opts.voice ?? config.voice, config);
  if (cloud.includes(voice.engine)) {
    return { engine: voice.engine, explicit: !!explicit, provider: voice.provider || voice.engine, voice };
  }

  let engine = hint || voice.engine;
  if (engine === "auto") engine = voice.engine;
  if (engine === "native") engine = "piper";

  if (engine !== voice.engine) {
    if (engine === "piper") {
      voice = resolveVoice({ engine: "piper" }, config);
    } else if (engine === "kokoro") {
      voice = resolveVoice({ engine: "kokoro" }, config);
    } else if (engine === "espeak") {
      const name = voice.engine === "espeak" ? voice.name : config.espeak?.voice || "en-us";
      voice = { engine: "espeak", name, language: name, sampleRate: 22050 };
    }
  }
  return { engine, explicit: !!explicit, provider: null, voice };
}

export function buildPlan(text, opts, config, { basePresetName = "natural" } = {}) {
  const ssml = !!opts.ssml || looksLikeSsml(text);
  let source = text;
  if (!ssml && opts.clean !== false) source = stripMarkdown(source);
  const parsed = parseMarkup(source, { ssml });
  const plan = planFromBlocks(parsed.blocks, opts, config, { basePresetName });
  plan.warnings.unshift(...parsed.warnings);
  plan.mode = ssml ? "ssml" : "markup";
  return plan;
}

/** Turn already-parsed blocks (text/pause/paragraph) into timed plan items. */
export function planFromBlocks(blocks, opts, config, { basePresetName = "natural" } = {}) {
  const warnings = [];
  const sentencesPerBlock = (block) => {
    const out = [];
    const paragraphs = block.text.split(/\n\s*\n/);
    paragraphs.forEach((para, pi) => {
      if (pi > 0) out.push({ type: "paragraph" });
      const sentences = splitSentences(para).flatMap((s) => splitLong(s, opts.maxChunkChars || config.maxChunkChars || 320));
      sentences.forEach((sentence, si) => {
        if (si > 0) out.push({ type: "sentence" });
        out.push({ type: "speech", text: sentence, style: { ...block.style }, presetName: block.style.preset || basePresetName });
      });
    });
    return out;
  };

  const seq = [];
  for (const block of blocks) {
    if (block.type === "text") {
      seq.push(...sentencesPerBlock(block));
    } else if (block.type === "pause") {
      seq.push({ type: "pause", ms: block.ms });
    } else if (block.type === "paragraph") {
      seq.push({ type: "paragraph" });
    }
  }
  // A style change can leave punctuation in its own block ("[/rate]."). Keep
  // it attached to the sentence it belongs to.
  const compact = [];
  for (const node of seq) {
    if (node.type === "speech" && !/[\p{L}\p{N}]/u.test(node.text)) {
      const prev = [...compact].reverse().find((n) => n.type === "speech");
      if (prev) {
        prev.text += node.text;
        continue;
      }
    }
    compact.push(node);
  }

  // Resolve named presets now so a typo fails before any synthesis.
  for (const node of compact) {
    if (node.type === "speech") {
      try {
        getPreset(node.presetName, config);
      } catch (err) {
        fail(err.code || "E_USAGE", err.message, err.hint);
      }
    }
  }

  const items = [];
  let boundary = null;
  const addPause = (ms, auto = false, kind = null) => {
    if (ms <= 0) return;
    const last = items[items.length - 1];
    if (last && last.kind === "pause") {
      if (!auto && last.auto) {
        // Explicit pause replaces an automatic gap at the same spot.
        last.ms = ms;
        last.auto = false;
        last.boundary = null;
      } else if (auto && last.auto) {
        last.ms = Math.max(last.ms, ms);
        if (kind === "paragraph") last.boundary = "paragraph";
      } else if (!auto && !last.auto) {
        last.ms += ms;
      }
    } else {
      items.push({ kind: "pause", ms, auto, boundary: kind });
    }
  };

  for (const node of compact) {
    if (node.type === "sentence") {
      if (boundary !== "paragraph") boundary = "sentence";
      continue;
    }
    if (node.type === "paragraph") {
      boundary = "paragraph";
      continue;
    }
    if (node.type === "pause") {
      boundary = null;
      addPause(node.ms, false, null);
      continue;
    }
    if (node.type === "speech") {
      if (items.length) {
        const prevSpeech = [...items].reverse().find((it) => it.kind === "speech");
        if (boundary && prevSpeech) {
          const preset = getPreset(prevSpeech.presetName || basePresetName, config);
          const gap = boundary === "paragraph" ? (opts.paragraphGap ?? config.paragraphGap ?? preset.paragraphGap) : (opts.gap ?? config.gap ?? preset.gap);
          addPause(gap, true, boundary);
        }
      }
      boundary = null;
      items.push({
        kind: "speech",
        text: node.text,
        style: node.style,
        presetName: node.presetName,
      });
    }
  }

  if (!items.some((it) => it.kind === "speech")) {
    fail("E_NO_TEXT", "no speakable text found", "pass some text, a file, or stdin");
  }

  return { items, warnings, mode: "markup" };
}

function providerCacheSpec(config, providerName) {
  const p = config.providers?.[providerName];
  if (!p) return "";
  const { apiKey, ...rest } = p;
  return JSON.stringify(rest);
}

function baseValues(opts, config, voice, preset) {
  return {
    rate: opts.rate ?? voice.rate ?? config.rate ?? preset.rate,
    pitch: opts.pitch ?? voice.pitch ?? config.pitch ?? preset.pitch,
    volume: opts.volume ?? voice.volume ?? config.volume ?? preset.volume,
  };
}

/**
 * Resolve every speech item into an engine request plus a cache key, without
 * synthesizing. This lets a repeated call return the final file immediately.
 */
function prepareItems(items, opts, config, resolution, lexicon) {
  const prepared = [];
  const nodes = [];
  const maxGroupChars = opts.maxGroupChars || config.maxGroupChars || 900;
  let group = null;
  let nextId = 0;
  let pendingGap = 0;

  const flush = () => {
    if (!group) return;
    group.key = hash(
      "v2",
      group.engine,
      voiceKey(group.voice),
      group.text,
      group.rate.toFixed(5),
      group.pitch.toFixed(5),
      group.volume.toFixed(5),
      group.lowpass,
      INTERNAL_RATE,
      group.engine === "espeak"
        ? JSON.stringify({ wpm: config.espeak?.rateWpm, p: config.espeak?.pitch, a: config.espeak?.amplitude, v: group.voice.name })
        : "",
      ["openai", "elevenlabs", "http"].includes(group.engine) ? providerCacheSpec(config, group.providerName) : "",
      opts.instructions || ""
    );
    prepared.push(group);
    nodes.push({ kind: "speech", prep: group });
    group = null;
  };

  const startGroup = (item, text) => {
    const preset = getPreset(item.presetName, config);
    let voice = resolution.voice;
    let engine = resolution.engine;
    if (item.style.voice) {
      voice = resolveVoice(item.style.voice, config);
      engine = voice.engine;
    }
    if (engine === "auto" || !engine) engine = voice.engine;
    const base = baseValues(opts, config, voice, preset);
    const rate = clamp(base.rate * (item.style.rate ?? 1), 0.25, 4);
    const pitch = clamp(base.pitch + (item.style.pitch ?? 0), -12, 12);
    const volume = clamp(base.volume + (item.style.volume ?? 0), -60, 12);
    const lowpass = preset.lowpass || 0;
    const providerName = voice.provider || opts.provider || (["openai", "elevenlabs", "http"].includes(engine) ? engine : null);
    const g = {
      text: text,
      chars: text.length,
      sentences: [{ id: ++nextId, text }],
      voice,
      engine,
      providerName,
      presetName: item.presetName,
      rate,
      pitch,
      volume,
      lowpass,
      key: null,
      signature: JSON.stringify([SYNTH_VERSION, engine, voiceKey(voice), providerName, item.presetName, rate.toFixed(5), pitch.toFixed(5), volume.toFixed(5), lowpass]),
    };
    return g;
  };

  for (const item of items) {
    if (item.kind === "pause") {
      // Sentence gaps are already performed naturally by the engine while a
      // group keeps going; remember the gap in case the next line changes
      // speaker or exceeds the group limit.
      if (item.auto && item.boundary === "sentence" && group) {
        pendingGap = Math.max(pendingGap, item.ms);
        continue;
      }
      flush();
      pendingGap = 0;
      nodes.push({ kind: "pause", ms: item.ms, auto: !!item.auto, boundary: item.boundary || null });
      continue;
    }
    const text = applyLexicon(normalizeWhitespace(item.text), lexicon);
    if (!text.trim()) continue;

    if (!group) {
      group = startGroup(item, text);
      pendingGap = 0;
      continue;
    }
    const preset = getPreset(item.presetName, config);
    let voice = group.voice;
    let engine = group.engine;
    if (item.style.voice) {
      voice = resolveVoice(item.style.voice, config);
      engine = voice.engine;
    }
    const base = baseValues(opts, config, voice, preset);
    const rate = clamp(base.rate * (item.style.rate ?? 1), 0.25, 4);
    const pitch = clamp(base.pitch + (item.style.pitch ?? 0), -12, 12);
    const volume = clamp(base.volume + (item.style.volume ?? 0), -60, 12);
    const lowpass = preset.lowpass || 0;
    const providerName = voice.provider || opts.provider || (["openai", "elevenlabs", "http"].includes(engine) ? engine : null);
    const signature = JSON.stringify([SYNTH_VERSION, engine, voiceKey(voice), providerName, item.presetName, rate.toFixed(5), pitch.toFixed(5), volume.toFixed(5), lowpass]);

    if (signature === group.signature && group.chars + text.length + 1 <= maxGroupChars) {
      group.text += " " + text;
      group.chars += text.length + 1;
      group.sentences.push({ id: ++nextId, text });
      pendingGap = 0;
    } else {
      flush();
      if (pendingGap > 0) nodes.push({ kind: "pause", ms: pendingGap, auto: true, boundary: "sentence" });
      pendingGap = 0;
      group = startGroup(item, text);
    }
  }
  flush();
  return { prepared, nodes };
}

export async function synthesizeSpeech({ text, items: inputItems, opts = {}, config, onProgress = null, subtitles = null, run = null, runPrefix = "" }) {
  const presetName = opts.preset || config.preset || "natural";
  const basePreset = getPreset(presetName, config);
  const lexicon = opts.lexicon || {};

  let planItems = inputItems;
  let warnings = [];
  let mode = "markup";
  if (!planItems) {
    const plan = buildPlan(text, opts, config, { basePresetName: presetName });
    planItems = plan.items;
    warnings = plan.warnings;
    mode = plan.mode;
  }

  const resolution = resolveEngineVoice(opts, config);
  const { prepared, nodes } = prepareItems(planItems, opts, config, resolution, lexicon);
  if (!prepared.length) {
    fail("E_NO_TEXT", "no speakable text after processing", "check the input text and lexicon");
  }

  const format = opts.format || config.format || "wav";
  if (!FORMATS[format]) fail("E_USAGE", `unsupported format "${format}"`, "use wav, mp3, ogg, opus or flac");
  const outputRate = Number(opts.sampleRate) || Number(config.sampleRate) || INTERNAL_RATE;
  const outPath = opts.out || path.join(process.cwd(), `speech.${FORMATS[format].ext}`);
  const toStdout = outPath === "-";

  const limits = opts.limits || null;
  const deadline = opts.deadline || null;
  if (limits && !opts.dryRun) {
    checkResources(limits, {
      engine: prepared[0]?.engine || "piper",
      chars: prepared.reduce((sum, p) => sum + p.chars, 0),
      chunks: prepared.length,
      threads: config.native?.threads || 2,
      outputPath: toStdout ? null : outPath,
    });
  }

  const cache = new Cache({ dir: opts.cacheDir || null, enabled: opts.cache !== false });
  const prefixDir = runPrefix ? String(runPrefix).replace(/[^a-z0-9_-]+/gi, "-").replace(/-+$/g, "") : "";
  const stepIdFor = (name) => (runPrefix ? `${runPrefix}${name}` : name);
  const workDir = run
    ? path.join(run.workDir, prefixDir)
    : opts.workDir || path.join(cache.root, "tmp", `run-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
  ensureDir(workDir);
  const cleanup = !run && !opts.keepWork && !opts.workDir;

  const normalize = opts.normalize !== false && config.normalize !== false;
  const lufs = opts.lufs ?? config.lufs ?? basePreset.lufs;
  const truePeak = opts.truePeak ?? config.truePeak ?? -1.5;
  const room = opts.room ?? config.room ?? basePreset.room;
  const masterOpts = {
    lufs,
    truePeak,
    presence: opts.presence ?? basePreset.presence,
    bass: opts.bass ?? basePreset.bass,
    comp: opts.comp ?? basePreset.comp,
    deess: opts.deess ?? basePreset.deess,
    denoise: opts.denoise ?? config.denoise,
    room,
    lowpass: opts.lowpass ?? opts.masterLowpass ?? 0,
    highpass: opts.highpass ?? 75,
    normalize,
    format,
    sampleRate: outputRate,
    fadeIn: opts.fadeIn || 0,
    fadeOut: opts.fadeOut || 0,
  };

  if (opts.dryRun) {
    const seconds = prepared.reduce((sum, p) => sum + Math.max(0.4, p.text.length / (14 * p.rate)), 0) +
      nodes.filter((n) => n.kind === "pause").reduce((sum, n) => sum + n.ms, 0) / 1000;
    return {
      dryRun: true,
      output: toStdout ? "-" : outPath,
      format,
      duration: Number(seconds.toFixed(2)),
      engine: resolution.engine,
      voice: resolution.voice.name,
      preset: presetName,
      mode,
      segments: prepared.flatMap((p) =>
        p.sentences.map((sentence) => ({
          id: sentence.id,
          text: sentence.text,
          voice: p.voice.name,
          engine: p.engine,
          rate: Number(p.rate.toFixed(3)),
          pitch: Number(p.pitch.toFixed(3)),
          volume: Number(p.volume.toFixed(1)),
        }))
      ),
      plan: nodes.map((n) =>
        n.kind === "pause" ? { pause: n.ms } : { text: n.prep.text, voice: n.prep.voice.name, engine: n.prep.engine }
      ),
      warnings,
    };
  }

  if (toStdout && opts.json) {
    fail("E_USAGE", "cannot combine --json with -o -", "write to a file when asking for JSON");
  }

  const finalKey = hash(
    "final-v4",
    prepared.map((p) => p.key).join(","),
    JSON.stringify(masterOpts),
    format,
    outputRate,
    opts.words ? "words" : "",
    opts.fadeIn || 0,
    opts.fadeOut || 0
  );
  const ext = FORMATS[format].ext;
  const earlyCache = !opts.fadeIn && !opts.fadeOut;

  if (earlyCache) {
    const hit = cache.getFinal(finalKey, ext);
    if (hit) {
      if (run) {
        run.completeStep(stepIdFor("early-cache"), { finalKey, file: hit.file, source: "cache" });
        run.setProgress({ completed: prepared.length, total: prepared.length, unit: "chunk" });
        run.addArtifact({ kind: "output", path: outPath === "-" ? "-" : outPath, bytes: hit.meta?.bytes || fileSize(hit.file) });
      }
      const result = finishFromCache(hit, { outPath, toStdout, format, sampleRate: outputRate, cache, presetName, mode, warnings });
      await maybePlay(result, opts, config);
      if (cleanup) safeRm(workDir);
      return result;
    }
  }

  let speechSeen = 0;
  const totalSpeech = prepared.length;
  let cachedChunks = 0;
  let resumedChunks = 0;
  // Test hook: deterministic mid-render crash without killing the process.
  const failAfter = Number(process.env.LOGIC_AUDIO_TEST_FAIL_AFTER || 0);
  if (run) run.setProgress({ completed: 0, total: totalSpeech, unit: "chunk" });

  try {
  for (const node of nodes) {
    if (node.kind === "pause") {
      const file = path.join(workDir, `silence-${node.ms}.wav`);
      if (!fs.existsSync(file)) {
        const tmp = `${file}.tmp-${process.pid}.wav`;
        writeSilence(node.ms, tmp, INTERNAL_RATE);
        fs.renameSync(tmp, file);
      }
      node.file = file;
      node.duration = node.ms / 1000;
      continue;
    }
    const prep = node.prep;
    speechSeen++;
    const stepId = stepIdFor(`chunk:${prep.key}`);
    const processed = path.join(workDir, `chunk-${prep.key}.wav`);
    let file = cache.getChunk(prep.key);
    let from = "cache";

    if (!file && run?.reusable(stepId) && run.step(stepId)?.file && usableAudio(run.step(stepId).file)) {
      file = run.step(stepId).file;
      from = "resume";
    }
    if (!file && !run && fs.existsSync(processed) && usableAudio(processed)) {
      file = processed;
      from = "work";
    }
    if (file) {
      if (from === "cache") cachedChunks++;
      else resumedChunks++;
      if (run && !run.reusable(stepId)) {
        run.completeStep(stepId, { chunkKey: prep.key, file, source: from, duration: probe(file).duration });
      }
      if (cache.enabled && from !== "cache") cache.putChunk(prep.key, file);
    } else {
      if (deadline) deadline.check("render");
      if (run) run.beginStep(stepId, { chunkKey: prep.key, chars: prep.chars, text: preview(prep.text), engine: prep.engine });
      // Each speech node needs its own work file; key by the content hash so a
      // resumed run can find exactly the chunks that were already finished.
      const raw = path.join(workDir, `raw-${prep.key.slice(0, 16)}-${process.pid}.wav`);
      const processedTmp = `${processed}.tmp-${process.pid}.wav`;
      let synthConfig = config;
      try {
        await withRetry(
          async (attempt) => {
            if (deadline) deadline.check("render");
            synthConfig = attempt > 0 ? relaxedConfig(config) : config;
            if (attempt > 0 && run) {
              run.event("retry", {
                step: stepId,
                attempt,
                threads: synthConfig.native?.threads,
                kokoroThreads: synthConfig.kokoro?.threads,
              });
            }
            await synthesize({
              engine: prep.engine,
              text: prep.text,
              voice: prep.voice,
              config: synthConfig,
              outFile: raw,
              workDir,
              instructions: opts.instructions,
              provider: prep.providerName,
            });
          },
          {
            attempts: limits?.retries || 0,
            backoffMs: limits?.backoffMs || 1200,
            onRetry: (err, attempt) => {
              if (run) run.event("retry-scheduled", { step: stepId, attempt, code: err?.code, message: err?.message });
            },
          }
        );
        processChunk(raw, processedTmp, {
          rate: prep.rate,
          pitch: prep.pitch,
          volume: prep.volume,
          lowpass: prep.lowpass,
          sampleRate: INTERNAL_RATE,
          trimSilence: true,
        });
        fs.renameSync(processedTmp, processed);
        file = processed;
      } catch (err) {
        if (run) run.failStep(stepId, err, { chunkKey: prep.key, text: preview(prep.text) });
        throw err;
      } finally {
        safeUnlink(raw);
        safeUnlink(processedTmp);
      }
      cache.putChunk(prep.key, processed);
      if (run) run.completeStep(stepId, { chunkKey: prep.key, file: processed, source: "synthesized", duration: probe(processed).duration });
    }
    const info = probe(file);
    if (!info.hasAudio || !(info.duration > 0)) {
      if (run) run.failStep(stepId, { code: "E_ENGINE", message: "no audio produced" }, { chunkKey: prep.key });
      fail("E_ENGINE", `no audio produced for: ${prep.text.slice(0, 60)}`, "try a different voice or engine");
    }
    node.file = file;
    node.duration = info.duration;
    if (run) run.setProgress({ completed: speechSeen, total: totalSpeech, unit: "chunk", cached: cachedChunks, resumed: resumedChunks });
    if (onProgress) onProgress(speechSeen, totalSpeech, prep);
    if (failAfter > 0 && speechSeen >= failAfter) {
      fail("E_ENGINE", `injected test failure after chunk ${speechSeen}`, "unset LOGIC_AUDIO_TEST_FAIL_AFTER");
    }
  }

  const files = nodes.map((n) => n.file);
  const joined = path.join(workDir, "joined.wav");
  concatWavs(files, joined, { sampleRate: INTERNAL_RATE });
  const joinedInfo = probe(joined);
  const joinedDuration = joinedInfo.duration;

  // Build measured segments from the actual concatenated timeline.
  let cursor = 0;
  const segments = [];
  for (const node of nodes) {
    if (node.kind === "speech") {
      const p = node.prep;
      const timings = sentenceTimings(p, node.duration, node.file, opts.silenceDetect !== false);
      for (let i = 0; i < p.sentences.length; i++) {
        const sentence = p.sentences[i];
        const [relStart, relEnd] = timings[i];
        const start = cursor + relStart;
        const end = cursor + relEnd;
        const seg = {
          id: sentence.id,
          text: sentence.text,
          start: round3(start),
          end: round3(end),
          duration: round3(end - start),
          voice: p.voice.name,
          engine: p.engine,
          rate: round3(p.rate),
          pitch: round3(p.pitch),
          volume: round1(p.volume),
        };
        if (opts.words) seg.words = wordTimings(sentence.text, start, end);
        segments.push(seg);
      }
      cursor += node.duration;
    } else {
      cursor += node.duration;
    }
  }
  if (joinedDuration > 0 && Math.abs(joinedDuration - cursor) > 0.05 && cursor > 0) {
    const scale = joinedDuration / cursor;
    for (const seg of segments) {
      seg.start = round3(seg.start * scale);
      seg.end = round3(seg.end * scale);
      seg.duration = round3(seg.end - seg.start);
    }
  }

  const base = {
    output: toStdout ? "-" : outPath,
    format,
    duration: round3(joinedDuration),
    sampleRate: outputRate,
    channels: 1,
    engine: prepared[0]?.engine || resolution.engine,
    engines: [...new Set(prepared.map((p) => p.engine))],
    voice: prepared[0]?.voice.name || resolution.voice.name || "default",
    voices: [...new Set(prepared.map((p) => p.voice.name).filter(Boolean))],
    preset: presetName,
    mode,
    segments,
    targetLufs: lufs,
    truePeak,
    sourceLufs: null,
    cached: false,
    chunksCached: cachedChunks,
    chunksResumed: resumedChunks,
    chunkCount: totalSpeech,
    warnings,
    wordsApproximate: opts.words ? true : undefined,
  };

  if (earlyCache) {
    const hit = cache.getFinal(finalKey, ext);
    if (hit) {
      if (run) run.completeStep(stepIdFor("early-cache"), { finalKey, file: hit.file, source: "cache" });
      const result = finishFromCache(hit, { outPath, toStdout, format, sampleRate: outputRate, cache, presetName, mode, warnings });
      await maybePlay(result, opts, config);
      if (cleanup) safeRm(workDir);
      return result;
    }
  }

  const finalTmp = path.join(workDir, `final.${ext}`);
  let finalFile = null;
  let mastered = null;
  const finalStep = run?.step(stepIdFor("final"));
  if (run?.reusable(stepIdFor("final")) && finalStep?.file && usableAudio(finalStep.file) && finalStep.masterResult) {
    finalFile = finalStep.file;
    mastered = finalStep.masterResult;
    run.event("final-reuse", { file: finalFile, finalKey });
  } else {
    if (run) run.beginStep(stepIdFor("final"), { finalKey, format, file: finalTmp });
    if (deadline) deadline.check("master");
    const rendered = master(joined, finalTmp, {
      ...masterOpts,
      totalDuration: joinedDuration,
      workDir,
    });
    finalFile = finalTmp;
    mastered = {
      duration: round3(probe(finalFile).duration || joinedDuration),
      sourceLufs:
        rendered.measured && Number.isFinite(rendered.measured.integratedLufs) ? round1(rendered.measured.integratedLufs) : null,
      achievedLufs: Number.isFinite(rendered.achievedLufs) ? round1(rendered.achievedLufs) : null,
      truePeakDb: Number.isFinite(rendered.truePeakDb) ? round1(rendered.truePeakDb) : null,
      targetMet: rendered.targetMet,
      warning: rendered.warning || null,
    };
    if (run) run.completeStep(stepIdFor("final"), { file: finalFile, finalKey, masterResult: mastered });
  }

  const finalDuration = mastered.duration || round3(probe(finalFile).duration || joinedDuration);
  scaleSegments(segments, joinedDuration, finalDuration);

  const sourceLufs = mastered.sourceLufs;
  const achievedLufs = mastered.achievedLufs;
  const truePeakDb = mastered.truePeakDb;
  if (mastered.warning) warnings.push(mastered.warning);

  const result = {
    ...base,
    duration: finalDuration,
    sourceLufs,
    achievedLufs,
    truePeakDb,
    targetMet: mastered.targetMet,
  };

  const meta = {
    ...result,
    segments,
    duration: result.duration,
    channelCount: 1,
    cachedAt: new Date().toISOString(),
  };

  if (toStdout) {
    result.output = "-";
    result.buffer = fs.readFileSync(finalFile);
    result.bytes = result.buffer.length;
    cache.putFinal(finalKey, finalFile, meta, ext);
  } else {
    ensureDir(path.dirname(outPath));
    // Always atomically stage: a killed process must never leave a truncated
    // file at the path a caller is watching.
    cache.copyAtomic(finalFile, outPath);
    if (cache.enabled) cache.putFinal(finalKey, finalFile, meta, ext);
    result.bytes = fileSize(outPath);
    if (limits) enforceOutputSize(limits, outPath);
  }
  if (run) run.addArtifact({ kind: "output", path: toStdout ? "-" : outPath, bytes: result.bytes, duration: result.duration });

  if (subtitles) {
    result.subtitles = subtitles;
  }

  if (cache.enabled && cache.stats().bytes > (config.cacheMaxBytes || 512 * 1024 * 1024)) {
    cache.prune(config.cacheMaxBytes || 512 * 1024 * 1024);
  }
  if (cleanup) safeRm(workDir);

  await maybePlay(result, opts, config);
  return result;
  } catch (err) {
    if (cleanup) safeRm(workDir);
    throw err;
  }
}

function finishFromCache(hit, { outPath, toStdout, format, sampleRate, cache, presetName, mode, warnings }) {
  const meta = hit.meta;
  const result = {
    ...meta,
    output: toStdout ? "-" : outPath,
    format,
    sampleRate,
    preset: meta.preset || presetName,
    mode: meta.mode || mode,
    cached: true,
    warnings: warnings?.length ? warnings : meta.warnings || [],
  };
  if (toStdout) {
    result.buffer = fs.readFileSync(hit.file);
    result.bytes = result.buffer.length;
  } else {
    ensureDir(path.dirname(outPath));
    cache.copyAtomic(hit.file, outPath);
    result.bytes = fileSize(outPath);
  }
  return result;
}

async function maybePlay(result, opts, config) {
  if (!opts.play) return;
  if (result.output === "-") return;
  await playFile(result.output, config, { wait: !!opts.wait });
}

/**
 * Split one synthesized group across its sentences. Expected boundaries come
 * from character weight; detected silences snap them onto real pauses.
 */
function sentenceTimings(group, duration, file, refine = true) {
  const n = group.sentences.length;
  if (n <= 1 || duration <= 0) return [[0, duration]];
  const weights = group.sentences.map((s) => Math.max(6, s.text.replace(/\s+/g, " ").length));
  const total = weights.reduce((a, b) => a + b, 0) || 1;
  const expected = [];
  let acc = 0;
  for (let i = 0; i < n - 1; i++) {
    acc += weights[i];
    expected.push((acc / total) * duration);
  }
  let mids = [];
  if (refine) {
    try {
      mids = detectSilences(file)
        .map((s) => (s.start + s.end) / 2)
        .filter((m) => m > 0.08 && m < duration - 0.08);
    } catch {
      mids = [];
    }
  }
  const used = new Set();
  const bounds = [0];
  for (let i = 0; i < expected.length; i++) {
    const want = expected[i];
    let best = null;
    let bestDist = Infinity;
    for (let j = 0; j < mids.length; j++) {
      if (used.has(j)) continue;
      const m = mids[j];
      if (m <= bounds[bounds.length - 1] + 0.04) continue;
      const dist = Math.abs(m - want);
      if (dist < bestDist) {
        bestDist = dist;
        best = j;
      }
    }
    const tolerance = Math.max(0.28, duration * 0.08);
    if (best != null && bestDist <= tolerance) {
      used.add(best);
      bounds.push(mids[best]);
    } else {
      bounds.push(Math.max(bounds[bounds.length - 1] + 0.04, want));
    }
  }
  bounds.push(duration);
  for (let i = 1; i < bounds.length; i++) {
    if (bounds[i] < bounds[i - 1]) bounds[i] = bounds[i - 1];
  }
  const out = [];
  for (let i = 0; i < n; i++) out.push([bounds[i], bounds[i + 1]]);
  return out;
}

function round3(n) {
  return Math.round(n * 1000) / 1000;
}

function scaleSegments(segments, from, to) {
  if (!from || !to || Math.abs(from - to) < 0.02) return;
  const k = to / from;
  for (const seg of segments) {
    seg.start = round3(seg.start * k);
    seg.end = round3(seg.end * k);
    seg.duration = round3(seg.end - seg.start);
    if (seg.words) {
      for (const w of seg.words) {
        w.start = round3(w.start * k);
        w.end = round3(w.end * k);
      }
    }
  }
}

function round1(n) {
  return Math.round(n * 10) / 10;
}

function usableAudio(file) {
  try {
    if (!fs.statSync(file).isFile() || fs.statSync(file).size <= 44) return false;
    const info = probe(file);
    return !!(info.hasAudio && info.duration > 0);
  } catch {
    return false;
  }
}

function preview(text) {
  const s = String(text || "").replace(/\s+/g, " ").trim();
  return s.length > 80 ? s.slice(0, 77) + "…" : s;
}

/** On a retry after an OOM kill, give the graph fewer threads and smaller arenas. */
function relaxedConfig(config) {
  const out = structuredClone(config);
  out.native = { ...(out.native || {}), threads: Math.max(1, Math.floor((out.native?.threads || 2) / 2)), lowMemory: true };
  out.kokoro = { ...(out.kokoro || {}), threads: Math.max(1, Math.floor((out.kokoro?.threads || 4) / 2)), lowMemory: true };
  return out;
}

export function defaultOutputName(text, format = "wav") {
  return `${slugify(text || "speech", "speech").slice(0, 40)}.${FORMATS[format]?.ext || format}`;
}
