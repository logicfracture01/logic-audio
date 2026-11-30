import { fail, parsePause, clamp } from "./util.js";
import { decodeEntities, spellOut } from "./text.js";

export const DEFAULT_STYLE = Object.freeze({
  rate: 1,
  pitch: 0,
  volume: 0,
  voice: null,
  preset: null,
});

export function looksLikeSsml(text) {
  return /<speak[\s>]/i.test(text) || /<(?:prosody|break|voice|emphasis|say-as|phoneme|sub)[\s/>]/i.test(text);
}

/**
 * Parse the lightweight performance markup ([pause 500], [rate 0.9], [voice x])
 * or a practical subset of SSML. Returns a flat list of blocks:
 *   { type: "text", text, style }
 *   { type: "pause", ms }
 *   { type: "paragraph" }
 */
export function parseMarkup(input, { ssml = false } = {}) {
  const text = String(input ?? "");
  if (ssml || looksLikeSsml(text)) return parseSsml(text);
  return parseBrackets(text);
}

export function parseBrackets(input) {
  const warnings = [];
  const blocks = [];
  const state = { style: { ...DEFAULT_STYLE }, frames: [] };

  const addText = (raw) => {
    if (!raw) return;
    if (!raw.trim() && !raw.includes("\n")) return;
    const last = blocks[blocks.length - 1];
    if (last && last.type === "text" && sameStyle(last.style, state.style)) {
      last.text += raw;
    } else {
      blocks.push({ type: "text", text: raw, style: { ...state.style } });
    }
  };

  const push = (tag, changes) => {
    const prev = {};
    for (const [k, v] of Object.entries(changes)) {
      prev[k] = state.style[k];
      state.style[k] = v;
    }
    state.frames.push({ tag, prev });
  };

  const pop = (tag) => {
    for (let i = state.frames.length - 1; i >= 0; i--) {
      if (state.frames[i].tag !== tag) continue;
      const frame = state.frames[i];
      for (const [k, v] of Object.entries(frame.prev)) state.style[k] = v;
      state.frames.splice(i, 1);
      return;
    }
  };

  const re = /\[(\/?)([a-zA-Z][a-zA-Z0-9_-]*)(?:\s+([^\]\n]*))?\]/g;
  let last = 0;
  let m;
  while ((m = re.exec(input))) {
    addText(input.slice(last, m.index));
    last = m.index + m[0].length;

    const closing = m[1] === "/";
    const tag = m[2].toLowerCase();
    const rawValue = (m[3] || "").trim().replace(/^["']|["']$/g, "");

    if (!KNOWN_TAGS.has(tag)) {
      addText(m[0]); // keep unknown brackets, e.g. espeak [[phonemes]]
      continue;
    }

    if (closing) {
      pop(tag);
      continue;
    }

    switch (tag) {
      case "pause":
      case "break":
      case "silence": {
        const ms = rawValue ? parsePause(rawValue, `[${tag}]`) : 300;
        blocks.push({ type: "pause", ms });
        break;
      }
      case "paragraph":
      case "p":
        blocks.push({ type: "paragraph" });
        break;
      case "rate":
      case "speed":
        if (!rawValue) push(tag, { rate: DEFAULT_STYLE.rate });
        else push(tag, { rate: parseRate(rawValue) });
        break;
      case "pitch":
        if (!rawValue) push(tag, { pitch: DEFAULT_STYLE.pitch });
        else push(tag, { pitch: parsePitch(rawValue) });
        break;
      case "volume":
      case "vol":
        if (!rawValue) push(tag, { volume: DEFAULT_STYLE.volume });
        else push(tag, { volume: parseVolume(rawValue) });
        break;
      case "voice":
        if (!rawValue) push(tag, { voice: null });
        else push(tag, { voice: rawValue });
        break;
      case "preset":
      case "style": {
        if (!rawValue) push(tag, { preset: null });
        else {
          push(tag, { preset: rawValue.toLowerCase() });
          if (!rawValue.toLowerCase()) warnings.push(`empty [${tag}] ignored`);
        }
        break;
      }
      case "reset":
        state.style = { ...DEFAULT_STYLE };
        state.frames = [];
        break;
      case "phoneme":
        warnings.push("[phoneme] needs a value; use SSML <phoneme ph=\"...\">");
        break;
      default:
        addText(m[0]);
    }
  }
  addText(input.slice(last));
  return finalize(blocks, warnings, "markup");
}

const KNOWN_TAGS = new Set([
  "pause", "break", "silence", "paragraph", "p", "rate", "speed", "pitch",
  "volume", "vol", "voice", "preset", "style", "reset", "phoneme",
]);

function parseSsml(input) {
  const warnings = [];
  const blocks = [];
  let text = String(input);
  text = text.replace(/<\?[\s\S]*?\?>/g, "").replace(/<!--[\s\S]*?-->/g, "");

  text = text.replace(/<sub\s+[^>]*alias\s*=\s*("([^"]*)"|'([^']*)')[^>]*>[\s\S]*?<\/sub>/gi, (_, _q, a, b) => a ?? b ?? "");
  text = text.replace(/<say-as\s+[^>]*interpret-as\s*=\s*("characters"|'characters'|"spell-out"|'spell-out')[^>]*>([\s\S]*?)<\/say-as>/gi, (_, _q, inner) =>
    spellOut(decodeEntities(inner))
  );
  text = text.replace(/<phoneme\s+[^>]*ph\s*=\s*("([^"]*)"|'([^']*)')[^>]*>[\s\S]*?<\/phoneme>/gi, (_, _q, a, b) => `[[${a ?? b ?? ""}]]`);
  text = text.replace(/<audio\s+[^>]*>[\s\S]*?<\/audio>/gi, () => {
    warnings.push("<audio> is not supported; its content was skipped");
    return "";
  });

  const state = { style: { ...DEFAULT_STYLE }, frames: [] };
  const addText = (raw) => {
    if (!raw) return;
    if (!raw.trim() && !raw.includes("\n")) return;
    const last = blocks[blocks.length - 1];
    if (last && last.type === "text" && sameStyle(last.style, state.style)) last.text += raw;
    else blocks.push({ type: "text", text: raw, style: { ...state.style } });
  };
  const push = (tag, changes) => {
    const prev = {};
    for (const [k, v] of Object.entries(changes)) {
      prev[k] = state.style[k];
      state.style[k] = v;
    }
    state.frames.push({ tag, prev });
  };
  const pop = (tag) => {
    for (let i = state.frames.length - 1; i >= 0; i--) {
      if (state.frames[i].tag !== tag) continue;
      const frame = state.frames[i];
      for (const [k, v] of Object.entries(frame.prev)) state.style[k] = v;
      state.frames.splice(i, 1);
      return;
    }
  };

  const tagRe = /<[^>]*>|[^<]+/g;
  let m;
  while ((m = tagRe.exec(text))) {
    const token = m[0];
    if (!token.startsWith("<")) {
      addText(decodeEntities(token));
      continue;
    }
    const closing = /^<\//.test(token);
    const nameMatch = token.match(/^<\/?\s*([a-zA-Z][\w:.-]*)/);
    if (!nameMatch) continue;
    const name = nameMatch[1].toLowerCase().split(":").pop();
    if (closing) {
      if (name === "p") blocks.push({ type: "paragraph" });
      pop(name);
      continue;
    }
    const attrs = parseAttrs(token);
    const selfClosing = /\/>\s*$/.test(token);

    switch (name) {
      case "speak":
      case "s":
      case "mark":
      case "w":
        break;
      case "break": {
        const time = attrs.time || attrs["time"];
        const strength = (attrs.strength || "medium").toLowerCase();
        if (time) blocks.push({ type: "pause", ms: parsePause(time, "<break>") });
        else blocks.push({ type: "pause", ms: strength === "none" ? 0 : strength === "weak" || strength === "x-weak" ? 200 : strength === "strong" || strength === "x-strong" ? 900 : 500 });
        break;
      }
      case "p":
        break;
      case "prosody": {
        const changes = {};
        if (attrs.rate) changes.rate = parseRate(attrs.rate);
        if (attrs.pitch) changes.pitch = parsePitch(attrs.pitch);
        if (attrs.volume) changes.volume = parseVolume(attrs.volume);
        if (Object.keys(changes).length) push("prosody", changes);
        break;
      }
      case "voice":
        push("voice", { voice: attrs.name || null });
        break;
      case "emphasis": {
        const level = (attrs.level || "moderate").toLowerCase();
        push("emphasis", level === "strong" || level === "reduced"
          ? { volume: level === "reduced" ? -2 : 2, rate: level === "reduced" ? 1.02 : 0.96 }
          : { volume: 1, rate: 0.99 });
        break;
      }
      default:
        if (!warnings.some((w) => w.includes(`<${name}>`))) warnings.push(`<${name}> is not supported and was ignored`);
    }
  }

  return finalize(blocks, warnings, "ssml");
}

function parseAttrs(tag) {
  const attrs = {};
  for (const m of tag.matchAll(/([\w:-]+)\s*=\s*("([^"]*)"|'([^']*)')/g)) {
    attrs[m[1].toLowerCase()] = m[3] ?? m[4] ?? "";
  }
  return attrs;
}

function finalize(blocks, warnings, mode) {
  // Collapse consecutive pause blocks and drop leading/trailing empty text.
  const out = [];
  for (const block of blocks) {
    if (block.type === "text") {
      block.text = block.text.replace(/[ \t]+/g, " ").replace(/ *\n */g, "\n");
      if (!block.text.trim()) continue;
      out.push(block);
    } else if (block.type === "pause") {
      if (block.ms <= 0) continue;
      const prev = out[out.length - 1];
      if (prev && prev.type === "pause") prev.ms += block.ms;
      else out.push(block);
    } else out.push(block);
  }
  return { blocks: out, warnings, mode };
}

function sameStyle(a, b) {
  return a.rate === b.rate && a.pitch === b.pitch && a.volume === b.volume && a.voice === b.voice && a.preset === b.preset;
}

export function parseRate(value) {
  const v = String(value).trim().toLowerCase();
  const named = { "x-slow": 0.7, slow: 0.85, medium: 1, normal: 1, fast: 1.15, "x-fast": 1.3 };
  if (named[v] !== undefined) return named[v];
  if (v.endsWith("%")) return clamp(Number.parseFloat(v) / 100, 0.25, 4);
  const n = Number.parseFloat(v);
  if (!Number.isFinite(n)) fail("E_USAGE", `rate must be 0.5-2, 90% or slow/fast, got "${value}"`);
  return clamp(n, 0.25, 4);
}

export function parsePitch(value) {
  const v = String(value).trim().toLowerCase();
  const named = { "x-low": -4, low: -2, medium: 0, normal: 0, high: 2, "x-high": 4 };
  if (named[v] !== undefined) return named[v];
  if (v.endsWith("st")) {
    const n = Number.parseFloat(v.slice(0, -2));
    if (!Number.isFinite(n)) fail("E_USAGE", `pitch must be semitones like +2st, got "${value}"`);
    return clamp(n, -12, 12);
  }
  if (v.endsWith("%")) {
    const n = Number.parseFloat(v) / 100;
    if (!Number.isFinite(n) || n <= 0) fail("E_USAGE", `pitch percentage must be positive, got "${value}"`);
    return clamp(12 * Math.log2(n), -12, 12);
  }
  const n = Number.parseFloat(v);
  if (!Number.isFinite(n)) fail("E_USAGE", `pitch must be semitones like -2 or +2st, got "${value}"`);
  return clamp(n, -12, 12);
}

export function parseVolume(value) {
  const v = String(value).trim().toLowerCase();
  const named = { silent: -60, "x-soft": -12, soft: -6, medium: 0, normal: 0, loud: 6, "x-loud": 12 };
  if (named[v] !== undefined) return named[v];
  if (v.endsWith("db")) {
    const n = Number.parseFloat(v.slice(0, -2));
    if (!Number.isFinite(n)) fail("E_USAGE", `volume must be dB like -3dB, got "${value}"`);
    return clamp(n, -60, 12);
  }
  if (v.endsWith("%")) {
    const pct = Number.parseFloat(v) / 100;
    if (!Number.isFinite(pct)) fail("E_USAGE", `volume must be a percentage or dB, got "${value}"`);
    if (pct <= 0) return -60;
    return clamp(20 * Math.log10(pct), -60, 12);
  }
  const n = Number.parseFloat(v);
  if (!Number.isFinite(n)) fail("E_USAGE", `volume must be dB like -3, got "${value}"`);
  return clamp(n, -60, 12);
}
