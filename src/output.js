import { VERSION, LogicError } from "./util.js";

let cfg = { json: false, quiet: false, verbose: false };
const loadedAt = Date.now();

export function configure(next = {}) {
  cfg = { ...cfg, ...next };
}

export function isJson() {
  return cfg.json;
}

export function isQuiet() {
  return cfg.quiet;
}

export function isVerbose() {
  return cfg.verbose;
}

export function human(line = "") {
  if (cfg.json || cfg.quiet) return;
  process.stdout.write(line + "\n");
}

export function debug(line = "") {
  if (!cfg.verbose || cfg.json || cfg.quiet) return;
  process.stderr.write(line + "\n");
}

export function emit(command, data, warnings = [], startedAt = Date.now()) {
  if (cfg.json) {
    const envelope = {
      ok: true,
      command,
      version: VERSION,
      elapsedMs: Date.now() - startedAt,
    };
    if (warnings.length) envelope.warnings = warnings;
    envelope.data = data;
    process.stdout.write(JSON.stringify(envelope, null, 2) + "\n");
  } else if (warnings.length) {
    for (const w of warnings) if (!cfg.quiet) process.stderr.write(`  warn: ${w}\n`);
  }
  return data;
}

export function emitError(command, err) {
  const code = err?.code || "E_INTERNAL";
  const message = err?.message || String(err);
  const hint = err?.hint || "";
  if (cfg.json) {
    const envelope = {
      ok: false,
      command,
      version: VERSION,
      elapsedMs: Date.now() - loadedAt,
      error: { code, message },
    };
    if (hint) envelope.error.hint = hint;
    if (err?.runId) envelope.error.runId = err.runId;
    if (err?.stateDir) envelope.error.stateDir = err.stateDir;
    process.stdout.write(JSON.stringify(envelope, null, 2) + "\n");
    return;
  }
  if (cfg.quiet) return;
  process.stderr.write(`\n  [${code}] ${message}\n`);
  if (hint) process.stderr.write(`  hint: ${hint}\n`);
  if (process.env.LOGIC_AUDIO_DEBUG) {
    process.stderr.write(`\n${err?.stack || err}\n`);
  }
}

export { LogicError };
