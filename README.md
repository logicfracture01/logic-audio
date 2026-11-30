# Logic Audio

Studio-grade text-to-speech for AI agents and the terminal.

Logic Audio is a local-first TTS CLI with a real audio pipeline: every
utterance is trimmed, cleaned, de-essed, EQ'd, compressed, room-treated when
asked, loudness-normalized to EBU R128, limited, and exported as wav, mp3, ogg,
opus or flac. It speaks plain text, Markdown, a small performance markup, an
SSML subset, or a multi-speaker script with chapters.

It is built for automation: one-line text or stdin, long-text chunking, JSON
with measured segment and word timings, SRT/VTT subtitles, deterministic
caching, and pluggable cloud voices.

> **Honest quality note.** The ceiling is the voice model. Local Piper voices
> are small, fast and private, but a 22 kHz `medium` model is not an
> ElevenLabs-class studio voice. eSpeak is a robotic fallback. Logic Audio's
> advantage is *control*: performance markup, per-speaker casting, mastering,
> caching and machine-readable output around whichever engine you choose. For
> top-tier naturalness, point `--engine elevenlabs` or `--engine openai` at a
> cloud voice.

## Features

- Local engines: **Piper** neural voices and **eSpeak-ng** fallback.
- Cloud engines: **OpenAI** speech and **ElevenLabs**, same markup and master chain.
- Deep performance control: rate, pitch, volume, pauses, per-line voice and preset.
- Presets for narration, audiobooks, podcasts, news, whispers, emotion and more.
- Practical SSML subset: `speak`, `break`, `prosody`, `voice`, `emphasis`,
  `p`, `s`, `say-as`, `sub`, `phoneme`.
- Script mode: speaker lines, cast, chapters, chapter splitting, audiobook output.
- Mastering: silence trim, high-pass, denoise, de-esser, EQ, compression,
  ambience, two-pass loudness normalization, true-peak limiter, fades.
- Subtitles and timings: SRT, WebVTT, measured segment times, approximate word times.
- Two-level cache (processed chunks + final render) keyed by text, voice,
  performance and mastering options.
- Zero runtime dependencies. Node.js 18+. MIT.

## Install

Requirements:

- Node.js **18 or newer**
- `ffmpeg` and `ffprobe` (the audio pipeline)
- `espeak-ng` (fallback engine)
- Optional: `piper` with a voice model for neural local speech
- Optional: `termux-media-player` for `--play` on Android/Termux

Termux:

```sh
pkg install nodejs ffmpeg espeak-ng piper-tts-cli
```

Then, from this repository:

```sh
pnpm link --global     # or: npm link
```

Both `logic-audio` and `la` are installed as command names.

```sh
logic-audio doctor --synth
```

`doctor` checks Node, ffmpeg/ffprobe, Piper, eSpeak, playback, cache and config.
`--synth` runs a real one-line synthesis test.

### Voices

Piper models live in `PIPER_VOICE_PATH`, `~/voices`,
`~/.local/share/piper`, `./voices` or `./piper-voices`.

```sh
logic-audio voices
logic-audio voices --install en_US-lessac-medium
logic-audio voices --install en_US-amy-medium de_DE-thorsten-medium
logic-audio voices --catalog
```

`--install` pulls the `.onnx` model and its `.json` config from the public
[rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices) catalog.
Voice ids use `locale-speaker-quality`, for example `en_US-lessac-medium`.

If Piper is installed in a non-standard place, set:

```sh
export PIPER_VOICE_PATH="$HOME/voices"
```

## Quick start

```sh
# one line to a mastered wav
logic-audio say "Welcome to Logic Audio." -o hello.wav

# long article from stdin, audiobook performance, with subtitles
cat article.md | logic-audio say -o article.mp3 --preset audiobook --srt

# expression and timing
logic-audio say "Wait.[pause 700] Did you hear that?" --preset whisper --room small

# alias an emotion and tweak the master
logic-audio say "It is going to be fine." --emotion calm --comp 0.25 --presence 0.5

# use a specific neural voice
logic-audio say "Chapter one." --voice en_US-lessac-medium --preset narration

# stream audio into a player
logic-audio say "Stream me." -o - | ffplay -autoexit -

# dialogue with casting
logic-audio script story.txt -o story.wav --srt

# fix a recording you already have
logic-audio master take.wav -o clean.wav --lufs -16 --denoise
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
| `voices` | List voices, install Piper models, show the catalog |
| `doctor` | Check ffmpeg, engines, voices, playback and cache |
| `cache` | Stats, prune, clear, path |
| `config` | Show resolved config, paths, or write a default config |
| `capabilities` | Machine-readable feature list for agents |
| `help [command]` | Overview or detailed command help |
| `version` | Print the version |

Global flags: `--json`/`-j`, `--quiet`/`-q`, `--dry-run`, `--verbose`.
`--dry-run` plans the work without writing audio, subtitles, chapter files,
downloaded voices, cache entries or config changes. It also previews
`master`, `voices --install`, `cache prune|clear` and `config init`.

## `say` options

Run `logic-audio help say` for the full list. The ones that matter:

| Option | Default | Meaning |
| --- | --- | --- |
| `-o, --out PATH` | `speech.wav` | File, directory, or `-` for stdout |
| `-f, --format FMT` | `wav` | `wav`, `mp3`, `ogg`, `opus`, `flac` |
| `-t, --text TEXT` | — | Text, repeatable |
| `--file PATH` | stdin | Read text from a file (`-` = stdin) |
| `--voice NAME` | first Piper | Model, eSpeak voice, alias, or cloud voice |
| `--engine NAME` | `auto` | `auto`, `piper`, `espeak`, `openai`, `elevenlabs`, `http` |
| `--provider NAME` | — | Provider key from config |
| `--model NAME` | — | Cloud model id |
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
| `--lexicon PATH` | auto | JSON pronunciation dictionary |
| `--instructions TEXT` | — | Steer cloud voices (OpenAI) |

Text is read from positional arguments, repeated `--text`, `--file`, or stdin,
in that order of precedence. Markdown is cleaned unless `--raw` is used.
`-o -` writes audio bytes to stdout; `--json` cannot be combined with it.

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
literally, which leaves room for engine-specific syntax.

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
@cast narrator=en_US-lessac-medium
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
| `# comment` | Ignored |

Lines before the first `##` belong to a chapter named `Main`. `name: text`
start a speaker line; a missing cast entry falls back to the default voice with
a warning. Cast can also be added on the command line:

```sh
logic-audio script story.txt -o story.wav \
  --cast host=en_US-amy-medium --cast guest=espeak:en-gb --srt
```

Long-form output:

```sh
# one continuous file, 1.2 s between chapters
logic-audio script story.txt -o story.wav --chapter-pause 1200

# one mastered file plus subtitles per chapter, and index.json
logic-audio script story.txt --split-chapters --chapter-dir chapters/ --srt
```

`--split-chapters` writes `01-chapter-one.wav`, `01-chapter-one.srt`, …, plus
`index.json` with titles, durations and byte sizes. In split mode explicit
subtitle paths are replaced by per-chapter sibling files.

## How the master chain works

The internal pipeline is 44.1 kHz mono:

1. **Chunking** — sentences are split at `--max-chars` (320 by default) and
   grouped by voice/performance up to 900 characters, so long text does not
   hit engine limits and repeated text can be cached.
2. **Engine output** — Piper raw PCM is wrapped to wav; eSpeak and cloud
   engines produce wav/mp3 as needed.
3. **Performance** — leading/trailing silence is trimmed, `rubberband` changes
   tempo without shifting pitch, then pitch and volume are applied.
4. **Join** — chunks and pauses are concatenated at 44.1 kHz.
5. **Master** — high-pass, optional FFT denoise, de-esser, low-mid cut,
   presence EQ, bass shelf, gentle bus compression, optional ambience
   (`small`/`medium`/`large`), two-pass EBU R128 loudness normalization with a
   linear gain when possible, true-peak limiter, then export.
6. **Subtitles and metadata** — measured segment timings come from the real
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

# ElevenLabs (pass a voice id from your account)
logic-audio say "A dramatic line." --engine elevenlabs \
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
supported; use an mp3 or wav output format.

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
| `PIPER_VOICE_PATH` | Piper model search path |
| `OPENAI_API_KEY`, `ELEVENLABS_API_KEY` | Provider keys |
| `NO_COLOR` | Disable ANSI colour |
| `LOGIC_AUDIO_DEBUG` | Print stack traces |

### Voice aliases and casting

```json
{
  "voices": {
    "narrator": { "model": "en_US-lessac-medium", "rate": 0.95, "pitch": -0.5 },
    "host": { "model": "en_US-amy-medium", "preset": "podcast" },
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
  "version": "0.1.0",
  "elapsedMs": 4210,
  "warnings": [],
  "data": {
    "output": "/abs/path/speech.wav",
    "format": "wav",
    "duration": 9.325,
    "sampleRate": 44100,
    "channels": 1,
    "engine": "piper",
    "engines": ["piper"],
    "voice": "en_US-hfc_male-medium",
    "voices": ["en_US-hfc_male-medium"],
    "preset": "narration",
    "mode": "markup",
    "targetLufs": -18,
    "truePeak": -1.5,
    "sourceLufs": -24,
    "cached": false,
    "chunksCached": 0,
    "chunkCount": 2,
    "bytes": 822528,
    "wordsApproximate": true,
    "segments": [
      {
        "id": 1,
        "text": "Hello.",
        "start": 0,
        "end": 0.793,
        "duration": 0.793,
        "voice": "en_US-hfc_male-medium",
        "engine": "piper",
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
  "version": "0.1.0",
  "error": {
    "code": "E_NO_VOICE",
    "message": "voice \"nope\" is not installed",
    "hint": "run: logic-audio voices --install nope"
  }
}
```

Exit codes:

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Internal error |
| 2 | Usage, text or option error |
| 3 | File or voice not found |
| 4 | Engine failure |
| 5 | I/O error |
| 6 | ffmpeg/ffprobe failure |
| 7 | Network or provider failure |

### Agent tips

- Prefer `--json` and read `data.segments` for citations, captions and sync.
- Use `--dry-run --json` to plan cost and timing before synthesis.
- `--srt` and `--vtt` give ready-to-publish captions.
- `-o -` streams audio bytes; do not combine it with `--json`.
- Long inputs are safe: chunking is automatic and cached chunks make a retry
  after an edit cheap.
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

Keys include the model path and modification time, so reinstalling a voice
invalidates its entries. Cloud keys include provider settings but never the API
key. The cache prunes itself to `cacheMaxBytes` (512 MB by default) after a
render; manage it manually with:

```sh
logic-audio cache
logic-audio cache prune --max-size 256MB
logic-audio cache clear
logic-audio cache path
```

## Limitations

- Local naturalness is bounded by the installed Piper model. `medium` 22 kHz
  voices are efficient but not indistinguishable from humans; `high` models are
  larger and slower. eSpeak is intentionally a fallback.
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
LA_TEST_PIPER=1 node test/smoke.js   # add one real Piper render
```

The smoke suite uses a temporary home, config and cache, never touches the
network, and skips audio checks when ffmpeg or espeak-ng is missing. Set
`LA_KEEP_TEST_FILES=1` to keep its temporary directory.

Layout:

```text
bin/logic-audio.js   executable entry point and error envelope
src/cli.js           commands, argv parsing, help, JSON output
src/speech.js        plan, chunk, synthesize, join, master, cache orchestration
src/audio.js         ffmpeg helpers: probe, process, concat, loudness, master
src/markup.js        bracket markup and SSML subset parser
src/script.js        cast/chapter dialogue parser
src/text.js          Markdown cleanup, sentences, lexicon, word timings
src/presets.js       performance and mastering presets
src/voices.js        Piper/eSpeak discovery, aliases, HuggingFace install
src/cache.js         chunk/final cache, stats, prune
src/subtitles.js     SRT/WebVTT cue rendering
src/config.js        defaults, JSONC loading, env overrides
```

Zero runtime dependencies, ESM, Node 18+.

## License

MIT.
