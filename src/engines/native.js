import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { cacheDir, ensureDir, fail, fileSize, hash, which } from "../util.js";
import { concatWavs } from "../audio.js";
import { espeakBinary } from "../config.js";

/**
 * Logic Audio's own neural speech engine.
 *
 * We do not shell out to Piper (or any other TTS executable). A tiny C runner
 * (native/la-tts.c) loads the ONNX graph through the ONNX Runtime C API; this
 * module does the language work: eSpeak-ng phonemization, phoneme-to-id
 * mapping, text chunking and PNG-free wav handoff.
 *
 * Two graph families are supported:
 *   - VITS / Piper voices   input, input_lengths, scales -> waveform
 *   - Kokoro-82M            input_ids, style, speed     -> waveform
 */

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PROJECT = path.resolve(HERE, "..", "..");
const RUNNER_SOURCE = path.join(PROJECT, "native", "la-tts.c");
const KOKORO_LIMIT = 500;

const KOKORO_LANG = {
  af: "en-us", am: "en-us",
  bf: "en-gb", bm: "en-gb",
  ef: "es", em: "es",
  ff: "fr",
  hf: "hi", hm: "hi",
  if: "it", im: "it",
  jf: "ja", jm: "ja",
  pf: "pt-br", pm: "pt-br",
  zf: "zh", zm: "zh",
};

let runnerCache = null;

function findOrt(config) {
  const prefixed = [
    process.env.LOGIC_AUDIO_ORT_PREFIX,
    config?.native?.ortPrefix,
    process.env.PREFIX ? path.join(process.env.PREFIX, "opt", "ort") : null,
    path.join(os.homedir(), ".local", "ort"),
    process.env.PREFIX || null,
    "/usr/local",
    "/usr",
    "/opt/homebrew",
  ].filter(Boolean);

  for (const root of prefixed) {
    const nested = path.join(root, "include", "onnxruntime", "onnxruntime_c_api.h");
    const flat = path.join(root, "include", "onnxruntime_c_api.h");
    const includeDir = fs.existsSync(nested)
      ? path.join(root, "include", "onnxruntime")
      : fs.existsSync(flat)
        ? path.join(root, "include")
        : null;
    if (!includeDir) continue;
    const libDir = path.join(root, "lib");
    let lib = null;
    try {
      lib = fs.readdirSync(libDir).find((n) => /^libonnxruntime\.(so|dylib)(\..*)?$/.test(n)) || null;
    } catch {
      /* keep looking */
    }
    if (lib) return { root, includeDir, libDir, lib };
  }
  return null;
}

export function nativeStatus(config) {
  const ort = findOrt(config);
  if (!ort) {
    return {
      ok: false,
      reason: "ONNX Runtime headers and library were not found",
      hint: "pkg install onnxruntime, or set LOGIC_AUDIO_ORT_PREFIX to include/onnxruntime and lib/libonnxruntime.so",
    };
  }
  if (!fs.existsSync(RUNNER_SOURCE)) {
    return { ok: false, reason: `native runner source is missing: ${RUNNER_SOURCE}`, hint: "reinstall logic-audio" };
  }
  return { ok: true, ort };
}

export function ensureRunner(config) {
  if (runnerCache && fs.existsSync(runnerCache.bin)) return runnerCache;
  const status = nativeStatus(config);
  if (!status.ok) fail("E_ENGINE", status.reason, status.hint);

  const binDir = ensureDir(path.join(cacheDir(), "bin"));
  const bin = path.join(binDir, "la-tts");
  const marker = `${bin}.build`;
  const source = fs.readFileSync(RUNNER_SOURCE);
  const stamp = hash(source, status.ort.includeDir, status.ort.libDir, process.env.CC || "cc").slice(0, 16);

  let current = "";
  try {
    current = fs.readFileSync(marker, "utf8").trim();
  } catch {
    /* rebuild */
  }

  if (fs.existsSync(bin) && current === stamp) {
    runnerCache = { bin, libDir: status.ort.libDir };
    return runnerCache;
  }

  const cc = process.env.CC || "cc";
  if (!which(cc)) {
    fail("E_ENGINE", `no C compiler found ("${cc}")`, "pkg install clang (Termux) or build-essential (Debian)");
  }

  const tmp = `${bin}.tmp-${process.pid}`;
  const args = [
    "-O2",
    "-std=c11",
    "-o",
    tmp,
    RUNNER_SOURCE,
    "-I",
    status.ort.includeDir,
    "-L",
    status.ort.libDir,
    "-Wl,-rpath," + status.ort.libDir,
    "-lonnxruntime",
    "-lm",
  ];
  if (process.platform !== "darwin" && process.platform !== "win32") args.push("-ldl");
  const res = spawnSync(cc, args, { encoding: "utf8", timeout: 180000, maxBuffer: 16 * 1024 * 1024 });
  if (res.error) {
    try {
      fs.unlinkSync(tmp);
    } catch {
      /* ignore */
    }
    fail("E_ENGINE", `could not run the C compiler: ${res.error.message}`, "install clang or build-essential");
  }
  if (res.status !== 0) {
    try {
      fs.unlinkSync(tmp);
    } catch {
      /* ignore */
    }
    const tail = String(res.stderr || res.stdout || "").trim().split("\n").slice(-6).join("\n");
    fail(
      "E_ENGINE",
      "could not build the native speech runner",
      tail || "set LOGIC_AUDIO_ORT_PREFIX to a directory with include/onnxruntime and lib/libonnxruntime.so"
    );
  }
  fs.renameSync(tmp, bin);
  fs.writeFileSync(marker, stamp + "\n");
  runnerCache = { bin, libDir: status.ort.libDir };
  return runnerCache;
}

function runRunner(runner, args, config) {
  const env = { ...process.env };
  env.LD_LIBRARY_PATH = [runner.libDir, env.LD_LIBRARY_PATH].filter(Boolean).join(path.delimiter);
  env.DYLD_LIBRARY_PATH = [runner.libDir, env.DYLD_LIBRARY_PATH].filter(Boolean).join(path.delimiter);
  const res = spawnSync(runner.bin, args, {
    env,
    encoding: "utf8",
    timeout: config.native?.timeoutMs || 300000,
    maxBuffer: 32 * 1024 * 1024,
  });
  if (res.error) fail("E_ENGINE", `native speech runner could not start: ${res.error.message}`, "run: logic-audio doctor");
  if (res.status !== 0) {
    const tail = String(res.stderr || res.stdout || "").trim().split("\n").slice(-6).join("\n");
    const reason = res.signal ? `killed by ${res.signal}` : `exit ${res.status}`;
    const hint = res.signal
      ? "the model ran out of memory; lower native/kokoro threads or --max-chars"
      : tail || "run with LOGIC_AUDIO_DEBUG=1";
    fail("E_ENGINE", `native speech engine failed (${reason})`, hint);
  }
  return res;
}

function writeIds(file, ids) {
  fs.writeFileSync(file, Buffer.from(new Int32Array(ids).buffer));
}

function tail(file) {
  try {
    const text = fs.readFileSync(file, "utf8");
    return JSON.parse(text);
  } catch {
    fail("E_ENGINE", `voice metadata is missing or invalid: ${file}`, "re-install the voice model");
  }
}

function phonemize(text, language, config, workDir) {
  const bin = espeakBinary(config);
  if (!bin) fail("E_ENGINE", "espeak-ng is needed for phonemization", "pkg install espeak-ng");
  const res = spawnSync(bin, ["-q", "--ipa", "--sep=|", "-v", language], {
    input: text,
    encoding: "utf8",
    timeout: 30000,
    maxBuffer: 8 * 1024 * 1024,
  });
  if (res.error) fail("E_ENGINE", `espeak-ng could not run: ${res.error.message}`, "pkg install espeak-ng");
  const ipa = String(res.stdout || "").replace(/\s*\n\s*/g, " ").trim();
  if (!ipa) fail("E_ENGINE", `espeak-ng could not phonemize: ${text.slice(0, 60)}`, `check the voice language "${language}"`);
  return ipa;
}

function piperIds(ipa, map) {
  const pad = (map["_"] || [0])[0];
  const tokens = [];
  const words = ipa.split(/\s+/).filter(Boolean);
  words.forEach((word, index) => {
    if (index) tokens.push(...(map[" "] || [3]));
    for (const segment of word.split("|")) {
      for (const ch of segment) {
        const mapped = map[ch];
        if (mapped) tokens.push(...mapped);
      }
    }
  });
  // Piper/VITS is trained on blank (pad) tokens between every phoneme. The
  // duration predictor relies on that rhythm: without the padding the
  // alignment collapses and the voice comes out roughly twice as fast and
  // clipped. Keep the interspersed form.
  const ids = [1];
  for (const id of tokens) ids.push(pad, id);
  ids.push(pad, 2);
  return ids;
}

function kokoroMerged(ipa) {
  return ipa
    .replace(/[\u0361\u035c]/g, "")
    .replace(/dʒ/g, "ʤ")
    .replace(/tʃ/g, "ʧ");
}

function kokoroWordIds(word, vocab) {
  const ids = [];
  for (const ch of word) {
    if (vocab[ch] !== undefined) ids.push(vocab[ch]);
  }
  return ids;
}

/**
 * Phonemize once, then pack the IPA words into model-sized groups. Kokoro has
 * a 510-token context; we stop at 500 and add boundary tokens. This avoids
 * one eSpeak call per word (which made long text quadratically slow).
 */
export function kokoroGroups(ipa, vocab, text = "", limit = KOKORO_LIMIT) {
  const words = kokoroMerged(ipa).split(/\s+/).filter(Boolean);
  const space = vocab[" "];
  const groups = [];
  let current = [];
  let length = 2; // leading + trailing boundary tokens
  const flush = () => {
    if (current.length) groups.push(current);
    current = [];
    length = 2;
  };

  for (const word of words) {
    const ids = kokoroWordIds(word, vocab);
    if (!ids.length) continue;
    if (ids.length + 2 > limit) {
      flush();
      for (let i = 0; i < ids.length; i += limit - 2) groups.push(ids.slice(i, i + limit - 2));
      continue;
    }
    // Kokoro is trained on phoneme strings that keep the word separators: the
    // space is a real token (id 16), and the style vector's row counts it too.
    const sep = current.length && space !== undefined ? 1 : 0;
    if (length + sep + ids.length > limit) flush();
    if (current.length && space !== undefined) {
      current.push(space);
      length += 1;
    }
    current.push(...ids);
    length += ids.length;
  }
  flush();
  if (!groups.length) return [];

  const punct = String(text).trim().match(/[.;:,.!?—…]$/)?.[0];
  if (punct && vocab[punct] !== undefined && groups.at(-1).length + 2 <= limit) {
    groups.at(-1).push(vocab[punct]);
  }
  return groups.map((ids) => [0, ...ids, 0]);
}

function vitsVoiceConfig(voice) {
  const file = voice.configPath || `${voice.path}.json`;
  const meta = tail(file);
  return { meta, language: meta?.espeak?.voice || voice.language || "en-us" };
}

function deviceArgs(config) {
  const device = config.native?.device;
  if (device !== "gpu") return [];
  return ["--device", "gpu", "--device-id", String(config.native?.deviceId ?? 0)];
}

export function synthVits({ text, voice, config, outFile, workDir }) {
  if (!voice.path || !fs.existsSync(voice.path)) {
    fail("E_NO_VOICE", `voice model not found: ${voice.path || voice.name}`, "run: logic-audio voices");
  }
  const runner = ensureRunner(config);
  const { meta, language } = vitsVoiceConfig(voice);
  const sampleRate = voice.sampleRate || meta?.audio?.sample_rate || 22050;
  const ids = piperIds(phonemize(text, language, config, workDir), meta.phoneme_id_map || {});
  if (ids.length < 3) fail("E_ENGINE", "no speakable phonemes were produced", "try different text or a different voice");

  ensureDir(workDir);
  const token = crypto.randomBytes(4).toString("hex");
  const idsFile = path.join(workDir, `native-ids-${token}.i32`);
  writeIds(idsFile, ids);
  try {
    const args = [
      "--model", voice.path,
      "--kind", "vits",
      "--ids", idsFile,
      "--out", outFile,
      "--sample-rate", String(sampleRate),
      "--threads", String(config.native?.threads || 2),
      ...deviceArgs(config),
    ];
    if (config.native?.lowMemory) args.push("--low-memory");
    runRunner(runner, args, config);
  } finally {
    try {
      fs.unlinkSync(idsFile);
    } catch {
      /* ignore */
    }
  }
  if (!fileSize(outFile)) fail("E_ENGINE", "native engine produced no audio");
  return { file: outFile, engine: "piper", sampleRate, contentType: "audio/wav" };
}

function kokoroTokenizer(voice) {
  const dir = path.dirname(voice.path);
  for (const name of ["tokenizer.json", "config.json"]) {
    const file = path.join(dir, name);
    if (!fs.existsSync(file)) continue;
    try {
      const data = JSON.parse(fs.readFileSync(file, "utf8"));
      const vocab = data?.model?.vocab;
      if (vocab) return vocab;
    } catch {
      /* next */
    }
  }
  fail("E_ENGINE", `Kokoro tokenizer not found next to ${voice.path}`, "re-run: logic-audio voices --install kokoro");
}

function kokoroLanguage(voice, config) {
  if (voice.language) return voice.language;
  const prefix = String(voice.name || "").split("_")[0] || "";
  return KOKORO_LANG[prefix] || config.kokoro?.language || "en-us";
}

function synthesizeKokoroGroup({ ids, voice, config, runner, outFile, workDir }) {
  if (ids.length <= 2) fail("E_ENGINE", "no speakable phonemes were produced", "try different text or a different voice");
  const token = crypto.randomBytes(4).toString("hex");
  const idsFile = path.join(workDir, `kokoro-ids-${token}.i32`);
  writeIds(idsFile, ids);
  try {
    const args = [
      "--model", voice.path,
      "--kind", "kokoro",
      "--ids", idsFile,
      "--style", voice.stylePath,
      // The ONNX model expects the style row at input_ids length - 2, where the
      // two boundary zeros are already included (kokoro-js does the same).
      "--style-row", String(Math.max(0, ids.length - 2)),
      "--out", outFile,
      "--sample-rate", String(voice.sampleRate || 24000),
      "--threads", String(config.kokoro?.threads || 4),
      ...deviceArgs(config),
    ];
    // fp16/fp32 graphs need more memory than the int8 build. Disabling the
    // ORT arena keeps a small chunk under Android's process limit.
    if (config.kokoro?.lowMemory || /fp16|fp32|model\.onnx|uint8f16|q8f16/i.test(path.basename(voice.path))) args.push("--low-memory");
    runRunner(runner, args, config);
  } finally {
    try {
      fs.unlinkSync(idsFile);
    } catch {
      /* ignore */
    }
  }
}

export function synthKokoro({ text, voice, config, outFile, workDir }) {
  if (!voice.path || !fs.existsSync(voice.path)) {
    fail("E_NO_VOICE", `Kokoro model not found: ${voice.path || voice.name}`, "run: logic-audio voices --install kokoro");
  }
  if (!voice.stylePath || !fs.existsSync(voice.stylePath)) {
    fail("E_NO_VOICE", `Kokoro style vector not found: ${voice.stylePath || voice.name}`, "run: logic-audio voices --install kokoro");
  }
  const runner = ensureRunner(config);
  const vocab = kokoroTokenizer(voice);
  ensureDir(workDir);

  const ipa = phonemize(text, kokoroLanguage(voice, config), config, workDir);
  const groups = kokoroGroups(ipa, vocab, text);
  if (!groups.length) fail("E_ENGINE", "no speakable phonemes were produced", "try different text or a different voice");

  if (groups.length === 1) {
    synthesizeKokoroGroup({ ids: groups[0], voice, config, runner, outFile, workDir });
  } else {
    const files = groups.map((ids, index) => {
      const file = path.join(workDir, `kokoro-part-${index}.wav`);
      synthesizeKokoroGroup({ ids, voice, config, runner, outFile: file, workDir });
      return file;
    });
    concatWavs(files, outFile, { sampleRate: voice.sampleRate || 24000 });
    for (const file of files) {
      try {
        fs.unlinkSync(file);
      } catch {
        /* ignore */
      }
    }
  }

  if (!fileSize(outFile)) fail("E_ENGINE", "native engine produced no audio");
  return { file: outFile, engine: "kokoro", sampleRate: voice.sampleRate || 24000, contentType: "audio/wav" };
}
