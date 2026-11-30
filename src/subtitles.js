import fs from "node:fs";
import path from "node:path";
import { formatTimestamp, ensureDir } from "./util.js";

const MAX_LINE = 42;

/** Split a long caption into <=2 line cues, keeping timings proportional. */
export function splitCues(segment) {
  const text = String(segment.text || "").replace(/\s+/g, " ").trim();
  if (!text) return [];
  const words = text.split(" ");
  const lines = [];
  let line = "";
  for (const word of words) {
    if ((line + " " + word).trim().length > MAX_LINE && line) {
      lines.push(line.trim());
      line = word;
    } else {
      line = (line ? line + " " : "") + word;
    }
  }
  if (line.trim()) lines.push(line.trim());

  const cues = [];
  for (let i = 0; i < lines.length; i += 2) {
    cues.push(lines.slice(i, i + 2).join("\n"));
  }
  if (cues.length <= 1) {
    return [{ start: segment.start, end: segment.end, text: cues[0] || text }];
  }
  const weights = cues.map((c) => c.replace(/\n/g, " ").length);
  const total = weights.reduce((a, b) => a + b, 0) || 1;
  const span = Math.max(0.1, segment.end - segment.start);
  let cursor = segment.start;
  return cues.map((cue, i) => {
    const dur = (weights[i] / total) * span;
    const out = { start: cursor, end: i === cues.length - 1 ? segment.end : cursor + dur, text: cue };
    cursor += dur;
    return out;
  });
}

export function buildSrt(segments) {
  const cues = segments.flatMap(splitCues);
  return (
    cues
      .map(
        (cue, i) =>
          `${i + 1}\n${formatTimestamp(cue.start, true)} --> ${formatTimestamp(cue.end, true)}\n${cue.text}\n`
      )
      .join("\n") + (cues.length ? "" : "")
  );
}

export function buildVtt(segments) {
  const cues = segments.flatMap(splitCues);
  return (
    "WEBVTT\n\n" +
    cues
      .map(
        (cue, i) =>
          `${i + 1}\n${formatTimestamp(cue.start, false)} --> ${formatTimestamp(cue.end, false)}\n${cue.text}\n`
      )
      .join("\n")
  );
}

export function writeSubtitles(file, segments, { format = null } = {}) {
  const fmt = format || (file.endsWith(".vtt") ? "vtt" : "srt");
  const body = fmt === "vtt" ? buildVtt(segments) : buildSrt(segments);
  ensureDir(path.dirname(path.resolve(file)));
  fs.writeFileSync(file, body, "utf8");
  return { file, format: fmt, cues: segments.flatMap(splitCues).length };
}
