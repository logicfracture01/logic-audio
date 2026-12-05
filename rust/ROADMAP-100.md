# Logic Audio — 100-feature roadmap

Source: `Logic Audio Prompt.md` (attached spec, 2026-12-05).
Target: Realme C20 class device (Helio G35, 8× Cortex-A53, 2 GB RAM,
Android/Termux aarch64), Kokoro-82M INT8, peak RSS target ~350 MB.

This file is the persistent plan. Work proceeds in small slices because the
app/session can be OOM-killed roughly every 20 minutes. Each slice: implement,
build, test, commit. `cargo test` must stay green.

Status legend:

- **DONE** — works today (may use ffmpeg rather than pure Rust).
- **PARTIAL** — related behaviour exists but does not meet the spec.
- **NEW** — not implemented.
- **RESEARCH** — feasibility must be proven before committing to it.
- **RELEASE** — packaging/CI work, not runtime code.

## Honest starting point

The current Rust port is a full feature-parity port of the Node CLI. It already
covers about 30 of the 100 items in some form: cache, chunking, multi-speaker
scripts, auto engine fallback, lexicons, silence trim, mastering, SRT/VTT,
M4B, JSON errors, doctor, stdin, and split chapters. The rest is new.

Three constraints need explicit decisions:

1. **350 MB RSS vs the current governor.** The port's admission check estimates
   ~634 MB for INT8 Kokoro with one thread. Actual RSS may be lower, but the
   target needs measurement before it can be guaranteed. `bench` comes first.
2. **Pure-Rust DSP vs the ffmpeg chain.** Today mastering, resampling and
   encoding shell out to ffmpeg. Items 41–60 and 81–82 require a native DSP
   path. This is the largest engineering block.
3. **Node parity vs Rust-first features.** New commands (`bench`, `inspect`,
   `serve`, `mcp`, `completions`, …) exist only in Rust. Help text will diverge
   from the Node CLI from that point on. The Node implementation stays as the
   reference for existing behaviour.

## Status map

### 1. Inference, memory and ARM64 low-RAM engine

| # | Feature | Status | Notes |
|---|---|---|---|
| 1 | mmap ONNX loader | RESEARCH | ORT C API loads by path and mmaps weights internally; measured peak RSS is already 127.6 MB at 1 thread, so explicit mapping is not on the critical path. |
| 2 | big.LITTLE core pinning | DONE | `--cores all|big|little` reads cpufreq topology and pins via `sched_setaffinity`; `doctor` reports the split. |
| 3 | Zero-allocation PCM ring buffer | NEW | Requires the native DSP chain first. |
| 4 | Auto INT8/Q8F16/FP16 selector | DONE | Kokoro now defaults to INT8; `kokoro.precision` selects fp16/fp32 explicitly. |
| 5 | Warm `serve` daemon | PARTIAL | Thread-local ONNX session cache keeps the graph warm across chunks in one run; the socket daemon is still open. |
| 6 | Disk-backed chunk LRU cache | DONE | Cache key needs `seed` once seeding exists. |
| 7 | Idle memory trim | DONE | `M_PURGE` on bionic / `malloc_trim` on glibc after every native session. |
| 8 | Thermal-aware throttle | DONE | `--thermal auto|off`; 68/75/85 °C cap threads to 1/2, 1/4 and 1; `doctor` shows the sensor. |
| 9 | Deterministic `--seed` | NEW | Seed pause jitter, room tone, dither. |
| 10 | EP fallback probe (NNAPI/XNNPACK) | RESEARCH | Depends on the Termux ORT build. |

### 2. Voice blending, context padding, short bursts

| # | Feature | Status | Notes |
|---|---|---|---|
| 11 | N-way style-vector blender | NEW | Interpolate 256-d style vectors. |
| 12 | Short-burst carrier wrapper | NEW | Needs duration handling / slicing. |
| 13 | Sliding-window continuous synthesis | NEW | Overlapping phoneme windows. |
| 14 | Named voice mixes (`voices.toml`) | PARTIAL | Casts/presets exist; no named blends. |
| 15 | Per-sentence style temperature | NEW | Seeded perturbation. |
| 16 | Multi-speaker script parser | DONE | `script` + `--cast`. |
| 17 | Duration-tensor word aligner | PARTIAL | `--words` is approximate. |
| 18 | Parenthetical/final-clause speed curves | NEW | Needs markup spans. |
| 19 | Chunk-length optimizer | DONE | `maxGroupChars` / `--max-chars`. |
| 20 | Fallback engine router | DONE | `--engine auto` → Kokoro/Piper/eSpeak. |

### 3. G2P, phonemization, normalization

| # | Feature | Status | Notes |
|---|---|---|---|
| 21 | Hybrid dictionary + eSpeak G2P | PARTIAL | eSpeak + lexicon only. |
| 22 | Pronunciation lexicon (`lexicon.toml`) | PARTIAL | JSON lexicon; exact/whole-word only. |
| 23 | Inline IPA escape syntax | NEW | `[word](/ipa/)`. |
| 24 | Number/currency/date normalizer | PARTIAL | Basic number expansion only. |
| 25 | Code/technical token verbalizer | PARTIAL | Markdown cleanup, no camelCase/URL. |
| 26 | Abbreviation/unit expander | PARTIAL | A few units only. |
| 27 | Homograph disambiguator | NEW | read/lead/live/record. |
| 28 | Markdown/HTML stripper | PARTIAL | Markdown yes; HTML/badges unclear. |
| 29 | `--dry-run-g2p` inspector | NEW | Text, IPA, estimated duration. |
| 30 | Sentence-type intonation hints | PARTIAL | Punctuation preserved, no explicit hints. |

### 4. Prosody, SSMD, pacing

| # | Feature | Status | Notes |
|---|---|---|---|
| 31 | SSMD `...n/w/c/s/p` markers | NEW | Existing `[pause]` and SSML `<break>` only. |
| 32 | Gaussian pause jitter | NEW | Seeded PRNG. |
| 33 | Emphasis gain envelopes | NEW | `*moderate*`, `**strong**`, `~soft~`. |
| 34 | WSOLA rate warping | NEW | 0.75–1.4× pitch-preserving. |
| 35 | Formant-preserving pitch nudges | NEW | ±1.5 semitones. |
| 36 | Breath/inhale injector | NEW | Level-matched, randomized. |
| 37 | Emotion/delivery tags | PARTIAL | Presets only (whisper, narration…). |
| 38 | 0.95× default for `am_michael` | NEW | Quality default change. |
| 39 | Onset/offset silence trim | DONE | Energy-gate trim in the pipeline. |
| 40 | Paragraph cadence contour | NEW | Longer breath + −1 dB tail. |

### 5. Vocal DSP and mastering

| # | Feature | Status | Notes |
|---|---|---|---|
| 41 | Pure-Rust 24→48 kHz sinc resampler | NEW | Currently ffmpeg `aresample`. |
| 42 | 80 Hz Linkwitz-Riley HPF | PARTIAL | ffmpeg high-pass only. |
| 43 | Adaptive INT8 de-esser | PARTIAL | ffmpeg de-esser. |
| 44 | 280–350 Hz boxiness dip | PARTIAL | Generic EQ options. |
| 45 | Warmth + presence EQ | PARTIAL | Generic EQ options. |
| 46 | Harmonic air exciter | PARTIAL | High-shelf only. |
| 47 | Transparent vocal compressor | PARTIAL | ffmpeg compressor. |
| 48 | EBU R128 normalizer | DONE | Two-pass ffmpeg loudnorm. |
| 49 | True-peak lookahead limiter | DONE | ffmpeg limiter. |
| 50 | New mastering presets | PARTIAL | `eleven-studio` etc. missing. |

### 6. Stitching, silence, ambience, mixing

| # | Feature | Status | Notes |
|---|---|---|---|
| 51 | Zero-crossing crossfade stitcher | PARTIAL | Plain WAV concat today. |
| 52 | −55 dBFS room-tone bed | NEW | Seeded pink/brown noise. |
| 53 | Early-reflection reverb | PARTIAL | ffmpeg room effect. |
| 54 | BGM sidechain ducking | NEW | `--bgm`. |
| 55 | Intro/outro stinger muxer | NEW | Crossfaded bumpers. |
| 56 | Binaural/stereo widener | NEW | Keep voice centered. |
| 57 | Adaptive noise-floor matcher | NEW | Match a reference clip. |
| 58 | Click/pop de-glitcher | NEW | Spike detection + interpolation. |
| 59 | `--channels 1|2` | NEW | Mono/stereo selector. |
| 60 | A/B DSP bypass | NEW | Emit raw + mastered. |

### 7. Agent, MCP and streaming APIs

| # | Feature | Status | Notes |
|---|---|---|---|
| 61 | Native MCP server | NEW | `mcp` over stdio/SSE. |
| 62 | OpenAI-compatible HTTP API | NEW | `POST /v1/audio/speech`. |
| 63 | Raw stdout PCM | PARTIAL | Encoded `-o -`; no f32le/s16le. |
| 64 | Chunked WebSocket/SSE streaming | NEW | Sentence-level frames. |
| 65 | NDJSON progress events | DONE | `--progress-json` on say/script/bench: start/chunk/done/error on stderr. |
| 66 | Batch storyboard manifest | NEW | Keep session loaded. |
| 67 | Idempotent output mode | NEW | WAV INFO hash; cache exists. |
| 68 | Webhook completion callback | NEW | Local POST of stats. |
| 69 | Agent-friendly error codes | DONE | Stable JSON envelope + hints. |
| 70 | Shell completions | DONE | `completions bash|zsh|fish|powershell` (static flags, no dynamic voice lookup yet). |

### 8. Timings, subtitles, logic-motion

| # | Feature | Status | Notes |
|---|---|---|---|
| 71 | Word-level JSON timings | PARTIAL | `--words` approximate. |
| 72 | Phoneme→viseme export | NEW | 8-shape mouth set. |
| 73 | SRT/VTT export | DONE | `--srt`, `--vtt`. |
| 74 | ASS karaoke export | NEW | `{\kf}` word highlight. |
| 75 | Beat/pause marker JSON | NEW | Scene-cut cues. |
| 76 | RMS envelope sidecar | NEW | 30/60 fps arrays. |
| 77 | `--for-motion` bundle | NEW | wav + timings + envelope + ass. |
| 78 | `--fit-duration` | NEW | Speed search 0.88–1.12×. |
| 79 | Pause-to-cue alignment | NEW | `[cue:...]` timestamps. |
| 80 | Chapter metadata | PARTIAL | M4B chapters; no WAV cues. |

### 9. Formats, scripting, batch

| # | Feature | Status | Notes |
|---|---|---|---|
| 81 | Pure-Rust WAV/FLAC encoder | PARTIAL | WAV native; FLAC via ffmpeg. |
| 82 | Pure-Rust Opus/Ogg writer | PARTIAL | Opus/Ogg via ffmpeg. |
| 83 | M4B audiobook packager | DONE | `--m4b`. |
| 84 | EPUB/PDF narrator | PARTIAL | md/txt only. |
| 85 | TOML/YAML project config | NEW | JSON config today. |
| 86 | Stdin/pipe support | DONE | `-` and `--file -`. |
| 87 | Diff-aware re-render | NEW | Sentence hashing + restitch. |
| 88 | Pronunciation test harness | NEW | Lexicon → valid phonemes. |
| 89 | Multi-language auto-detector | NEW | Route spans to phonemizers. |
| 90 | Split-by-sentence export | PARTIAL | Split chapters only. |

### 10. Packaging, quality gates, benchmarks

| # | Feature | Status | Notes |
|---|---|---|---|
| 91 | crates.io split | RELEASE | core lib + CLI crate. |
| 92 | Prebuilt ARM64 releases | RELEASE | GitHub Actions cross-compile. |
| 93 | Interactive model puller | PARTIAL | `voices --install`, checksum issue. |
| 94 | Silence/clipping/NaN QA gate | DONE | `inspect` PCM audit + `--qa` on say/script/master; exit code 12 (`E_QA`). |
| 95 | Hardware `bench` command | DONE | Real render, RTF, peak RSS, chunks, projected 1-hour time. |
| 96 | `inspect` loudness audit | DONE | Streamed PCM audit: LUFS/LRA/true peak, peak/RMS, crest, noise floor, sibilance, DC, clipping, NaN. |
| 97 | Spectrogram diff CI | NEW | Golden spectral tests. |
| 98 | Voice audition TUI | NEW | Preview blends live. |
| 99 | Offline `doctor` | DONE | Already checks RAM/CPU/ORT/voices. |
| 100 | Examples and showcase | PARTIAL | Demo assets; recipes need refreshing. |

## Phase plan

### Phase 0 — instrumentation and guardrails (first)

Items: 95, 96, 94, 70 (done), then 9, 65 (next).

Why first: every later claim (350 MB RSS, RTF, “no clipping”, thermal behaviour)
needs a measurement command. This phase is low risk and does not touch the
audio path.

Acceptance: `logic-audio bench --json` reports RTF, peak RSS, chunks and a
projected 1-hour time; `inspect` reports LUFS/crest/sibilance; a QA gate fails
on NaN/Inf/clipping. `cargo test` green.

### Phase 1 — low-RAM engine and streaming

Items: 1–8, 10.

Landed so far (Phase 1a): big.LITTLE pinning (2), automatic INT8 selection (4),
thermal-aware thread capping (8) and allocator purging (7), plus `doctor`/`bench`
reporting. Phase 1b adds a thread-local warm ONNX session so a run loads the
92 MB Kokoro graph once instead of once per sub-chunk (partial item 5).
Remaining: streaming PCM ring buffer (3), the `serve` socket (5), then the
research-gated mmap (1) and EP probe (10).

Acceptance: measured peak RSS on the target phone, a streaming PCM path that
does not hold a full track, thermal slowdown, and `serve` with a resident
session. This is the largest risk; mmap/EP items are research-gated.

### Phase 2 — voice, G2P and prosody quality

Items: 11–40.

Acceptance: style blending, carriers/sliding windows, normalization, SSMD,
jitter, emphasis, breath and cadence with unit tests.

### Phase 3 — pure-Rust DSP and mastering

Items: 41–60.

Acceptance: native resampler, filters, de-esser, compressor, limiter, room
tone/reverb, BGM ducking, stereo, A/B; no ffmpeg required for the DSP chain.
Golden spectral tests guard each filter.

### Phase 4 — agent APIs and streaming

Items: 61–70.

### Phase 5 — timings, motion and formats

Items: 71–90.

### Phase 6 — packaging and release

Items: 91–100 (already-done items excepted).

## Engineering rules

- Keep the Node implementation working as the parity reference.
- No Python runtime. Hand-write parsers/encoders where a crate would be large.
- Every new DSP filter gets unit tests and a golden-output check.
- Long renders stream and stay resumable; never buffer a whole book.
- Commit after each working slice; update `.progress.md` and this file.
- New Rust-only commands may diverge from Node help text; document it.
