# MaaC DAW Plugins (`MaaC Arranger` & `MaaC Listen`)

Bring MaaC's plain-text score engine and objective BS.1770 / 10-octave mixing telemetry directly inside your existing DAW (**REAPER**, **Logic Pro**, **GarageBand**, **Ableton Live**, **FL Studio**, **Bitwig Studio**, **Cubase**).

Both plugins are **authoring-time DAW tools**: compose and mix with your real VST3/CLAP/AUv2 instruments and effects inside your DAW, then bounce ordinary `.ogg` / `.wav` loops or stems for your game or video (nothing runs or ships inside your game engine).

| Plugin | Role | Formats | Latency |
| --- | --- | --- | --- |
| **`MaaC Arranger`** | Plain-Text Score DAW Instrument + Multi-Channel MIDI Out + Native MIDI Clip Drag-and-Drop | **CLAP**, **VST3**, **AUv2** (macOS) | 0 samples (beat-locked) |
| **`MaaC Listen`** | Transparent Multi-Bus Mixing Analyzer FX + Cross-Bus Masking Hub + Reference Comparator + `maac listen` CLI Bridge | **CLAP**, **VST3**, **AUv2** (macOS) | **0 samples** (bit-identical pass-through) |

Both plugins live in the standalone [`plugin/`](../plugin/Cargo.toml) workspace and share pure-Rust MIDI, diff, AI CLI agent, and telemetry logic via [`crates/maac-workbench/`](../crates/maac-workbench/Cargo.toml), keeping the core `maac` crate free of GUI and audio-device dependencies.

---

## Install

### Prebuilt release archives

Download the archive for your platform from [GitHub Releases](https://github.com/tksuns12/maac/releases):

- **macOS (Apple Silicon — CLAP, VST3, AUv2):**
  Unpack `maac-plugins-v<version>-aarch64-apple-darwin.tar.gz` and double-click `Install-macOS.command` (or run `bash Install-macOS.command`). It installs:
  - `~/Library/Audio/Plug-Ins/CLAP/MaaC Arranger.clap` & `MaaC Listen.clap`
  - `~/Library/Audio/Plug-Ins/VST3/MaaC Arranger.vst3` & `MaaC Listen.vst3`
  - `~/Library/Audio/Plug-Ins/Components/MaaC Arranger.component` & `MaaC Listen.component`
  - Refreshes macOS `AudioComponentRegistrar` automatically for Logic Pro / GarageBand.
- **Windows (x86_64 — CLAP, VST3):**
  Unpack `maac-plugins-v<version>-x86_64-pc-windows-msvc.zip` and run `.\install-windows.ps1` (installs to `%LOCALAPPDATA%\Programs\Common\CLAP` and `%LOCALAPPDATA%\Programs\Common\VST3`).
- **Linux (x86_64 — CLAP, VST3):**
  Unpack `maac-plugins-v<version>-x86_64-unknown-linux-gnu.tar.gz` and run `bash install-linux.sh` (installs to `~/.clap` and `~/.vst3`).

### Build from source

```sh
cd plugin
cargo run --package xtask -- bundle --all --release
```

On macOS, install and validate all 6 bundles (including Apple's official `auval` check for Logic Pro):

```sh
bash plugin/scripts/install_local_macos.sh
```

---

## Using `MaaC Arranger`

Insert **`MaaC Arranger`** on an instrument track in your DAW:

1. **Link or create a `.maac` score:** click **`Open`** / **`New`**, or drag a `.maac` or `.mid` file onto the plugin window.
2. **Host clock & tempo sync:** **`DAW`** mode overrides tempo in memory so audio and MIDI stay locked to your DAW transport across any sample rate (44.1 / 48 / 88.2 / 96 / 192 kHz) without mutating your authored `.maac` file. Click **`Sync`** when you want to write the DAW's BPM back into `.maac`.
3. **Three output workflows:**
   - **Instant 1-track preview (`MON` ON):** audition the arrangement immediately using MaaC's built-in synthesizers.
   - **Live multi-channel MIDI Out (`MON` OFF + per-track `CH 01–16` + `EXPR` + `ARTIC / KS`):** route sample-accurate MIDI from `MaaC Arranger` into Kontakt, BBC Symphony Orchestra Discover, Serum, Dexed, or drum tracks.
     - With **`EXPR`** enabled (default), `.maac` `pressure` curves map to `CC1` (Dynamics) and `CC11` (Expression), `gain` / track `level` automations map to `CC11`, `timbre` maps to `CC74` (Brightness), `pitch` / `slide` glides map to 14-bit Pitch Bend (±2 semitones), consecutive same-pitch notes leave a clean re-articulation gap, seeking mid-song chases the active CC state, and stopping resets pitch bend to center.
     - With **`ARTIC / KS`** configured per track, `MaaC Arranger` (and `maac export-midi --articulation / --articulation-map`) emits sample-ordered keyswitch notes or UACC `CC32` switches strictly before the target note, with zero-allocation seek chase on jump/loop and per-channel deduplication (so routing `violins_long` and `violins_spicc` onto the same MIDI channel drives one single external instrument instance seamlessly). Built-in presets cover **BBCSO Strings** (`MIDI 0–3`), **BBCSO Winds/Brass** (`MIDI 0–1`), **UACC Strings / Winds (`CC32`)**, and **General Strings (`C1–E1`, `MIDI 24–28`)**, in either **Auto** mode (reads authored `.maac` `articulation = "spiccato"` on `place`/`use`, `label = "pizz"` / `label = "art:tremolo"`, pattern/placement/track tokens, slurs, and short-note durations) or pinned to one technique. Drop or load a custom `<song>.maac-artic.json` (`maac.articulation-map/1`) for custom library maps (auto-discovered when placed next to `<song>.maac`).
   - **Native MIDI clip drag-and-drop:** grab any track's miniature piano-roll clip (or **`DRAG ALL`**) and drop it directly onto a DAW track to commit standard Format 1 `.mid` clips (including tempo ramps, MIDI expression lanes when `EXPR` is enabled, and active keyswitch / UACC switches).
4. **Capture your melody & guard it:** toggle **`CAPTURE MELODY`**, play MIDI into the track (at `1/16`, `1/8`, or `RAW` grid), and stop to write directly into the `.maac` `melody` track with **`GUARD`** enabled.
5. **Zero-stop live reload & A/B review:** edit `.maac` in any external editor or terminal, or run an optional local CLI console (`Claude`, `Codex`, `Gemini`, `AGY`) from the bottom panel. The live watcher reloads without stopping DAW playback and opens the **`A BEFORE | B AFTER`** review bar with line diffs and Melody Guard warnings.
6. **Project portability:** saving your DAW project stores both the linked `.maac` path and an embedded source snapshot backup inside the plugin state chunk, so reopening the project on another machine still plays.

---

## Using `MaaC Listen` & `maac listen`

Insert **`MaaC Listen`** on your **Master** bus (role `MASTER`) and optionally on individual instrument buses such as **Kick**, **Bass**, **Drums**, **Lead**, or **Vocal** (role `BUS`):

1. **Zero-latency pass-through:** audio passes through bit-identically with 0 samples latency.
2. **Real-time & bar-indexed telemetry:** measures ITU-R BS.1770-5 Momentary / Short-Term / Integrated LUFS, LRA, 4× oversampled True Peak (dBTP), 10-octave spectrum (`31.5 Hz – 16 kHz`), crest factor, stereo phase correlation, L/R balance, and mono-sum loss, bucketed by exact DAW musical bar (`Bar 1..N`).
3. **Cross-bus masking & clash detection:** all active `MaaC Listen` instances automatically share live snapshots through `~/.maac/listen/mix-session.json` (overridable via `MAAC_LISTEN_DIR`). When two buses overlap in the same octave band on the same bar (e.g., `Kick` and `Bass` at `63–125 Hz`), **`FINDINGS`** and the red **`MASK`** spectrum markers pinpoint the exact bar range, frequency, and dB margin.
4. **Reference track comparison:** pick a built-in genre target (`Pop / Rock`, `EDM / Club`, `Acoustic`, `Hip-Hop`) or drag/load any commercial reference `.wav` (`Ref .wav`) to overlay a loudness-matched target curve and inspect per-band dB deltas.
5. **Before/After mix diff (`SNAP A` & `DIFF`):** click **`SNAP A`** before making an EQ, sidechain, or dynamics adjustment to pin the current multi-bus session into `<session_dir>/baseline.json` (synced live with `maac listen --save-baseline`). Toggle **`BASE A`** on the 10-octave spectrum to overlay the baseline curve and per-band `±dB` shifts, and open the **`DIFF`** tab to inspect per-bus `Δ LUFS` / `Δ True Peak` / `Δ Crest` / `Δ Corr` / `Δ Mono Loss` alongside **Resolved**, **New**, and **Persistent** masking findings (with **`COPY DIFF`** and **`CLEAR A`**).
6. **CLI & automation bridge:**
   - Click **`COPY REPORT`** (automatically includes the Before/After diff when Baseline A is pinned) or ask directly via the optional **`ASK`** advisor console (`Claude` / `Codex` / `Gemini` / `AGY`).
   - From any terminal, script, or coding tool session, run:

```sh
maac listen                        # Live multi-bus Markdown telemetry report
maac listen --bars 5-12            # Filter bar-by-bar table to Bars 5–12
maac listen --save-baseline        # Pin current session to baseline.json (or pass a name)
maac listen --diff                 # Compare live mix against baseline (or pass a name)
maac listen --clear-baseline       # Remove saved baseline snapshot
maac --json listen --diff          # Structured JSON diff payload for scripts and coding tools
```

---

## DAW Compatibility Notes

| DAW | Recommended Format | Notes |
| --- | --- | --- |
| **REAPER** | **CLAP** (or VST3 / AUv2) | Full support: audio preview, multi-channel live MIDI Out, native MIDI clip drag-and-drop, and multi-bus `MaaC Listen`. |
| **Logic Pro / GarageBand** | **AUv2 (`.component`)** | Native `aumu` (`MaaC Arranger`) and `aufx` (`MaaC Listen`) bundles validated by Apple `auval`. Use drag-and-drop for committing multi-track MIDI clips onto Logic tracks. |
| **Bitwig Studio / FL Studio / Cubase** | **CLAP** / **VST3** | Full audio preview, multi-channel MIDI Out routing, MIDI drag-and-drop, and `MaaC Listen` metering. |
| **Ableton Live** | **VST3** / **AUv2** | Audio preview, MIDI clip drag-and-drop, and `MaaC Listen` work out of the box. Ableton merges VST3 MIDI output onto channel 1, so drag-and-drop is preferred for multi-part splits. |

---

## macOS Signing & Notarization (Release Packaging)

`plugin/scripts/bundle_macos.sh` automatically signs all 6 macOS bundles (`.clap`, `.vst3`, `.component`):

- **Default (no secrets):** ad-hoc signs with `codesign --force --deep --sign -` and verifies via `codesign --verify --deep --strict`.
- **Developer ID + Apple Notarization:** set `APPLE_SIGNING_IDENTITY` (e.g. `"Developer ID Application: ..."`), plus either `APPLE_NOTARY_PROFILE` or (`APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`, `APPLE_NOTARY_KEY_PATH`). The script signs with hardened runtime + timestamp, submits via `xcrun notarytool submit --wait`, and staples every bundle before creating the `.tar.gz` and `.sha256`.
