# MaaC Studio

[![Latest release](https://img.shields.io/github/v/release/tksuns12/maac?label=release&logo=github&color=orange)](https://github.com/tksuns12/maac/releases/latest)
[![macOS Apple Silicon](https://img.shields.io/badge/macOS-Apple%20Silicon-000000?logo=apple&logoColor=white)](https://github.com/tksuns12/maac/releases/latest)
[![Linux x86_64](https://img.shields.io/badge/Linux-x86__64-FCC624?logo=linux&logoColor=black)](https://github.com/tksuns12/maac/releases/latest)
[![Windows x86_64](https://img.shields.io/badge/Windows-x86__64-0078D4)](https://github.com/tksuns12/maac/releases/latest)
[![GUI: iced + cpal](https://img.shields.io/badge/GUI-iced%20%2B%20cpal-38bdf8)](#run--package)
[![Plugins: VST3, CLAP and AUv2](https://img.shields.io/badge/Plugins-VST3%20%7C%20CLAP%20%7C%20AUv2-7c3aed)](#features)
[![MIDI](https://img.shields.io/badge/MIDI-.mid%20Round--Trip-0284c7?logo=midi&logoColor=white)](#features)
[![Auto-Update](https://img.shields.io/badge/Updates-SHA--256%20Auto--Update-f59e0b)](#features)

An AI-native desktop workstation for [MaaC (Music as a Code)](../README.md), built in Rust with `iced`, `cpal`, and `maac` linked in-process inside this monorepo.

![MaaC Studio AI-native DAW co-producing "Lantern Street" with AI Co-Producer panel, live 3-band spectral telemetry, Harmony Chord Track, piano keyboard roll, automation curve, and drum hits](../docs/assets/maac-studio.png)

Launch with no file to start a new track from a prompt with your local CLI agent (`claude`, `codex`, `gemini`, or `agy`):

![MaaC Studio 0-to-1 AI Compose from Prompt welcome launcher](../docs/assets/maac-studio-welcome.png)

## Features

- **AI-First Co-Producer Workspace (Cursor/Zed for Music):** opens directly onto the **`✦ AI` Co-Producer** main panel alongside the piano roll, with automatic focused audio telemetry (**RMS / Peak / Stereo Width + 3-band Low/Mid/High spectral balance bar**), collapsible bar-anchored **Review Pins**, one-click musical co-production cards (`Arrange`, `Harmony`, `Groove`, `Mix`), docked prompt composer, streamlined sub-bar (`Code` / `+ Pin` / `Mixer` / collapsible `Tools ▾` DAW drawer), and a **0-to-1 AI Compose from Prompt** welcome launcher. Secondary tabs (`Inspect`, `Arrange`, `Audio`) keep every precision DAW tool one click away.
- **Obsidian Studio UI & Piano Keyboard Roll:** matte-black DAW transport LCD (`BPM`, bar/clock, exact/sync status), 12-segment stereo LED peak meter, 44 px clickable piano keyboard gutter with octave labels and black-key row shading, rounded tactile notes, and tabbed inspector cards.

- **Desktop workflow, packaging & built-in self-updater:** native app icons across macOS (`.icns`), Windows (`.ico`), and Linux (`.png` + `.desktop`), persistent **Recent Projects** (on the welcome screen and top-bar `Open ▾` quick strip), **window drag-and-drop** onto the window to open `.maac` scores, import `.wav` audio clips at the playhead, import `.mid`/`.midi` files, or import `.sf2`/`.sfz` sampler banks, and an **in-app GitHub Releases self-updater** (silent background version check on startup, clickable `vX.Y.Z` footer check button, cryptographic **SHA-256** verification against the release `.sha256` checksum, atomic swap with backup/rollback across macOS `.app`, Linux, and Windows, and automatic relaunch back into your open `.maac` score; set `MAAC_STUDIO_NO_UPDATE_CHECK=1` to disable startup checks).
- **In-process live playback & Audio I/O selector:** opens `.maac` projects with `BackgroundSession` + `Playback` + `cpal` CoreAudio/ALSA/WASAPI output (allocation-free audio callback with 5 ms de-click play/pause fades) and an interactive footer `Audio ▾` device selector to switch output/input audio devices live without restarting.
- **Native MaaC `audio` Clips, Direct Timeline Drag/Trim/Fades, WAV Import, & Live Mic Recording:** renders `audio` clips with stereo/mono waveform envelopes and fade-in/fade-out ramps in a dedicated `AUDIO CLIPS` timeline lane, supports **direct timeline drag-to-move and left/right edge-trimming**, imports `.wav` files via dialog or drag-and-drop, captures live microphone/line audio via `cpal` (`Mic` button in the sub-bar with live peak meter & duration), writes deterministic SHA-256 pinned `pcm_f32le_interleaved/1` assets (`audio/*.pcm`), and edits clip `at`, `gain`, `speed`, `reverse`, `fade_in`/`fade_out`, `trim_in`/`trim_out`, or deletion transactionally in `.maac`.
- **Native MaaC Takes & Comping (`maac.takes/1`):** promote any audio clip into a `maac.takes/1` take group (`→ Takes`), record additional live `Mic` takes or import alternate `.wav` takes matching the group's format, switch active takes per comp region in a single atomic transaction, and `Split` comp regions cleanly into adjacent phrase slices with live `[take]` badges on the waveform lane.
- **Native MaaC `harmony` / `voicings` Chord Track:** renders a dedicated top **Chord Track** strip below the bar ruler showing every `harmony` progression and transposed modulation (`+2` etc.), plus a sidebar `HARMONY · CHORD TRACK` card to swap chord symbols across all linked parts (`piano`, `guitar`, `bass`, `pad`) simultaneously, split/delete chord slots, or scaffold a starter progression (`+ Harmony`).
- **Advanced MaaC Timing & Graph Routing (`METER · TEMPO RAMPS · ROUTING`):** edit project `meter` time signatures (`4/4`, `3/4`, `6/8`, `5/4`, `7/8`) and multi-point `tempo` ramps (`+ Accel` / `+ Rit` with `linear`/`step` shape toggles), create parallel **Reverb/Delay `send` FX buses** with per-track send routing toggles, wire external **`fx.compressor/1` sidechain ducking** (`detector = external`), and attach **`core.lfo/1` + `modulate`** LFO modulation (`Sin`/`Tri`/`Saw`/`Sq`) atomically into `.maac`.
- **Bar grid, snapping, & seamless looping:** `MeterMap`/`TempoMap`-driven bar ruler (`Bar X.Y` readout), bar-snapped click-to-seek (`Alt` for free seek), drag on the ruler (or `Shift`+drag on the piano roll) to set a bar-snapped seamless bit-exact loop, double-click a region to loop it, right-click to clear loop, and `Auto-Follow` viewport scrolling (`L` loop, `S` snap, `F` follow).
- **Drum Hit & Automation Curve Editing:** click or drag drum bars in the bottom `HITS` strip (vertical = velocity, horizontal = timing, double-click = add hit, sidebar = switch kit piece `key` / duplicate / delete / Make Unique), and visualize/edit `automation` curves directly on the timeline automation lane (drag control points vertically, double-click to add points, switch `step`/`linear`/`exponential` shapes, or delete points in the inspector).
- **Live `.maac` Code & Diff Collaboration Panel (`C`):** collapsible bottom split panel showing live `.maac` source code with instant line highlighting for the selected note or mixer/FX node (`Focused` / `Full` modes), a live `Unsaved Diff` tab showing exact minimal `.maac` changes produced by GUI edits (with `Save*` / `Discard`), and an `AI / External Diff` tab that automatically captures external file-watcher edits from AI agents or editors with one-click `Revert AI Edit`.
- **Live Mixer & Native MaaC FX / Parameter Editor (`M`):** toggleable DAW mixing console and sidebar `NODE / FX INSPECTOR` exposing every instrument, kit, bus (`core.gain/1`, `core.fader/1`, `core.pan/1`), and production effect (`fx.reverb/1`, `fx.compressor/1`, `fx.limiter/1`, `fx.eq/1`) parameter with logarithmic Hz/time sliders, `AUTO` badges on automated parameters, reset-to-default (`↺`), one-click **native `+ MaaC FX` insertion & removal** (`HPF`/`Peak`/`High-Shelf EQ`, `Compressor`, `Reverb`, `Master Limiter` auto-spliced into track or master chains with 100% bit-identity), and atomic `maac::editing` updates that flow live into playback with full Undo/Redo/Save.
- **External DAW Plugins (macOS Audio Unit v2, CLAP 1.2, & VST3) + Cross-Platform Native Plugin UI + Freeze to `.maac`:** mount installed AUv2, `.clap`, or `.vst3` instruments and effects (`+ Inst`, `+ FX`, `+ Master FX`) directly on tracks, mixer nodes, or the master bus with live parameter sliders inside the sidebar inspector, floating native plugin UI windows (`Open UI` / `UI` button — supporting VST3 `IPlugView` and CLAP `clap.gui` on **macOS Cocoa, Windows Win32 `HWND`, and Linux `X11`**, plus AUv2 `AUCocoaUIBase`/`AUGenericView` on macOS), and sidecar state persistence (`<song>.maac-rack.json`). Click **Freeze → .maac** to render any plugin-hosted track, insert, or master chain offline into a pinned `frozen/*.pcm` (`pcm_f32le_interleaved/1`) asset wired atomically into the `.maac` source so pure MaaC CLI, CI, and AI agents render bit-identically without the plugin.
- **SoundFont (`.sf2`) & SFZ (`.sfz`) Sample Instrument Importer:** pure-Rust importer (`Import SF2 / SFZ...` in the Mixer header) that parses `.sf2` presets and `.sfz` key/velocity/loop/ADSR regions into portable, 100% bit-identical native MaaC `synth.sample/1` libraries (`imported/<slug>/<slug>.maac` + pinned `.wav` assets) and wires them directly onto a track.
- **Direct piano-roll authoring (`maac::editing`):** click or `⌘`-click/`⌘`-drag (marquee box) to select one or many notes, copy & paste phrases at the playhead (`Cmd+C` / `Cmd+V`), quantize selected notes (`Q`), highlight in-scale rows with scale-snapped note entry (`Scale`: 12 roots × Major/Minor/Pentatonic/Dorian), edit single-note pitch/beat/duration/velocity or **`chord` voices (`pitches` add/remove/transpose/invert & `strum` down/up)**, toggle MaaC connected-note **`slur` / `slide`** (rendered as gold slur arcs and cyan glide lines on the piano roll) and per-note **expression presets (`Vibrato`, `Scoop`, `Fall`, `Swell`)**, batch-transpose/shift/resize/delete in a single atomic transaction, double-click empty space on the piano roll to insert a new note directly into the active track's pattern, and click **Make Unique** (`prepare_materialize_instance`) to split a shared pattern placement into its own independent pattern. All edits validate via `SourceDocument` + `BundleEditContext::checking_compile` (preserving comments and formatting), flow live into playback, support full `Undo` (`Cmd+Z`) / `Redo` (`Cmd+Shift+Z`), and write to disk only on explicit `Save` (`Cmd+S`).
- **Per-track live audio Solo / Mute:** `S` / `M` buttons on every track filter events through the exact synth, effect, and master chain while keeping transport running.
- **Live collaboration with AI & external editors (`G`):** built-in **AI Co-Producer Collaboration Panel** (auto-detecting local `claude`, `agy`, `codex`, and `gemini` CLIs plus one-click `Copy Context`), **Shared Focus & Timeline Review Pins** (`<song>.maac-collab.json`), **Focused Audio Telemetry** (RMS/Peak/Crest/Stereo Width + Low/Mid/High energy balance + `maac analyze` summary attached to every agent turn), **Cyan AI Edit Timeline Highlights** with `Loop Changed`, and **Instant Zero-Stop Before/After A·B Auditioning** (`A: Before` / `B: After` / `Accept` / `Reject`). External file-watcher saves from AI agents also flow into playback without stopping transport and automatically open the A/B review banner.
- **Track-timbre audition, Musical Typing, live MIDI overdub recording, & metronome (`midir`):** audition piano-roll notes, drum hits, and live keyboard playing through the active track's actual MaaC instrument / drum kit (or mounted AU/CLAP/VST3 instrument) via an LRU-cached background renderer (`Aud: Track`), switch to the zero-latency 16-voice built-in synth (`Aud: Synth`), or mute (`Aud: Off`). Play or record with any class-compliant MIDI keyboard (`MIDI`) or directly on your laptop keyboard using **Musical Typing** (`Keys`: `A–L/;` white keys, `W E T Y U O P` black keys, `Z/X` octave shift), arm `Rec: Step ●` for beat-by-beat step input, or arm `Rec: Live ●` with selectable quantize grid (`Q: 1/16`, `1/8`, `1/4`, `Free`), optional `1-Bar` metronome count-in, and bar-synchronized `Click` metronome (`K`) to overdub polyphonic phrases straight into `.maac` in a single atomic Undo/Redo transaction.
- **From-scratch songwriting, arrangement, velocity lane, `maac analyze`, & WAV / Stems / MIDI export:** start from `New` starter projects or `Import .mid` (pure-Rust Standard MIDI File Format 0/1 parser supporting PPQ & SMPTE divisions, multi-track GM program → `std/studio` / `std/orchestra` / `std/acoustic` mapping, Channel 10 drums, and exact triplet/16th rationals), add or delete built-in instrument/kit tracks (`+ Track` picker / `Del Track`), arrange song sections in the sidebar **`ARRANGEMENT`** card (shift placement `at`, repeat `count`, duplicate sections, grow/shrink pattern `length` with automatic `project.score` extension), edit project tempo (`-` / inline `BPM` / `+`) and declared song `REGIONS` (`+ From Loop` / `+ 4 Bars` / `×`) atomically in `.maac`, shape dynamics with the toggleable piano-roll velocity stem editor (`Vel` / `V`), and run asynchronous `maac analyze` loudness/sections/findings checks or one-click `WAV`, **Multi-Track `Stems`** (`00_master.wav` + `01_<track>.wav`...), and `MIDI` (multi-track Format 1 `.mid`) export.

## Run & Package

From the repository root:

```sh
cargo run --manifest-path studio/Cargo.toml -- examples/hello.maac
cargo run --manifest-path studio/Cargo.toml --release -- examples/ferry/ferry.maac
```

To build a standalone macOS `MaaC Studio.app` release archive locally:

```sh
cargo build --manifest-path studio/Cargo.toml --release --locked
bash studio/scripts/bundle_macos_app.sh 0.10.0 studio/target/release/maac-studio studio/target/bundle
```

On Linux (Ubuntu/Debian), install the ALSA and display development headers before building or packaging:

```sh
sudo apt-get install -y pkg-config libasound2-dev libwayland-dev libxkbcommon-dev libx11-dev
cargo build --manifest-path studio/Cargo.toml --release --locked
bash studio/scripts/bundle_linux.sh 0.10.0 x86_64-unknown-linux-gnu studio/target/release/maac-studio studio/target/bundle
```

On Windows (PowerShell):

```powershell
cargo build --manifest-path studio/Cargo.toml --release --locked
.\studio\scripts\bundle_windows.ps1 -Version 0.10.0 -Target x86_64-pc-windows-msvc -BinaryPath studio\target\release\maac-studio.exe -OutDir studio\target\bundle
```

> On macOS with CLT 26.6 + leftover 27.0 SDK, export `SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk` before running Cargo.
