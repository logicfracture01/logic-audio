import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import crypto from "node:crypto";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { spawnSync } from "node:child_process";
import { fail, fileExists, expandHome, nearest, ensureDir, hash } from "./util.js";
import { voiceDirs, espeakBinary, DEFAULT_CONFIG } from "./config.js";

let piperCache = null;
let espeakCache = null;
let kokoroCache = null;

const KOKORO_BASE = "https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX/resolve/main";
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

export function discoverKokoro(config = DEFAULT_CONFIG, { fresh = false } = {}) {
  if (kokoroCache && !fresh) return kokoroCache;
  const found = [];
  const seenModels = new Set();

  const consider = (dir) => {
    let entries = [];
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    const models = entries
      .filter((e) => e.isFile() && /\.onnx$/i.test(e.name) && /^(model|kokoro)/i.test(e.name))
      .map((e) => e.name);
    for (const modelName of models) {
      const model = path.join(dir, modelName);
      if (seenModels.has(model)) continue;
      seenModels.add(model);
      const voicesDir = path.join(dir, "voices");
      let files = [];
      try {
        files = fs.readdirSync(voicesDir).filter((f) => /\.(bin|pt)$/i.test(f));
      } catch {
        files = entries.filter((e) => e.isFile() && /\.(bin|pt)$/i.test(e.name)).map((e) => e.name);
      }
      files = files.filter((f) => !/^model/i.test(f)).sort();
      if (!files.length) {
        found.push({
          engine: "kokoro",
          name: "default",
          path: model,
          stylePath: null,
          sampleRate: 24000,
          language: config.kokoro?.language || "en-us",
          quality: "82M",
        });
        continue;
      }
      for (const file of files) {
        const name = file.replace(/\.(bin|pt)$/i, "");
        const inVoicesDir = fs.existsSync(path.join(voicesDir, file));
        found.push({
          engine: "kokoro",
          name,
          path: model,
          stylePath: inVoicesDir ? path.join(voicesDir, file) : path.join(dir, file),
          sampleRate: 24000,
          language: KOKORO_LANG[name.split("_")[0]] || config.kokoro?.language || "en-us",
          quality: "82M",
        });
      }
    }
  };

  for (const dir of voiceDirs(config)) {
    consider(path.join(dir, "kokoro"));
    consider(dir);
  }

  // Prefer the highest-fidelity graph when several variants sit in the same
  // directory. int8 weights are small, but they are the grainiest option.
  const preferred = path.basename(String(config.kokoro?.model || "")).toLowerCase();
  const rank = (file) => {
    const name = path.basename(file).toLowerCase();
    if (preferred && name === preferred) return -1;
    if (/^model\.onnx$/.test(name)) return 0;
    if (/fp16/.test(name) && !/q\d|uint8|quant/.test(name)) return 1;
    if (/q8f16/.test(name)) return 2;
    if (/uint8f16/.test(name)) return 3;
    if (/quant|uint8/.test(name)) return 4;
    if (/q4/.test(name)) return 5;
    return 2;
  };
  const best = new Map();
  for (const voice of found) {
    const previous = best.get(voice.name);
    if (!previous || rank(voice.path) < rank(previous.path)) best.set(voice.name, voice);
  }
  kokoroCache = [...best.values()].sort((a, b) => a.name.localeCompare(b.name));
  return kokoroCache;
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
  let voices = [...discoverKokoro(config), ...discoverPiper(config), ...discoverEspeak(config), ...aliases];
  if (engine && engine !== "alias") voices = voices.filter((v) => v.engine === engine || (engine === "native" && v.engine === "piper"));
  const order = { kokoro: 0, piper: 1, espeak: 2 };
  return voices.sort((a, b) => {
    if (a.alias !== b.alias) return a.alias ? 1 : -1;
    if (a.engine !== b.engine) return (order[a.engine] ?? 3) - (order[b.engine] ?? 3);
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
  const kokoro = discoverKokoro(config);
  const espeak = discoverEspeak(config);
  const wanted = spec ?? config.voice ?? null;

  if (wanted && typeof wanted === "object") {
    const s = normalizeSpec(wanted);
    if (s.path) {
      const p = expandHome(s.path);
      if (!fileExists(p)) fail("E_NOT_FOUND", `voice model not found: ${p}`);
      return piperVoiceFromPath(p, s);
    }
    const engine = s.engine || inferEngine(s.model || s.voice || s.name, piper, espeak, kokoro);
    if (engine === "kokoro") {
      const wanted = s.model || s.name || s.voice;
      const match = kokoro.find((v) => v.name === wanted) || (wanted ? null : kokoro[0]);
      if (!match) fail("E_NO_VOICE", `Kokoro voice "${wanted || ""}" is not installed`, "run: logic-audio voices --install kokoro");
      return applyOverrides(match, s);
    }
    if (engine === "piper" || engine === "native") {
      const wanted = s.model || s.name || s.voice;
      const match = piper.find((v) => v.name === wanted || v.path === wanted) || (wanted ? null : piper[0]);
      if (!match) fail("E_NO_VOICE", `piper voice "${wanted || ""}" is not installed`, "run: logic-audio voices --install <name>");
      return applyOverrides(match, s);
    }
    if (engine === "espeak") {
      const name = s.voice || s.name || config.espeak?.voice || "en-us";
      return applyOverrides({ engine: "espeak", name, sampleRate: 22050, language: name }, s);
    }
    fail("E_USAGE", `cannot resolve voice object: ${JSON.stringify(wanted)}`);
  }

  if (!wanted) {
    if (kokoro.length) {
      const preferred = kokoro.find((v) => v.name === (config.kokoro?.voice || "am_michael")) || kokoro[0];
      return { ...preferred };
    }
    if (piper.length) return { ...piper[0] };
    if (espeak.length) {
      const name = config.espeak?.voice || espeak.find((v) => v.name === "en")?.name || espeak[0].name;
      return { engine: "espeak", name, sampleRate: 22050, language: name };
    }
    fail("E_NO_VOICE", "no voices are installed", "install a piper voice: logic-audio voices --install en_US-lessac-medium");
  }

  const text = String(wanted);
  if (config.voices?.[text]) return resolveVoice(normalizeSpec(config.voices[text]), config);

  if (isKokoroVoiceName(text) && !kokoro.some((v) => v.name === text)) {
    if (!kokoro.length) {
      fail("E_NO_VOICE", `Kokoro voice "${text}" needs the Kokoro-82M model`, "run: logic-audio voices --install kokoro");
    }
    fail("E_NO_VOICE", `Kokoro voice "${text}" is not installed`, `run: logic-audio voices --install kokoro:${text}`);
  }

  if (text.startsWith("piper:")) {
    const name = text.slice(6);
    const match = piper.find((v) => v.name === name);
    if (!match) fail("E_NO_VOICE", `piper voice "${name}" is not installed`, `run: logic-audio voices --install ${name}`);
    return { ...match };
  }
  if (text.startsWith("kokoro:")) {
    const name = text.slice(7);
    const match = kokoro.find((v) => v.name === name) || (!name ? kokoro[0] : null);
    if (!match) fail("E_NO_VOICE", `Kokoro voice "${name}" is not installed`, "run: logic-audio voices --install kokoro");
    return { ...match };
  }
  if (text === "kokoro") {
    if (!kokoro.length) fail("E_NO_VOICE", "Kokoro is not installed", "run: logic-audio voices --install kokoro");
    const preferred = kokoro.find((v) => v.name === (config.kokoro?.voice || "am_michael")) || kokoro[0];
    return { ...preferred };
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

  const kokoroMatch = kokoro.find((v) => v.name === text);
  if (kokoroMatch) return { ...kokoroMatch };

  const piperMatch = piper.find((v) => v.name === text);
  if (piperMatch) return { ...piperMatch };

  const espeakMatch = hasEspeakVoice(text, config);
  if (espeakMatch) return { engine: "espeak", name: espeakMatch.name, sampleRate: 22050, language: espeakMatch.name };

  if (["openai", "elevenlabs", "http"].includes(text)) return { engine: text, name: null };

  if (/^[a-z]{2}(-[a-z]{2,4})?$/i.test(text)) {
    return { engine: "espeak", name: text.toLowerCase(), sampleRate: 22050, language: text.toLowerCase() };
  }

  const names = [...kokoro.map((v) => v.name), ...piper.map((v) => v.name), ...espeak.map((v) => v.name)];
  const near = nearest(text, names);
  fail(
    "E_NO_VOICE",
    `voice "${text}" is not installed${near ? `, did you mean "${near}"?` : ""}`,
    `run: logic-audio voices    (or: logic-audio voices --install ${text})`
  );
}

function inferEngine(name, piper, espeak, kokoro = []) {
  if (!name) return kokoro.length ? "kokoro" : piper.length ? "piper" : "espeak";
  if (kokoro.some((v) => v.name === name)) return "kokoro";
  if (piper.some((v) => v.name === name)) return "piper";
  if (espeak.some((v) => v.name === name)) return "espeak";
  if (/^[a-z]{2}(-[a-z]{2,4})?$/i.test(name)) return "espeak";
  return piper.length ? "piper" : kokoro.length ? "kokoro" : "espeak";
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
  let styleMtime = 0;
  if (voice.path) {
    try {
      mtime = fs.statSync(voice.path).mtimeMs;
    } catch {
      /* ignore */
    }
  }
  if (voice.stylePath) {
    try {
      styleMtime = fs.statSync(voice.stylePath).mtimeMs;
    } catch {
      /* ignore */
    }
  }
  return hash(
    voice.engine,
    voice.name || "",
    voice.model || "",
    voice.path || "",
    voice.stylePath || "",
    String(mtime),
    String(styleMtime),
    voice.language || ""
  );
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

export function isKokoroVoiceName(name) {
  return /^(af|am|bf|bm|ef|em|ff|hf|hm|if|im|jf|jm|pf|pm|zf|zm)_[a-z0-9]+$/i.test(String(name));
}

export async function installKokoroVoice(name, config = DEFAULT_CONFIG, { dir = null, force = false, onProgress = null } = {}) {
  const raw = String(name);
  const voice = raw.includes(":") ? raw.split(":")[1] : isKokoroVoiceName(raw) ? raw : config.kokoro?.voice || "am_michael";
  const targetDir = path.join(path.resolve(expandHome(dir || defaultInstallDir(config))), "kokoro");
  ensureDir(targetDir);
  ensureDir(path.join(targetDir, "voices"));

  const files = [];
  const checksums = [];
  let skipped = true;
  const fetchFile = async (url, dest) => {
    if (fileExists(dest) && !force) return;
    skipped = false;
    const info = await download(url, dest, onProgress);
    files.push(dest);
    if (info) checksums.push({ file: dest, ...info });
  };

  const modelName = /^model[\w.-]*\.onnx$/i.test(path.basename(String(config.kokoro?.model || "")))
    ? path.basename(config.kokoro.model)
    : "model_q8f16.onnx";
  await fetchFile(`${KOKORO_BASE}/onnx/${modelName}`, path.join(targetDir, modelName));
  await fetchFile(`${KOKORO_BASE}/tokenizer.json`, path.join(targetDir, "tokenizer.json"));
  await fetchFile(`${KOKORO_BASE}/config.json`, path.join(targetDir, "config.json"));
  await fetchFile(`${KOKORO_BASE}/voices/${voice}.bin`, path.join(targetDir, "voices", `${voice}.bin`));

  kokoroCache = null;
  return {
    name: voice,
    dir: targetDir,
    files: [
      path.join(targetDir, modelName),
      path.join(targetDir, "voices", `${voice}.bin`),
    ],
    checksums,
    skipped,
  };
}

export async function installVoice(name, config = DEFAULT_CONFIG, { dir = null, force = false, onProgress = null } = {}) {
  if (String(name) === "kokoro" || String(name).startsWith("kokoro:") || isKokoroVoiceName(name)) {
    return installKokoroVoice(name, config, { dir, force, onProgress });
  }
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
  const checksums = [];
  const first = await download(onnxUrl, onnxFile, onProgress);
  if (first) checksums.push({ file: onnxFile, ...first });
  const second = await download(jsonUrl, jsonFile, onProgress);
  if (second) checksums.push({ file: jsonFile, ...second });
  piperCache = null;
  return { name: baseName, dir: targetDir, files: [onnxFile, jsonFile], checksums, skipped: false };
}

async function download(url, dest, onProgress, { attempts = 4, backoffMs = 1000 } = {}) {
  ensureDir(path.dirname(dest));
  const part = `${dest}.part`;
  const partMeta = `${part}.json`;
  const lockFile = `${dest}.lock`;
  const lock = acquireDownloadLock(lockFile, dest);
  try {
    let lastError = null;
    for (let attempt = 0; attempt < attempts; attempt++) {
      try {
        return await downloadAttempt(url, dest, part, partMeta, onProgress);
      } catch (err) {
        lastError = err;
        if (err?.code === "E_NETWORK" && /404|not found|not a piper/i.test(err.message)) break;
        if (attempt + 1 < attempts) {
          await new Promise((resolve) => setTimeout(resolve, backoffMs * (attempt + 1)));
        }
      }
    }
    throw lastError;
  } finally {
    try {
      fs.unlinkSync(lockFile);
    } catch {
      /* ignore */
    }
  }
}

async function downloadAttempt(url, dest, part, partMeta, onProgress) {
  if (fileExists(dest)) return { bytes: fs.statSync(dest).size, sha256: null, verified: null, skipped: true };
  let meta = null;
  try {
    meta = JSON.parse(fs.readFileSync(partMeta, "utf8"));
  } catch {
    meta = null;
  }
  let have = 0;
  try {
    have = fs.statSync(part).size;
  } catch {
    have = 0;
  }
  if (!meta || meta.url !== url) {
    have = 0;
    safeUnlink(part);
    meta = { url, startedAt: new Date().toISOString(), total: null, sha256: null };
    fs.writeFileSync(partMeta, JSON.stringify(meta));
  }

  const headers = {};
  if (have > 0) headers.Range = `bytes=${have}-`;
  let res;
  try {
    res = await fetch(url, { redirect: "follow", headers, signal: AbortSignal.timeout(15 * 60 * 1000) });
  } catch (err) {
    fail("E_NETWORK", `cannot download ${url}`, err.message);
  }

  if (res.status === 416 && have > 0 && meta.total && have === meta.total) {
    return finishDownload(part, dest, partMeta, meta, have, onProgress, true);
  }
  if (!res.ok && res.status !== 206) {
    fail("E_NETWORK", `download failed (${res.status} ${res.statusText}): ${url}`, res.status === 404 ? "check the voice id with: logic-audio voices --catalog" : "");
  }
  if (res.status === 200 && have > 0) {
    // The server ignored Range: start over rather than appending a second copy.
    safeUnlink(part);
    have = 0;
    meta.resumed = false;
  }

  const etag = String(res.headers.get("x-linked-etag") || res.headers.get("etag") || "")
    .replace(/^W\//, "")
    .replace(/"/g, "")
    .trim()
    .toLowerCase();
  const expected = /^[0-9a-f]{64}$/.test(etag) ? etag : null;
  const len = Number(res.headers.get("content-length") || 0);

  if (res.status === 206) {
    const range = String(res.headers.get("content-range") || "");
    const m = range.match(/^bytes\s+(\d+)-(\d+)\/(\d+|\*)$/i);
    if (!m || Number(m[1]) !== have) {
      safeUnlink(part);
      fail("E_NETWORK", `server sent an unexpected range for ${url}`, `expected bytes=${have}-, got "${range}"`);
    }
    meta.total = m[3] === "*" ? have + len : Number(m[3]);
    meta.sha256 = expected || meta.sha256 || null;
    fs.writeFileSync(partMeta, JSON.stringify(meta));
  } else {
    meta.total = len || null;
    meta.sha256 = expected || null;
    meta.resumed = false;
    fs.writeFileSync(partMeta, JSON.stringify(meta));
    have = 0;
  }

  const total = meta.total || 0;
  let received = have;
  const resumedNow = have > 0;
  const body = Readable.fromWeb(res.body);
  body.on("data", (chunk) => {
    received += chunk.length;
    if (onProgress) onProgress({ received, total, percent: total ? (received / total) * 100 : null, url, resumed: resumedNow });
  });
  try {
    await pipeline(body, fs.createWriteStream(part, { flags: have > 0 ? "a" : "w" }));
  } catch (err) {
    // A broken connection leaves the .part file in place; the next attempt
    // resumes from its current size.
    fail("E_NETWORK", `download interrupted: ${url}`, err.message);
  }

  const size = fs.statSync(part).size;
  if (meta.total && size !== meta.total) {
    fail("E_NETWORK", `incomplete download: ${url} (${size} of ${meta.total} bytes)`, "run the command again to resume");
  }
  return finishDownload(part, dest, partMeta, meta, size, onProgress, resumedNow);
}

function finishDownload(part, dest, partMeta, meta, size, onProgress, resumed) {
  const sha256 = hashFile(part);
  if (meta.sha256 && meta.sha256 !== sha256) {
    safeUnlink(part);
    safeUnlink(partMeta);
    fail("E_NETWORK", `checksum mismatch for ${dest}`, `expected sha256 ${meta.sha256}, got ${sha256}`);
  }
  fs.renameSync(part, dest);
  safeUnlink(partMeta);
  return { bytes: size, sha256, verified: meta.sha256 ? true : null, resumed: !!resumed };
}

function hashFile(file) {
  const h = crypto.createHash("sha256");
  const fd = fs.openSync(file, "r");
  try {
    const buf = Buffer.allocUnsafe(1024 * 1024);
    let n;
    while ((n = fs.readSync(fd, buf, 0, buf.length, null)) > 0) h.update(buf.subarray(0, n));
  } finally {
    fs.closeSync(fd);
  }
  return h.digest("hex");
}

function safeUnlink(file) {
  try {
    fs.unlinkSync(file);
  } catch {
    /* ignore */
  }
}

function acquireDownloadLock(file, dest) {
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const fd = fs.openSync(file, "wx", 0o600);
      fs.writeFileSync(fd, JSON.stringify({ pid: process.pid, at: new Date().toISOString() }) + "\n");
      fs.closeSync(fd);
      return true;
    } catch (err) {
      if (err.code !== "EEXIST") fail("E_IO", `cannot lock download target: ${dest}`, err.message);
      let held = null;
      try {
        held = JSON.parse(fs.readFileSync(file, "utf8"));
      } catch {
        held = null;
      }
      let alive = false;
      if (held?.pid) {
        try {
          process.kill(held.pid, 0);
          alive = held.pid !== process.pid;
        } catch {
          alive = false;
        }
      }
      if (alive) fail("E_BUSY", `download target is already in use by pid ${held.pid}: ${dest}`, "wait for it to finish");
      safeUnlink(file);
    }
  }
  fail("E_BUSY", `could not lock download target: ${dest}`, "remove the .lock file if no download is running");
}


export function voiceModelDirs() {
  return [...new Set([path.join(os.homedir(), "voices"), path.join(os.homedir(), ".local", "share", "piper")])];
}

// Exported for the resume/download regression test.
export const downloadFile = download;
