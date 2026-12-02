import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fail, bytes, parseNumber, clamp } from "./util.js";

/**
 * Resource governor.
 *
 * It covers the things that actually break a long render on a small machine:
 * CPU threads, process priority, available RAM, free disk, engine timeouts,
 * output size, chunk count and retry behaviour. GPU selection is passed to the
 * native runner when an ONNX Runtime GPU provider is installed; on a CPU-only
 * build `auto` quietly stays on CPU and `on` fails loudly instead of pretending.
 */

export const DEFAULT_LIMITS = {
  threads: 0, // 0 = engine default, capped by maxThreads and CPU count
  maxThreads: 0, // hard ceiling; 0 = CPU count
  memoryMB: 0, // engine memory budget; 0 = auto (admission check only)
  minFreeMB: 64, // refuse to start when free RAM is below this
  concurrency: 1, // parallel synthesis groups (kept low on phones)
  timeoutMs: 0, // whole-run deadline; 0 = unlimited
  engineTimeoutMs: 0, // per engine call; 0 = engine config default
  gpu: "auto", // auto | off | on
  gpuDevice: 0,
  nice: 0, // 0..19, applied to this process and its children
  retries: 1, // extra attempts for transient engine failures
  backoffMs: 1200,
  maxChunks: 4000,
  minFreeDiskMB: 200,
  maxOutputMB: 0, // 0 = no explicit cap
};

function envNumber(name) {
  const v = process.env[name];
  return v === undefined || v === "" ? null : parseNumber(v, name);
}

/** Merge CLI flags, config.limits and LOGIC_AUDIO_* environment variables. */
export function resolveLimits(opts = {}, config = {}) {
  const cfg = { ...DEFAULT_LIMITS, ...(config.limits || {}) };
  const pick = (flag, env, key = flag) => {
    if (opts[flag] !== undefined && opts[flag] !== null) return opts[flag];
    const e = envNumber(env);
    if (e !== null) return e;
    return cfg[key];
  };

  const threads = Math.round(pick("threads", "LOGIC_AUDIO_THREADS", "threads"));
  const memoryMB = Math.round(pick("memory", "LOGIC_AUDIO_MEMORY_MB", "memoryMB"));
  const concurrency = Math.round(pick("concurrency", "LOGIC_AUDIO_CONCURRENCY", "concurrency"));
  const timeoutSec = opts.timeout !== undefined ? parseNumber(opts.timeout, "timeout") : envNumber("LOGIC_AUDIO_TIMEOUT_SEC");
  const engineTimeoutSec =
    opts["engine-timeout"] !== undefined ? parseNumber(opts["engine-timeout"], "engine timeout") : envNumber("LOGIC_AUDIO_ENGINE_TIMEOUT_SEC");
  const nice = Math.round(pick("nice", "LOGIC_AUDIO_NICE", "nice"));
  const retries = Math.round(pick("retries", "LOGIC_AUDIO_RETRIES", "retries"));
  const maxChunks = Math.round(pick("max-chunks", "LOGIC_AUDIO_MAX_CHUNKS", "maxChunks"));
  const minFreeMB = Math.round(pick("min-free-mb", "LOGIC_AUDIO_MIN_FREE_MB", "minFreeMB"));
  const minFreeDiskMB = Math.round(pick("min-free-disk-mb", "LOGIC_AUDIO_MIN_FREE_DISK_MB", "minFreeDiskMB"));
  const maxOutputMB = Math.round(pick("max-output-mb", "LOGIC_AUDIO_MAX_OUTPUT_MB", "maxOutputMB"));
  const maxThreads = Math.round(pick("max-threads", "LOGIC_AUDIO_MAX_THREADS", "maxThreads"));
  const gpu = String(opts.gpu ?? process.env.LOGIC_AUDIO_GPU ?? cfg.gpu ?? "auto").toLowerCase();
  const gpuDevice = Math.round(opts["gpu-device"] ?? envNumber("LOGIC_AUDIO_GPU_DEVICE") ?? cfg.gpuDevice ?? 0);

  if (!["auto", "off", "on", "cpu"].includes(gpu)) {
    fail("E_USAGE", `--gpu must be auto, off or on, got "${gpu}"`);
  }
  if (threads < 0 || threads > 64) fail("E_USAGE", `--threads must be between 0 and 64, got ${threads}`);
  if (memoryMB < 0) fail("E_USAGE", `--memory must be zero or more MB, got ${memoryMB}`);
  if (concurrency < 1 || concurrency > 16) fail("E_USAGE", `--concurrency must be between 1 and 16, got ${concurrency}`);
  if (nice < 0 || nice > 19) fail("E_USAGE", `--nice must be between 0 and 19, got ${nice}`);
  if (retries < 0 || retries > 10) fail("E_USAGE", `--retries must be between 0 and 10, got ${retries}`);
  if (maxChunks < 1) fail("E_USAGE", `--max-chunks must be at least 1, got ${maxChunks}`);
  if (timeoutSec !== undefined && timeoutSec !== null && timeoutSec < 0) fail("E_USAGE", "--timeout must be zero or positive");

  return {
    threads,
    maxThreads,
    memoryMB,
    minFreeMB,
    concurrency,
    timeoutMs: timeoutSec ? Math.round(timeoutSec * 1000) : cfg.timeoutMs || 0,
    engineTimeoutMs: engineTimeoutSec ? Math.round(engineTimeoutSec * 1000) : cfg.engineTimeoutMs || 0,
    gpu: gpu === "cpu" ? "off" : gpu,
    gpuDevice,
    nice,
    retries,
    backoffMs: cfg.backoffMs ?? DEFAULT_LIMITS.backoffMs,
    maxChunks,
    minFreeDiskMB,
    maxOutputMB,
  };
}

export function cpuCount() {
  return Math.max(1, os.cpus()?.length || 1);
}

/** Effective threads for an engine after CLI, config and hardware caps. */
export function effectiveThreads(limits, engine = "piper", configured = null) {
  const cores = cpuCount();
  const base = configured || (engine === "kokoro" ? 4 : 2);
  let n = limits.threads > 0 ? limits.threads : base;
  if (limits.maxThreads > 0) n = Math.min(n, limits.maxThreads);
  // Leave one core for the OS on 1-2 core phones, but never go below one.
  const headroom = cores > 2 ? cores - 1 : cores;
  n = Math.min(n, headroom);
  return Math.max(1, Math.round(n));
}

export function limitConfig(config, limits) {
  const out = structuredClone(config);
  out.native = out.native || {};
  out.kokoro = out.kokoro || {};
  const piperThreads = effectiveThreads(limits, "piper", out.native.threads || 2);
  const kokoroThreads = effectiveThreads(limits, "kokoro", out.kokoro.threads || 4);
  out.native.threads = piperThreads;
  out.kokoro.threads = kokoroThreads;
  out.native.lowMemory = limits.memoryMB > 0 && limits.memoryMB < 1536 ? true : out.native.lowMemory;
  out.kokoro.lowMemory = limits.memoryMB > 0 && limits.memoryMB < 2048 ? true : out.kokoro.lowMemory;
  if (limits.engineTimeoutMs > 0) {
    out.native.timeoutMs = limits.engineTimeoutMs;
    out.kokoro.timeoutMs = limits.engineTimeoutMs;
    out.espeak = { ...(out.espeak || {}), timeoutMs: limits.engineTimeoutMs };
    out.piper = { ...(out.piper || {}), timeoutMs: limits.engineTimeoutMs };
  }
  return out;
}

const GPU_LIBS = [
  /^libonnxruntime_providers_cuda\.(so|dylib)/i,
  /^libonnxruntime_providers_rocm\.(so|dylib)/i,
  /^onnxruntime_providers_cuda\.dll/i,
];

/** Find an ONNX Runtime GPU provider next to the CPU library. */
export function gpuAvailability(config = {}, limits = {}) {
  const roots = [
    process.env.LOGIC_AUDIO_ORT_PREFIX,
    config?.native?.ortPrefix,
    process.env.PREFIX ? path.join(process.env.PREFIX, "opt", "ort") : null,
    path.join(os.homedir(), ".local", "ort"),
    process.env.PREFIX || null,
    "/usr/local",
    "/usr",
    "/opt/homebrew",
  ].filter(Boolean);
  for (const root of roots) {
    for (const libDir of [path.join(root, "lib"), path.join(root, "bin"), root]) {
      let names = [];
      try {
        names = fs.readdirSync(libDir);
      } catch {
        continue;
      }
      const hit = names.find((n) => GPU_LIBS.some((re) => re.test(n)));
      if (hit) {
        const kind = /cuda|rocm/i.test(hit) ? (/rocm/i.test(hit) ? "rocm" : "cuda") : "gpu";
        return { available: true, kind, lib: path.join(libDir, hit), dir: libDir };
      }
    }
  }
  return { available: false, kind: null, lib: null, dir: null };
}

/** Resolve the requested compute device, failing loudly when it is impossible. */
export function resolveDevice(limits, config = {}) {
  const gpu = gpuAvailability(config, limits);
  if (limits.gpu === "on") {
    if (!gpu.available) {
      fail(
        "E_ENGINE",
        "GPU rendering was requested but this ONNX Runtime build has no GPU provider",
        "install an ONNX Runtime CUDA/ROCm build into ~/.local/ort, or use --gpu off"
      );
    }
    return { device: "gpu", provider: gpu.kind, deviceId: limits.gpuDevice, ...gpu };
  }
  if (limits.gpu === "auto" && gpu.available) {
    return { device: "gpu", provider: gpu.kind, deviceId: limits.gpuDevice, ...gpu };
  }
  return { device: "cpu", provider: null, deviceId: null, ...gpu, available: gpu.available };
}

export function memoryEstimate(engine, chars = 0, threads = 1) {
  const base = engine === "kokoro" ? 620 : engine === "piper" ? 420 : 120;
  const perThread = engine === "espeak" ? 0 : Math.max(0, threads - 1) * 32;
  return Math.ceil(base + perThread + Math.min(256, String(chars).length * 0.02));
}

export function freeDiskMB(dir = process.cwd()) {
  if (typeof fs.statfsSync !== "function") return null;
  try {
    const st = fs.statfsSync(dir);
    return Math.floor((Number(st.bavail) * Number(st.bsize)) / (1024 * 1024));
  } catch {
    return null;
  }
}

export function systemSnapshot() {
  const mem = {
    totalMB: Math.floor(os.totalmem() / 1024 / 1024),
    freeMB: Math.floor(os.freemem() / 1024 / 1024),
    usedMB: Math.floor((os.totalmem() - os.freemem()) / 1024 / 1024),
  };
  return {
    cpu: { count: cpuCount(), model: os.cpus()?.[0]?.model || "unknown", load: os.loadavg() },
    memory: mem,
    disk: { cwdFreeMB: freeDiskMB(process.cwd()) },
  };
}

/**
 * Admission check before a render. It is intentionally conservative: the goal
 * is to fail with a useful message before Android kills the process, not to
 * model every allocation.
 */
export function checkResources(limits, { engine = "piper", chars = 0, chunks = 0, threads = 1, outputPath = null, expectedBytes = 0 } = {}) {
  const snap = systemSnapshot();
  const free = snap.memory.freeMB;
  if (engine !== "espeak" && limits.minFreeMB > 0 && free < limits.minFreeMB) {
    fail(
      "E_RESOURCE",
      `only ${free} MB free RAM; the safety floor is ${limits.minFreeMB} MB`,
      "close other apps, free memory, or lower limits.minFreeMB if you accept the risk"
    );
  }
  if (limits.memoryMB > 0) {
    const need = memoryEstimate(engine, chars, threads);
    if (need > limits.memoryMB) {
      fail(
        "E_RESOURCE",
        `${engine} needs about ${need} MB with ${threads} thread(s); --memory is ${limits.memoryMB} MB`,
        `raise --memory, lower --threads, or use a smaller graph (kokoro.model=model_quantized.onnx)`
      );
    }
  }
  if (limits.maxChunks > 0 && chunks > limits.maxChunks) {
    fail(
      "E_LIMIT",
      `the plan has ${chunks} speech chunks; --max-chunks is ${limits.maxChunks}`,
      "raise --max-chunks or split the input into smaller files"
    );
  }
  if (limits.minFreeDiskMB > 0) {
    const dir = outputPath ? path.dirname(path.resolve(outputPath)) : process.cwd();
    const freeMb = freeDiskMB(fs.existsSync(dir) ? dir : process.cwd());
    if (freeMb != null && freeMb < limits.minFreeDiskMB) {
      fail(
        "E_RESOURCE",
        `only ${freeMb} MB free disk in ${dir}; the safety floor is ${limits.minFreeDiskMB} MB`,
        "delete old renders or cache entries, or lower limits.minFreeDiskMB"
      );
    }
    if (freeMb != null && expectedBytes > 0 && expectedBytes > (freeMb - limits.minFreeDiskMB) * 1024 * 1024) {
      fail("E_RESOURCE", `this render may need ${bytes(expectedBytes)} but only ${freeMb} MB is free`, "free disk space first");
    }
  }
  return snap;
}

export function enforceOutputSize(limits, file) {
  if (!limits.maxOutputMB) return;
  let size = 0;
  try {
    size = fs.statSync(file).size;
  } catch {
    return;
  }
  if (size > limits.maxOutputMB * 1024 * 1024) {
    fail(
      "E_LIMIT",
      `output is ${bytes(size)}; --max-output-mb is ${limits.maxOutputMB} MB`,
      "raise --max-output-mb, lower the bitrate/format, or split the render"
    );
  }
}

/** Apply a nice level to this process; children inherit it. */
export function applyNice(limits) {
  if (!limits.nice) return { applied: false, level: 0 };
  try {
    if (typeof os.setPriority === "function") {
      os.setPriority(0, clamp(Math.round(limits.nice), 0, 19));
      return { applied: true, level: limits.nice };
    }
  } catch {
    /* unprivileged users cannot always raise nice; it is best-effort */
  }
  return { applied: false, level: limits.nice };
}

export class Deadline {
  constructor(ms = 0) {
    this.ms = ms || 0;
    this.startedAt = Date.now();
  }
  get active() {
    return this.ms > 0;
  }
  elapsed() {
    return Date.now() - this.startedAt;
  }
  remaining() {
    if (!this.active) return Infinity;
    return Math.max(0, this.ms - this.elapsed());
  }
  check(label = "run") {
    if (this.active && this.remaining() <= 0) {
      fail("E_LIMIT", `${label} exceeded the ${Math.round(this.ms / 1000)}s timeout`, "raise --timeout or split the job");
    }
  }
  childTimeout(fallbackMs = 300000) {
    if (!this.active) return fallbackMs;
    return Math.max(1000, Math.min(fallbackMs, this.remaining()));
  }
}

/** Small async semaphore; a render can grow into parallel groups later. */
export class Limiter {
  constructor(concurrency = 1) {
    this.concurrency = Math.max(1, concurrency);
    this.active = 0;
    this.queue = [];
  }
  async run(fn) {
    if (this.active >= this.concurrency) await new Promise((resolve) => this.queue.push(resolve));
    this.active++;
    try {
      return await fn();
    } finally {
      this.active--;
      const next = this.queue.shift();
      if (next) next();
    }
  }
}

export async function withRetry(fn, { attempts = 1, backoffMs = 1200, onRetry = null } = {}) {
  let last = null;
  for (let attempt = 0; attempt <= attempts; attempt++) {
    try {
      return await fn(attempt);
    } catch (err) {
      last = err;
      if (attempt >= attempts) break;
      if (onRetry) onRetry(err, attempt + 1);
      await new Promise((resolve) => setTimeout(resolve, backoffMs * (attempt + 1)));
    }
  }
  throw last;
}

export function limitsSummary(limits, config = {}) {
  return {
    ...limits,
    effective: {
      piperThreads: effectiveThreads(limits, "piper", config.native?.threads || 2),
      kokoroThreads: effectiveThreads(limits, "kokoro", config.kokoro?.threads || 4),
      cpuCount: cpuCount(),
      gpuAvailable: gpuAvailability(config, limits).available,
      gpuRequested: limits.gpu,
    },
    system: systemSnapshot(),
  };
}
