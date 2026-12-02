import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import crypto from "node:crypto";

export const VERSION = "0.4.0";

export const EXIT = {
  OK: 0,
  INTERNAL: 1,
  USAGE: 2,
  NOT_FOUND: 3,
  ENGINE: 4,
  IO: 5,
  FFMPEG: 6,
  NETWORK: 7,
  RESOURCE: 8,
  STATE: 9,
  BUSY: 10,
  LIMIT: 11,
};

export class LogicError extends Error {
  constructor(code, message, hint = "") {
    super(message);
    this.name = "LogicError";
    this.code = code;
    this.hint = hint;
  }
}

export function fail(code, message, hint) {
  throw new LogicError(code, message, hint);
}

export function exitCodeFor(err) {
  switch (err?.code) {
    case "E_USAGE":
    case "E_NO_TEXT":
      return EXIT.USAGE;
    case "E_NOT_FOUND":
    case "E_NO_VOICE":
      return EXIT.NOT_FOUND;
    case "E_ENGINE":
      return EXIT.ENGINE;
    case "E_IO":
      return EXIT.IO;
    case "E_FFMPEG":
      return EXIT.FFMPEG;
    case "E_NETWORK":
      return EXIT.NETWORK;
    case "E_RESOURCE":
      return EXIT.RESOURCE;
    case "E_STATE":
      return EXIT.STATE;
    case "E_BUSY":
      return EXIT.BUSY;
    case "E_LIMIT":
      return EXIT.LIMIT;
    default:
      return EXIT.INTERNAL;
  }
}

export function clamp(n, min, max) {
  return Math.min(max, Math.max(min, n));
}

export function round(n, places = 3) {
  const f = 10 ** places;
  return Math.round(n * f) / f;
}

export function parseNumber(value, name = "value") {
  const n = typeof value === "number" ? value : Number(String(value).trim());
  if (!Number.isFinite(n)) fail("E_USAGE", `${name} must be a number, got "${value}"`);
  return n;
}

/** "500", "500ms", "0.5s", "1m" -> milliseconds */
export function parsePause(value, name = "pause") {
  const s = String(value).trim().toLowerCase();
  const m = s.match(/^([0-9]*\.?[0-9]+)\s*(ms|s|m)?$/);
  if (!m) fail("E_USAGE", `${name} must look like 250, 250ms, 0.25s or 1m, got "${value}"`);
  const n = Number(m[1]);
  const unit = m[2] || "ms";
  return unit === "s" ? n * 1000 : unit === "m" ? n * 60000 : n;
}

/** "1.5", "90s", "1m30s", "2:10", "00:02:10.5" -> seconds */
export function parseTime(value, name = "time") {
  const s = String(value).trim();
  if (/^\d+:\d{1,2}(:\d{1,2}(\.\d+)?)?$/.test(s)) {
    const parts = s.split(":").map(Number);
    let sec = 0;
    for (const p of parts) sec = sec * 60 + p;
    return sec;
  }
  const m = s.toLowerCase().match(/^(?:(\d+(?:\.\d+)?)h)?(?:(\d+(?:\.\d+)?)m)?(?:(\d+(?:\.\d+)?)s)?$/);
  if (m && (m[1] || m[2] || m[3])) {
    return Number(m[1] || 0) * 3600 + Number(m[2] || 0) * 60 + Number(m[3] || 0);
  }
  const n = Number(s);
  if (Number.isFinite(n)) return n;
  fail("E_USAGE", `${name} must look like 1.5, 90s, 1m30s or 00:02:10, got "${value}"`);
}

export function formatDuration(seconds) {
  if (!Number.isFinite(seconds)) return "—";
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = seconds % 60;
  if (h) return `${h}:${String(m).padStart(2, "0")}:${s.toFixed(1).padStart(4, "0")}`;
  return `${m}:${s.toFixed(1).padStart(4, "0")}`;
}

export function formatTimestamp(seconds, comma = true) {
  if (!Number.isFinite(seconds) || seconds < 0) seconds = 0;
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = Math.floor(seconds % 60);
  const ms = Math.round((seconds - Math.floor(seconds)) * 1000);
  const carry = ms === 1000 ? 1 : 0;
  const ss = String(s + carry).padStart(2, "0");
  const mmm = String(carry ? 0 : ms).padStart(3, "0");
  return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${ss}${comma ? "," : "."}${mmm}`;
}

export function hash(...parts) {
  const h = crypto.createHash("sha256");
  for (const p of parts) h.update(typeof p === "string" ? p : JSON.stringify(p));
  return h.digest("hex");
}

export function expandHome(p) {
  if (!p) return p;
  if (p === "~") return os.homedir();
  if (p.startsWith("~/")) return path.join(os.homedir(), p.slice(2));
  return p;
}

export function configDir() {
  return expandHome(process.env.LOGIC_AUDIO_CONFIG_DIR || path.join(process.env.XDG_CONFIG_HOME || path.join(os.homedir(), ".config"), "logic-audio"));
}

export function cacheDir() {
  return expandHome(process.env.LOGIC_AUDIO_CACHE_DIR || path.join(process.env.XDG_CACHE_HOME || path.join(os.homedir(), ".cache"), "logic-audio"));
}

export function dataDir() {
  return expandHome(process.env.LOGIC_AUDIO_DATA_DIR || path.join(process.env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share"), "logic-audio"));
}

export function ensureDir(dir) {
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

export function fileExists(p) {
  try {
    fs.accessSync(p, fs.constants.R_OK);
    return true;
  } catch {
    return false;
  }
}

export function fileSize(p) {
  try {
    return fs.statSync(p).size;
  } catch {
    return 0;
  }
}

export function safeUnlink(p) {
  try {
    fs.unlinkSync(p);
  } catch {
    /* ignore */
  }
}

export function safeRm(dir) {
  try {
    fs.rmSync(dir, { recursive: true, force: true });
  } catch {
    /* ignore */
  }
}

export function atomicWriteFile(dest, data) {
  ensureDir(path.dirname(dest));
  const tmp = path.join(path.dirname(dest), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
  fs.writeFileSync(tmp, data);
  fs.renameSync(tmp, dest);
  return dest;
}

export function slugify(s, fallback = "audio") {
  const out = String(s || "")
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 60);
  return out || fallback;
}

export function readStdin() {
  return new Promise((resolve, reject) => {
    if (process.stdin.isTTY) {
      resolve("");
      return;
    }
    let data = "";
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk) => (data += chunk));
    process.stdin.on("end", () => resolve(data));
    process.stdin.on("error", reject);
  });
}

export function bytes(n) {
  if (!Number.isFinite(n)) return "—";
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(1)} MB`;
  return `${(n / 1024 ** 3).toFixed(2)} GB`;
}

export function which(bin) {
  for (const dir of (process.env.PATH || "").split(path.delimiter)) {
    if (!dir) continue;
    const p = path.join(dir, bin);
    try {
      fs.accessSync(p, fs.constants.X_OK);
      return p;
    } catch {
      /* keep looking */
    }
  }
  return null;
}

export function nearest(word, list) {
  if (!word || !list?.length) return null;
  const w = String(word).toLowerCase();
  let best = null;
  let bestScore = Infinity;
  for (const item of list) {
    const s = String(item).toLowerCase();
    const d = levenshtein(w, s);
    if (d < bestScore) {
      bestScore = d;
      best = item;
    }
  }
  return bestScore <= Math.max(2, Math.floor(w.length / 3)) ? best : null;
}

function levenshtein(a, b) {
  const m = a.length;
  const n = b.length;
  let prev = Array.from({ length: n + 1 }, (_, i) => i);
  for (let i = 1; i <= m; i++) {
    const cur = [i];
    for (let j = 1; j <= n; j++) {
      cur[j] = Math.min(prev[j] + 1, cur[j - 1] + 1, prev[j - 1] + (a[i - 1] === b[j - 1] ? 0 : 1));
    }
    prev = cur;
  }
  return prev[n];
}
