# Logic Audio — Rust port

A full Rust implementation of the Logic Audio CLI, built as a parallel crate
next to the Node.js original. It is not a wrapper: command parsing, text
markup, chunking, phonemization, the native ONNX runner, mastering, caching,
run journals, resource limits and JSON output all live in this crate.

The Node implementation stays in the repository as the reference
implementation while parity is verified.

## Build

```sh
cd rust
cargo build --release
```

The binary is `rust/target/release/logic-audio`. No external crates are used;
the build needs only a Rust toolchain (`pkg install rust` on Termux).

Runtime requirements are the same as the Node CLI:

- `ffmpeg` and `ffprobe`
- `espeak-ng` for phonemization and fallback synthesis
- ONNX Runtime `>= 1.16` (plus the Kokoro/Piper model files) for native voices
- optional `termux-media-player` for `--play`

ONNX Runtime is loaded at runtime with `dlopen`, searched in
`LOGIC_AUDIO_ORT_PREFIX`, the `native.ortPrefix` config value,
`$PREFIX/opt/ort`, `~/.local/ort`, then the usual system prefixes.

```sh
export LOGIC_AUDIO_ORT_PREFIX="$HOME/.local/ort"
rust/target/release/logic-audio doctor --synth
```

## Usage

The command surface is identical to `node bin/logic-audio.js`:

```sh
rust/target/release/logic-audio say "Hello." --engine espeak --voice en-us -o hello.wav
rust/target/release/logic-audio say "Hello." --json
rust/target/release/logic-audio script story.md --json
rust/target/release/logic-audio master input.wav --json
rust/target/release/logic-audio doctor --json
```

## Measurement and QA (Rust-only)

The Rust CLI adds commands that the Node CLI does not have. They are the first
slice of the 100-feature roadmap and are documented in `ROADMAP-100.md`.

```sh
# Real-time factor, peak RSS, chunk count and projected 1-hour time
logic-audio bench --engine kokoro --voice am_michael --threads 4 --memory 800

# PCM audit: LUFS, LRA, true peak, crest, noise floor, sibilance, DC,
# silence ratio, clipping and NaN/Inf samples
logic-audio inspect voice.wav --json

# Fail a render that trips the QA gate (exit code 12, E_QA)
logic-audio say --file book.txt -o book.wav --qa

# NDJSON progress on stderr (stdout stays clean)
logic-audio say --file book.txt -o book.wav --progress-json

# Shell completion
logic-audio completions bash > ~/.local/share/bash-completion/completions/logic-audio
```

## Low-RAM tuning (Rust-only)

The phone-class path is the default: Kokoro uses the INT8 graph
(`model_quantized.onnx`) unless `kokoro.precision` is `fp16`/`fp32` or an exact
`kokoro.model` is configured.

```sh
# Pin to the little cores for cool, low-power long renders
logic-audio say --file book.txt -o book.wav --cores little --thermal auto

# Two big cores are the best speed/heat trade-off on a Helio G35
logic-audio say --file article.txt -o article.wav --cores big --threads 2
```

Measured on the target Realme C20 class phone with Kokoro INT8 (`am_michael`,
24 kHz, narration preset; `bench` peak RSS):

| Threads | Cores | Peak RSS | 3.65 s audio |
|---|---|---|---|
| 1 | little | 127.6 MB | 85.4 s |
| 2 | big | 141.7 MB | 35.8 s |

Both are well inside the 350 MB target. `--thermal auto` halves the threads at
68 °C, quarters them at 75 °C and drops to one at 85 °C. `doctor` prints the
hottest CPU/SOC zone and the current cap. A run keeps one ONNX session warm for
all of its chunks, so the 92 MB Kokoro graph is loaded once rather than per
sub-chunk. Allocator pages are returned to the kernel after every native run
(`mallopt(M_PURGE)` on bionic, `malloc_trim` on glibc), so long chunked renders
do not accumulate arena slack.

`bench` accepts the same flags as `say`, disables the cache by default so an
earlier render cannot shorten the sample, and renders to a temporary directory
that is removed unless `--keep-work` is given. `inspect` streams decoded f32
samples and never loads a whole file into memory. `--qa` runs the same audit on
say/script/master output and fails on clipping, near-total silence, NaN/Inf or
excessive DC offset. `--progress-json` writes one compact JSON object per line
to stderr (`start`, `chunk`, `done`, `error`), so agents can follow a long
render while stdout keeps only the final result.

The same environment variables apply:

- `LOGIC_AUDIO_CONFIG_DIR`, `LOGIC_AUDIO_CACHE_DIR`
- `LOGIC_AUDIO_ORT_PREFIX`
- `LOGIC_AUDIO_TEST_FAIL_AFTER` (mid-render crash hook)
- `LOGIC_AUDIO_DEBUG_KEY=1` (print cache-key parts)
- `NO_COLOR=1`

Cache keys and run-journal fingerprints are byte-compatible with the Node
implementation, so either runtime can reuse the other's cached audio and
resume each other's interrupted runs.

## Tests

```sh
cd rust
cargo test
```

The suite includes unit tests for JSON, text and cache keys plus black-box CLI
contract tests that run the built binary against isolated config/cache
directories.

## Parity notes

- JSON key order, exit codes, help text and error envelopes match the Node CLI.
- Unknown commands, missing files, invalid options, failure hints and resumable
  runs match.
- WAV/MP3/FLAC output and mastered audio are byte-identical for eSpeak input.
- Native Kokoro PCM is not bit-identical to Node (different inference math),
  but metadata, duration and byte size match. Node itself is not stable across
  machines for native inference.
- `doctor` reports a `rust` runtime check instead of `node`; this is the one
  intentional schema difference in existing commands.
- `bench`, `inspect`, `completions` and `--qa` are Rust-only additions; they do
  not exist in the Node CLI. The exit code `12` maps to `E_QA`.
- OGG/Opus containers include a random stream serial in both runtimes, so those
  bytes differ run-to-run and are not compared byte-for-byte.
- The invalid-JSON config hint uses the crate's own parser wording rather than
  V8's exact message.
