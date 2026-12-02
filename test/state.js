#!/usr/bin/env node
/**
 * Crash-recovery and resumable-download regression tests.
 *
 * Run directly (`node test/state.js`) or through test/smoke.js. Uses a local
 * HTTP server, so it needs no network and no audio tools.
 */
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import http from "node:http";
import crypto from "node:crypto";

const work = fs.mkdtempSync(path.join(os.tmpdir(), "logic-audio-state-"));
process.env.LOGIC_AUDIO_CACHE_DIR = path.join(work, "cache");

const { Run, listRuns, findRun, cleanRuns, runsDir } = await import("../src/state.js");

let passed = 0;
let failed = 0;
const failures = [];
async function test(name, fn) {
  try {
    await fn();
    passed++;
    process.stdout.write(`  ok   ${name}\n`);
  } catch (err) {
    failed++;
    failures.push({ name, err });
    process.stdout.write(`  FAIL ${name}\n       ${String(err.message || err).split("\n").join("\n       ")}\n`);
  }
}
function assert(cond, message) {
  if (!cond) throw new Error(message || "assertion failed");
}
function equal(a, b, message) {
  if (a !== b) throw new Error(`${message || "not equal"}: expected ${JSON.stringify(b)}, got ${JSON.stringify(a)}`);
}
function exists(file) {
  assert(fs.existsSync(file), `missing ${file}`);
}

function makeRun(overrides = {}) {
  return Run.create({
    command: "say",
    input: { output: path.join(work, "out.wav"), chars: 12 },
    options: { voice: "test" },
    parts: { text: "hello" },
    ...overrides,
  });
}

await test("run state is written atomically and records steps", async () => {
  const run = makeRun();
  const state = path.join(run.dir, "state.json");
  exists(state);
  equal(JSON.parse(fs.readFileSync(state, "utf8")).status, "running");
  const tmp = fs.readdirSync(run.dir).filter((n) => n.startsWith(".tmp-"));
  equal(tmp.length, 0, "no leftover temp state files");
  run.beginStep("chunk:a", { chars: 5 });
  run.completeStep("chunk:a", { file: path.join(work, "a.wav"), duration: 1.2 });
  const saved = JSON.parse(fs.readFileSync(state, "utf8"));
  equal(saved.steps["chunk:a"].status, "done");
  equal(saved.steps["chunk:a"].attempts, 1);
  run.release();
});

await test("a dead run is recovered and finished steps are reusable", async () => {
  const run = makeRun({ parts: { text: "resume-me" } });
  const id = run.data.id;
  const dir = run.dir;
  const audio = path.join(work, "chunk.wav");
  fs.writeFileSync(audio, Buffer.alloc(1024, 7));
  run.completeStep("chunk:a", { file: audio, duration: 1 });
  // Simulate a crash: no fail(), no release(), no interrupt().
  const resumed = Run.create({
    command: "say",
    input: { output: path.join(work, "out.wav"), chars: 12 },
    options: { voice: "test" },
    parts: { text: "resume-me" },
    resume: id,
  });
  equal(resumed.data.status, "running");
  assert(resumed.data.resumeCount >= 1, "resume count");
  assert(resumed.data.recoveries >= 1, "recovery count");
  assert(resumed.reusable("chunk:a"), "completed step stays reusable");
  resumed.release();
  exists(path.join(dir, "journal.ndjson"));
});

await test("resume refuses a different input or option set", async () => {
  const run = makeRun({ parts: { text: "original" } });
  const id = run.data.id;
  run.release();
  let err = null;
  try {
    Run.create({
      command: "say",
      input: { output: path.join(work, "other.wav"), chars: 12 },
      options: { voice: "different" },
      parts: { text: "changed" },
      resume: id,
    });
  } catch (e) {
    err = e;
  }
  assert(err, "expected a mismatch error");
  equal(err.code, "E_STATE");
});

await test("stale locks are recovered automatically", async () => {
  const run = makeRun({ parts: { text: "stale-lock" } });
  const id = run.data.id;
  run.release();
  fs.writeFileSync(path.join(run.dir, "lock"), JSON.stringify({ pid: 999999, at: new Date().toISOString() }));
  const resumed = Run.create({
    command: "say",
    input: { output: path.join(work, "out.wav"), chars: 12 },
    options: { voice: "test" },
    parts: { text: "stale-lock" },
    resume: id,
  });
  equal(resumed.data.id, id);
  resumed.release();
});

await test("runs list, find and clean keep failed runs", async () => {
  const rows = listRuns();
  assert(rows.length >= 2, "listed runs");
  const found = findRun("last", { command: "say" });
  assert(found, "findRun(last)");
  const failedRun = makeRun({ parts: { text: "to-fail" } });
  failedRun.fail({ code: "E_ENGINE", message: "boom" });
  for (const text of ["done-a", "done-b"]) {
    const finished = makeRun({ parts: { text } });
    finished.done({ output: path.join(work, `${text}.wav`), bytes: 1024 });
  }
  const done = cleanRuns({ keep: 0, all: true });
  assert(done.removed.length >= 2, "clean removed done runs");
  const after = listRuns();
  assert(after.some((r) => r.status === "failed"), "failed run survives clean");
  assert(after.every((r) => r.id !== failedRun.data.id || r.status === "failed"), "failed state intact");
});

// ── resumable downloads ──────────────────────────────────────────────────

const data = crypto.randomBytes(2 * 1024 * 1024 + 123);
let rangeRequests = 0;
const server = http.createServer((req, res) => {
  const range = String(req.headers.range || "");
  const m = range.match(/^bytes=(\d+)-$/);
  if (m) {
    rangeRequests++;
    const start = Number(m[1]);
    res.writeHead(206, {
      "Content-Type": "application/octet-stream",
      "Content-Length": data.length - start,
      "Content-Range": `bytes ${start}-${data.length - 1}/${data.length}`,
      "Accept-Ranges": "bytes",
    });
    res.end(data.subarray(start));
    return;
  }
  res.writeHead(200, { "Content-Type": "application/octet-stream", "Content-Length": data.length });
  res.end(data);
});
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
const url = `http://127.0.0.1:${server.address().port}/voice.bin`;

await test("an interrupted download resumes with HTTP Range", async () => {
  const { downloadFile } = await import("../src/voices.js");
  const dest = path.join(work, "voice.bin");
  const part = `${dest}.part`;
  const half = Math.floor(data.length / 2);
  fs.writeFileSync(part, data.subarray(0, half));
  fs.writeFileSync(`${part}.json`, JSON.stringify({ url, total: data.length, sha256: null }));
  const before = rangeRequests;
  const result = await downloadFile(url, dest, null, { attempts: 1 });
  assert(rangeRequests > before, "server received a Range request");
  assert(fs.readFileSync(dest).equals(data), "resumed file matches the source");
  equal(fs.existsSync(part), false, "part file renamed away");
  equal(result.resumed, true, "reported as resumed");
});

await test("a server that ignores Range restarts cleanly", async () => {
  const inert = http.createServer((req, res) => {
    res.writeHead(200, { "Content-Type": "application/octet-stream", "Content-Length": data.length });
    res.end(data);
  });
  await new Promise((resolve) => inert.listen(0, "127.0.0.1", resolve));
  try {
    const { downloadFile } = await import("../src/voices.js");
    const dest = path.join(work, "ignored.bin");
    fs.writeFileSync(`${dest}.part`, Buffer.alloc(100, 1));
    fs.writeFileSync(`${dest}.part.json`, JSON.stringify({ url: `http://127.0.0.1:${inert.address().port}/f`, total: data.length }));
    await downloadFile(`http://127.0.0.1:${inert.address().port}/f`, dest, null, { attempts: 1 });
    assert(fs.readFileSync(dest).equals(data), "restarted file matches");
  } finally {
    inert.close();
  }
});

server.close();

const { resolveLimits, Deadline, enforceOutputSize, memoryEstimate } = await import("../src/limits.js");

await test("limits resolve flags and enforce deadlines and output caps", async () => {
  const limits = resolveLimits(
    { threads: "3", memory: "700", timeout: "1", nice: "5", retries: "2" },
    { limits: { minFreeMB: 10 } }
  );
  equal(limits.threads, 3);
  equal(limits.memoryMB, 700);
  equal(limits.timeoutMs, 1000);
  equal(limits.minFreeMB, 10);
  equal(limits.nice, 5);
  equal(limits.retries, 2);
  assert(memoryEstimate("kokoro", 1000, 4) > memoryEstimate("piper", 10, 1), "kokoro budget is larger");

  const deadline = new Deadline(1);
  await new Promise((resolve) => setTimeout(resolve, 5));
  let timeoutErr = null;
  try {
    deadline.check("render");
  } catch (err) {
    timeoutErr = err;
  }
  equal(timeoutErr?.code, "E_LIMIT");

  const big = path.join(work, "oversized.bin");
  fs.writeFileSync(big, Buffer.alloc(2 * 1024 * 1024));
  let sizeErr = null;
  try {
    enforceOutputSize({ maxOutputMB: 1 }, big);
  } catch (err) {
    sizeErr = err;
  }
  equal(sizeErr?.code, "E_LIMIT");
  enforceOutputSize({ maxOutputMB: 0 }, big);
});

process.stdout.write(`\n${passed} passed, ${failed} failed\n`);
if (!process.env.LA_KEEP_TEST_FILES) fs.rmSync(work, { recursive: true, force: true });
if (failed) {
  for (const f of failures) process.stdout.write(`  - ${f.name}: ${f.err.stack || f.err.message}\n`);
  process.exitCode = 1;
}
