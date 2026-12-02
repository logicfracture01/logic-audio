import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { configDir, expandHome, fail, which } from "./util.js";

export const DEFAULT_CONFIG = {
  engine: "auto",
  voice: null,
  preset: "natural",
  format: "wav",
  sampleRate: 0,
  cache: true,
  cacheMaxBytes: 512 * 1024 * 1024,
  normalize: true,
  lufs: null,
  truePeak: -1.5,
  room: null,
  denoise: false,
  deess: null,
  rate: null,
  pitch: null,
  volume: null,
  gap: null,
  paragraphGap: null,
  internalRate: 44100,
  maxChunkChars: 320,
  voiceDirs: ["~/voices", "~/.local/share/piper", "./voices", "./piper-voices"],
  state: {
    // Durable run journals under <cache>/runs. They make a killed render
    // resumable and keep resumable work files between attempts.
    enabled: true,
    keep: 20,
    keepWork: true,
  },
  limits: {
    threads: 0,
    maxThreads: 0,
    memoryMB: 0,
    minFreeMB: 64,
    concurrency: 1,
    timeoutMs: 0,
    engineTimeoutMs: 0,
    gpu: "auto",
    gpuDevice: 0,
    nice: 0,
    retries: 1,
    backoffMs: 1200,
    maxChunks: 4000,
    minFreeDiskMB: 200,
    maxOutputMB: 0,
  },
  native: {
    // ONNX Runtime is the only native dependency. Point this at a directory
    // containing include/onnxruntime and lib/libonnxruntime.so if it is not
    // in the usual places.
    ortPrefix: null,
    threads: 2,
    timeoutMs: 300000,
  },
  kokoro: {
    threads: 4,
    model: "model_quantized.onnx",
    voice: "am_michael",
    language: "en-us",
    timeoutMs: 600000,
  },
  piper: {
    binary: "piper",
    timeoutMs: 180000,
  },
  espeak: {
    binary: "espeak-ng",
    voice: "en-us",
    rateWpm: 172,
    pitch: 50,
    amplitude: 110,
    timeoutMs: 120000,
  },
  providers: {
    openai: {
      type: "openai",
      baseURL: "https://api.openai.com/v1",
      model: "gpt-4o-mini-tts",
      voice: "alloy",
      apiKeyEnv: "OPENAI_API_KEY",
      timeoutMs: 120000,
    },
    elevenlabs: {
      type: "elevenlabs",
      baseURL: "https://api.elevenlabs.io/v1",
      model: "eleven_multilingual_v2",
      voice: "21m00Tcm4TlvDq8ikWAM",
      apiKeyEnv: "ELEVENLABS_API_KEY",
      timeoutMs: 180000,
      settings: {
        stability: 0.45,
        similarity_boost: 0.8,
        style: 0.15,
        use_speaker_boost: true,
      },
    },
  },
  playback: {
    command: "termux-media-player",
    wait: false,
  },
  lexicon: {},
  cast: {},
  voices: {},
};

/** Aliases understood on the command line, mapped to canonical config keys. */
export const CONFIG_KEYS = new Set(Object.keys(DEFAULT_CONFIG));

export function userConfigPath() {
  return path.join(configDir(), "config.json");
}

export function localConfigPaths(cwd = process.cwd()) {
  return [path.join(cwd, "logic-audio.json"), path.join(cwd, ".logic-audio.json")];
}

export function isPlainObject(v) {
  return !!v && typeof v === "object" && !Array.isArray(v);
}

export function deepMerge(base, extra) {
  if (!isPlainObject(extra)) return base;
  const out = { ...base };
  for (const [k, v] of Object.entries(extra)) {
    if (isPlainObject(v) && isPlainObject(out[k])) out[k] = deepMerge(out[k], v);
    else out[k] = v;
  }
  return out;
}

function readJson(file, label) {
  let raw;
  try {
    raw = fs.readFileSync(file, "utf8");
  } catch (err) {
    fail("E_IO", `cannot read ${label}: ${file}`, err.message);
  }
  try {
    return JSON.parse(stripJsonComments(raw));
  } catch (err) {
    fail("E_CONFIG", `${label} is not valid JSON: ${file}`, err.message);
  }
}

/** Allow // and /* *\/ comments and trailing commas in config files. */
export function stripJsonComments(src) {
  let out = "";
  let i = 0;
  let inString = false;
  let quote = "";
  while (i < src.length) {
    const ch = src[i];
    const next = src[i + 1];
    if (inString) {
      out += ch;
      if (ch === "\\") {
        out += next || "";
        i += 2;
        continue;
      }
      if (ch === quote) inString = false;
      i++;
      continue;
    }
    if (ch === '"' || ch === "'") {
      inString = true;
      quote = ch;
      out += ch;
      i++;
      continue;
    }
    if (ch === "/" && next === "/") {
      while (i < src.length && src[i] !== "\n") i++;
      continue;
    }
    if (ch === "/" && next === "*") {
      i += 2;
      while (i < src.length && !(src[i] === "*" && src[i + 1] === "/")) i++;
      i += 2;
      continue;
    }
    out += ch;
    i++;
  }
  // remove trailing commas before } or ]
  return out.replace(/,\s*([}\]])/g, "$1");
}

export function loadConfig(cwd = process.cwd()) {
  let config = structuredClone(DEFAULT_CONFIG);

  const globalFile = userConfigPath();
  if (fs.existsSync(globalFile)) config = deepMerge(config, readJson(globalFile, "config"));

  for (const file of localConfigPaths(cwd)) {
    if (fs.existsSync(file)) {
      config = deepMerge(config, readJson(file, "project config"));
      break;
    }
  }

  if (process.env.LOGIC_AUDIO_ENGINE) config.engine = process.env.LOGIC_AUDIO_ENGINE;
  if (process.env.LOGIC_AUDIO_VOICE) config.voice = process.env.LOGIC_AUDIO_VOICE;
  if (process.env.LOGIC_AUDIO_PRESET) config.preset = process.env.LOGIC_AUDIO_PRESET;
  if (process.env.LOGIC_AUDIO_FORMAT) config.format = process.env.LOGIC_AUDIO_FORMAT;
  if (process.env.LOGIC_AUDIO_LEXICON) config.lexiconPath = process.env.LOGIC_AUDIO_LEXICON;
  if (process.env.LOGIC_AUDIO_STATE) config.state = { ...(config.state || {}), enabled: !/^(0|off|false|no)$/i.test(process.env.LOGIC_AUDIO_STATE) };
  if (process.env.LOGIC_AUDIO_STATE_KEEP) config.state = { ...(config.state || {}), keep: Number(process.env.LOGIC_AUDIO_STATE_KEEP) };
  if (process.env.LOGIC_AUDIO_CACHE_MAX) config.cacheMaxBytes = Number(process.env.LOGIC_AUDIO_CACHE_MAX);

  validateConfig(config);
  return config;
}

export function validateConfig(config) {
  const formats = ["wav", "mp3", "ogg", "opus", "flac"];
  if (!formats.includes(config.format)) {
    fail("E_CONFIG", `format "${config.format}" is not supported`, `choose one of: ${formats.join(", ")}`);
  }
  if (!["auto", "piper", "native", "kokoro", "espeak", "openai", "elevenlabs", "http"].includes(config.engine)) {
    fail("E_CONFIG", `engine "${config.engine}" is not known`, "use: auto, kokoro, piper, espeak, openai, elevenlabs, http");
  }
  return config;
}

export function writeDefaultConfig(force = false) {
  const file = userConfigPath();
  if (fs.existsSync(file) && !force) return { file, created: false };
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(DEFAULT_CONFIG, null, 2) + "\n");
  return { file, created: true };
}

export function loadLexicon(config, extraPath) {
  const lexicon = {};
  const source = extraPath || config.lexiconPath;
  if (source) {
    const file = expandHome(source);
    if (!fs.existsSync(file)) fail("E_NOT_FOUND", `lexicon file not found: ${file}`);
    Object.assign(lexicon, readJson(file, "lexicon"));
  }
  const auto = path.join(configDir(), "lexicon.json");
  if (fs.existsSync(auto)) Object.assign(lexicon, readJson(auto, "lexicon"));
  if (isPlainObject(config.lexicon)) Object.assign(lexicon, config.lexicon);
  return lexicon;
}

export function voiceDirs(config) {
  const dirs = [];
  if (process.env.PIPER_VOICE_PATH) dirs.push(...process.env.PIPER_VOICE_PATH.split(path.delimiter));
  dirs.push(...(config.voiceDirs || []));
  dirs.push(path.join(os.homedir(), "voices"));
  return [...new Set(dirs.map(expandHome).map((d) => path.resolve(d)))].filter((d) => {
    try {
      return fs.statSync(d).isDirectory();
    } catch {
      return false;
    }
  });
}

export function piperBinary(config) {
  const bin = config.piper?.binary || "piper";
  return which(bin) || (bin.includes("/") && fs.existsSync(bin) ? bin : null);
}

export function espeakBinary(config) {
  const bin = config.espeak?.binary || "espeak-ng";
  return which(bin) || (bin.includes("/") && fs.existsSync(bin) ? bin : null);
}
