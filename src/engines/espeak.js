import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { spawnSync } from "node:child_process";
import { fail, ensureDir, fileSize, safeUnlink } from "../util.js";
import { espeakBinary } from "../config.js";

export function synthEspeak({ text, voice, config, outFile, workDir }) {
  const bin = espeakBinary(config);
  if (!bin) {
    fail("E_ENGINE", "espeak-ng is not installed", "pkg install espeak-ng");
  }
  ensureDir(workDir);
  const token = crypto.randomBytes(4).toString("hex");
  const inputFile = path.join(workDir, `espeak-${token}.txt`);
  fs.writeFileSync(inputFile, text, "utf8");

  const name = voice.name || config.espeak?.voice || "en-us";
  const args = [
    "-f", inputFile,
    "-w", outFile,
    "-v", name,
    "-s", String(Math.round(config.espeak?.rateWpm || 172)),
    "-p", String(Math.round(config.espeak?.pitch ?? 50)),
    "-a", String(Math.round(config.espeak?.amplitude ?? 110)),
  ];
  const res = spawnSync(bin, args, {
    encoding: "utf8",
    timeout: config.espeak?.timeoutMs || 120000,
    maxBuffer: 32 * 1024 * 1024,
  });
  safeUnlink(inputFile);
  if (res.error) fail("E_ENGINE", `espeak could not start: ${res.error.message}`, "pkg install espeak-ng");
  if (res.status !== 0) {
    const tail = String(res.stderr || res.stdout || "").trim().split("\n").slice(-4).join("\n");
    fail("E_ENGINE", `espeak failed (exit ${res.status})`, tail || `check the voice name "${name}"`);
  }
  if (!fileSize(outFile)) fail("E_ENGINE", "espeak produced no audio");
  return { file: outFile, engine: "espeak", sampleRate: 22050, contentType: "audio/wav" };
}
