import { parseMarkup } from "./markup.js";
import { planFromBlocks } from "./speech.js";
import { fail, parsePause } from "./util.js";

/**
 * Parse a performance script. Speaker lines get their own voice:
 *
 *   @title The Long Night
 *   @preset audiobook
 *   @cast narrator=en_US-lessac-medium
 *   @cast alice=espeak:en-gb
 *
 *   ## Chapter One
 *   narrator: It was a cold night in the city.
 *   alice: [style whisper] Did you hear that?
 *   narrator: [pause 700] Nothing. Just the wind.
 */
export function parseScript(source, opts, config, { cast: cliCast = [], name = null } = {}) {
  const warnings = [];
  const cast = { ...(config.cast || {}) };
  let defaultVoice = opts.voice ?? config.voice ?? null;
  let defaultPreset = opts.preset || config.preset || "natural";
  let title = name || null;

  const applyCast = (value) => {
    for (const pair of String(value).split(/[,;]/)) {
      const idx = pair.indexOf("=");
      if (idx === -1) {
        warnings.push(`ignored cast entry "${pair.trim()}" (expected name=voice)`);
        continue;
      }
      const key = pair.slice(0, idx).trim().toLowerCase();
      const voice = pair.slice(idx + 1).trim();
      if (key && voice) cast[key] = voice;
    }
  };
  for (const entry of cliCast) applyCast(entry);

  const chapters = [];
  let current = { title: "Main", blocks: [] };
  let currentSpeaker = null;
  let unknownSpeakers = new Set();

  const finishChapter = () => {
    if (!current.blocks.some((b) => b.type === "text" && String(b.text).trim())) return;
    let plan;
    try {
      plan = planFromBlocks(current.blocks, opts, config, { basePresetName: defaultPreset });
    } catch (err) {
      if (err.code === "E_NO_TEXT") return;
      throw err;
    }
    chapters.push({
      title: current.title,
      items: plan.items,
      warnings: plan.warnings,
    });
  };

  const startChapter = (chapterTitle) => {
    finishChapter();
    current = { title: chapterTitle || `Chapter ${chapters.length + 1}`, blocks: [] };
    currentSpeaker = null;
  };

  const addLine = (line, speaker) => {
    const parsed = parseMarkup(line);
    for (const warning of parsed.warnings) {
      if (!warnings.includes(warning)) warnings.push(warning);
    }
    for (const block of parsed.blocks) {
      if (block.type === "text") {
        if (block.style.voice == null && speaker) {
          block.style.voice = cast[speaker.key] ?? null;
        }
        if (block.style.preset == null) block.style.preset = defaultPreset;
        current.blocks.push(block);
      } else if (block.type === "pause" || block.type === "paragraph") {
        current.blocks.push(block);
      }
    }
  };

  const lines = String(source).replace(/\r\n?/g, "\n").split("\n");
  for (const rawLine of lines) {
    const line = rawLine.replace(/\uFEFF/g, "");
    const trimmed = line.trim();
    if (!trimmed) {
      const last = current.blocks[current.blocks.length - 1];
      if (!last || last.type !== "paragraph") current.blocks.push({ type: "paragraph" });
      continue;
    }
    if (trimmed.startsWith("//")) continue;
    if (trimmed.startsWith("@")) {
      const m = trimmed.match(/^@([a-zA-Z_-]+)\s+(.*)$/);
      if (!m) continue;
      const key = m[1].toLowerCase();
      const value = m[2].trim().replace(/^["']|["']$/g, "");
      if (key === "title") title = value;
      else if (key === "voice") defaultVoice = value;
      else if (key === "preset" || key === "style") defaultPreset = value.toLowerCase();
      else if (key === "cast") applyCast(value);
      else if (key === "chapter") startChapter(value);
      else if (key === "pause" || key === "break") current.blocks.push({ type: "pause", ms: parsePause(value) });
      else warnings.push(`unknown script directive @${key}`);
      continue;
    }
    if (/^##\s+/.test(trimmed) || trimmed === "---") {
      startChapter(trimmed.replace(/^##\s+/, "") || `Chapter ${chapters.length + 1}`);
      continue;
    }
    if (trimmed.startsWith("#")) {
      if (/^#\s+\S/.test(trimmed)) {
        warnings.push(`ignored heading "${trimmed.replace(/^#\s+/, "")}": only ## starts a chapter`);
      }
      continue;
    }

    const speakerMatch = trimmed.match(/^([A-Za-z][\w .'’-]{0,30}?):\s+(.*)$/);
    let speaker = currentSpeaker;
    let text = trimmed;
    if (speakerMatch) {
      const rawName = speakerMatch[1].trim();
      const key = rawName.toLowerCase();
      const known = Object.prototype.hasOwnProperty.call(cast, key);
      const looksLikeName = !rawName.includes(" ") || rawName === rawName.toUpperCase();
      if (known || looksLikeName) {
        speaker = { key, name: rawName };
        text = speakerMatch[2];
        if (!known) {
          if (!unknownSpeakers.has(key)) {
            unknownSpeakers.add(key);
            warnings.push(`speaker "${rawName}" has no cast entry; using the default voice`);
          }
          cast[key] = defaultVoice;
        }
        currentSpeaker = speaker;
      }
    }
    addLine(text, speaker);
  }
  finishChapter();

  if (!chapters.length) {
    fail("E_NO_TEXT", "the script has no speakable lines", "write lines like: narrator: Hello there.");
  }

  return { title, chapters, cast, defaultVoice, defaultPreset, warnings: [...new Set(warnings)] };
}

export function mergeChapterItems(chapters, { chapterPause = 1200 } = {}) {
  const items = [];
  chapters.forEach((chapter, i) => {
    if (i > 0 && chapterPause > 0) items.push({ kind: "pause", ms: chapterPause });
    items.push(...chapter.items);
  });
  return items;
}
