# Logic Audio

Studio-grade text-to-speech for AI agents and the terminal.

Logic Audio is a local-first TTS CLI with its **own neural inference runner**.
It does not shell out to Piper: a small C harness talks to ONNX Runtime directly,
and the Node side does phonemization, token mapping, chunking, performance
control and mastering. Every utterance is trimmed, cleaned, de-essed, EQ'd,
compressed, room-treated when asked, loudness-normalized to EBU R128, limited,
and exported as wav, mp3, ogg, opus or flac.

It speaks plain text, Markdown, a performance markup, an SSML subset, or a
multi-speaker script with chapters. It is built for automation: one-line text or
stdin, long-text chunking, JSON with measured segment and word timings, SRT/VTT
subtitles, deterministic caching, and pluggable cloud voices.

**Agents:** read [AGENT.md](AGENT.md) for the stable command/JSON/exit-code
contract, or fetch it directly:
`curl -fsSL https://raw.githubusercontent.com/logicfracture01/logic-audio/master/AGENT.md`.

> **Honest quality note.** `kokoro` (82M) is the default local engine and is a
> large step up from the small Piper `medium` voices, but it is still a compact
> open model, not a clone of ElevenLabs v3. `piper`/VITS remains the fast, tiny
> option. eSpeak is a robotic fallback. Logic Audio's advantage is *control*:
> performance markup, per-speaker casting, mastering, caching and
> machine-readable output around whichever engine you choose. If you need
> actual v3-level naturalness today, point `--engine elevenlabs --model
> eleven_v3` at your ElevenLabs account; the same markup, timings, subtitles
> and master chain apply.

## Demo

**[Listen: demo/logic-audio-demo.mp3](demo/logic-audio-demo.mp3)** — 8.4 s,
Kokoro-82M `am_michael` (int8), `--preset narration`, mastered to −18.4 LUFS. Rendered
on the phone with the command below (the wav source was not committed):

```sh
logic-audio say "Logic Audio. [pause 350] Studio grade speech for agents and \
the terminal. [pause 250] Every line is performed, mastered, and measured, locally." \
  --engine kokoro --voice am_michael --preset narration --max-chars 80 --threads 2 \
  --format mp3 -o demo/logic-audio-demo.mp3
```

**[Stress test: demo/logic-audio-stress.mp3](demo/logic-audio-stress.mp3)** — 54.2 s,
14 segments, rates from **0.64× to 1.32×**, explicit pauses, dense jargon and
tongue twisters, rendered with `--threads 2` on the phone:

```sh
logic-audio say --file demo/stress.txt --engine kokoro --voice am_michael \
  --preset narration --max-chars 80 --threads 2 \
  --format mp3 -o demo/logic-audio-stress.mp3
```

## Features

- **Own native engine.** `native/la-tts.c` runs ONNX graphs through the ONNX
  Runtime C API. No Piper binary, no Python, no torch.
- Local engines: **Kokoro-82M** (50+ expressive voices) and **Piper/VITS**
  voices, with **eSpeak-ng** as a fallback.
- Cloud engines: **OpenAI** speech and **ElevenLabs** (including `eleven_v3`),
  same markup and master chain.
- Deep performance control: rate, pitch, volume, pauses, per-line voice and preset.
- Presets for narration, audiobooks, podcasts, news, whispers, emotion and more.
- Practical SSML subset: `speak`, `break`, `prosody`, `voice`, `emphasis`,
  `p`, `s`, `say-as`, `sub`, `phoneme`.
- Script mode: speaker lines, cast, chapters, chapter splitting, and a single
  `.m4b`/MP4 audiobook with real chapter markers.
- Mastering: silence trim, high-pass, denoise, de-esser, EQ, compression,
  ambience, iterative EBU R128 gain correction, true-peak limiter, fades.
- Loudness verification: `analyze` measures integrated LUFS, LRA and true peak;
  `say`/`master` report `achievedLufs`, `truePeakDb` and `targetMet`.
- Subtitles and timings: SRT, WebVTT, measured segment times, approximate word times.
- Two-level cache (processed chunks + final render) keyed by text, voice,
  performance and mastering options, with a size cap.
- Crash-safe and resumable: every long render journals each finished chunk,
  chapter and install, so `--resume` continues after a crash, OOM or Ctrl-C.
- Resource governor: RAM/disk admission, thread caps, memory budget, nice,
  GPU selection, deadlines, retries with backoff, chunk/output limits.
- Voice installs show download progress and verify the SHA-256 published by
  Hugging Face when it is available; interrupted downloads resume with `Range`.
- Zero npm runtime dependencies. Node.js 18+. MIT.

## Install

Requirements:

- Node.js **18 or newer**
- `ffmpeg` and `ffprobe` (the audio pipeline)
- `espeak-ng` (phonemization for every local engine, plus fallback synthesis)
- **ONNX Runtime** `>= 1.16` with headers for the first native build
- A C compiler (`cc`/`clang`) for the first native build
- Optional: `termux-media-player` for `--play` on Android/Termux

Termux:

```sh
pkg install nodejs ffmpeg espeak-ng onnxruntime clang
```

If `pkg install onnxruntime` reports a conflict with `piper-tts-cli` (both ship
`libonnxruntime.so`), remove the Piper CLI — Logic Audio does not use it:

```sh
pkg uninstall piper-tts-cli
pkg install onnxruntime
```

On other systems install the ONNX Runtime development package (`libonnxruntime-dev`
on Debian/Ubuntu, `onnxruntime` on Homebrew). If it lives somewhere unusual:

```sh
export LOGIC_AUDIO_ORT_PREFIX=/path/with/include/onnxruntime/and/lib
```

The runner is compiled once into the cache directory (`~/.cache/logic-audio/bin/la-tts`)
on first synthesis. The source is `native/la-tts.c`; it is rebuilt automatically
when it changes.

Then, from this repository:

```sh
pnpm link --global     # or: npm link
```

Both `logic-audio` and `la` are installed as command names.

```sh
logic-audio doctor --synth
```

`doctor` checks Node, ffmpeg/ffprobe, ONNX Runtime, the native runner, Kokoro,
Piper, eSpeak, playback, cache and config. `--synth` runs a real one-line
synthesis test.

The same engine is available for existing recordings through `master`; see
[How the master chain works](#how-the-master-chain-works).

### Voices

Kokoro lives in a `kokoro/` directory under a voice directory
(`PIPER_VOICE_PATH`, `~/voices`, `~/.local/share/piper`, `./voices`,
`./piper-voices`):

```text
~/voices/kokoro/
  model_quantized.onnx     # 92 MB, 82M parameters, 24 kHz (default, int8)
  tokenizer.json
  config.json
  voices/am_michael.bin    # 510 style vectors
  voices/af_bella.bin
  ...
```

`model_quantized.onnx` (int8) is the default: it is the smallest graph and
uses the least memory, which keeps longer sentences safe on a phone.
Higher-precision graphs (`model_q8f16.onnx`, `model_fp16.onnx`,
`model.onnx`) can be placed in the same directory and selected with
`kokoro.model` in the config; they are optional.

Install the model and a voice:

```sh
logic-audio voices --install kokoro              # model + am_michael (default)
logic-audio voices --install kokoro:af_bella
logic-audio voices --install kokoro:bf_emma
```

`voices --install` downloads from the public
[onnx-community/Kokoro-82M-v1.0-ONNX](https://huggingface.co/onnx-community/Kokoro-82M-v1.0-ONNX)
catalog. A voice is `kokoro:NAME` or just `NAME`; the language is inferred from
the prefix (`af`/`am` = en-US, `bf`/`bm` = en-GB, `ef`/`em` = es, `ff` = fr,
`hf`/`hm` = hi, `if`/`im` = it, `jf`/`jm` = ja, `pf`/`pm` = pt-BR, `zf`/`zm` = zh).

### Bundled model files

The repository also carries the full-precision Kokoro graph, its tokenizer and
the default voices, so a checkout is usable without a download step:

```text
models/kokoro/model.onnx        # 311 MiB, fp32 (stored with Git LFS)
models/kokoro/tokenizer.json
models/kokoro/config.json
models/kokoro/voices/am_michael.bin
models/kokoro/voices/af_heart.bin
...
```

`model.onnx` uses Git LFS: run `git lfs install` once, then clone normally.
Point the CLI at the checkout with:

```sh
PIPER_VOICE_PATH="$PWD/models" logic-audio say "Hello" --engine kokoro --voice am_michael
```

That graph is full precision and needs a lot of RAM; the phone-friendly
default is still `model_quantized.onnx` under `~/voices`.

Piper models live in the same directories and use `locale-speaker-quality`
names:

```sh
logic-audio voices
logic-audio voices --engine kokoro
logic-audio voices --engine piper
logic-audio voices --install en_US-lessac-medium
logic-audio voices --install en_US-amy-medium de_DE-thorsten-medium
logic-audio voices --catalog
```

`--install` pulls the `.onnx` model and its `.json` config from the public
[rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices) catalog.
Keep the `.onnx` and `.onnx.json` files together.

If Piper models are stored in a non-standard place, set:

```sh
export PIPER_VOICE_PATH="$HOME/voices"
```

The variable is used for Kokoro discovery too (it is simply a voice directory),
not just for Piper.

## Quick start

```sh
# default local engine: Kokoro, if installed
logic-audio say "Welcome to Logic Audio." -o hello.wav

# choose a specific Kokoro voice and an expressive preset
logic-audio say "Wait.[pause 700] Did you hear that?" \
  --voice am_michael --preset whisper --room small -o line.wav

# long article from stdin, audiobook performance, with subtitles
cat article.md | logic-audio say -o article.mp3 --preset audiobook --srt

# the small Piper/VITS path
logic-audio say "Chapter one." --engine piper --voice en_US-lessac-medium \
  --preset narration

# stream audio into a player
logic-audio say "Stream me." -o - | ffplay -autoexit -

# dialogue with casting
logic-audio script story.txt -o story.wav --srt

# single-file audiobook with chapter markers
logic-audio script story.txt -o story.m4b --m4b

# fix a recording you already have
logic-audio master take.wav -o clean.wav --lufs -16 --denoise

# verify what a file actually measures
logic-audio analyze clean.wav
```

Agent-friendly JSON:

```sh
logic-audio say "Hello." --json
logic-audio script story.txt --json
logic-audio capabilities --json
```

## Commands

| Command | What it does |
| --- | --- |
| `say [text...]` | Synthesize text, a file or stdin into one mastered file |
| `script <file>` | Multi-speaker script or audiobook, optional chapter split |
| `master <file...>` | Clean, normalize and export an existing recording |
| `analyze <file...>` | Measure integrated LUFS, LRA and true peak |
| `voices` | List voices, install Kokoro/Piper models, show the catalog |
| `doctor` | Check ffmpeg, ONNX Runtime, engines, voices, playback and cache |
| `cache` | Stats, prune, clear, path |
| `runs` | List, inspect and clean resumable run journals |
| `config` | Show resolved config, paths, or write a default config |
| `capabilities` | Machine-readable feature list for agents |
| `help [command]` | Overview or detailed command help |
| `version` | Print the version |

Global flags: `--json`/`-j`, `--quiet`/`-q`, `--dry-run`, `--verbose`.
`--dry-run` plans the work without writing audio, subtitles, chapter files,
downloaded voices, cache entries or config changes. It also previews
`master`, `voices --install`, `cache prune|clear` and `config init`.

Recovery and resource flags work on every long command: `--resume[=ID]`,
`--state PATH`, `--no-state`, `--fresh`, `--threads N`, `--memory MB`,
`--gpu auto|off|on`, `--timeout SEC`, `--nice N`, `--retries N`,
`--max-chunks N`, `--min-free-mb N`, `--min-free-disk-mb N` and
`--max-output-mb N`. See [Crash recovery](#crash-recovery-and-resumable-runs)
and [Resource limits](#resource-limits).

## `say` options

Run `logic-audio help say` for the full list. The ones that matter:

| Option | Default | Meaning |
| --- | --- | --- |
| `-o, --out PATH` | `speech.wav` | File, directory, or `-` for stdout |
| `-f, --format FMT` | `wav` | `wav`, `mp3`, `ogg`, `opus`, `flac` |
| `-t, --text TEXT` | — | Text, repeatable |
| `--file PATH` | stdin | Read text from a file (`-` = stdin) |
| `--voice NAME` | best local | Kokoro/Piper model, eSpeak voice, alias, or cloud voice |
| `--engine NAME` | `auto` | `auto`, `kokoro`, `piper`, `native`, `espeak`, `openai`, `elevenlabs` |
| `--provider NAME` | — | Provider key from config |
| `--model NAME` | — | Cloud model id (`eleven_v3`, `gpt-4o-mini-tts`, …) |
| `--preset NAME` | `natural` | Performance and mastering preset |
| `--emotion NAME`, `--style NAME` | — | Aliases for `--preset` |
| `--rate N` | preset | Speed `0.25–4`, pitch preserved |
| `--speed N` | — | Alias for `--rate` |
| `--pitch N` | preset | Pitch shift in semitones `-12…12` |
| `--volume N` | preset | Level in dB `-60…12` |
| `--gap MS` | preset | Pause between sentences |
| `--paragraph-gap MS` | preset | Pause between paragraphs |
| `--lufs N` | preset | Loudness target, e.g. `-16` |
| `--true-peak N` | `-1.5` | True peak ceiling in dBTP |
| `--room SIZE` | preset | `none`, `small`, `medium`, `large` |
| `--presence DB` | preset | Intelligibility EQ around 3 kHz |
| `--bass DB` | preset | Warmth around 180 Hz |
| `--comp 0..1` | preset | Bus compression amount |
| `--highpass HZ` | `75` | Remove rumble below HZ |
| `--lowpass HZ` | `0` | Darken the master (`0` = off) |
| `--denoise` | off | FFT denoise before mastering |
| `--deess` / `--no-deess` | preset | Toggle the de-esser |
| `--normalize` / `--no-normalize` | on | EBU R128 loudness normalization |
| `--fade-in SEC`, `--fade-out SEC` | 0 | Fade the master |
| `--ssml` | auto | Treat input as SSML |
| `--raw` | off | Do not strip Markdown |
| `--words` | off | Approximate word timings in JSON |
| `--srt [PATH]`, `--vtt [PATH]` | — | Write subtitles |
| `--subtitles PATH` | — | `.srt` or `.vtt`, inferred by extension |
| `--play`, `--wait` | off | Play the result, optionally wait |
| `--no-cache` | cache on | Bypass the chunk and final cache |
| `--cache-dir PATH` | auto | Override the cache location |
| `--max-chars N` | 320 | Longest chunk sent to an engine |
| `--threads N` | config | Native model threads, `1–16`; lower on a memory-tight phone |
| `--memory MB` | auto | Engine memory budget; enables low-memory mode when tight |
| `--gpu auto\|off\|on` | `auto` | Use an installed ONNX Runtime GPU provider |
| `--timeout SEC` | `0` | Whole-run deadline (`0` = none) |
| `--engine-timeout SEC` | engine | Per-engine-call deadline |
| `--nice N` | `0` | Lower process priority (`0–19`) |
| `--retries N` | `1` | Extra attempts after a transient engine/OOM failure |
| `--max-chunks N` | 4000 | Refuse a runaway plan |
| `--min-free-mb N` | 64 | Refuse to start below this much free RAM |
| `--min-free-disk-mb N` | 200 | Refuse to start below this much free disk |
| `--max-output-mb N` | `0` | Refuse oversized output (`0` = no cap) |
| `--resume[=ID]`, `--state PATH`, `--no-state`, `--fresh` | — | Crash recovery (see below) |
| `--lexicon PATH` | auto | JSON pronunciation dictionary |
| `--instructions TEXT` | — | Steer cloud voices (OpenAI) |

Text is read from positional arguments, repeated `--text`, `--file`, or stdin,
in that order of precedence. Markdown is cleaned unless `--raw` is used.
`-o -` writes audio bytes to stdout; `--json` cannot be combined with it.

`native` is an alias for `piper` and selects the same VITS graph family through
the native runner. `auto` prefers an installed Kokoro voice, then Piper, then
eSpeak. Cloud engines are never selected by `auto`.

## Presets

| Preset | Character | LUFS |
| --- | --- | --- |
| `natural` | Clean neutral assistant | -16 |
| `narration` | Measured documentary | -18 |
| `audiobook` | Slow, warm, long-form | -18 |
| `podcast` | Punchy two-host | -16 |
| `news` | Crisp broadcast | -16 |
| `calm` | Soft, unhurried | -20 |
| `whisper` | Close-mic, airy | -22 |
| `excited` | Upbeat and forward | -15 |
| `sad` | Slow, low, reflective | -19 |
| `angry` | Tense and compressed | -14 |
| `warm` | Friendly and rounded | -17 |
| `announcer` | Big and confident | -14 |

A preset sets prosody (rate, pitch, volume, sentence/paragraph gaps) and the
master (loudness, tone, compression, ambience). Command-line flags override
preset values.

Custom presets are merged from config:

```json
{
  "presets": {
    "night": { "rate": 0.82, "pitch": -1.5, "lufs": -21, "room": "small" }
  }
}
```

```sh
logic-audio say "Sleep now." --preset night
```

## Performance markup

Inline tags change the delivery from that point until the closing tag, the end
of input, or `[reset]`:

```text
[pause 500]            silence, also [break 500ms] or [pause 1s]
[rate 0.9]             slower; [rate 1.1] faster, [rate] resets
[pitch -2]             semitones, [pitch +1.5]
[volume -3]            dB
[voice alice]          switch voice mid-utterance
[preset whisper]       switch performance preset
[/rate] [/pitch] …     close a tag and restore the previous value
[reset]                clear all active styles
```

Example:

```sh
logic-audio say \
  "The room went quiet. [pause 800] [rate 0.85] [pitch -2] \
   Then, a whisper.[/pitch][/rate] [preset news] Back to the news."
```

A tag must be attached to text to affect it. Unknown brackets are kept
literally, which leaves room for engine-specific syntax — including ElevenLabs
v3 audio tags such as `[whispers]` or `[laughs]` when using
`--engine elevenlabs --model eleven_v3`.

## SSML subset

`--ssml` forces SSML parsing; SSML-looking input is detected automatically.
Supported:

```xml
<speak>
  Normal text.
  <break time="600ms"/>
  <prosody rate="90%" pitch="-2st" volume="soft">slower and lower</prosody>
  <voice name="en-gb">a different voice</voice>
  <emphasis level="strong">important</emphasis>
  <say-as interpret-as="characters">ABC</say-as>
  <sub alias="Logic Audio">LA</sub>
  <phoneme ph="...">word</phoneme>
</speak>
```

Unsupported tags are ignored with a warning. `prosody` accepts named rates
(`slow`, `fast`), percentages and multipliers; pitch accepts semitones (`-2st`),
named values and percentages; volume accepts dB, percentages and named values.

## Scripts and audiobooks

`script` renders dialogue with one voice per speaker:

```text
@title The Long Night
@preset audiobook
@cast narrator=kokoro:am_michael
@cast alice=espeak:en-gb

## Chapter One
narrator: It was a cold night in the city.
alice: [style whisper] Did you hear that?
narrator: [pause 700] Nothing. Just the wind.

## Chapter Two
narrator: Morning came slowly.
alice: I told you it was nothing.
```

Directives:

| Directive | Meaning |
| --- | --- |
| `@title TITLE` | Script title |
| `@voice NAME` | Default voice for uncast speakers |
| `@preset NAME` | Default performance preset |
| `@cast name=voice` | Map a speaker to a voice |
| `@chapter TITLE` | Start a chapter |
| `@pause MS` | Insert silence |
| `## TITLE` | Start a chapter |
| `# comment` | Ignored (a single `# heading` warns; use `##` for chapters) |

Lines before the first `##` belong to a chapter named `Main`. `name: text`
start a speaker line; a missing cast entry falls back to the default voice with
a warning. Cast can also be added on the command line:

```sh
logic-audio script story.txt -o story.wav \
  --cast host=kokoro:am_michael --cast guest=espeak:en-gb --srt
```

Long-form output:

```sh
# one continuous file, 1.2 s between chapters
logic-audio script story.txt -o story.wav --chapter-pause 1200

# one mastered file plus subtitles per chapter, and index.json
logic-audio script story.txt --split-chapters --chapter-dir chapters/ --srt

# one AAC audiobook with embedded chapter markers
logic-audio script story.txt -o book.m4b --m4b
```

`--split-chapters` writes `01-chapter-one.wav`, `01-chapter-one.srt`, …, plus
`index.json` with titles, durations and byte sizes. In split mode explicit
subtitle paths are replaced by per-chapter sibling files.

`--m4b [PATH]` renders and masters each chapter, concatenates them, and muxes
one AAC `.m4b`/MP4 file with chapter markers read by players and audiobook
apps. It and `--split-chapters` are mutually exclusive.

## Engines

| Engine | Model | Rate | Notes |
| --- | --- | --- | --- |
| `kokoro` | Kokoro-82M, int8 | 24 kHz | Best local quality; 50+ voices; ~13 s per sentence on a phone |
| `piper` / `native` | Piper VITS | 22.05/44.1 kHz | Tiny and private; quality depends on the voice |
| `espeak` | eSpeak-ng | 22.05 kHz | Instant, robotic fallback |
| `openai` | `gpt-4o-mini-tts` etc. | provider | Cloud; supports `--instructions` |
| `elevenlabs` | `eleven_v3`, `eleven_multilingual_v2`, … | provider | Cloud; best naturalness |

Local engines do not need a network after the model is installed. They need
`espeak-ng` at runtime for phonemization: Logic Audio sends IPA phones to the
ONNX graph, it does not use eSpeak's audio for Kokoro/Piper synthesis.

### Kokoro specifics

Kokoro has a 510-token context. Logic Audio counts tokens before synthesis and
splits on word boundaries, then joins the parts at 24 kHz before mastering, so
long text is safe. Style vectors are selected per token length from the voice
`.bin` file.

The English tokenizer path is the most mature. Other languages are phonemized
with eSpeak-ng's IPA, which is serviceable but does not use Kokoro's original
language-specific dictionaries; treat Japanese and Chinese as experimental.

### Piper specifics

Logic Audio no longer runs the `piper` executable. The `.onnx` graph is fed
directly with `input`, `input_lengths` and `scales` (noise, length, noise-w),
and the resulting waveform is written as wav. Speed, pitch and volume are then
applied by the shared pipeline, never by a second wrapper.

## How the master chain works

The internal pipeline is 44.1 kHz mono:

1. **Chunking** — sentences are split at `--max-chars` (320 by default) and
   grouped by voice/performance up to 900 characters, so long text does not
   hit engine limits and repeated text can be cached. Kokoro parts are further
   bounded to its 510-token context.
2. **Engine output** — the native runner writes a wav at the model's own rate
   (22.05 kHz for VITS, 24 kHz for Kokoro); eSpeak and cloud engines produce
   wav/mp3 as needed.
3. **Performance** — leading/trailing silence is trimmed, `rubberband` changes
   tempo without shifting pitch, then pitch and volume are applied.
4. **Join** — chunks and pauses are concatenated at 44.1 kHz.
5. **Master** — high-pass, optional FFT denoise, de-esser, low-mid cut,
   presence EQ, bass shelf, gentle bus compression, optional ambience
   (`small`/`medium`/`large`), then loudness. The conditioned track is measured
   with EBU R128, the exact gain is applied, true peaks are limited, and the
   result is measured and corrected again until it is within ±0.5 LU of the
   target (or the ceiling prevents more gain). This avoids `loudnorm`'s linear
   mode silently under-shooting short, high-crest speech.
6. **Verify and report** — the encoded file is measured again; JSON exposes
   `sourceLufs`, `achievedLufs`, `truePeakDb` and `targetMet`, and an unmet
   target is a warning. `analyze` runs the same measurement on any file.
7. **Subtitles and metadata** — measured segment timings come from the real
   timeline; sentence boundaries snap to detected pauses.

The same chain is available for existing recordings with `master`, which can
also trim silence, concatenate several files with a gap, and apply fades or
manual EQ/compression settings:

```sh
logic-audio master intro.wav body.wav --concat --gap 400 -o joined.wav --lufs -16
logic-audio master take.wav -o clean.flac --denoise --presence 1.5 --bass 1
```

## Cloud voices

Both providers use the same markup, chunking, caching and mastering. API keys
come from environment variables (or a provider `apiKey` in config, which is
redacted by `config show`):

```sh
export OPENAI_API_KEY=...
export ELEVENLABS_API_KEY=...
```

```sh
# OpenAI (default gpt-4o-mini-tts, voice alloy)
logic-audio say "A calm, close narration." --engine openai --voice alloy \
  --instructions "warm, close mic, unhurried"

# ElevenLabs, highest-quality model
logic-audio say "A dramatic line. [whispers] And then silence." \
  --engine elevenlabs --voice 21m00Tcm4TlvDq8ikWAM --model eleven_v3

# a stable multilingual voice
logic-audio say "Bonjour." --engine elevenlabs \
  --voice 21m00Tcm4TlvDq8ikWAM --model eleven_multilingual_v2
```

Provider settings live under `providers` in config:

```json
{
  "providers": {
    "openai": {
      "type": "openai",
      "baseURL": "https://api.openai.com/v1",
      "model": "gpt-4o-mini-tts",
      "voice": "alloy",
      "apiKeyEnv": "OPENAI_API_KEY"
    },
    "elevenlabs": {
      "type": "elevenlabs",
      "baseURL": "https://api.elevenlabs.io/v1",
      "model": "eleven_multilingual_v2",
      "voice": "21m00Tcm4TlvDq8ikWAM",
      "apiKeyEnv": "ELEVENLABS_API_KEY",
      "outputFormat": "mp3_44100_128",
      "settings": {
        "stability": 0.45,
        "similarity_boost": 0.8,
        "style": 0.15,
        "use_speaker_boost": true
      }
    }
  }
}
```

An OpenAI-compatible endpoint can be added under any provider key with
`"type": "openai"` and its own `baseURL`. ElevenLabs raw PCM output is not
supported; use an mp3 or wav output format. Pass `--model eleven_v3` per
request or set `providers.elevenlabs.model` to make v3 the default.

## Configuration

Config is merged, later wins:

1. `~/.config/logic-audio/config.json` (or `$LOGIC_AUDIO_CONFIG_DIR/config.json`)
2. `./logic-audio.json` or `./.logic-audio.json`
3. `LOGIC_AUDIO_*` environment variables
4. command-line flags

```sh
logic-audio config init
logic-audio config path
logic-audio config show
```

JSON with `//` comments and trailing commas is accepted. `config show`
redacts keys that look like `apiKey`, `token` or `secret`.

Useful environment variables:

| Variable | Meaning |
| --- | --- |
| `LOGIC_AUDIO_CONFIG_DIR` | Config directory |
| `LOGIC_AUDIO_CACHE_DIR` | Cache directory |
| `LOGIC_AUDIO_DATA_DIR` | Data directory |
| `LOGIC_AUDIO_ENGINE` | Default engine |
| `LOGIC_AUDIO_VOICE` | Default voice |
| `LOGIC_AUDIO_PRESET` | Default preset |
| `LOGIC_AUDIO_FORMAT` | Default output format |
| `LOGIC_AUDIO_LEXICON` | Pronunciation dictionary path |
| `LOGIC_AUDIO_FFMPEG`, `LOGIC_AUDIO_FFPROBE` | Binary overrides |
| `LOGIC_AUDIO_ORT_PREFIX` | ONNX Runtime prefix |
| `LOGIC_AUDIO_STATE` | `0`/`off` disables run journals |
| `LOGIC_AUDIO_STATE_KEEP` | Finished runs kept by automatic cleanup (20) |
| `LOGIC_AUDIO_CACHE_MAX` | Cache size cap in bytes |
| `PIPER_VOICE_PATH` | Voice directory (Kokoro and Piper) |
| `OPENAI_API_KEY`, `ELEVENLABS_API_KEY` | Provider keys |
| `NO_COLOR` | Disable ANSI colour |
| `LOGIC_AUDIO_DEBUG` | Print stack traces |

### Engine tuning

```json
{
  "native": { "ortPrefix": null, "threads": 2, "timeoutMs": 300000 },
  "kokoro": { "threads": 4, "model": "model_quantized.onnx", "voice": "am_michael" }
}
```

`native.threads` controls the VITS runner; `kokoro.threads` controls Kokoro
(on a phone, 4 threads is a good balance of speed and memory). `--threads N`
overrides both for one run; if Android kills the model on a loaded phone, try
`--threads 2` (Logic Audio names the signal in the error when this happens).

### Voice aliases and casting

```json
{
  "voices": {
    "narrator": { "model": "am_michael", "rate": 0.95, "pitch": -0.5 },
    "host": { "model": "en_US-lessac-medium", "preset": "podcast" },
    "british": "espeak:en-gb"
  },
  "cast": {
    "alice": "narrator"
  }
}
```

```sh
logic-audio say "Once upon a time." --voice narrator
```

### Pronunciation lexicon

```json
{
  "Logic Audio": "lojik audio",
  "API": "A P I",
  "kubectl": "kube control"
}
```

Pass it with `--lexicon words.json`, set `lexiconPath`, or place
`lexicon.json` next to the user config. Entries are whole-word,
case-insensitive regular expressions and are applied per chunk. An inline
lexicon can also live under `lexicon` in config.

## JSON output

Every command accepts `--json` and returns one object on stdout:

```json
{
  "ok": true,
  "command": "say",
  "version": "0.4.0",
  "elapsedMs": 18420,
  "warnings": [],
  "data": {
    "output": "/abs/path/speech.wav",
    "format": "wav",
    "duration": 3.214,
    "sampleRate": 44100,
    "channels": 1,
    "engine": "kokoro",
    "engines": ["kokoro"],
    "voice": "am_michael",
    "voices": ["am_michael"],
    "preset": "narration",
    "mode": "markup",
    "targetLufs": -18,
    "truePeak": -1.5,
    "sourceLufs": -24,
    "achievedLufs": -18.1,
    "truePeakDb": -1.8,
    "targetMet": true,
    "cached": false,
    "chunksCached": 0,
    "chunkCount": 1,
    "bytes": 283456,
    "wordsApproximate": true,
    "segments": [
      {
        "id": 1,
        "text": "Hello.",
        "start": 0,
        "end": 0.793,
        "duration": 0.793,
        "voice": "am_michael",
        "engine": "kokoro",
        "rate": 0.94,
        "pitch": -0.4,
        "volume": 0,
        "words": [
          { "word": "Hello", "start": 0, "end": 0.7 }
        ]
      }
    ],
    "subtitles": [
      { "file": "/abs/path/speech.srt", "format": "srt", "cues": 3 }
    ]
  }
}
```

Errors keep the same envelope with `ok: false` and an `error` object:

```json
{
  "ok": false,
  "command": "say",
  "version": "0.4.0",
  "error": {
    "code": "E_ENGINE",
    "message": "ffmpeg failed (exit 234)",
    "hint": "check the input file; resume with the same command plus --resume=20261202T161551-say-769e5f",
    "runId": "20261202T161551-say-769e5f",
    "stateDir": "/home/me/.cache/logic-audio/runs/20261202T161551-say-769e5f"
  }
}
```

Exit codes:

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Internal error (`E_INTERNAL`) |
| 2 | Usage, text or option error (`E_USAGE`, `E_NO_TEXT`) |
| 3 | File or voice not found (`E_NOT_FOUND`, `E_NO_VOICE`) |
| 4 | Engine failure (`E_ENGINE`) |
| 5 | I/O error (`E_IO`) |
| 6 | ffmpeg/ffprobe failure (`E_FFMPEG`) |
| 7 | Network or provider failure (`E_NETWORK`) |
| 8 | RAM or disk below the safety floor (`E_RESOURCE`) |
| 9 | Run state missing, corrupt or for different input (`E_STATE`) |
| 10 | Run or download locked by another process (`E_BUSY`) |
| 11 | Timeout, chunk or output-size limit reached (`E_LIMIT`) |

### Agent tips

- Prefer `--json` and read `data.segments` for citations, captions and sync.
- Use `--dry-run --json` to plan timing before synthesis.
- `--srt` and `--vtt` give ready-to-publish captions.
- `-o -` streams audio bytes; do not combine it with `--json`.
- Long inputs are safe: chunking is automatic and cached chunks make a retry
  after an edit cheap.
- After a failure, read `error.runId` and retry with `--resume`: finished
  chunks are reused, so a crash does not cost the whole render.
- Use `runs --json` to poll status from a supervising process. A run is
  `done`, `failed` or `interrupted`.
- Set `--timeout`, `--max-chunks` and `--max-output-mb` when an agent runs
  unattended; `E_LIMIT` is a clean, resumable stop rather than a hang.
- `--no-cache` when the same text must be re-rendered with a changed voice
  model file or engine state that is not part of the key.
- Every command is idempotent for the same inputs; when the cache is enabled,
  output files are copied atomically.

## Caching

Two levels:

- **Chunk cache** — the processed audio for one engine/voice/text/performance
  combination. Unchanged sentences are reused when neighboring text changes.
- **Final cache** — the fully mastered file for one exact request, including
  format, sample rate, words flag and fades.

Keys include the model path, model mtime and (for Kokoro) the style-vector path
and mtime, so reinstalling a voice invalidates its entries. Cloud keys include
provider settings but never the API key. Mastering options are part of the
final key, so changing `--lufs`, `--true-peak`, EQ or fades cannot reuse a
stale master. The cache prunes itself to `cacheMaxBytes` (512 MB by default)
after a render; manage it manually with:

```sh
logic-audio cache
logic-audio cache prune --max 256
logic-audio cache prune --max-size 256MB
logic-audio cache clear
logic-audio cache path
```

## Crash recovery and resumable runs

Every `say`, `script`, `master` and `voices --install` call writes a durable
run journal under `<cache>/runs/<id>/`:

```text
state.json      atomic snapshot (temp file, fsync, rename)
journal.ndjson  append-only event log
work/           chunk, chapter and intermediate audio
lock            pid + host; stale locks from dead processes are recovered
```

Steps are content-keyed (`chunk:<hash>`, `chapter-01:final`,
`install:<voice>`), so a resumed run reuses every finished chunk instead of
starting over. A step left `running` by a dead process is marked `interrupted`
and retried. The journal is updated after each step, not at the end.

```sh
# after a crash, OOM kill or Ctrl-C
logic-audio say --file book.md -o book.wav --resume
logic-audio script story.txt -o book.wav --resume=<id>
logic-audio master take.wav -o clean.wav --resume

# inspect what survived
logic-audio runs
logic-audio runs show last
logic-audio runs show 20261202T161551-say-769e5f
logic-audio runs clean --keep 20
logic-audio runs path
```

| Flag | Meaning |
| --- | --- |
| `--resume` | Resume the newest unfinished run of this command |
| `--resume=<id>` | Resume one specific run (also accepts a state path) |
| `--state PATH` | Put the journal at PATH (implies `--resume` if it exists) |
| `--no-state` | Do not write a journal for this call |
| `--fresh` | Start a new run even if one is unfinished |

The same input text and non-runtime options must be repeated: the journal
stores a fingerprint and refuses (`E_STATE`) to mix two different requests.
A JSON failure includes `error.runId` and `error.stateDir`, and its hint
contains the exact `--resume=<id>` command. Failed and interrupted runs are
never deleted by `runs clean` unless you pass `--failed`.

Voice and model downloads resume too. A partial file is kept as `file.part`
with a small `file.part.json` sidecar, the next attempt asks for the remaining
bytes with an HTTP `Range` header, and the finished file is verified against
the publisher's sha256 before it is renamed into place. A server that ignores
`Range` is restarted cleanly rather than appended twice.

## Resource limits

The governor covers what actually breaks a long render on a small machine:
RAM, disk, CPU threads, priority, timeouts, retries, chunk count and output
size. Admission runs before synthesis; it refuses with `E_RESOURCE` when free
RAM or disk is below the floor.

```json
{
  "state": { "enabled": true, "keep": 20 },
  "limits": {
    "threads": 0,
    "maxThreads": 0,
    "memoryMB": 0,
    "minFreeMB": 64,
    "minFreeDiskMB": 200,
    "timeoutMs": 0,
    "engineTimeoutMs": 0,
    "gpu": "auto",
    "gpuDevice": 0,
    "nice": 0,
    "retries": 1,
    "backoffMs": 1200,
    "maxChunks": 4000,
    "maxOutputMB": 0
  }
}
```

`threads: 0` keeps each engine's own default, capped by `maxThreads` and the
CPU count (one core is left for the OS). `memoryMB` below roughly 2 GB puts the
native runner in low-memory mode: the ORT arena and memory pattern are disabled
and inter-op threads drop to one. A transient OOM halves the thread count and
retries with backoff. `timeoutMs` is the whole-run deadline and
`engineTimeoutMs` the per-call deadline; both fail with `E_LIMIT`.

GPU selection is explicit:

- `auto` (default) uses the CPU when ONNX Runtime is a CPU-only build.
- `off` never asks for a GPU.
- `on` fails loudly (`E_ENGINE`) unless a CUDA/ROCm provider shared library is
  installed and loadable. It never silently pretends the CPU is a GPU.
- `--gpu-device N` chooses the device id.

```sh
# a 1 GB phone: politeness, fewer threads, a 10 minute cap
logic-audio say --file book.md -o book.wav \
  --threads 2 --memory 900 --nice 10 --timeout 600 --resume

# refuse a runaway or oversized job
logic-audio say --file book.md --max-chunks 500 --max-output-mb 1024
```

Environment variables: `LOGIC_AUDIO_THREADS`, `LOGIC_AUDIO_MAX_THREADS`,
`LOGIC_AUDIO_MEMORY_MB`, `LOGIC_AUDIO_MIN_FREE_MB`,
`LOGIC_AUDIO_MIN_FREE_DISK_MB`,
`LOGIC_AUDIO_TIMEOUT_SEC`, `LOGIC_AUDIO_ENGINE_TIMEOUT_SEC`,
`LOGIC_AUDIO_GPU`, `LOGIC_AUDIO_GPU_DEVICE`, `LOGIC_AUDIO_NICE`,
`LOGIC_AUDIO_RETRIES`, `LOGIC_AUDIO_MAX_CHUNKS`,
`LOGIC_AUDIO_MAX_OUTPUT_MB`, `LOGIC_AUDIO_STATE`, `LOGIC_AUDIO_STATE_KEEP`
and `LOGIC_AUDIO_CACHE_MAX`. `doctor` reports the resolved limits and current
free memory/disk; `capabilities --json` includes the same block.

## Limitations

- Local naturalness is bounded by the model. Kokoro-82M is strong for its size
  and clearly better than small Piper `medium` voices, but it is not
  ElevenLabs v3. eSpeak is intentionally a fallback. Use the cloud engine when
  v3-level expressiveness is required.
- Kokoro is evaluated mainly on English here. Non-English voices are
  phonemized with eSpeak IPA rather than the model's original G2P, so Japanese,
  Chinese and some others are experimental.
- Kokoro on a phone is slow relative to Piper (roughly 10–25 s per sentence on
  this device, depending on threads); the cache makes repeated renders cheap.
- Word timings are approximate. No supported engine exposes phoneme-level
  alignment, so words are distributed inside measured sentence durations.
  Results are flagged with `wordsApproximate: true`.
- Inline `[preset ...]` changes performance per line, not the final master
  chain; the file-wide master comes from the command or script preset.
- Raw ElevenLabs PCM output is rejected; choose an mp3 or wav output format.
- Playback uses `termux-media-player` by default and is fire-and-forget unless
  `--wait` is set.
- No live streaming synthesis yet; `-o -` writes a completed file to stdout.

## Development

```sh
node bin/logic-audio.js help
node test/smoke.js
node test/state.js                      # recovery + resumable downloads
LA_TEST_PIPER=1 node test/smoke.js     # add one real VITS render
LA_TEST_KOKORO=1 node test/smoke.js    # add one real Kokoro render
```

The smoke suite uses a temporary home, config and cache, never touches the
network, and skips audio checks when ffmpeg or espeak-ng is missing. Set
`LA_KEEP_TEST_FILES=1` to keep its temporary directory.

The native runner is built on demand:

```sh
cc -O2 -std=c11 -o native/bin/la-tts native/la-tts.c \
  -I"$LOGIC_AUDIO_ORT_PREFIX/include/onnxruntime" \
  -L"$LOGIC_AUDIO_ORT_PREFIX/lib" -lonnxruntime -lm
```

Layout:

```text
bin/logic-audio.js   executable entry point and error envelope
native/la-tts.c      ONNX Runtime C runner (VITS + Kokoro graphs)
src/cli.js           commands, argv parsing, help, JSON output
src/speech.js        plan, chunk, synthesize, join, master, cache orchestration
src/audio.js         ffmpeg helpers: probe, process, concat, loudness, master
src/engines/native.js  phonemization, token mapping, runner build, VITS/Kokoro
src/engines/espeak.js  eSpeak fallback
src/engines/http.js    OpenAI-compatible and ElevenLabs adapters
src/markup.js        bracket markup and SSML subset parser
src/script.js        cast/chapter dialogue parser
src/text.js          Markdown cleanup, sentences, lexicon, word timings
src/presets.js       performance and mastering presets
src/voices.js        Kokoro/Piper/eSpeak discovery, aliases, install
src/cache.js         chunk/final cache, stats, prune
src/state.js         atomic run journal, lock, recovery, resume, runs
src/limits.js        resource governor: RAM/disk/CPU/GPU/timeouts/retries
src/subtitles.js     SRT/WebVTT cue rendering
src/config.js        defaults, JSONC loading, env overrides
test/state.js        crash-recovery and Range-download regression tests
AGENT.md             compact, agent-first usage contract
```

Zero npm runtime dependencies, ESM, Node 18+.

### Rust port

`rust/` is a full, dependency-free Rust implementation of the same CLI. It
shares the config/cache/run-journal formats with the Node version, so the two
runtimes can reuse each other's cached audio and resume each other's runs.

```sh
cd rust
cargo build --release
rust/target/release/logic-audio doctor --synth
cargo test
```

See [rust/README.md](rust/README.md) for build notes, runtime requirements and
the current parity status. The Node implementation remains the reference while
parity is finished; both accept the same commands, options, environment
variables and JSON shapes.

## License

MIT.
