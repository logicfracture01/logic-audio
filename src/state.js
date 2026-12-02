import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { VERSION, cacheDir, ensureDir, fail, hash, safeRm, fileSize } from "./util.js";

/**
 * Durable run state for crash recovery.
 *
 * A run lives in `<cache>/runs/<id>/`:
 *
 *   state.json      atomic snapshot: status, fingerprint, steps, artifacts
 *   journal.ndjson  append-only event log, safe to read after a truncation
 *   lock            pid/host lock; stale locks are recovered automatically
 *   work/           resumable intermediate files (chunks, chapter wavs, ...)
 *
 * Every step is idempotent and keyed by something stable (a content cache key,
 * a chapter number, an input path). A process that dies mid-step leaves the
 * step as "running"; the next resume marks it "interrupted", checks whether a
 * complete artifact exists, and retries only what is missing.
 */

export const STATE_SCHEMA = 1;

const MAX_LOCK_AGE_MS = 12 * 60 * 60 * 1000;
const TERMINAL = new Set(["done", "failed", "interrupted"]);

export function runsDir() {
  return path.join(cacheDir(), "runs");
}

export function runId(command = "run") {
  const d = new Date();
  const stamp =
    d.getFullYear() +
    String(d.getMonth() + 1).padStart(2, "0") +
    String(d.getDate()).padStart(2, "0") +
    "T" +
    String(d.getHours()).padStart(2, "0") +
    String(d.getMinutes()).padStart(2, "0") +
    String(d.getSeconds()).padStart(2, "0");
  const safe = String(command).replace(/[^a-z0-9_-]+/gi, "-").slice(0, 20) || "run";
  return `${stamp}-${safe}-${crypto.randomBytes(3).toString("hex")}`;
}

export function fingerprint(parts) {
  return hash("run-v1", VERSION, JSON.stringify(parts || {}));
}

function now() {
  return new Date().toISOString();
}

function pidAlive(pid) {
  if (!pid || !Number.isInteger(Number(pid))) return false;
  try {
    process.kill(Number(pid), 0);
    return true;
  } catch (err) {
    return err.code === "EPERM";
  }
}

/** Write JSON so a crash leaves either the old file or the new one, never half. */
export function writeJsonAtomic(file, value) {
  ensureDir(path.dirname(file));
  const tmp = path.join(path.dirname(file), `.tmp-${process.pid}-${crypto.randomBytes(4).toString("hex")}`);
  const fd = fs.openSync(tmp, "w", 0o600);
  try {
    fs.writeFileSync(fd, JSON.stringify(value, null, 2) + "\n");
    fs.fsyncSync(fd);
  } finally {
    fs.closeSync(fd);
  }
  fs.renameSync(tmp, file);
  try {
    const dfd = fs.openSync(path.dirname(file), "r");
    try {
      fs.fsyncSync(dfd);
    } finally {
      fs.closeSync(dfd);
    }
  } catch {
    /* directory fsync is not available on every platform */
  }
}

function appendEvent(file, event) {
  ensureDir(path.dirname(file));
  const line = JSON.stringify({ at: now(), pid: process.pid, ...event }) + "\n";
  const fd = fs.openSync(file, "a", 0o600);
  try {
    fs.writeFileSync(fd, line);
    fs.fsyncSync(fd);
  } finally {
    fs.closeSync(fd);
  }
}

/** Read the last complete JSON line(s); a crash may leave one partial line. */
export function readJournal(file) {
  let text = "";
  try {
    text = fs.readFileSync(file, "utf8");
  } catch {
    return [];
  }
  const events = [];
  for (const line of text.split("\n")) {
    if (!line.trim()) continue;
    try {
      events.push(JSON.parse(line));
    } catch {
      /* truncated trailing line: ignore */
    }
  }
  return events;
}

function readState(dir) {
  const file = path.join(dir, "state.json");
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch {
    return null;
  }
}

function sanitize(value, depth = 0) {
  if (value == null || depth > 8) return value ?? null;
  if (typeof value === "string") return value.length > 500 ? value.slice(0, 500) + "…" : value;
  if (typeof value === "number" || typeof value === "boolean") return value;
  if (Array.isArray(value)) return value.slice(0, 200).map((v) => sanitize(v, depth + 1));
  if (typeof value === "object") {
    const out = {};
    for (const [k, v] of Object.entries(value)) {
      if (/apikey|api_key|token|secret|password|authorization/i.test(k)) out[k] = "***";
      else out[k] = sanitize(v, depth + 1);
    }
    return out;
  }
  return null;
}

export function errorInfo(err) {
  return {
    code: err?.code || "E_INTERNAL",
    message: String(err?.message || err || "unknown error").slice(0, 2000),
    hint: String(err?.hint || "").slice(0, 2000),
  };
}

export function summarize(data) {
  if (!data) return null;
  return {
    id: data.id,
    command: data.command,
    status: data.status,
    createdAt: data.createdAt,
    updatedAt: data.updatedAt,
    pid: data.pid,
    host: data.host,
    output: data.input?.output || null,
    progress: data.progress || null,
    steps: Object.keys(data.steps || {}).length,
    doneSteps: Object.values(data.steps || {}).filter((s) => s.status === "done").length,
    resumeCount: data.resumeCount || 0,
    recoveries: data.recoveries || 0,
    error: data.error || null,
    dir: data.dir,
  };
}

export function listRuns({ command = null, status = null, limit = null } = {}) {
  const root = runsDir();
  let names = [];
  try {
    names = fs.readdirSync(root, { withFileTypes: true }).filter((e) => e.isDirectory() && !e.name.startsWith(".")).map((e) => e.name);
  } catch {
    return [];
  }
  const rows = [];
  for (const name of names) {
    const dir = path.join(root, name);
    const data = readState(dir);
    if (!data) continue;
    // A state left "running" by a process that is gone is effectively
    // interrupted, even before a resume rewrites it. Report that honestly.
    const effective = data.status === "running" && data.pid && !pidAlive(data.pid) ? "interrupted" : data.status;
    if (command && data.command !== command) continue;
    if (status && effective !== status) continue;
    rows.push({ ...summarize(data), status: effective, dir });
  }
  rows.sort((a, b) => String(b.updatedAt || "").localeCompare(String(a.updatedAt || "")));
  return limit ? rows.slice(0, limit) : rows;
}

export function findRun(ref, { command = null } = {}) {
  if (!ref || ref === true || ref === "last") {
    const rows = listRuns({ command }).filter((r) => r.status !== "done");
    if (!rows.length) return null;
    return path.join(runsDir(), rows[0].id);
  }
  const raw = String(ref);
  if (/[\\/]/.test(raw) || raw.endsWith(".json")) {
    const abs = path.resolve(raw);
    if (raw.endsWith(".json")) return path.dirname(abs);
    return abs;
  }
  const dir = path.join(runsDir(), raw);
  if (fs.existsSync(dir)) return dir;
  const match = listRuns({ command }).find((r) => r.id === raw || r.id.startsWith(raw));
  return match ? match.dir : null;
}

function acquireLock(dir, command) {
  const file = path.join(dir, "lock");
  const payload = { pid: process.pid, host: os.hostname(), command, at: now() };
  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      const fd = fs.openSync(file, "wx", 0o600);
      try {
        fs.writeFileSync(fd, JSON.stringify(payload) + "\n");
        fs.fsyncSync(fd);
      } finally {
        fs.closeSync(fd);
      }
      return { file, payload };
    } catch (err) {
      if (err.code !== "EEXIST") fail("E_IO", `cannot lock run state: ${file}`, err.message);
      let held = null;
      try {
        held = JSON.parse(fs.readFileSync(file, "utf8"));
      } catch {
        held = null;
      }
      const age = held?.at ? Date.now() - Date.parse(held.at) : MAX_LOCK_AGE_MS + 1;
      const live = held && held.pid !== process.pid && pidAlive(held.pid) && age < MAX_LOCK_AGE_MS;
      if (live) {
        fail(
          "E_BUSY",
          `run is already in use by pid ${held.pid} on ${held.host || "this host"}`,
          "wait for it to finish, or use --fresh to start a separate run"
        );
      }
      try {
        fs.renameSync(file, `${file}.stale-${Date.now()}`);
      } catch {
        /* another process may have recovered it first */
      }
    }
  }
  fail("E_BUSY", `could not acquire the run lock: ${file}`, "remove the lock file if no logic-audio process is running");
}

export class Run {
  constructor(dir, data) {
    this.dir = dir;
    this.data = data;
    this.statePath = path.join(dir, "state.json");
    this.journalPath = path.join(dir, "journal.ndjson");
    this.workDir = path.join(dir, "work");
    this.lock = null;
    this.closed = false;
  }

  static create({ command, input = {}, options = {}, parts = null, resume = null, statePath = null, fresh = false, onRecover = null }) {
    const fp = fingerprint({ command, input, options, parts });
    const wantResume = !fresh && (resume === true || resume === "last" || (resume && resume !== false) || !!statePath);

    let dir = null;
    let existing = null;
    if (wantResume) {
      if (statePath) {
        dir = resolveStateDir(statePath);
      } else {
        const ref = resume === true ? "last" : resume === "last" ? "last" : resume;
        dir = findRun(ref, { command });
        if (!dir) {
          fail(
            "E_STATE",
            ref === "last" ? `no interrupted ${command} run to resume` : `run "${ref}" was not found`,
            "start a normal run, or list saved runs with: logic-audio runs"
          );
        }
      }
      existing = readState(dir);
      if (!existing && statePath && !fs.existsSync(path.join(dir, "state.json"))) {
        // --state points at a new file: create there rather than refusing.
        dir = null;
        existing = null;
      } else if (!existing) {
        fail("E_STATE", `no readable run state at ${dir}`, "check the path, or omit --resume to start fresh");
      }
    } else if (!fresh) {
      // No --resume: always start a new run. The old one stays available.
      dir = null;
      existing = null;
    }

    if (existing) {
      if (existing.fingerprint && existing.fingerprint !== fp) {
        fail(
          "E_STATE",
          `run ${existing.id} was created for different input or options`,
          `resume it with the original command, or pass --fresh to start over (old state: ${dir})`
        );
      }
      const run = new Run(dir, existing);
      run.recover();
      run.data.status = "running";
      run.data.pid = process.pid;
      run.data.host = os.hostname();
      run.data.updatedAt = now();
      run.data.resumeCount = (run.data.resumeCount || 0) + 1;
      run.data.fingerprint = fp;
      run.lock = acquireLock(dir, command);
      run.save();
      run.event("resume", { resumeCount: run.data.resumeCount, recoveries: run.data.recoveries || 0 });
      if (onRecover) onRecover(run);
      return run;
    }

    dir = statePath ? resolveStateDir(statePath) : path.join(runsDir(), runId(command));
    ensureDir(dir);
    const data = {
      schema: STATE_SCHEMA,
      id: path.basename(dir),
      command,
      status: "running",
      createdAt: now(),
      updatedAt: now(),
      pid: process.pid,
      host: os.hostname(),
      version: VERSION,
      fingerprint: fp,
      input: sanitize(input),
      options: sanitize(options),
      progress: { completed: 0, total: null, unit: "step" },
      steps: {},
      artifacts: [],
      result: null,
      error: null,
      resumeCount: 0,
      recoveries: 0,
      dir,
    };
    const run = new Run(dir, data);
    run.lock = acquireLock(dir, command);
    run.save();
    run.event("create", { command, fingerprint: fp });
    return run;
  }

  /** Recover a state left running by a dead process. */
  recover() {
    const d = this.data;
    const live = d.pid && d.pid !== process.pid && pidAlive(d.pid) && Date.now() - Date.parse(d.updatedAt || 0) < MAX_LOCK_AGE_MS;
    if (live) {
      fail("E_BUSY", `run ${d.id} is still owned by pid ${d.pid}`, "wait for it to finish, or use --fresh");
    }
    let changed = false;
    if (d.status === "running") {
      d.status = "interrupted";
      d.recoveries = (d.recoveries || 0) + 1;
      changed = true;
    }
    for (const [id, step] of Object.entries(d.steps || {})) {
      if (step.status === "running") {
        d.steps[id] = { ...step, status: "interrupted", endedAt: now(), error: step.error || null };
        changed = true;
      } else if (step.status === "done" && step.file && !isUsableFile(step.file)) {
        d.steps[id] = { ...step, status: "missing", note: "artifact disappeared before resume" };
        changed = true;
      }
    }
    if (changed) {
      d.updatedAt = now();
      this.save();
      this.event("recover", { recoveries: d.recoveries || 0, status: d.status });
    }
  }

  save() {
    this.data.updatedAt = now();
    writeJsonAtomic(this.statePath, this.data);
    return this;
  }

  event(type, data = {}) {
    try {
      appendEvent(this.journalPath, { type, ...data });
    } catch {
      /* journal is diagnostic; never fail the render because of it */
    }
  }

  setProgress(patch) {
    this.data.progress = { ...(this.data.progress || {}), ...patch };
    this.save();
    this.event("progress", this.data.progress);
  }

  step(id) {
    return this.data.steps?.[id] || null;
  }

  beginStep(id, meta = {}) {
    const prev = this.step(id) || {};
    const step = {
      ...prev,
      ...meta,
      id,
      status: "running",
      attempts: (prev.attempts || 0) + 1,
      startedAt: now(),
      endedAt: null,
      error: null,
    };
    this.data.steps[id] = step;
    this.save();
    this.event("step-begin", { id, attempts: step.attempts, ...meta });
    return step;
  }

  completeStep(id, meta = {}) {
    const prev = this.step(id) || {};
    const step = { ...prev, ...meta, id, status: "done", endedAt: now() };
    this.data.steps[id] = step;
    this.save();
    this.event("step-done", { id, ...meta });
    return step;
  }

  skipStep(id, meta = {}) {
    this.data.steps[id] = { ...(this.step(id) || {}), ...meta, id, status: "done", skipped: true, endedAt: now() };
    this.save();
    this.event("step-skip", { id, ...meta });
  }

  failStep(id, err, meta = {}) {
    const prev = this.step(id) || {};
    this.data.steps[id] = { ...prev, ...meta, id, status: "failed", endedAt: now(), error: errorInfo(err) };
    this.save();
    this.event("step-fail", { id, error: errorInfo(err) });
  }

  /** True when a completed step still has a valid file on disk. */
  reusable(id) {
    const step = this.step(id);
    return !!step && step.status === "done" && (!step.file || isUsableFile(step.file));
  }

  addArtifact(artifact) {
    const list = (this.data.artifacts || []).filter((a) => a.path !== artifact.path);
    list.push({ ...artifact, at: now() });
    this.data.artifacts = list;
    return this;
  }

  done(result = null) {
    this.data.status = "done";
    this.data.endedAt = now();
    this.data.result = summarizeResult(result);
    this.data.progress = { ...(this.data.progress || {}), completed: this.data.progress?.total ?? this.data.progress?.completed ?? 0 };
    this.save();
    this.event("done", { result: this.data.result });
    this.release();
    return this;
  }

  fail(err) {
    this.data.status = "failed";
    this.data.endedAt = now();
    this.data.error = errorInfo(err);
    this.save();
    this.event("fail", this.data.error);
    this.release();
    return this;
  }

  interrupt() {
    if (this.data.status === "done" || this.data.status === "failed") return this;
    this.data.status = "interrupted";
    this.data.endedAt = now();
    this.save();
    this.event("interrupt");
    this.release();
    return this;
  }

  release() {
    if (this.closed) return;
    this.closed = true;
    try {
      if (this.lock?.file) fs.unlinkSync(this.lock.file);
    } catch {
      /* already gone */
    }
  }

  summary() {
    return summarize(this.data);
  }
}

function summarizeResult(result) {
  if (!result || typeof result !== "object") return null;
  const keep = [
    "output",
    "format",
    "duration",
    "bytes",
    "engine",
    "voice",
    "preset",
    "chunksCached",
    "chunkCount",
    "cached",
    "title",
    "totalDuration",
  ];
  const out = {};
  for (const k of keep) if (result[k] !== undefined) out[k] = result[k];
  if (Array.isArray(result.chapters)) out.chapters = result.chapters.length;
  return out;
}

export function resolveStateDir(value) {
  const abs = path.resolve(String(value));
  return abs.endsWith(".json") ? path.dirname(abs) : abs;
}

export function isUsableFile(file) {
  try {
    return fs.statSync(file).isFile() && fs.statSync(file).size > 0;
  } catch {
    return false;
  }
}

/** Keep the newest `keep` finished runs and remove the rest. Failed runs stay. */
export function cleanRuns({ keep = 20, all = false, failed = false, dryRun = false } = {}) {
  const rows = listRuns();
  const done = rows.filter((r) => r.status === "done");
  const failedRows = rows.filter((r) => r.status === "failed" || r.status === "interrupted");
  const remove = [];
  if (all) remove.push(...done);
  else if (keep >= 0) remove.push(...done.slice(keep));
  if (failed) remove.push(...failedRows);
  let bytesFreed = 0;
  const removed = [];
  for (const row of remove) {
    const size = dirSize(row.dir);
    if (!dryRun) safeRm(row.dir);
    bytesFreed += size;
    removed.push({ id: row.id, status: row.status, bytes: size });
  }
  return { removed, kept: rows.length - removed.length, bytes: bytesFreed };
}

function dirSize(dir) {
  let total = 0;
  const walk = (d) => {
    let list = [];
    try {
      list = fs.readdirSync(d, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of list) {
      const p = path.join(d, e.name);
      if (e.isDirectory()) walk(p);
      else {
        try {
          total += fs.statSync(p).size;
        } catch {
          /* ignore */
        }
      }
    }
  };
  walk(dir);
  return total;
}
