import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import { fail, ensureDir } from "../util.js";

/**
 * Cloud providers. Both OpenAI-compatible /audio/speech endpoints and
 * ElevenLabs are supported so Logic Audio can use the best voice available
 * while keeping the same markup, pipeline and mastering.
 */
export async function synthHttp({ text, voice, config, outFile, instructions, providerName, workDir }) {
  const name = providerName || voice.provider || (voice.engine !== "http" ? voice.engine : null);
  const provider = name ? config.providers?.[name] : null;
  if (!provider) {
    fail(
      "E_CONFIG",
      `no provider configured for "${name || voice.engine}"`,
      "add it under providers in ~/.config/logic-audio/config.json"
    );
  }
  const apiKey = process.env[provider.apiKeyEnv || ""] || provider.apiKey;
  if (!apiKey) {
    fail(
      "E_ENGINE",
      `${name} needs an API key`,
      `export ${provider.apiKeyEnv || "the provider API key env var"} before running`
    );
  }

  const type = (provider.type || name).toLowerCase();
  const baseURL = String(provider.baseURL || defaultBaseURL(type)).replace(/\/+$/, "");
  const timeout = provider.timeoutMs || voice.timeoutMs || 120000;
  ensureDir(workDir);

  if (type === "openai") {
    const body = {
      model: voice.model || provider.model || "tts-1",
      input: text,
      voice: voice.name || provider.voice || "alloy",
      response_format: "wav",
    };
    if (instructions || provider.instructions) body.instructions = instructions || provider.instructions;
    if (provider.speed) body.speed = provider.speed;
    const res = await postJson(`${baseURL}/audio/speech`, body, { Authorization: `Bearer ${apiKey}` }, timeout);
    return saveResponse(res, outFile, "wav", name);
  }

  if (type === "elevenlabs") {
    const voiceId = voice.name || provider.voice;
    if (!voiceId) fail("E_USAGE", "elevenlabs needs a voice id", "pass --voice <id> or set providers.elevenlabs.voice");
    const body = {
      text,
      model_id: voice.model || provider.model || "eleven_multilingual_v2",
      voice_settings: normalizeSettings(provider.settings),
    };
    const outputFormat = provider.outputFormat || "mp3_44100_128";
    if (outputFormat.startsWith("pcm")) {
      fail("E_CONFIG", "raw PCM ElevenLabs output is not supported", "use mp3_44100_128 or wav_44100 as outputFormat");
    }
    const url = `${baseURL}/text-to-speech/${encodeURIComponent(voiceId)}?output_format=${encodeURIComponent(outputFormat)}`;
    const res = await postJson(url, body, { "xi-api-key": apiKey }, timeout);
    const ext = outputFormat.startsWith("wav") ? "wav" : "mp3";
    return saveResponse(res, outFile, ext, name);
  }

  fail("E_CONFIG", `provider "${name}" has unsupported type "${type}"`, "supported types: openai, elevenlabs");
}

function defaultBaseURL(type) {
  return type === "elevenlabs" ? "https://api.elevenlabs.io/v1" : "https://api.openai.com/v1";
}

function normalizeSettings(settings) {
  if (!settings) return undefined;
  return settings;
}

async function postJson(url, body, headers, timeoutMs) {
  let lastError = null;
  for (let attempt = 0; attempt < 3; attempt++) {
    let res;
    try {
      res = await fetch(url, {
        method: "POST",
        headers: { "Content-Type": "application/json", ...headers },
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(timeoutMs),
      });
    } catch (err) {
      lastError = err;
      if (attempt < 2) {
        await sleep(600 * (attempt + 1));
        continue;
      }
      fail("E_NETWORK", `cannot reach ${new URL(url).host}`, err.message);
    }
    if (res.ok) return res;
    const detail = await safeText(res);
    if ((res.status === 429 || res.status >= 500) && attempt < 2) {
      await sleep(1200 * (attempt + 1));
      lastError = new Error(`${res.status} ${detail}`);
      continue;
    }
    fail(
      "E_NETWORK",
      `TTS provider error (${res.status} ${res.statusText})`,
      detail.slice(0, 400) || "check the provider settings and API key"
    );
  }
  fail("E_NETWORK", "TTS provider request failed", lastError?.message || "unknown error");
}

async function safeText(res) {
  try {
    const text = await res.text();
    try {
      const json = JSON.parse(text);
      return json?.error?.message || json?.detail?.message || json?.message || JSON.stringify(json).slice(0, 400);
    } catch {
      return text;
    }
  } catch {
    return "";
  }
}

function saveResponse(res, preferredBase, ext, providerName) {
  const actualExt = ext === "pcm" ? "pcm" : ext;
  const file = preferredBase || `${providerName}-${crypto.randomBytes(4).toString("hex")}.${actualExt}`;
  return res.arrayBuffer().then((buf) => {
    fs.writeFileSync(file, Buffer.from(buf));
    return { file, engine: providerName, sampleRate: 0, contentType: res.headers.get("content-type") || "" };
  });
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}
