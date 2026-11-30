import { synthPiper } from "./piper.js";
import { synthEspeak } from "./espeak.js";
import { synthHttp } from "./http.js";

export async function synthesize({ engine, text, voice, config, outFile, workDir, instructions, provider }) {
  switch (engine) {
    case "piper":
      return synthPiper({ text, voice, config, outFile, workDir });
    case "espeak":
      return synthEspeak({ text, voice, config, outFile, workDir });
    case "openai":
    case "elevenlabs":
    case "http":
      return synthHttp({
        text,
        voice: { ...voice, engine },
        config,
        outFile,
        workDir,
        instructions,
        providerName: provider,
      });
    default:
      throw Object.assign(new Error(`unknown engine "${engine}"`), {
        code: "E_ENGINE",
        hint: "use auto, piper, espeak, openai or elevenlabs",
      });
  }
}

export const ENGINES = ["auto", "piper", "espeak", "openai", "elevenlabs"];
