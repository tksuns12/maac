<div align="center">

<img src="docs/assets/maac-banner.jpg" alt="MaaC: write music as text, render it to audio. A score in code turns into a glowing audio waveform." width="800">

# MaaC (Music as a Code)

**Write music as text. Render it to audio.**<br>
Every sound is synthesized from code, with no recordings or sound libraries to download.<br>
On the same machine and build, the same source renders to the same bytes, offline.

[![CI](https://github.com/tksuns12/maac/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/tksuns12/maac/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tksuns12/maac?label=release&color=orange)](https://github.com/tksuns12/maac/releases/latest)
[![Status: experimental](https://img.shields.io/badge/status-experimental-orange.svg)](CHANGELOG.md)
[![License: Apache 2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Platforms: macOS, Linux and Windows](https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-lightgrey.svg)](#install)
[![Written in Rust](https://img.shields.io/badge/written%20in-Rust-b7410e.svg?logo=rust&logoColor=white)](https://www.rust-lang.org)

[![Commits per month](https://img.shields.io/github/commit-activity/m/tksuns12/maac?label=commits)](https://github.com/tksuns12/maac/commits/main)
[![Documentation](https://img.shields.io/badge/docs-guides%20and%20reference-blue.svg)](docs/README.md)
[![For people and AI models](https://img.shields.io/badge/for-people%20and%20AI%20models-8250df.svg)](docs/ai-producer-guide.md)
[![Discussions](https://img.shields.io/badge/discussions-ask%20or%20share-2ea44f.svg?logo=github)](https://github.com/tksuns12/maac/discussions)

[Listen](#listen) · [What a score looks like](#what-a-score-looks-like) · [Install](#install) · [Quick start](#quick-start) · [Documentation](#documentation)

</div>

https://github.com/user-attachments/assets/5267df8e-7702-46f0-a5bd-edf78ea8b474

A 50-second tour: a song written as text, rendered, edited and measured. The
terminal output is redrawn from real `maac` 0.6.1 runs.

MaaC is a text language for music, and a Rust command-line tool that turns it
into audio. You write a score, its instruments and its mix as plain `.maac`
source. `maac` checks it, compiles it to an inspectable performance plan and
renders a WAV file. Every sound is synthesized from code, with no recordings or
sound libraries to download. On the same machine and build, the same source
always renders to the same bytes, offline. Across platforms the audio matches to
within floating-point rounding, not bit for bit.

It is built to be written by people and by AI models alike. `maac analyze`
reports what a render sounds like in numbers: loudness per section, peaks,
octave bands, buried or mistuned notes. A producer who cannot listen can
still check a mix.

**Status:** experimental, version 0.7.5. Tested on macOS, Linux, and Windows,
with prebuilt binaries for all three. The [changelog](CHANGELOG.md) records what
has changed.

## Listen

Five songs written entirely in MaaC source by an AI producer, rendered and
mastered by `maac`, with no samples or recordings. Every instrument is built
in, except "Homeward"'s brass, flute and percussion, "Afterlight"'s kick and
synthesizers and "Lantern Street"'s acoustic guitar, which the songs build
from MaaC's synthesis nodes:

- **"Homeward"**, an orchestral film cue that turns from D minor to D
  major, with bowed strings, harp, horns, trumpets, flute and timpani
  (2:08):
  [listen](docs/assets/audio/homeward.m4a) ·
  [source](examples/homeward/homeward.maac)

  https://github.com/user-attachments/assets/abe40905-cf90-43e2-8d28-ccce06af1043

- **"Afterlight"**, a 126 bpm progressive-house track with a supersaw lead
  and chords, a plucked arpeggio, a saw bass, piano, drums and a riser,
  pumping to the kick (2:44):
  [listen](docs/assets/audio/afterlight.m4a) ·
  [source](examples/afterlight/afterlight.maac)

  https://github.com/user-attachments/assets/9bc65d39-c3e9-4384-81bf-3af6a79a7636

- **"Lantern Street"**, a 100 bpm pop song with piano, strummed acoustic
  guitar, an electric-guitar melody, bass, drums and pad (2:09):
  [listen](docs/assets/audio/lantern-street.m4a) ·
  [source](examples/lantern/lantern.maac)

  https://github.com/user-attachments/assets/431b6c29-5ece-442a-a056-a11e0050cdbe

- **"Morning Ferry"**, a 72 bpm rock ballad with electric guitars, picked
  acoustic guitar, bass, drums and pad (2:17):
  [listen](docs/assets/audio/morning-ferry.m4a) ·
  [source](examples/ferry/ferry.maac)

  https://github.com/user-attachments/assets/8e2f0317-84f8-40d0-852b-5cfa182f3827

- **"Late Window"**, a 90 bpm lo-fi hip-hop track with electric piano,
  nylon guitar, bass, drums and pad (1:18):
  [listen](docs/assets/audio/late-window.m4a) ·
  [source](examples/lofi/lofi.maac)

  https://github.com/user-attachments/assets/0ff10c58-6695-4d53-a81c-c97c4fbe98b4

`maac analyze --images` draws what it measures. The spectrogram of "Morning
Ferry"'s master, with its six sections marked:

![Spectrogram of the "Morning Ferry" master: dense choruses between sparser verses](docs/assets/ferry-spectrogram.png)

And its piano roll, one color per part:

![Piano roll of "Morning Ferry": melody, chords, bass and drum hits by part](docs/assets/ferry-piano-roll.png)

And the companion AI-native desktop workstation, [**MaaC Studio**](studio/README.md),
co-producing "Lantern Street" live with the **AI Co-Producer** panel (Claude /
Codex / Gemini / AGY CLI integration, live 3-band spectral telemetry, bar
Review Pins, and instant A/B auditioning), Harmony Chord Track, piano keyboard
roll, automation curve, and drum hits:

![MaaC Studio AI-native DAW co-producing "Lantern Street" with AI Co-Producer panel, live 3-band spectral telemetry, Harmony Chord Track, piano keyboard roll, automation curve, and drum hits](docs/assets/maac-studio.png)

## What a score looks like

[`examples/hello.maac`](examples/hello.maac), a piano and a drum kit:

```maac
maac 1;

project hello {
  score = [0q, 16q]; rate = 48000Hz; tail = 3s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 84bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }

node piano { instrument = &studio.piano; config = { voices = 16; }; }
node drums { instrument = &studio.drums; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect piano_mix { from = &piano:out; to = &mix:in; }
connect drums_mix { from = &drums:out; to = &mix:in; }

pattern chords { length = 4q;
  chord c { at = 0q; dur = 2q; pitches = [C3, E4, G4]; velocity = 0.6; }
  chord a { at = 2q; dur = 2q; pitches = [A2, C4, E4]; velocity = 0.5; }
}
pattern beat { length = 2q;
  hit kick  { at = 0q; key = "kick";  velocity = 0.7; }
  hit hat   { at = 1/2q; key = "hat"; velocity = 0.4; }
  hit snare { at = 1q; key = "snare"; velocity = 0.6; }
  hit hat2  { at = 3/2q; key = "hat"; velocity = 0.4; }
}
track keys { target = &piano:events; }
track kit { target = &drums:events; }
place progression { pattern = &chords; track = &keys; at = 0q; count = 4; }
place groove { pattern = &beat; track = &kit; at = 0q; count = 8; }
```

Positions and lengths are exact fractions of a quarter note (`q`), so
nothing drifts. Patterns are placed on tracks, tracks feed instrument nodes,
and nodes connect into a mix.

## Install

**Prebuilt binary.** Download the archive for your platform from the
[latest release](https://github.com/tksuns12/maac/releases/latest): macOS on
Apple silicon (`aarch64-apple-darwin`), Linux on x86_64 or arm64
(`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`), or Windows on x86_64
(`x86_64-pc-windows-msvc`, `.zip`). The Linux binaries need glibc 2.35 or newer
(Ubuntu 22.04, Debian 12). Each archive holds `maac` and the examples, and has a
`.sha256` checksum beside it. On a Mac:

```sh
curl -LO https://github.com/tksuns12/maac/releases/download/v0.7.5/maac-v0.7.5-aarch64-apple-darwin.tar.gz
tar -xzf maac-v0.7.5-aarch64-apple-darwin.tar.gz
cd maac-v0.7.5-aarch64-apple-darwin
./maac --version
```

Prebuilt companion GUI archives for macOS Apple silicon
(`maac-studio-v0.7.5-aarch64-apple-darwin.tar.gz`, containing `MaaC Studio.app`),
Linux x86_64 (`maac-studio-v0.7.5-x86_64-unknown-linux-gnu.tar.gz`), and
Windows x86_64 (`maac-studio-v0.7.5-x86_64-pc-windows-msvc.zip`) are also
attached to each GitHub release.

Move `maac` to a directory on your `PATH` to run it from anywhere. macOS
quarantines a binary downloaded with a web browser; run
`xattr -d com.apple.quarantine maac` once to allow it.

**From crates.io,** with a current stable [Rust toolchain](https://rustup.rs):

```sh
cargo install maac --locked
```

This installs only `maac`. To follow the quick start you need the `examples`
folder, which is in the repository and in each release archive.

**From source,** on any platform with a current stable
[Rust toolchain](https://rustup.rs); with rustup, the build uses the version in
`rust-toolchain.toml`. Intel Macs are untested.

```sh
git clone https://github.com/tksuns12/maac.git
cd maac
cargo install --path . --locked
```

This puts `maac` on your path. `maac` never contacts the network.

## Quick start

From the repository root, or the unpacked archive, render the example above
and listen to `hello.wav` in any audio player:

```sh
maac build examples/hello.maac -o hello.wav
```

Hear what the built-in instruments can do with two complete songs, both
written by an AI producer with MaaC:

```sh
maac build examples/ferry/ferry.maac --profile song -o ferry.wav   # a rock ballad
maac build examples/lofi/lofi.maac --profile song -o lofi.wav      # a lo-fi track
```

Ask the analyzer how a render sounds, section by section:

```sh
maac analyze examples/ferry/ferry.maac --profile song --section regions
```

Browse the instruments and their controls:

```sh
maac instruments --library std/studio/1.2.0
maac instruments piano --library std/studio/1.2.0 --json
```

The steps behind `build` are also separate commands:

```sh
maac check examples/hello.maac
maac compile examples/hello.maac -o hello.performance.json
maac render hello.performance.json -o hello.wav --force
```

Renders are 48 kHz float WAV by default; `--format pcm16` writes 16-bit.
Existing files are kept unless you pass `--force`. Long songs need
`--profile song`, which raises the render-work allowance.

## What's included

- **A language for scores:** notes, chords and drum hits with exact timing;
  reusable patterns with transposition and repeats; tempo ramps, meters,
  grooves and named sections. See the [tutorial](docs/tutorial.md).
- **Built-in instruments,** all synthesized and needing no downloads:
  - [studio](docs/studio-instruments.md): electric and acoustic piano,
    electric guitar, bass, pad and drum kit, whose sound follows velocity;
  - [orchestra](docs/orchestra-instruments.md): violin, viola, cello and
    bass sections that bow connected lines, and a concert harp;
  - [acoustic](docs/acoustic-guitars.md): steel, nylon and muted acoustic
    guitars;
  - [basic](docs/basic-instruments.md): 24 general-purpose sounds.
- **Your own instruments:** oscillators, wavetables, FM, plucked and bowed
  strings, resonator banks, filters and saturation, wired as voice graphs with
  controls and presets ([instruments](docs/instruments.md)).
- **Recorded audio:** sample kits, arranged clips with fades, and
  tempo-following warps ([core kit](docs/core-kit.md),
  [audio clips](docs/audio-clips.md)).
- **Mixing and delivery:** EQ, compression, reverb and a limiter, and
  `maac deliver` for masters and stems checked against loudness and peak
  targets ([production](docs/production.md)).
- **Per-note expression:** independent pitch bends, swells, timbre and
  pressure on overlapping notes.
- **Analysis:** loudness, peaks, spectra, stereo image and per-note findings,
  plus spectrogram and piano-roll images ([analyze](docs/analyze.md)).
- **Interactive playback & companion GUI:** the Rust library provides
  checkpointed sessions, seamless looping, real-time mute/parameter overrides
  and an optional Cranelift `jit` renderer
  ([reference](docs/reference.md#interactive-sessions-and-playback)). A
  companion native Rust GUI lives in [`studio/`](studio/README.md) as a
  separate workspace (excluded from the core `maac` crate) with piano-roll,
  drum-hit, automation and mixer editing, AI co-producer collaboration,
  AUv2/CLAP/VST3 hosting with **Freeze → .maac**, and `.sf2`/`.sfz` import.

The [feature tour](docs/features.md) walks through each with a runnable
example, and the [capability matrix](docs/capabilities.md) gives exact
limits.

## How MaaC relates to other tools

MaaC is not the first language that turns text into audio.
[Csound](https://csound.com) renders text scores and instruments too. It has a
far larger instrument library, real-time and MIDI support and a long-standing
community, so if you need a mature sound engine, use it. MaaC aims at a
different layer: a score-first language with chords, patterns, sections,
tempo and time as exact fractions, built-in synthesized instruments, and
`maac analyze`, a report per section and per note for a producer, or an AI
model, that cannot listen. Csound can measure loudness too (its `lufs`
opcode). We did not find a per-note report like `maac analyze` in Csound, but
we have not compared the two systematically. The `maac` CLI renders offline; interactive playback and GUI authoring live in
the library session API and the separate [`studio/`](studio/README.md) workspace.

## Documentation

The [documentation index](docs/README.md) lists every guide by topic.

- **Start here:** [quick start](docs/quickstart.md),
  [tutorial](docs/tutorial.md), [AI producer guide](docs/ai-producer-guide.md)
- **Reference:** [CLI and library reference](docs/reference.md),
  [diagnostics](docs/diagnostics.md),
  [performance-plan format](docs/performance-plan.md),
  [capability matrix](docs/capabilities.md)
- **Language:** the [MaaC/1 specification](MaaC-1-Specification.md), its
  [grammar](spec/grammar.ebnf) and [syntax-tree schema](spec/syntax-tree.schema.json).
  The specification is a design draft; the implementation covers a
  documented subset.
- **Design and evidence:** the
  [design principles](docs/design/design-principles.md) and the
  [roadmap](docs/design/language-specification-plan.md#current-priorities).
  The proposals and decisions in [`docs/design/`](docs/design/) record why
  each feature works as it does, and the reports and AI production trials in
  [`docs/reports/`](docs/reports/) how it was checked.

## Contributing

Bug reports, ideas and reports on how the instruments sound are welcome in
[issues](https://github.com/tksuns12/maac/issues/new/choose); questions and
music made with MaaC in
[discussions](https://github.com/tksuns12/maac/discussions). The
[contribution guide](CONTRIBUTING.md) explains the ways to help, the
development setup and the checks CI runs. Everyone taking part follows the
[code of conduct](CODE_OF_CONDUCT.md). Report security issues privately,
as described in [SECURITY.md](SECURITY.md).

## License

Apache License, Version 2.0; see [LICENSE](LICENSE). Unless a file states
otherwise, this covers the Rust source, specification, grammars, schemas,
examples, tests and documentation. The [NOTICE](NOTICE) file records the
scope and how dependencies' own licenses apply.
