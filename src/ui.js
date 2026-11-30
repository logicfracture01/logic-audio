import { formatDuration, bytes } from "./util.js";

const enabled = process.env.NO_COLOR ? false : process.stdout.isTTY;

const wrap = (open, close) => (s) => (enabled ? `\x1b[${open}m${s}\x1b[${close}m` : String(s));

export const c = {
  bold: wrap("1", "22"),
  dim: wrap("2", "22"),
  red: wrap("31", "39"),
  green: wrap("32", "39"),
  yellow: wrap("33", "39"),
  blue: wrap("34", "39"),
  magenta: wrap("35", "39"),
  cyan: wrap("36", "39"),
  gray: wrap("90", "39"),
};

export function banner() {
  return [
    "  ┌─────────────────────────────────────┐",
    "  │  L O G I C   A U D I O              │",
    "  │  speech, mastered · local-first     │",
    "  └─────────────────────────────────────┘",
  ].join("\n");
}

export function heading(text) {
  return `\n  ${c.bold(text)}`;
}

export function ok(text) {
  return `  ${c.green("✓")} ${text}`;
}

export function info(text) {
  return `  ${c.blue("•")} ${text}`;
}

export function warn(text) {
  return `  ${c.yellow("!")} ${text}`;
}

export function bad(text) {
  return `  ${c.red("✗")} ${text}`;
}

export function kv(pairs, indent = "  ") {
  const width = Math.max(...pairs.map(([k]) => k.length));
  return pairs.map(([k, v]) => `${indent}${c.gray(k.padEnd(width))}  ${v}`).join("\n");
}

export function table(headers, rows, { indent = "  " } = {}) {
  const widths = headers.map((h, i) => Math.max(h.length, ...rows.map((r) => String(r[i] ?? "").length)));
  const line = (cells, color = (x) => x) =>
    indent + cells.map((cell, i) => color(String(cell ?? "").padEnd(widths[i]))).join("  ");
  const out = [line(headers, c.gray)];
  out.push(indent + widths.map((w) => c.gray("─".repeat(w))).join("  "));
  for (const row of rows) out.push(line(row));
  return out.join("\n");
}

export function speechResult(data) {
  const bits = [
    c.green("✓"),
    c.bold(data.output),
    formatDuration(data.duration),
    `${data.engine} · ${data.voice}`,
    data.bytes ? bytes(data.bytes) : "",
    data.cached ? c.gray("cached") : "",
  ].filter(Boolean);
  return "  " + bits.join(c.gray("  ·  "));
}

export function progress(current, total, label = "synthesizing") {
  if (!enabled) return;
  const width = 18;
  const filled = Math.round((current / Math.max(total, 1)) * width);
  const bar = "█".repeat(filled) + "░".repeat(width - filled);
  process.stderr.write(`\r  ${c.cyan(bar)} ${current}/${total} ${c.gray(label)}   `);
  if (current >= total) process.stderr.write("\n");
}
