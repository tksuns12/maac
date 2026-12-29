<div align="center">

<img src="docs/assets/maac-banner.jpg" alt="MaaC: write music as text, render it to audio. A score in code turns into a glowing audio waveform." width="800">

# MaaC (Music as a Code)

**Write music as plain text. Inspect mixes in numbers. Plug straight into your DAW.**<br>
An offline Rust score language and deterministic synthesizer, paired with native **CLAP / VST3 / macOS AUv2** plugins<br>
for **REAPER, Logic Pro, Ableton Live, FL Studio, Bitwig, and Cubase**.

[![Try in Browser (WASM Playground)](https://img.shields.io/badge/Try%20in%20Browser-WASM%20Playground-38bdf8?logo=webassembly&logoColor=white)](https://tksuns12.github.io/maac/)
[![CI](https://img.shields.io/github/actions/workflow/status/tksuns12/maac/ci.yml?branch=main&label=CI&logo=githubactions&logoColor=white)](https://github.com/tksuns12/maac/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tksuns12/maac?label=release&logo=github&color=orange)](https://github.com/tksuns12/maac/releases/latest)
[![crates.io](https://img.shields.io/crates/v/maac?logo=rust&logoColor=white&color=fc8d62)](https://crates.io/crates/maac)
[![License: Apache 2.0](https://img.shields.io/github/license/tksuns12/maac?color=blue)](LICENSE)
[![Status: experimental](https://img.shields.io/badge/status-experimental-orange)](CHANGELOG.md)

[![DAW Plugins: CLAP, VST3 and AUv2](https://img.shields.io/badge/DAW%20Plugins-CLAP%20%7C%20VST3%20%7C%20AUv2-7c3aed)](docs/plugins.md)
[![Core CLI: Offline](https://img.shields.io/badge/Core%20CLI-Offline-10b981)](#install)
[![Engine: Deterministic + Cranelift JIT](https://img.shields.io/badge/Engine-Deterministic%20%2B%20Cranelift%20JIT-06b6d4)](docs/reference.md)
[![Platforms: macOS, Linux and Windows](https://img.shields.io/badge/Platforms-macOS%20%7C%20Linux%20%7C%20Windows-0969da)](#install)

[**▶ Try in Browser**](https://tksuns12.github.io/maac/) · [Use inside your DAW](#use-inside-your-daw) · [What a score looks like](#what-a-score-looks-like) · [Listen](#listen) · [Install](#install) · [Quick start](#quick-start) · [Documentation](#documentation)

</div>

> **Try MaaC right in your browser (zero install):** Open the [**MaaC WASM Playground**](https://tksuns12.github.io/maac/) to edit scores, load local `.sf2` SoundFonts directly in WebAssembly, load WAM2 browser plugins or stream live Web MIDI Out to native DAW instruments, inspect `maac analyze` telemetry, import `.mid`, and export `.ogg` / `.wav` / `.mid` — or play the [**MaaC 4-Genre Game Arcade**](https://tksuns12.github.io/maac/demo.html) (Top-Down Cozy Town RPG + 0ms Winter Diff, Midnight Café Lo-Fi Rhythm, Cyber Boss Bullet-Hell Shmup, and Citadel JRPG Orchestra Battle), featuring real Studio External Plugin renders (Spitfire BBCSO Discover, Dexed, Apple DLS) alongside 1-click live WebAssembly synth editing and `.sf2` / Web MIDI / WAM2 loading.

MaaC is a plain-text score language, an offline Rust compiler and synthesizer
(`maac`), and two native DAW plugins ([**`MaaC Arranger`** and
**`MaaC Listen`**](docs/plugins.md)). You write notes, chords, grooves,
instruments, and full mixing graphs (parametric EQ, compression, sidechain
ducking, send buses, reverb, and true-peak limiting) in `.maac` source; `maac`
checks the score, compiles an inspectable performance plan, and renders
deterministic WAV or Ogg Vorbis audio with no sample downloads and no network
calls.

For production instruments, **`MaaC Arranger`** runs **at authoring time**
inside your DAW (driving Kontakt, BBC Symphony Orchestra, Serum, Dexed, or your
existing mix bus) so you bounce standard `.ogg` / `.wav` loops and stems to
ship in your game or video — you never ship VSTs or a custom audio runtime in
your build.

There is no AI model built into MaaC. Scores are plain text with exact rational
timing, so you can track them in Git, share common themes across variants with
`library`/`import` + `maac sync-imports`, edit them in any text editor, and
inspect mixes in objective numbers via **`maac analyze`** (offline) or
**`MaaC Listen` + `maac listen`** (live inside your DAW: bar-by-bar LUFS, true
peak, 10-octave spectra, stereo phase, buried notes, and cross-bus frequency
clashes). Because both the score/mix graph and the acoustic measurements are
plain text and JSON, the same edit-measure-refine loop pairs cleanly with
scripts or external coding assistants (`Claude`, `Codex`, `Gemini`, etc.) if
you use them.

**Status:** experimental, version 0.14.2. Tested on macOS, Linux, and Windows,
with prebuilt CLI binaries and DAW plugins for all three. The
[changelog](CHANGELOG.md) records what has changed.

## Use inside your DAW

You do not have to leave your DAW or give up Kontakt, BBC Symphony Orchestra,
Serum, or your mix bus — and if you make games, plugins stay strictly at
**authoring time** in your DAW while your build ships ordinary `.ogg` / `.wav`
loops and stems. MaaC ships two lightweight native plugins (**CLAP**, **VST3**,
and Apple `auval`-validated macOS **AUv2**; full setup in
[docs/plugins.md](docs/plugins.md)):

### 1. `MaaC Listen` + `maac listen`: Live Mix Telemetry (works on *any* DAW project)

Insert **`MaaC Listen`** on your **Master** bus and optionally on individual
buses (**Kick**, **Bass**, **Drums**, **Vocal**). Audio passes through
bit-identically with **0 samples latency**, while bar-indexed ITU-R BS.1770-5
loudness, 4× true peak, 10-octave spectra, stereo correlation/mono loss, and
cross-bus masking clashes stream to `~/.maac/listen/mix-session.json` (no
`.maac` score required).

From any terminal, script, or coding tool, run `maac listen` (or `maac --json listen`).
Pin a baseline before tweaking EQ or dynamics with **`SNAP A`** in the plugin or
`maac listen --save-baseline`, then run `maac listen --diff` (or switch to the
**`DIFF`** tab) to verify resolved masking clashes and exact `Δ LUFS` / `Δ dB`
changes:

```text
$ maac listen --bars 1-8
# MaaC Listen — Live DAW Mix Telemetry

## Active Buses
| Bus | Role | Int LUFS | Short LUFS | True Peak | Crest | Corr | Mono Loss |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Master | MASTER | -13.8 | -12.9 | -0.83 dBTP | 10.4 dB | +0.86 | 0.4 dB |
| Kick | BUS | -16.2 | -15.4 | -2.10 dBTP | 12.1 dB | +1.00 | 0.0 dB |
| Bass | BUS | -17.1 | -16.5 | -3.40 dBTP | 8.6 dB | +0.94 | 0.1 dB |

## Automated Findings
- **[WARN · MASK]** Kick and Bass overlap heavily at 63 Hz (Bar 5-8, +1.8 dB margin) — *Carve 2-3 dB around 63 Hz on Bass or tighten Kick sidechain release.*
```

### 2. `MaaC Arranger`: Plain-Text Scores inside your DAW

Insert **`MaaC Arranger`** on an instrument track to drive your existing DAW
synths and sample libraries from a live `.maac` file:

- **Host clock & tempo sync:** locks to your DAW transport and BPM across
  44.1 / 48 / 88.2 / 96 / 192 kHz without rewriting your `.maac` file unless you
  click **`Sync`**.
- **Drive your own instruments:** audition immediately with MaaC's built-in
  synths (`MON`), route live multi-channel MIDI Out (`CH 01–16`) straight into
  your own DAW instrument tracks, or drag-and-drop per-track miniature
  piano-roll clips (`DRAG ALL` / Format 1 `.mid`). With **`EXPR`** enabled
  (default), `.maac` expression curves and track level automations emit live
  `CC1` (Dynamics), `CC11` (Expression), `CC74` (Brightness), and 14-bit Pitch
  Bend, with CC chase on seek and pitch-bend reset on stop. You can also export
  the exact same Format 1 `.mid` files from the terminal via `maac export-midi`.
- **Melody Capture & Guard:** record your own melody over MIDI into `.maac`
  (`CAPTURE MELODY`) with **`GUARD`** enabled so external edits never silently
  alter your recorded notes.
- **Zero-stop A/B review:** edit `.maac` in any editor, terminal, or coding tool
  and save. The plugin hot-reloads without stopping playback and opens
  `A BEFORE | B AFTER` with line diffs, `Accept`, and `Revert`.

![MaaC Arranger CLAP plugin running inside REAPER with live zero-stop A/B review, Melody Guard, per-track MIDI channel routing, drag-and-drop piano-roll clip previews, and optional CLI console](docs/assets/maac-arranger-reaper.png)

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

Positions and lengths are exact fractions of a quarter note (`q`), so nothing
drifts. Patterns are placed on tracks, tracks feed instrument nodes, and nodes
connect into a mix. On the same machine and build, offline renders are
bit-identical; across platforms they match within floating-point rounding.

## Listen

### Driving an external sample library (and surgical `git diff` edits)

The same `.maac` score can be sketched offline with MaaC's built-in synths,
tweaked non-destructively in Git, and routed live into external DAW sample
libraries via `MaaC Arranger` (or `maac export-midi`) with no hand-edited MIDI
lanes:

- **"Starlight Harbor" — 3-stage continuous demo (0:34):**
  [listen (3-stage comparison)](docs/assets/audio/starlight-harbor-comparison.m4a) ·
  [listen (full 16-bar BBCSO Discover)](docs/assets/audio/starlight-harbor-bbcso-discover.m4a) ·
  [base score](skills/maac-audio/examples/game-bgm-base.maac) ·
  [Christmas diff](skills/maac-audio/examples/game-bgm-christmas.maac)
  - `0:00–0:08` (bars 1–4): built-in offline Rust synths (`maac build`, zero samples)
  - `0:08–0:15` (bars 5–8): additive `git diff` layering celesta, chimes, and sleigh bells onto the shared `harmony` timeline (all 873 original notes untouched)
  - `0:15–0:34` (bars 9–16): exact same `.maac` score driving Spitfire's free **BBC Symphony Orchestra Discover** across 20 orchestral stems via `MaaC Arranger`
- **"Homeward" climax via BBC Symphony Orchestra Discover (0:32):**
  [listen (external orchestra)](docs/assets/audio/homeward-bbcso-discover.m4a) ·
  [compare built-in synth (full 2:08)](docs/assets/audio/homeward.m4a) ·
  [source](examples/homeward/homeward.maac)
  — bars 23–33 routing notes and MIDI expression curves (`CC1` Dynamics, `CC11` Expression, 14-bit Pitch Bend) across 16 orchestral stems.

### Built-in offline synthesizer demos (zero samples)

Five full tracks written in `.maac` source and rendered offline by `maac` with
no samples or recordings (authored during early AI-assisted production trials).
Every instrument is built in, except "Homeward"'s brass, flute and percussion,
"Afterlight"'s kick and synthesizers and "Lantern Street"'s acoustic guitar,
which the songs build from MaaC's synthesis nodes:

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

## Install

### DAW Plugins (`MaaC Arranger` & `MaaC Listen`)

Download the plugin archive for your OS from the
[latest release](https://github.com/tksuns12/maac/releases/latest) (each has a
`.sha256` checksum and a one-click installer; see [docs/plugins.md](docs/plugins.md)):

- **macOS Apple silicon (CLAP, VST3, AUv2):** `maac-plugins-v0.14.2-aarch64-apple-darwin.tar.gz` → unpack and run `Install-macOS.command`
- **Windows x86_64 (CLAP, VST3):** `maac-plugins-v0.14.2-x86_64-pc-windows-msvc.zip` → unpack and run `.\install-windows.ps1`
- **Linux x86_64 (CLAP, VST3):** `maac-plugins-v0.14.2-x86_64-unknown-linux-gnu.tar.gz` → unpack and run `bash install-linux.sh`

### CLI (`maac`)

**One-line install (macOS Apple silicon, Linux x86_64 / arm64):** downloads the
latest release archive, verifies its `.sha256` checksum, and installs `maac` to
`~/.local/bin` (set `MAAC_INSTALL_DIR` or `MAAC_VERSION` to override):

```sh
curl -fsSL https://raw.githubusercontent.com/tksuns12/maac/main/install.sh | sh
```

**Manual archive download.** Prebuilt archives for macOS Apple silicon
(`aarch64-apple-darwin`), Linux x86_64 / arm64 (glibc 2.35+), and Windows x86_64
(`.zip`) are on the [latest release](https://github.com/tksuns12/maac/releases/latest).
Each archive holds `maac` and the `examples` folder:

```sh
curl -LO https://github.com/tksuns12/maac/releases/download/v0.14.2/maac-v0.14.2-aarch64-apple-darwin.tar.gz
tar -xzf maac-v0.14.2-aarch64-apple-darwin.tar.gz
cd maac-v0.14.2-aarch64-apple-darwin
./maac --version
```

Move `maac` to a directory on your `PATH` to run it from anywhere. macOS
quarantines a binary downloaded with a web browser; run
`xattr -d com.apple.quarantine maac` once to allow it.

**From crates.io,** with a current stable [Rust toolchain](https://rustup.rs):

```sh
cargo install maac --locked
```

This installs `maac` with built-in starter templates — run `maac init my-bgm --template game-bgm`
to scaffold a runnable score anywhere without cloning the repository.

**From source,** on any platform with a current stable
[Rust toolchain](https://rustup.rs); with rustup, the build uses the version in
`rust-toolchain.toml`. Intel Macs are untested.

```sh
git clone https://github.com/tksuns12/maac.git
cd maac
cargo install --path . --locked
```

This puts `maac` on your path. `maac` never contacts the network.

### Agent Skill (Melody Co-Production, Game BGM & SFX)

If you already use Claude Code, Codex, Cursor, or Antigravity to co-produce
music around your own melodies or build games/content, install the
[`maac-audio`](skills/maac-audio/SKILL.md) skill with guarded-melody arranging
workflows and starter templates for BGM, seasonal/mood variations, zero-bleed
game stems, and custom synth SFX:

```sh
npx skills add tksuns12/maac
```

## Quick start

Scaffold a starter project anywhere (no repo clone needed) or render an example
from the repository:

```sh
maac init --list
maac init my-bgm --template game-bgm
maac build my-bgm/main.maac --loop-wrap --format ogg --profile song -o bgm.ogg
```

Watch a score and auto-rebuild audio (or batch SFX) with live LUFS/True Peak
telemetry on every save — ideal when Godot/Unity hot-reloads `assets/audio/`:

```sh
maac watch my-bgm/main.maac -o assets/audio/bgm.ogg --loop-wrap --analyze
maac watch sfx.maac --sfx-dir assets/audio/sfx/ --format ogg --trim-silence --variations 3
```

Import an existing `.mid` file into editable `.maac` source, or export
expressive Format 1 MIDI (with `CC1`/`CC11`/`CC74`, Pitch Bend, and tempo ramps)
for external DAW instruments:

```sh
maac import-midi melody.mid -o song.maac
maac export-midi examples/homeward/homeward.maac --profile song -o homeward.mid
maac export-midi examples/homeward/homeward.maac --profile song --split-tracks -o stems_midi/
```

Inspect a render objectively section by section (and optionally write the WAV in
the exact same render pass with `--write-wav`), or inspect and diff a live DAW
mix streamed from `MaaC Listen`:

```sh
maac analyze examples/ferry/ferry.maac --profile song --section regions
maac analyze song.maac --profile song --lead lead:out --write-wav song.wav --force
maac listen                  # live multi-bus Markdown telemetry from your DAW
maac listen --save-baseline  # pin a Before snapshot (synced with SNAP A in plugin)
maac listen --diff           # Before -> After deltas & resolved/new clashes
maac --json listen           # structured JSON for scripts and coding tools
```

Export seamless looping game BGM (WAV with RIFF `smpl` loop chunk or compressed
pure-Rust Ogg Vorbis with `LOOPSTART`/`LOOPLENGTH` Vorbis Comments),
sample-locked vertical-remixing stems, or batch-sliced game SFX variations:

```sh
maac build skills/maac-audio/examples/game-bgm-stems.maac --loop-wrap --format ogg --profile song -o bgm_loop.ogg
maac deliver skills/maac-audio/examples/game-bgm-stems.maac --delivery layers --loop-wrap --profile song --output-dir out/
maac export-sfx skills/maac-audio/examples/game-sfx-pack.maac -o out/sfx/ --format ogg --trim-silence --variations 3 --pitch-jitter-cents 35 --manifest --profile song
```

Import local `.sf2` / `.sfz` SoundFonts directly from the CLI into SHA-256
pinned MaaC libraries (inline WAV by default, or full-resolution uncompressed
samples via `--disk-media`):

```sh
maac import-soundfont GeneralUser.sf2 --list-presets
maac import-soundfont GeneralUser.sf2 --bank 0 --program 0 --disk-media -o my_project/
```

Share a base theme `library` across seasonal or combat variants (`town_morning.maac`,
`town_winter.maac`, etc.) and propagate edits to all pinned `import` and asset
hashes in one pass (or verify freshness in CI with `--check`):

```sh
maac sync-imports .
maac sync-imports --check .
```

Browse built-in instruments and their controls:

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

Renders are 48 kHz float WAV by default; `--format pcm16` writes 16-bit WAV and
`--format ogg` writes pure-Rust Ogg Vorbis (with `LOOPSTART`/`LOOPLENGTH` tags
when paired with `--loop-wrap`). Existing files are kept unless you pass
`--force`. Long songs need `--profile song`, which raises the render-work
allowance.

## Optional companion: MaaC Studio

If you want to audition or edit `.maac` scores visually without opening a DAW,
an optional standalone native Rust scratchpad ([**MaaC Studio**](studio/README.md))
lives in the separate [`studio/`](studio/Cargo.toml) workspace (kept out of the
core `maac` crate) with prebuilt release archives for macOS
(`maac-studio-v0.14.2-aarch64-apple-darwin.tar.gz`), Linux
(`maac-studio-v0.14.2-x86_64-unknown-linux-gnu.tar.gz`), and Windows
(`maac-studio-v0.14.2-x86_64-pc-windows-msvc.zip`).

<details>
<summary>MaaC Studio features, screenshots &amp; Freeze → .maac walkthrough</summary>

- **Visual score inspection &amp; sketching:** piano-roll, chord track, drum-hit,
  automation, and mixer editing backed directly by `.maac` source with live
  playback and zero-stop A/B diffs.
- **External plugins, SoundFonts &amp; Freeze → `.maac`:** mount local VST3, CLAP,
  or macOS AUv2 plugins and click **Freeze → `.maac`** to render them into
  SHA-256 pinned `frozen/*.pcm` assets; import `.sf2`/`.sfz` SoundFonts into
  native `synth.sample/1` instruments; import/export `.mid` MIDI and `.wav`
  audio clips/takes.

https://github.com/user-attachments/assets/2e1605af-ef48-4d25-bc7e-636e8fb0651a

*28-second loudness-matched (`-16 LUFS`) comparison: Built-in MaaC Synth →
imported `.sfz` Yamaha C5 Grand Piano → CLAP `Dexed` + `Dragonfly Hall Reverb`
frozen back into `.maac`.*

![MaaC Studio standalone companion viewing "Lantern Street"](docs/assets/maac-studio.png)

![MaaC Studio mixer hosting CLAP Dexed and Dragonfly Hall Reverb with Freeze to .maac](docs/assets/maac-studio-plugins.png)

</details>

## What's included

- **A language for scores:** notes, chords and drum hits with exact rational
  timing; reusable patterns with transposition and repeats; tempo ramps, meters,
  grooves and named sections. See the [tutorial](docs/tutorial.md).
- **Native DAW plugins (`plugin/`) & MIDI export:**
  - **`MaaC Arranger`** (CLAP, VST3, macOS AUv2): beat-locked `.maac` playback,
    multi-channel MIDI Out with `EXPR` (`CC1`/`CC11`/`CC74` + 14-bit Pitch Bend
    and CC chase), drag-and-drop MIDI clips, live melody capture with Melody
    Guard, and zero-stop A/B review.
  - **`MaaC Listen`** (CLAP, VST3, macOS AUv2) + **`maac listen`**: zero-latency
    bit-identical pass-through analyzer with multi-bus masking clash detection,
    reference track comparison, Before/After baseline diffing (`SNAP A` / `DIFF`),
    and live CLI telemetry ([DAW plugins guide](docs/plugins.md)).
  - **`maac export-midi`**: offline Format 1 `.mid` export with expression curves,
    tempo ramps, `--track` filtering, and `--split-tracks` stem output.
- **Built-in instruments,** all synthesized and needing no downloads:
  - [studio](docs/studio-instruments.md): electric and acoustic piano,
    electric guitar, bass, pad and multi-out drum kit (`&drums:kick`,
    `&drums:snare`, … alongside `:out`), whose sound follows velocity;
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
- **Offline & live analysis:** loudness, peaks, spectra, stereo image and
  per-note findings, plus spectrogram and piano-roll images
  ([analyze](docs/analyze.md)).
- **Interactive library API & optional GUI:** checkpointed Rust sessions,
  seamless looping, real-time mute/parameter overrides, and an optional
  Cranelift `jit` renderer
  ([reference](docs/reference.md#interactive-sessions-and-playback)), plus the
  optional standalone companion in [`studio/`](studio/README.md).

The [feature tour](docs/features.md) walks through each with a runnable
example, and the [capability matrix](docs/capabilities.md) gives exact
limits.

## How MaaC relates to other tools

MaaC is not the first language that turns text into audio.
[Csound](https://csound.com) renders text scores and instruments too. It has a
far larger instrument library, real-time and MIDI support and a long-standing
community, so if you need a mature sound engine, use it. MaaC aims at a
different layer: a score-first language with chords, patterns, sections,
tempo and time as exact fractions, built-in synthesized instruments,
quantitative analysis (`maac analyze` offline and `MaaC Listen` / `maac listen`
live inside a DAW) for checking mixes in numbers alongside listening by ear,
and native DAW plugins so you can keep your existing synths and workflow. Csound can
measure loudness too (its `lufs` opcode). We did not find a per-note report
like `maac analyze` in Csound, but we have not compared the two systematically.

## Documentation

The [documentation index](docs/README.md) lists every guide by topic.

- **Start here:** [DAW plugins guide](docs/plugins.md),
  [quick start](docs/quickstart.md),
  [tutorial](docs/tutorial.md),
  [`maac-audio` agent skill](skills/maac-audio/SKILL.md),
  [AI producer guide](docs/ai-producer-guide.md)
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
examples and documentation. Notice obligations are in [NOTICE](NOTICE).
