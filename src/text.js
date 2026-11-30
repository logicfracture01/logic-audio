import { fail } from "./util.js";

const ABBREVIATIONS = [
  "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "vs", "etc", "e.g", "i.e",
  "a.m", "p.m", "u.s", "u.k", "no", "fig", "approx", "dept", "est", "inc", "ltd",
  "co", "min", "max", "sec", "vol", "ch", "p", "pp", "ed", "rev", "gen", "gov",
  "sen", "rep", "capt", "lt", "col", "maj", "sgt", "hon", "pres", "supt",
];

const SENTINEL = "\u0000";

/** Remove the most common Markdown noise so an agent can pass prose directly. */
export function stripMarkdown(text) {
  let out = String(text);
  out = out.replace(/```[\s\S]*?```/g, (block) => block.replace(/```[a-zA-Z0-9_-]*\n?/g, "").replace(/```/g, ""));
  out = out.replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1");
  out = out.replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
  out = out.replace(/^\s{0,3}#{1,6}\s+/gm, "");
  out = out.replace(/^\s{0,3}>\s?/gm, "");
  out = out.replace(/^\s{0,3}(?:[-*+]|\d{1,3}[.)])\s+/gm, "");
  out = out.replace(/^\s{0,3}(?:[-*_]\s*){3,}$/gm, "");
  out = out.replace(/`([^`]+)`/g, "$1");
  out = out.replace(/(\*\*|__)(.*?)\1/g, "$2");
  out = out.replace(/(\*|_)(.*?)\1/g, "$2");
  out = out.replace(/~~(.*?)~~/g, "$1");
  out = out.replace(/<br\s*\/?>/gi, "\n");
  out = out.replace(/<\/?[a-zA-Z][^>]*>/g, "");
  out = out.replace(/\bhttps?:\/\/\S+/gi, "");
  out = out.replace(/\bwww\.\S+/gi, "");
  out = out.replace(/[ \t]+\n/g, "\n");
  out = out.replace(/\n{3,}/g, "\n\n");
  return out.trim();
}

export function decodeEntities(text) {
  const named = {
    amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ",
    mdash: "—", ndash: "–", hellip: "…", rsquo: "’", lsquo: "‘",
    ldquo: "“", rdquo: "”", copy: "©", reg: "®", trade: "™",
  };
  return String(text)
    .replace(/&#x([0-9a-f]+);/gi, (_, hex) => safeChar(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, dec) => safeChar(parseInt(dec, 10)))
    .replace(/&([a-z]+);/gi, (m, name) => named[name.toLowerCase()] ?? m);
}

function safeChar(code) {
  try {
    return String.fromCodePoint(code);
  } catch {
    return "";
  }
}

export function normalizeWhitespace(text) {
  return String(text)
    .replace(/\r\n?/g, "\n")
    .replace(/[ \t\f\v]+/g, " ")
    .replace(/ *\n */g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** Whole-word, case-insensitive pronunciation substitutions. */
export function applyLexicon(text, lexicon = {}) {
  if (!lexicon || !Object.keys(lexicon).length) return text;
  const entries = Object.entries(lexicon)
    .filter(([k]) => k && String(k).trim())
    .sort((a, b) => String(b[0]).length - String(a[0]).length);
  let out = String(text);
  for (const [from, to] of entries) {
    const pattern = String(from)
      .trim()
      .split(/\s+/)
      .map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
      .join("\\s+");
    const re = new RegExp(`(?<![\\p{L}\\p{N}])${pattern}(?![\\p{L}\\p{N}])`, "giu");
    out = out.replace(re, String(to));
  }
  return out;
}

/** Split prose into sentences without breaking "Dr. Smith" or "3.14". */
export function splitSentences(text) {
  let s = String(text);
  for (const abbr of ABBREVIATIONS) {
    const re = new RegExp(`\\b(${abbr.replace(/\./g, "\\.")})\\.`, "gi");
    s = s.replace(re, `$1${SENTINEL}`);
  }
  s = s.replace(/(\d)\.(\d)/g, `$1${SENTINEL}$2`);
  const parts = [];
  let last = 0;
  const re = /[.!?…]+(?:["'”’)\]]*)\s+/g;
  let m;
  while ((m = re.exec(s))) {
    const end = m.index + m[0].length;
    parts.push(s.slice(last, end));
    last = end;
  }
  if (last < s.length) parts.push(s.slice(last));
  return parts
    .map((p) => p.replaceAll(SENTINEL, ".").trim())
    .filter(Boolean);
}

/** Split one very long sentence at clause boundaries, then at spaces. */
export function splitLong(sentence, maxChars = 320) {
  const text = String(sentence).trim();
  if (text.length <= maxChars) return text ? [text] : [];
  const pieces = [];
  const clause = /([^;:—–,]+[;:—–,]?)/g;
  let current = "";
  const flush = () => {
    if (current.trim()) pieces.push(current.trim());
    current = "";
  };
  for (const match of text.matchAll(clause)) {
    const part = match[0];
    if ((current + part).length > maxChars && current) flush();
    current += part;
  }
  flush();
  const out = [];
  for (const piece of pieces) {
    if (piece.length <= maxChars) {
      out.push(piece);
      continue;
    }
    const words = piece.split(/\s+/);
    let line = "";
    for (const word of words) {
      if ((line + " " + word).length > maxChars && line) {
        out.push(line.trim());
        line = word;
      } else {
        line += (line ? " " : "") + word;
      }
    }
    if (line.trim()) out.push(line.trim());
  }
  return out;
}

export function tokenizeWords(text) {
  return [...String(text).matchAll(/\p{L}[\p{L}\p{M}'’\-]*|\p{N}+(?:[.,]\p{N}+)*/gu)].map((m) => m[0]);
}

/**
 * Approximate word timings. No TTS engine in this tool exposes phoneme-level
 * alignment, so words are distributed inside the measured sentence duration
 * weighted by length. `approximate: true` is reported alongside them.
 */
export function wordTimings(text, start, end) {
  const words = tokenizeWords(text);
  if (!words.length) return [];
  const weights = words.map((w) => Math.max(2, [...w].filter((ch) => /[\p{L}\p{N}]/u.test(ch)).length));
  const total = weights.reduce((a, b) => a + b, 0);
  const span = Math.max(0, end - start);
  let cursor = start;
  return words.map((word, i) => {
    const dur = (weights[i] / total) * span;
    const item = { word, start: round3(cursor), end: round3(cursor + dur) };
    cursor += dur;
    return item;
  });
}

function round3(n) {
  return Math.round(n * 1000) / 1000;
}

/** "ABC 123" -> "A B C one two three" (for <say-as interpret-as="characters">). */
export function spellOut(text) {
  const digits = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];
  return String(text)
    .split(/\s+/)
    .map((token) =>
      [...token]
        .map((ch) => (/[0-9]/.test(ch) ? digits[Number(ch)] : /[a-zA-Z]/.test(ch) ? ch.toUpperCase() : ""))
        .filter(Boolean)
        .join(" ")
    )
    .filter(Boolean)
    .join(" ");
}

export function assertText(text) {
  if (!text || !String(text).trim()) {
    fail("E_NO_TEXT", "no text to speak", "pass text as arguments, with --text, --file, or on stdin");
  }
  return String(text);
}
