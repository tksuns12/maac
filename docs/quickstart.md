# Quick start

Get your first deterministic MaaC track rendered in under two minutes — either
straight in your browser or offline from the CLI.

> **Zero install:** Try the [**MaaC WASM Playground**](https://tksuns12.github.io/maac/)
> or the [**4-Genre Game Arcade**](https://tksuns12.github.io/maac/demo.html)
> directly in your browser.

## 1. Install the `maac` CLI

**One-line prebuilt binary (macOS Apple Silicon / Linux x86_64 & arm64):**

```sh
curl -fsSL https://raw.githubusercontent.com/tksuns12/maac/main/install.sh | sh
```

**Or install from crates.io:**

```sh
cargo install maac --locked
```

**Or build from a local repository clone (works offline once cached):**

```sh
cargo build --release --locked
cargo install --path . --locked
```

Verify the installation:

```sh
maac --version
```

The installed compiler and renderer do not use the network.

## 2. Scaffold and render a starter project

Generate a runnable starter score anywhere on disk with `maac init`:

```sh
maac init my-bgm --template game-bgm
cd my-bgm
maac build main.maac --loop-wrap --format ogg --profile song -o bgm.ogg
```

Available templates (`maac init --list`):
- `hello` — minimal 30-line piano + drums starter
- `game-bgm` — 16-bar seamless orchestral/studio BGM loop
- `christmas` — additive seasonal variation layered over `game-bgm`
- `game-stems` — vertical-remixing stems (`explore`, `combat`, `lead`, `kick`)
- `sfx-pack` — multi-region game/UI SFX bank (slice with `maac export-sfx`)

Or inspect the built-in instruments directly from the binary:

```sh
maac instruments --libraries
maac instruments --library std/studio/1.2.0
maac instruments --library std/orchestra/1.0.0
maac instruments piano --library std/studio/1.2.0 --json
```

Built-in libraries (`std/studio/1.2.0`, `std/orchestra/1.0.0`,
`std/acoustic/1.0.0`, `std/basic/1.1.0`) are embedded directly inside the
`maac` binary, so scores using them compile and render offline without
downloading external sample packs.

## 3. Measure mixes and iterate live

Run single-pass acoustic telemetry (ITU-R BS.1770-5 LUFS, 4× True Peak,
10-octave spectrum, stereo phase, buried notes, and mix findings) while writing
audio in the same render pass:

```sh
maac analyze main.maac --profile song --write-wav bgm.ogg --format ogg --loop-wrap
```

Auto-rebuild and inspect live telemetry on every save:

```sh
maac watch main.maac --profile song -o bgm.ogg --format ogg --loop-wrap
```

To share a reusable theme across multiple seasonal or mood variants (`library` +
`import`), propagate SHA-256 import pins in one pass with:

```sh
maac sync-imports .
```

## 4. Drive real DAW instruments (`MaaC Arranger` & `MaaC Listen`)

You do not need to give up Kontakt, Spitfire BBCSO, Serum, or your DAW mix bus.
Prebuilt native **CLAP / VST3 / macOS AUv2** plugins are published alongside
each release (see [docs/plugins.md](plugins.md)):

- **`MaaC Arranger`** — loads a live `.maac` score inside REAPER, Logic Pro,
  Ableton Live, FL Studio, Bitwig, or Cubase, syncs to host tempo/transport,
  and routes multi-channel MIDI + expression (`CC1`/`CC11`/`CC74`/Pitch Bend)
  straight into your existing DAW instruments.
- **`MaaC Listen` + `maac listen`** — zero-latency mix telemetry plugin on your
  DAW buses that streams bar-by-bar LUFS, True Peak, spectra, and cross-bus
  masking clashes to your terminal.

You can also export Format 1 MIDI or import an existing `.mid` sketch from the
CLI:

```sh
maac import-midi sketch.mid -o song.maac
maac export-midi song.maac -o song.mid
```

## 5. Project entrypoints, `--profile song`, and retained plans

In a directory containing `main.maac`, omitting the filename targets
`main.maac` directly (see [project-entrypoint.md](project-entrypoint.md)):

```sh
maac check . --profile song
maac compile . --profile song -o song.performance.json
maac render song.performance.json --profile song -o song.wav --format pcm16
```

- `--profile song` raises only the execution work budget from the default 500M
  to 100B units for multi-instrument full tracks; all other bounds stay
  unchanged.
- WAV export defaults to 48 kHz float32 (`--format pcm16` / `--format ogg` are
  also supported). Existing output files require `--force`; failed renders leave
  existing destinations intact.
- Add `--json` to CLI commands (`maac check main.maac --json`,
  `maac analyze main.maac --json`) for structured machine-readable diagnostics
  and measurements.

## Next steps

- [Authoring a first score](tutorial.md) — step-by-step introduction to
  patterns, chords, voicings, overrides, and routing.
- [CLI and library reference](reference.md) — full command flags and syntax.
- [Production & mixing guide](production.md) — `requires = ["maac.production/1"]`,
  `fx.eq/1`, `fx.compressor/1`, `fx.reverb/1`, `fx.limiter/1`, and `maac deliver`.
- [Capability matrix](capabilities.md) and [diagnostics guide](diagnostics.md) —
  exact feature scope and error codes.
- [`maac-audio` agent skill](../skills/maac-audio/SKILL.md) — ready-to-use BGM,
  stems, and SFX runbook for coding agents.
