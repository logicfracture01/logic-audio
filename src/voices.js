import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { spawnSync } from "node:child_process";
import { fail, fileExists, expandHome, nearest, ensureDir, hash } from "./util.js";
import { voiceDirs, espeakBinary, DEFAULT_CONFIG } from "./config.js";

let piperCache = null;
let espeakCache = null;

function walkOnnx(dir, depth = 0, out = []) {
  if (depth > 4) return out;
  let entries = [];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const entry of entries) {
    if (entry.name.startsWith(".")) continue;
    const p = path.join(dir, entry.name);
    if (entry.isDirectory()) walkOnnx(p, depth + 1, out);
    else if ((entry.isFile() || entry.isSymbolicLink()) && entry.name.endsWith(".onnx")) out.push(p);
  }
  return out;
}

export function discoverPiper(config = DEFAULT_CONFIG, { fresh = false } = {}) {
  if (piperCache && !fresh) return piperCache;
  const found = new Map();
  for (const dir of voiceDirs(config)) {
    for (const onnx of walkOnnx(dir)) {
      const base = path.basename(onnx, ".onnx");
      if (found.has(base)) continue;
      const jsonFile = `${onnx}.json`;
      let meta = {};
      try {
        meta = JSON.parse(fs.readFileSync(jsonFile, "utf8"));
      } catch {
        continue;
      }
      found.set(base, {
        engine: "piper",
        name: base,
        path: onnx,
        configPath: jsonFile,
        sampleRate: meta?.audio?.sample_rate || 22050,
        language: meta?.language?.code || base.split("-")[0] || "unknown",
        languageName: meta?.language?.name_english || "",
        quality: meta?.audio?.quality || base.split("-").pop() || "unknown",
        dataset: meta?.dataset || "",
      });
    }
  }
  piperCache = [...found.values()].sort((a, b) => a.name.localeCompare(b.name));
  return piperCache;
}

export function discoverEspeak(config = DEFAULT_CONFIG, { fresh = false } = {}) {
  if (espeakCache && !fresh) return espeakCache;
  const bin = espeakBinary(config);
  if (!bin) {
    espeakCache = [];
    return espeakCache;
  }
  const res = spawnSync(bin, ["--voices"], { encoding: "utf8", timeout: 15000 });
  const voices = [];
  for (const line of String(res.stdout || "").split("\n")) {
    const cols = line.trim().split(/\s{2,}/);
    if (cols.length < 5 || !/^\d+$/.test(cols[0])) continue;
    const [pty, language, ageGender, voiceName, file] = cols;
    voices.push({
      engine: "espeak",
      name: language,
      language,
      gender: ageGender?.split("/")[1] || "",
      age: ageGender?.split("/")[0] || "",
      label: voiceName,
      file,
      quality: "synthetic",
      sampleRate: 22050,
    });
  }
  espeakCache = voices;
  return voices;
}

export function listVoices(config = DEFAULT_CONFIG, { engine = null } = {}) {
  const aliases = Object.entries(config.voices || {}).map(([alias, value]) => {
    const spec = normalizeSpec(value);
    return {
      engine: spec.engine || "alias",
      name: alias,
      alias: true,
      target: spec.model || spec.voice || spec.name || String(value),
      language: spec.language || "",
      quality: "alias",
    };
  });
  let voices = [...discoverPiper(config), ...discoverEspeak(config), ...aliases];
  if (engine && engine !== "alias") voices = voices.filter((v) => v.engine === engine);
  return voices.sort((a, b) => {
    if (a.alias !== b.alias) return a.alias ? 1 : -1;
    if (a.engine !== b.engine) return a.engine === "piper" ? -1 : 1;
    return a.name.localeCompare(b.name);
  });
}

export function hasPiperVoice(name, config) {
  return discoverPiper(config).find((v) => v.name === name) || null;
}

export function hasEspeakVoice(name, config) {
  const all = discoverEspeak(config);
  const lower = String(name).toLowerCase();
  return all.find((v) => v.name.toLowerCase() === lower || v.file?.toLowerCase() === lower) || null;
}

function normalizeSpec(spec) {
  if (typeof spec === "string") {
    if (spec.startsWith("espeak:")) return { engine: "espeak", voice: spec.slice(7) };
    if (spec.startsWith("piper:")) return { engine: "piper", model: spec.slice(6) };
    return { model: spec };
  }
  if (!spec || typeof spec !== "object") return {};
  return { ...spec };
}

/**
 * Resolve a voice name, alias, model path, or "engine:voice" string.
 * Returns everything the engines and cache need, plus optional per-voice
 * performance overrides (rate, pitch, volume, preset).
 */
export function resolveVoice(spec, config = DEFAULT_CONFIG) {
  const piper = discoverPiper(config);
  const espeak = discoverEspeak(config);
  const wanted = spec ?? config.voice ?? null;

  if (wanted && typeof wanted === "object") {
    const s = normalizeSpec(wanted);
    if (s.path) {
      const p = expandHome(s.path);
      if (!fileExists(p)) fail("E_NOT_FOUND", `voice model not found: ${p}`);
      return piperVoiceFromPath(p, s);
    }
    const engine = s.engine || inferEngine(s.model || s.voice || s.name, piper, espeak);
    if (engine === "piper") {
      const match = piper.find((v) => v.name === s.model || v.name === s.name || v.path === s.model);
      if (!match) fail("E_NO_VOICE", `piper voice "${s.model || s.name}" is not installed`, "run: logic-audio voices --install <name>");
      return applyOverrides(match, s);
    }
    if (engine === "espeak") {
      const name = s.voice || s.name || config.espeak?.voice || "en-us";
      return applyOverrides({ engine: "espeak", name, sampleRate: 22050, language: name }, s);
    }
    fail("E_USAGE", `cannot resolve voice object: ${JSON.stringify(wanted)}`);
  }

  if (!wanted) {
    if (piper.length) return { ...piper[0] };
    if (espeak.length) {
      const name = config.espeak?.voice || espeak.find((v) => v.name === "en")?.name || espeak[0].name;
      return { engine: "espeak", name, sampleRate: 22050, language: name };
    }
    fail("E_NO_VOICE", "no voices are installed", "install a piper voice: logic-audio voices --install en_US-lessac-medium");
  }

  const text = String(wanted);
  if (config.voices?.[text]) return resolveVoice(normalizeSpec(config.voices[text]), config);

  if (text.startsWith("piper:")) {
    const name = text.slice(6);
    const match = piper.find((v) => v.name === name);
    if (!match) fail("E_NO_VOICE", `piper voice "${name}" is not installed`, `run: logic-audio voices --install ${name}`);
    return { ...match };
  }
  if (text.startsWith("espeak:")) {
    const name = text.slice(7);
    return { engine: "espeak", name, sampleRate: 22050, language: name };
  }
  if (text.startsWith("openai:")) return { engine: "openai", name: text.slice(7), provider: "openai" };
  if (text.startsWith("elevenlabs:")) return { engine: "elevenlabs", name: text.slice(11), provider: "elevenlabs" };
  if (text.startsWith("http:")) return { engine: "http", name: text.slice(5), provider: "openai" };

  if (text.endsWith(".onnx") || text.includes("/")) {
    const p = expandHome(text);
    if (fileExists(p)) return piperVoiceFromPath(p, {});
  }

  const piperMatch = piper.find((v) => v.name === text);
  if (piperMatch) return { ...piperMatch };

  const espeakMatch = hasEspeakVoice(text, config);
  if (espeakMatch) return { engine: "espeak", name: espeakMatch.name, sampleRate: 22050, language: espeakMatch.name };

  if (["openai", "elevenlabs", "http"].includes(text)) return { engine: text, name: null };

  if (/^[a-z]{2}(-[a-z]{2,4})?$/i.test(text)) {
    return { engine: "espeak", name: text.toLowerCase(), sampleRate: 22050, language: text.toLowerCase() };
  }

  const names = [...piper.map((v) => v.name), ...espeak.map((v) => v.name)];
  const near = nearest(text, names);
  fail(
    "E_NO_VOICE",
    `voice "${text}" is not installed${near ? `, did you mean "${near}"?` : ""}`,
    `run: logic-audio voices    (or: logic-audio voices --install ${text})`
  );
}

function inferEngine(name, piper, espeak) {
  if (!name) return piper.length ? "piper" : "espeak";
  if (piper.some((v) => v.name === name)) return "piper";
  if (espeak.some((v) => v.name === name)) return "espeak";
  if (/^[a-z]{2}(-[a-z]{2,4})?$/i.test(name)) return "espeak";
  return "piper";
}

function piperVoiceFromPath(p, extra = {}) {
  const base = path.basename(p, ".onnx");
  let meta = {};
  try {
    meta = JSON.parse(fs.readFileSync(`${p}.json`, "utf8"));
  } catch {
    fail("E_NOT_FOUND", `piper model config not found: ${p}.json`, "keep the .onnx.json file next to the model");
  }
  return applyOverrides(
    {
      engine: "piper",
      name: base,
      path: p,
      configPath: `${p}.json`,
      sampleRate: meta?.audio?.sample_rate || 22050,
      language: meta?.language?.code || base.split("-")[0],
      quality: meta?.audio?.quality || "unknown",
    },
    extra
  );
}

function applyOverrides(voice, spec) {
  const out = { ...voice };
  for (const key of ["rate", "pitch", "volume", "preset"]) {
    if (spec[key] !== undefined) out[key] = spec[key];
  }
  if (spec.engine) out.engine = spec.engine;
  if (spec.model) out.model = spec.model;
  if (spec.voice) out.name = spec.voice;
  if (spec.language) out.language = spec.language;
  return out;
}

export function voiceKey(voice) {
  let mtime = 0;
  if (voice.path) {
    try {
      mtime = fs.statSync(voice.path).mtimeMs;
    } catch {
      /* ignore */
    }
  }
  return hash(voice.engine, voice.name || "", voice.model || "", voice.path || "", String(mtime), voice.language || "");
}

export function defaultInstallDir(config) {
  const dirs = voiceDirs(config);
  if (dirs.length) return dirs[0];
  return expandHome((config.voiceDirs && config.voiceDirs[0]) || "~/voices");
}

export function voiceUrl(name) {
  const parts = String(name).split("-");
  if (parts.length < 3) return null;
  const locale = parts[0];
  const speaker = parts[1];
  const quality = parts.at(-1);
  const lang = locale.split("_")[0];
  return `https://huggingface.co/rhasspy/piper-voices/resolve/main/${lang}/${locale}/${speaker}/${quality}/${name}.onnx?download=true`;
}

export async function installVoice(name, config = DEFAULT_CONFIG, { dir = null, force = false, onProgress = null } = {}) {
  const targetDir = path.resolve(expandHome(dir || defaultInstallDir(config)));
  ensureDir(targetDir);

  let onnxUrl;
  let baseName;
  if (/^https?:\/\//.test(name)) {
    onnxUrl = name;
    baseName = path.basename(new URL(name).pathname, ".onnx");
  } else {
    baseName = name;
    onnxUrl = voiceUrl(name);
    if (!onnxUrl) {
      fail("E_USAGE", `voice name "${name}" is not a piper voice id`, "example: en_US-lessac-medium");
    }
  }

  const onnxFile = path.join(targetDir, `${baseName}.onnx`);
  const jsonFile = `${onnxFile}.json`;
  if (fileExists(onnxFile) && fileExists(jsonFile) && !force) {
    return { name: baseName, dir: targetDir, files: [onnxFile, jsonFile], skipped: true };
  }

  const jsonUrl = `${onnxUrl.replace(/\?.*$/, "")}.json?download=true`;
  await download(onnxUrl, onnxFile, onProgress);
  await download(jsonUrl, jsonFile, onProgress);
  piperCache = null;
  return { name: baseName, dir: targetDir, files: [onnxFile, jsonFile], skipped: false };
}

async function download(url, dest, onProgress) {
  const tmp = `${dest}.tmp-${process.pid}`;
  let res;
  try {
    res = await fetch(url, { redirect: "follow", signal: AbortSignal.timeout(15 * 60 * 1000) });
  } catch (err) {
    fail("E_NETWORK", `cannot download ${url}`, err.message);
  }
  if (!res.ok) {
    fail("E_NETWORK", `download failed (${res.status} ${res.statusText}): ${url}`, res.status === 404 ? "check the voice id with: logic-audio voices --catalog" : "");
  }
  const total = Number(res.headers.get("content-length") || 0);
  let received = 0;
  const body = Readable.fromWeb(res.body);
  body.on("data", (chunk) => {
    received += chunk.length;
    if (onProgress) onProgress({ received, total, url });
  });
  await pipeline(body, fs.createWriteStream(tmp));
  if (total && received !== total) {
    try {
      fs.unlinkSync(tmp);
    } catch {
      /* ignore */
    }
    fail("E_NETWORK", `incomplete download: ${url}`);
  }
  fs.renameSync(tmp, dest);
}

export function voiceModelDirs() {
  return [...new Set([path.join(os.homedir(), "voices"), path.join(os.homedir(), ".local", "share", "piper")])];
}
