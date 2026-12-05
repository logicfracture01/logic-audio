# Logic Audio — agent guide

Logic Audio is a local-first text-to-speech CLI. This file is the agent
contract: stable commands, JSON shapes, exit codes and recovery rules. Humans
should start with [README.md](README.md).

- Repo: <https://github.com/logicfracture01/logic-audio>
- Entry point: `node bin/logic-audio.js <command> [options]`
- Rust port: `rust/target/release/logic-audio <command> [options]` (same
  contract; build with `cd rust && cargo build --release`, see
  [rust/README.md](rust/README.md))
- Rust-only extras: `bench` (real render → RTF, peak RSS, 1-hour projection),
  `inspect` (streamed PCM audit: crest, noise floor, sibilance, clipping, NaN),
  `completions`, and `--qa` (fail a render that trips the audit; exit 12,
  `E_QA`). Node remains the reference for existing commands.
- Runtime: Node.js >= 18, ESM, zero npm dependencies
- Local engines: Kokoro-82M and Piper/VITS through the bundled ONNX Runtime C
  runner; eSpeak-ng as fallback. Cloud: OpenAI, ElevenLabs.
- Default suite: `node test/smoke.js` must stay green. It never touches the
  network.

```sh
curl -fsSL https://raw.githubusercontent.com/logicfracture01/logic-audio/master/AGENT.md
curl -fsSL https://raw.githubusercontent.com/logicfracture01/logic-audio/master/README.md
```

## Rules for agents

1. Always pass `--json` when you need to parse a result. One JSON object is
   written to stdout; progress and warnings stay on stderr.
2. Never parse human-formatted output. Use `data`, `warnings` and `error`.
3. Prefer `--dry-run --json` before a large or expensive render.
4. Long jobs: set `--timeout`, `--max-chunks` and `--max-output-mb`, and keep
   `error.runId` so you can `--resume` after any failure.
5. Do not use `-o -` together with `--json` (rejected with `E_USAGE`).
6. Do not delete `<cache>/runs/*` while a run may be active. Use
   `logic-audio runs clean` instead.
7. Treat audio/model downloads as network I/O: they can be resumed, but do not
   run two installs of the same voice concurrently (`E_BUSY`).
8. Before a long render, run `bench` with the exact flags you plan to use and
   keep `peakRssMb` below the phone's free RAM. After rendering, `inspect` (or
   `--qa`) catches clipping, silence and NaN before a listener does.

## Fast path

```sh
# 1. is this machine ready?
node bin/logic-audio.js doctor --json

# 2. what can it do?
node bin/logic-audio.js capabilities --json

# 3. install a local voice (idempotent, resumable)
node bin/logic-audio.js voices --install am_michael --json

# 4. render
node bin/logic-audio.js say "Hello from Logic Audio." \
  --engine kokoro --voice am_michael --preset natural \
  -o hello.wav --json
```

`capabilities --json` carries the command list, formats, error codes, resolved
limits and documentation URLs. `doctor --json` carries hardware, engines,
voices and the resource checks.

## Commands

| Command | Purpose |
| --- | --- |
| `say [text...]` | Text/file/stdin -> one mastered file |
| `script <file>` | Multi-speaker script, chapters, optional `.m4b` |
| `master <file...>` | Clean, normalize and export an existing recording |
| `analyze <file...>` | Integrated LUFS, LRA, true peak |
| `voices` | List voices, show catalog, install models |
| `doctor` | Environment and resource checks |
| `cache` | `stats` (default), `prune`, `clear`, `path`, `list` |
| `runs` | `list` (default), `show <id|last>`, `clean`, `path` |
| `config` | `show` (default), `init`, `path` |
| `capabilities` | Machine-readable feature contract |
| `help [command]`, `version` | Human help and version |

`logic-audio help <command>` is the authoritative option list; this file
highlights the stable subset.

## JSON envelope

Success:

```json
{
  "ok": true,
  "command": "say",
  "version": "0.4.0",
  "elapsedMs": 4210,
  "warnings": [],
  "data": {
    "output": "/abs/hello.wav",
    "format": "wav",
    "duration": 1.24,
    "sampleRate": 44100,
    "channels": 1,
    "engine": "kokoro",
    "voice": "am_michael",
    "preset": "natural",
    "cached": false,
    "chunksCached": 0,
    "chunksResumed": 0,
    "chunkCount": 1,
    "bytes": 218934,
    "targetLufs": -18,
    "achievedLufs": -18.1,
    "truePeakDb": -1.8,
    "targetMet": true,
    "wordsApproximate": true,
    "segments": [
      { "id": 1, "text": "Hello from Logic Audio.", "start": 0, "end": 1.24 }
    ]
  }
}
```

Failure:

```json
{
  "ok": false,
  "command": "say",
  "version": "0.4.0",
  "error": {
    "code": "E_ENGINE",
    "message": "engine was killed while synthesizing chunk 7 (likely OOM)",
    "hint": "retry with fewer threads; resume with the same command plus --resume=20261202T161551-say-769e5f",
    "runId": "20261202T161551-say-769e5f",
    "stateDir": "/home/me/.cache/logic-audio/runs/20261202T161551-say-769e5f"
  }
}
```

Exit codes are stable:

| Code | Code name | Meaning |
| --- | --- | --- |
| 0 | — | success |
| 1 | `E_INTERNAL` | unexpected failure |
| 2 | `E_USAGE`, `E_NO_TEXT` | bad arguments or no speakable text |
| 3 | `E_NOT_FOUND`, `E_NO_VOICE` | missing file, voice or model |
| 4 | `E_ENGINE` | engine, compile, OOM or GPU failure |
| 5 | `E_IO` | filesystem failure |
| 6 | `E_FFMPEG` | ffmpeg/ffprobe failure |
| 7 | `E_NETWORK` | download or provider failure |
| 8 | `E_RESOURCE` | RAM or disk below the safety floor |
| 9 | `E_STATE` | run state missing, corrupt or for different input |
| 10 | `E_BUSY` | run or download locked by another process |
| 11 | `E_LIMIT` | timeout, chunk count or output-size limit |

## Resume protocol (important)

Every `say`, `script`, `master` and `voices --install` writes a journal under
`<cache>/runs/<id>/` (`state.json` + `journal.ndjson` + `work/`). Finished
chunks, chapters and installs are reused.

```sh
# resume the newest unfinished run of the same command
node bin/logic-audio.js say --file book.md -o book.wav --resume --json

# resume a specific run reported in error.runId
node bin/logic-audio.js say --file book.md -o book.wav \
  --resume=20261202T161551-say-769e5f --json

# inspect / clean
node bin/logic-audio.js runs --json
node bin/logic-audio.js runs show last --json
node bin/logic-audio.js runs clean --keep 20 --json
```

- Repeat the exact same input and non-runtime options. The stored fingerprint
  refuses to mix requests (`E_STATE`); `--fresh` starts over.
- `--state PATH` puts the journal elsewhere; `--no-state` disables it.
- A step running under a dead pid becomes `interrupted` and is retried.
- Failed/interrupted runs survive `runs clean` unless you pass `--failed`.
- Downloads keep `file.part` and resume with HTTP `Range`; the SHA-256 is
  verified before the atomic rename.

## Resource control

```sh
node bin/logic-audio.js say --file book.md -o book.wav \
  --threads 2 --memory 900 --nice 10 --timeout 600 \
  --retries 1 --max-chunks 4000 --max-output-mb 1024 --json
```

| Flag | Env | Default | Effect |
| --- | --- | --- | --- |
| `--threads N` | `LOGIC_AUDIO_THREADS` | engine | Native graph threads |
| `--max-threads N` | `LOGIC_AUDIO_MAX_THREADS` | CPU count | Hard ceiling |
| `--memory MB` | `LOGIC_AUDIO_MEMORY_MB` | auto | Engine budget; low-memory mode when tight |
| `--gpu auto\|off\|on` | `LOGIC_AUDIO_GPU` | auto | GPU provider policy |
| `--gpu-device N` | `LOGIC_AUDIO_GPU_DEVICE` | 0 | Device id |
| `--timeout SEC` | `LOGIC_AUDIO_TIMEOUT_SEC` | 0 | Whole-run deadline |
| `--engine-timeout SEC` | `LOGIC_AUDIO_ENGINE_TIMEOUT_SEC` | engine | Per-call deadline |
| `--nice N` | `LOGIC_AUDIO_NICE` | 0 | Priority 0..19 |
| `--retries N` | `LOGIC_AUDIO_RETRIES` | 1 | Extra transient attempts |
| `--max-chunks N` | `LOGIC_AUDIO_MAX_CHUNKS` | 4000 | Refuse runaway plans |
| `--min-free-mb N` | `LOGIC_AUDIO_MIN_FREE_MB` | 64 | RAM admission floor |
| `--min-free-disk-mb N` | `LOGIC_AUDIO_MIN_FREE_DISK_MB` | 200 | Disk admission floor |
| `--max-output-mb N` | `LOGIC_AUDIO_MAX_OUTPUT_MB` | 0 | Output cap |

`--gpu auto` stays on the CPU when ONNX Runtime is CPU-only; `--gpu on` fails
loudly unless a CUDA/ROCm provider library is installed. It never silently
pretends to use a GPU. OOM retries halve the thread count and enable
low-memory mode.

## Engines and voice selection

| Engine | Use |
| --- | --- |
| `kokoro` | Default local quality; voices such as `am_michael` (male, default), `af_heart`, `bf_emma`, `am_onyx` |
| `piper` / `native` | Small fast VITS graphs (`en_US-lessac-medium`, ...) |
| `espeak` | Always-available fallback; robotic but instant |
| `openai` | Cloud, `gpt-4o-mini-tts`; needs `OPENAI_API_KEY` |
| `elevenlabs` | Cloud, `eleven_v3` and others; needs `ELEVENLABS_API_KEY` |
| `auto` | Kokoro, then Piper, then eSpeak; never cloud |

List and install:

```sh
node bin/logic-audio.js voices --json
node bin/logic-audio.js voices --catalog --json
node bin/logic-audio.js voices --install am_michael --json
```

The runtime ships int8 Kokoro (`model_quantized.onnx`) by default; fp16/fp32
graphs are opt-in and need more RAM. Do not assume a GPU exists.

## Text and performance

- Bracket markup: `[voice narrator]`, `[pause 400]`, `[rate 1.1]`,
  `[pitch -1]`, `[volume -2]`, `[preset podcast]`.
- SSML subset: `speak`, `break`, `prosody`, `voice`, `emphasis`, `p`, `s`,
  `say-as`, `sub`, `phoneme`.
- Markdown is cleaned by default (`--raw` keeps it).
- `--preset` selects both performance and mastering; `--lufs`,
  `--true-peak`, `--rate`, `--pitch`, `--room` override parts.
- Subtitles: `--srt [PATH]`, `--vtt [PATH]`, `--words` for approximate word
  timings.

## Scripts and audiobooks

```text
@title Example
@cast a=narrator
## Chapter One
a: First line.
## Chapter Two
a: Second line.
```

```sh
node bin/logic-audio.js script book.txt -o book.wav --json
node bin/logic-audio.js script book.txt --split-chapters --chapter-dir ch --json
node bin/logic-audio.js script book.txt --m4b book.m4b --json
```

`--split-chapters` writes one mastered file per chapter plus an atomic
`index.json`. `--m4b` writes one AAC file with chapter markers. Both are
resumable per chapter.

## Caching and config

- Chunk cache: processed audio per engine/voice/text/performance.
- Final cache: mastered file per exact request.
- Cache keys include model path and mtime, so reinstalling invalidates entries.
- Manage with `cache`, `cache prune --max 256`, `cache clear`, `cache path`.
- Config merge order: user config, project config, `LOGIC_AUDIO_*`, flags.
- `config show --json` redacts secrets. `config init` writes a documented
  default config.

Useful environment: `LOGIC_AUDIO_CACHE_DIR`, `LOGIC_AUDIO_CONFIG_DIR`,
`LOGIC_AUDIO_STATE`, `LOGIC_AUDIO_STATE_KEEP`, `LOGIC_AUDIO_CACHE_MAX`,
`LOGIC_AUDIO_ORT_PREFIX`, `PIPER_VOICE_PATH`.

## Troubleshooting

| Symptom | Action |
| --- | --- |
| `E_RESOURCE` (exit 8) | Close apps or lower `--min-free-mb`; clear cache/runs |
| `E_BUSY` (exit 10) | Another process owns the run/download; wait or use `--fresh` |
| `E_STATE` (exit 9) | Input/options changed; repeat the original command or use `--fresh` |
| `E_LIMIT` (exit 11) | Raise `--timeout`/`--max-chunks`/`--max-output-mb`, then `--resume` |
| Engine killed (OOM) | `--threads 1` or `--threads 2`, `--memory 900`, then `--resume` |
| Slow Kokoro on a phone | Normal (seconds per sentence); cache makes repeats cheap |
| No local voice | `voices --install <id>` or use `--engine espeak` |

`doctor --json` reports `resources` (RAM/disk/CPU/GPU) and resolved `limits`.
`capabilities --json` is the source of truth for the current version.
