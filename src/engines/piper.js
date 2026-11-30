import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import { fail, fileSize, safeUnlink, ensureDir } from "../util.js";
import { piperBinary } from "../config.js";
import { runFfmpeg } from "../audio.js";

export function synthPiper({ text, voice, config, outFile, workDir }) {
  const bin = piperBinary(config);
  if (!bin) {
    fail("E_ENGINE", "piper is not installed", "pkg install piper-tts-cli, or use --engine espeak");
  }
  if (!voice.path || !fs.existsSync(voice.path)) {
    fail("E_NO_VOICE", `piper voice model not found: ${voice.path || voice.name}`, "run: logic-audio voices");
  }
  ensureDir(workDir);
  const token = crypto.randomBytes(4).toString("hex");
  const inputFile = path.join(workDir, `piper-${token}.txt`);
  const rawFile = path.join(workDir, `piper-${token}.raw`);
  fs.writeFileSync(inputFile, text, "utf8");

  const env = { ...process.env, PIPER_VOICE_PATH: path.dirname(voice.path) };
  const res = spawnSync(
    bin,
    ["-m", path.basename(voice.path, ".onnx"), "-i", inputFile, "-f", rawFile],
    { env, encoding: "utf8", timeout: config.piper?.timeoutMs || 180000, maxBuffer: 32 * 1024 * 1024 }
  );
  safeUnlink(inputFile);
  if (res.error) {
    safeUnlink(rawFile);
    fail("E_ENGINE", `piper could not start: ${res.error.message}`, "check the voice model and PIPER_VOICE_PATH");
  }
  if (res.status !== 0) {
    const tail = String(res.stderr || res.stdout || "").trim().split("\n").slice(-4).join("\n");
    safeUnlink(rawFile);
    fail("E_ENGINE", `piper failed (exit ${res.status})`, tail || "run with LOGIC_AUDIO_DEBUG=1 for details");
  }
  if (!fileSize(rawFile)) {
    fail("E_ENGINE", "piper produced no audio", "the voice model may be corrupt; try re-installing it");
  }

  const sampleRate = voice.sampleRate || 22050;
  runFfmpeg([
    "-f", "s16le",
    "-ar", String(sampleRate),
    "-ac", "1",
    "-i", rawFile,
    "-c:a", "pcm_s16le",
    "-ar", String(sampleRate),
    outFile,
  ]);
  safeUnlink(rawFile);
  return { file: outFile, engine: "piper", sampleRate, contentType: "audio/wav" };
}
