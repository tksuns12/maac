<div align="center">

<img src="docs/assets/maac-banner.jpg" alt="MaaC: write music as text, render it to audio. A score in code turns into a glowing audio waveform." width="800">

# MaaC (Music as a Code)

**Write music as text. Co-produce with AI agents. Render with built-in synths — or your own plugins.**<br>
Start offline with zero downloads, or bring your existing **VST3 / CLAP / AUv2** plugins, **`.mid` MIDI**, **`.sf2`/`.sfz` SoundFonts**, and **`.wav`** clips into MaaC Studio.<br>
Freeze any plugin track back into `.maac` for deterministic, versionable, byte-identical offline renders.

[![CI](https://img.shields.io/github/actions/workflow/status/tksuns12/maac/ci.yml?branch=main&label=CI&logo=githubactions&logoColor=white)](https://github.com/tksuns12/maac/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tksuns12/maac?label=release&logo=github&color=orange)](https://github.com/tksuns12/maac/releases/latest)
[![crates.io](https://img.shields.io/crates/v/maac?logo=rust&logoColor=white&color=fc8d62)](https://crates.io/crates/maac)
[![crates.io downloads](https://img.shields.io/crates/d/maac?label=crate%20downloads&logo=rust&logoColor=white&color=2ea44f)](https://crates.io/crates/maac)
[![GitHub release downloads](https://img.shields.io/github/downloads/tksuns12/maac/total?label=release%20downloads&logo=github&color=0969da)](https://github.com/tksuns12/maac/releases)
[![docs.rs](https://img.shields.io/docsrs/maac?logo=docsdotrs&logoColor=white)](https://docs.rs/maac)
[![License: Apache 2.0](https://img.shields.io/github/license/tksuns12/maac?color=blue)](LICENSE)

[![GitHub stars](https://img.shields.io/github/stars/tksuns12/maac?style=flat&logo=github&color=e3b341)](https://github.com/tksuns12/maac/stargazers)
[![GitHub forks](https://img.shields.io/github/forks/tksuns12/maac?style=flat&logo=github&color=8b949e)](https://github.com/tksuns12/maac/network/members)
[![Commits per month](https://img.shields.io/github/commit-activity/m/tksuns12/maac?label=commits&logo=github&color=1f6feb)](https://github.com/tksuns12/maac/commits/main)
[![Last commit](https://img.shields.io/github/last-commit/tksuns12/maac?logo=git&logoColor=white&color=238636)](https://github.com/tksuns12/maac/commits/main)
[![Open issues](https://img.shields.io/github/issues/tksuns12/maac?logo=github&color=d29922)](https://github.com/tksuns12/maac/issues)
[![Discussions](https://img.shields.io/github/discussions/tksuns12/maac?logo=github&color=8957e5)](https://github.com/tksuns12/maac/discussions)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen?logo=github)](CONTRIBUTING.md)

[![Top language: Rust](https://img.shields.io/github/languages/top/tksuns12/maac?logo=rust&logoColor=white&color=b7410e)](https://www.rust-lang.org)
[![Code size](https://img.shields.io/github/languages/code-size/tksuns12/maac?color=5865f2)](https://github.com/tksuns12/maac)
[![macOS Apple Silicon](https://img.shields.io/badge/macOS-Apple%20Silicon-000000?logo=apple&logoColor=white)](#install)
[![Linux x86_64 and arm64](https://img.shields.io/badge/Linux-x86__64%20%7C%20arm64-FCC624?logo=linux&logoColor=black)](#install)
[![Windows x86_64](https://img.shields.io/badge/Windows-x86__64-0078D4)](#install)
[![Engine: Cranelift JIT and Bit-Identical](https://img.shields.io/badge/Engine-Cranelift%20JIT%20%2B%20Bit--Identical-06b6d4)](docs/reference.md)
[![Core CLI: 100% Offline](https://img.shields.io/badge/Core%20CLI-100%25%20Offline-10b981)](#install)

[![AI Agents: Claude, Codex and Gemini](https://img.shields.io/badge/AI%20Agents-Claude%20%7C%20Codex%20%7C%20Gemini-8b5cf6?logo=claude&logoColor=white)](docs/ai-producer-guide.md)
[![Plugins: VST3, CLAP and AUv2](https://img.shields.io/badge/Plugins-VST3%20%7C%20CLAP%20%7C%20AUv2-7c3aed)](#bring-your-own-plugins-midi--soundfonts)
[![MIDI: Import and Export .mid](https://img.shields.io/badge/MIDI-Import%20%26%20Export%20.mid-0284c7?logo=midi&logoColor=white)](#bring-your-own-plugins-midi--soundfonts)
[![SoundFonts: .sf2 and .sfz](https://img.shields.io/badge/SoundFonts-.sf2%20%7C%20.sfz-0d9488)](#bring-your-own-plugins-midi--soundfonts)
[![Freeze: Plugin to .maac](https://img.shields.io/badge/Freeze-Plugin%20%E2%86%92%20.maac-16a34a)](#bring-your-own-plugins-midi--soundfonts)
[![Studio: SHA-256 Auto-Update](https://img.shields.io/badge/Studio-SHA--256%20Auto--Update-f59e0b)](studio/README.md)
[![Status: experimental](https://img.shields.io/badge/status-experimental-orange)](CHANGELOG.md)

[Listen](#listen) · [Bring your own plugins & MIDI](#bring-your-own-plugins-midi--soundfonts) · [What a score looks like](#what-a-score-looks-like) · [Install](#install) · [Quick start](#quick-start) · [Documentation](#documentation)

</div>

https://github.com/user-attachments/assets/6ce8c42c-963c-4cb7-853a-da84c40e0bf9

A 70-second tour: a song written as plain text, co-produced live in MaaC Studio
with an AI agent, edited with instant A/B review, imported from `.mid` MIDI,
upgraded live from built-in synth → Salamander Yamaha C5 `.sfz` Grand Piano →
CLAP `Dexed` + `Dragonfly Hall Reverb`, and measured objectively with
`maac analyze`.

MaaC is a text language for music, a Rust command-line engine, and an AI-native
desktop workstation ([**MaaC Studio**](studio/README.md)). You write a score,
its instruments and its mix as plain `.maac` source; `maac` checks it, compiles
it to an inspectable performance plan and renders a WAV file. Its built-in
instruments synthesize everything from code with zero sample downloads so you
can start immediately offline — and whenever you want your studio sound library,
MaaC Studio lets you mount your own **VST3, CLAP, and macOS AUv2 plugins**,
import **`.sf2`/`.sfz` SoundFonts**, drag in **`.mid` MIDI** or **`.wav` audio
clips**, and **Freeze → `.maac`** so the entire project stays portable and
renders bit-identically on the same machine and build. Across platforms the
audio matches to within floating-point rounding, not bit for bit.

It is built to be written by people and by AI models alike. `maac analyze`
reports what a render sounds like in numbers: loudness per section, peaks,
octave bands, buried or mistuned notes. A producer who cannot listen can
still check a mix.

**Status:** experimental, version 0.8.0. Tested on macOS, Linux, and Windows,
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

  https://github.com/user-attachments/assets/79da8107-677c-4525-ba16-aeafc8333077

- **"Afterlight"**, a 126 bpm progressive-house track with a supersaw lead
  and chords, a plucked arpeggio, a saw bass, piano, drums and a riser,
  pumping to the kick (2:44):
  [listen](docs/assets/audio/afterlight.m4a) ·
  [source](examples/afterlight/afterlight.maac)

  https://github.com/user-attachments/assets/07cdbe8b-2524-45cf-b0c4-afd67a0178b8

- **"Lantern Street"**, a 100 bpm pop song with piano, strummed acoustic
  guitar, an electric-guitar melody, bass, drums and pad (2:09):
  [listen](docs/assets/audio/lantern-street.m4a) ·
  [source](examples/lantern/lantern.maac)

  https://github.com/user-attachments/assets/29868f78-560e-4350-afea-912ce1f6f813

- **"Morning Ferry"**, a 72 bpm rock ballad with electric guitars, picked
  acoustic guitar, bass, drums and pad (2:17):
  [listen](docs/assets/audio/morning-ferry.m4a) ·
  [source](examples/ferry/ferry.maac)

  https://github.com/user-attachments/assets/08cad10d-707a-46e3-b48b-663df7c52db2

- **"Late Window"**, a 90 bpm lo-fi hip-hop track with electric piano,
  nylon guitar, bass, drums and pad (1:18):
  [listen](docs/assets/audio/late-window.m4a) ·
  [source](examples/lofi/lofi.maac)

  https://github.com/user-attachments/assets/34db0c5f-16aa-4764-b9f9-c19c0fe12088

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

## Bring your own plugins, MIDI & SoundFonts

https://github.com/user-attachments/assets/2e1605af-ef48-4d25-bc7e-636e8fb0651a

A 28-second walkthrough: drag a `.mid` file straight into `.maac`, then hear
the exact same 2-bar phrase loudness-matched (`-16 LUFS`) across **A. Built-in
MaaC Synth** → **B. Imported `.sfz` Yamaha C5 Concert Grand Piano (Salamander)**
→ **C. External CLAP Plugins (`Dexed` + `Dragonfly Hall Reverb`)** with
one-click **Freeze → `.maac`**.

The built-in synthesizers let you and your AI agent sketch anywhere with zero
downloads, and when you want commercial or studio-grade timbres you do not have
to abandon your existing DAW gear. [**MaaC Studio**](studio/README.md) connects
directly to your local plugin, sampler, MIDI, and audio workflow:

- **VST3, CLAP & macOS AUv2 plugins + Native UI:** mount any installed synth or
  effect on a track, bus, or master insert (`+ Inst`, `+ FX`, `+ Master FX`),
  adjust live parameters or open floating native plugin UIs (macOS Cocoa,
  Windows Win32, Linux X11), and click **Freeze → `.maac`** to render any
  plugin chain into a SHA-256 pinned `frozen/*.pcm` asset wired into your
  `.maac` score — so CLI renders, CI, and AI agents stay 100% deterministic
  even on machines without the plugin.
- **SoundFont (`.sf2`) & SFZ (`.sfz`) import:** click **Import SF2 / SFZ...**
  (or drag-and-drop onto MaaC Studio) to convert existing sampler libraries
  into portable, bit-identical native MaaC `synth.sample/1` instruments.
- **Standard MIDI (`.mid`) round-trip:** drag in Format 0/1 `.mid` files to
  auto-map tracks, Channel 10 drums, and exact rational rhythms into `.maac`;
  record live from any class-compliant MIDI keyboard; and export multi-track
  `.mid` or per-track `.wav` stems back to Ableton, Logic, Reaper, or FL Studio.
- **Audio clips & multi-take mic recording:** drag in `.wav` recordings or
  record live microphone takes with comping (`maac.takes/1`) directly inside
  your `.maac` project.

![MaaC Studio Live Mixer & FX Console hosting CLAP Dexed on the picking track and CLAP Dragonfly Hall Reverb on the master bus, with Import SF2/SFZ, Open UI, and Freeze controls](docs/assets/maac-studio-plugins.png)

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
curl -LO https://github.com/tksuns12/maac/releases/download/v0.8.0/maac-v0.8.0-aarch64-apple-darwin.tar.gz
tar -xzf maac-v0.8.0-aarch64-apple-darwin.tar.gz
cd maac-v0.8.0-aarch64-apple-darwin
./maac --version
```

Prebuilt companion GUI archives for macOS Apple silicon
(`maac-studio-v0.8.0-aarch64-apple-darwin.tar.gz`, containing `MaaC Studio.app`),
Linux x86_64 (`maac-studio-v0.8.0-x86_64-unknown-linux-gnu.tar.gz`), and
Windows x86_64 (`maac-studio-v0.8.0-x86_64-pc-windows-msvc.zip`), as well as
prebuilt **DAW plugin archives** (`MaaC Arranger` & `MaaC Listen` —
`maac-plugins-v0.8.0-aarch64-apple-darwin.tar.gz` with CLAP/VST3/AUv2,
`maac-plugins-v0.8.0-x86_64-unknown-linux-gnu.tar.gz`, and
`maac-plugins-v0.8.0-x86_64-pc-windows-msvc.zip`; see [docs/plugins.md](docs/plugins.md)),
are also attached to each GitHub release.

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
- **Interactive playback, companion GUI & DAW plugins:** the Rust library provides
  checkpointed sessions, seamless looping, real-time mute/parameter overrides
  and an optional Cranelift `jit` renderer
  ([reference](docs/reference.md#interactive-sessions-and-playback)). A
  companion native Rust GUI lives in [`studio/`](studio/README.md) as a
  separate workspace (excluded from the core `maac` crate) with piano-roll,
  drum-hit, automation and mixer editing, AI co-producer collaboration,
  AUv2/CLAP/VST3 hosting with **Freeze → .maac**, and `.sf2`/`.sfz` import.
  Native **CLAP, VST3, and macOS AUv2** plugins (`MaaC Arranger` and
  `MaaC Listen`, plus `maac listen`) live in [`plugin/`](plugin/Cargo.toml)
  for using MaaC directly inside REAPER, Logic Pro, Ableton Live, FL Studio,
  Bitwig, and Cubase ([DAW plugins guide](docs/plugins.md)).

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
