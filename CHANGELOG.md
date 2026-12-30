# Changelog

This file records user-visible changes. The project is experimental and has no
promise of compatibility beyond the documented interfaces.

## [Unreleased]

## [0.16.0] — 2026-12-30

Major sampler and convolution engine release implementing all three phases of
[`docs/design/sampler-convolution-proposal.md`](docs/design/sampler-convolution-proposal.md)
with zero new external Cargo dependencies. Existing compositions that omit the
new opt-in sampler and convolution fields remain backward-compatible on their
original plan versions (V1–V7) with bit-identical renders.

### Added

- **Single-atlas PCM sampler & high-quality resampling (`synth.sample/1`, Phase 1):**
  - Added document-private `asset { kind = audio; ... }` declarations inside
    reusable `library` modules with path deduplication, plus `slice = [start frame,
    end frame]` and `loop_crossfade = <N>frame` on `sample` declarations so
    multi-sampled instruments pack into a single shared PCM bank (`--disk-media`
    compatible, up to 2,048 samples/zones and 16 simultaneous active layers).
  - Added deterministic `binary64` resampling kernels `config.interpolation =
    linear | cubic | sinc8` (4-point Catmull-Rom and 8-tap 5-band Hann-windowed
    sinc) and note-on `params.offset` (`0s..=3600s`, modulatable) on
    `synth.sample/1`.
  - Updated SF2 and SFZ importers (`src/sampler_import/`) to emit single-atlas
    PCM banks with `slice` references instead of per-zone files.
- **Sampler round-robin, release triggers & connected-note crossfade (`synth.sample/1`, Phase 2):**
  - Added deterministic per-instance round-robin zone tags (`rr_group`,
    `rr_index`, `rr_count` `2..=32`) advancing sequentially in canonical event
    order.
  - Added `config.trigger = attack | release` firing release-sample layers at
    note-off with `release_velocity` and note-off `offset` capture.
  - Added `config.on_join = pitch | crossfade` with `config.join_fade`
    (`1ms..=500ms`, default `30ms`) for click-free connected-note transitions,
    plus SFZ round-robin (`seq_length`/`seq_position`) and release-trigger
    (`trigger=release`) import.
- **Zero-latency partitioned convolution IR (`src/convolve.rs`, `synth.convolve/1`, `PlanV8` / `fx.convolve/1`, Phase 3):**
  - Added a pure-Rust deterministic `binary64` non-uniform partitioned
    convolution (NUPC) engine (`128`-frame direct FIR head + 4 overlap-save
    Real-FFT stages up to 480,000 frames / 10 s, strict 0-sample latency,
    `< 1e-12` max error vs direct FIR, ~978 ns/frame / 21.3× realtime on one
    core in `--release` for a 4 s true-stereo IR).
  - Added Copy-on-Write `Arc` frequency-domain delay line (FDL) slots and
    content-addressed `PreparedIr` caching in `CompiledResources`, keeping
    4 s true-stereo checkpoint clones under 510 KiB (`< 1 MiB`) with zero
    re-FFT work across score edits.
  - Added `impulse` declarations (48 kHz WAV or local audio `asset` + `slice`,
    up to 8,192 frames, max 64) and `synth.convolve/1` (`shared` and `effect`
    graphs only, with Cranelift JIT helper support).
  - Added performance-plan version 8 (`PlanV8`) and top-level `fx.convolve/1`
    under `maac.production/1` supporting mono, mono-broadcast, stereo, and
    4-path true-stereo pairs (`ir_left`/`ir_right` + optional slices),
    `predelay` (`0ms..=250ms`), sample-rate `mix` (`0..=1`) and `gain`
    (`-48dB..=+24dB`), and `--disk-media` storage.
  - Added `PlanLimits` bounds `max_synth_convolve_frames` (`8,192`),
    `max_fx_convolve_frames` (`480,000`), and `max_convolution_ir_cells`
    (`4,194,304`).
  - Added non-fatal `convolve_tail_clipped` warnings in `maac analyze` when a
    connected `fx.convolve/1` node's IR plus predelay exceeds `project.tail`.

### Changed

- **Processor catalog & plan version ceiling:**
  - Registered `synth.convolve/1` as the 28th `synth.*/1` processor in
    `src/processor.rs`, `tests/fixtures/processor_facts.txt`,
    `tests/processor_wire.rs`, and `tests/processor_song.rs`.
  - Boxed `PlanLimits` inside `studio/src/preview.rs`'s `WorkerMsg::SetProject`
    to keep enum size compact after adding convolution resource limits.

## [0.15.0] — 2026-12-29

Feature and performance release introducing a content-addressed per-node stem
cache, the headless `maac-rack` external-plugin hybrid renderer & 24-bit
mastering exporter, expanded mixing/arrangement diagnostics in `maac analyze`,
and a §9.4 `vary` clamping amendment for events at `score_start`.

### Added

- **Content-addressed per-node stem cache (`maac::stem_cache`, `maac render`, `maac analyze`):**
  - Added a deterministic sparse `f64` per-node stem cache (`--cache-dir`,
    2 GiB LRU cap, `--no-cache` opt-out) keyed by node definition, schedule,
    tempo, and upstream inputs so editing mix FX, buses, or a single track
    reuses unchanged built-in instruments and kits (including per-piece kit
    sub-ports) with bit-identical `f64` output.
- **Headless external-plugin hybrid CLI (`maac-rack` in `studio/`):**
  - Added `maac-rack` (`scan`, `inspect`, `probe`, `render`) to render local
    macOS AUv2, CLAP, and VST3 instruments (`TrackInstrument`), per-node and
    bus insert chains (`NodeInsert`), and `MasterInsert` effects from
    `<song>.maac-rack.json` directly inside MaaC's mix graph and single-pass
    `maac::analyze`.
  - Added continuous MIDI expression translation from MaaC expressions
    (`pressure` → CC1, `gain` → CC11, `timbre` → CC74, `pitch` bends/vibrato/slides
    → 14-bit pitch bend with configurable `pitch_bend_range`), articulation
    keyswitches, score-clock `param_automations` (`step`/`linear`), and a
    self-verifying sparse `f32` per-stage `rack-stems/` cache (`--no-plugin-cache`).
  - Added native 24-bit mastering export (`--format pcm24`, `--target-lufs`,
    `--ceiling-dbtp`) backed by a 4× oversampled ITU-R BS.1770-4 Annex 2
    lookahead true-peak limiter (`maac::production_limiter::limit_true_peak_offline`).
- **Expanded mix & arrangement analysis (`maac::analyze`):**
  - Added `automation_cuts_note` (detects downstream gain automation silencing
    a sustaining note early), `unison_stereo_clone` (detects identical L/R
    double-tracked parts collapsing toward mono), `low_end_stereo` (measures
    sub-120 Hz `low_side_to_mid_db` and `low_correlation` on mix/output buses),
    `climax_below_peak` (flags a final chorus falling below earlier chorus
    loudness), and per-section loudness/true-peak/balance/S-M summaries in CLI
    output.
- **32 MiB `song` profile plan budget (`src/plan.rs`):**
  - Raised the `song` execution profile's compiled-plan JSON limit to 32 MiB
    to support full-length multi-track arrangements with dense expression and
    humanization.

### Changed

- **`vary` timing clamping at `score_start` (`MaaC-1-Specification.md` §9.4, `src/compiler.rs`):**
  - Negative `vary` timing draws on events placed at `score_start` (`0q`) now
    clamp so `onset_offset` stays at `0s` instead of failing with `E_INTERVAL`,
    preserving touching-note handoffs, positive draws, and explicit negative
    `onset_offset` errors.

### Fixed

- **Mid/Side matrix false positives in `maac analyze` (`src/analyze/`):**
  - Suppressed false `mono_cancellation` and `stereo_imbalance` warnings on
    intermediate Mid/Side encoder/decoder matrix nodes (`core.matrix/1`) while
    preserving real phase and balance diagnostics on stereo buses and outputs.

### Performance

- **Multi-port upstream-cone pruning & safe parallel `maac-rack` rendering (`src/dsp.rs`, `studio/src/rack_cli.rs`):**
  - Added `DspEngine::node_reaches` and `DspEngine::render_ports_span_with_node_replacements`
    with exact upstream-cone pruning (stopping at replaced nodes across both
    captured ports and gain-reduction taps), `O(1)` replacement lookup, `Copy`
    `StepProcessor` dispatch, and instrument-only `block_horizon` calculation
    — verified bit-for-bit identical (`f64::to_bits()`) against unpruned renders.
  - Batched independent standalone `NodeInsert` buses into topological waves
    (one pruned capture pass per wave) and added `--jobs` / `-j` (default
    `min(cores, 4)`) cross-`plugin_id` pipelined parallel rendering with
    main-thread plugin instantiation/disposal affinity and per-`plugin_id`
    instance pooling, cutting warm window renders by ~1.8× (`2.3×` DSP) and
    full-song hybrid renders by ~2×.

## [0.14.2] — 2026-12-24

Patch release focused on developer/authoring diagnostics, faster bit-identical
WebAssembly rendering, and Browser Playground & Arcade UX improvements.
Existing `maac 1` scores remain 100% backward-compatible with unchanged
execution hashes and bit-identical offline `f64` / WAV renders.

### Added

- **Streaming analysis progress API (`maac::analyze`):**
  - Added `analyze::analyze_artifact_with_pcm_progress` reporting monotonic
    frame progress during single-pass render + analysis with bit-identical PCM
    and report output (`analyze_artifact_with_pcm` delegates to it).
- **Actionable `E_CAPABILITY` diagnostics (`src/semantic.rs`):**
  - Added explicit `; hint:` guidance when `synth.*` processors are placed at
    project top-level, when `production.*` processor names are mistyped instead
    of `fx.*`, when unsupported `project.requires` entries are listed, when
    nested objects (`note`, `chord`, `use`, `phrase`, `override`, `insert`) are
    placed at top-level, or when `clock = normalized` curves are used for
    automation.
- **Browser Playground UX (`web/`):**
  - Added live WASM compile/render/analyze progress streaming (`bar N/M`, `%`,
    elapsed seconds, and reverb-tail progress) via `env.js_progress` across both
    `Analyze ON/OFF` and `.sf2` override paths.
  - Added an inline line-by-line **Holiday Diff** viewer (`Changes + context`
    hunk toggle, alignment-insensitive seasonal diff highlights, and edit-vs-base
    diffing).
  - Added a `Start Here (30L)` minimal piano starter button, an inline 1-page
    **Cheatsheet** drawer with one-click snippet copy, direct `Production Rules`
    / `Full Docs` links on compile errors, and scroll-synced gutter + line error
    markers.

### Fixed

- **Playground stale error state & mobile layout (`web/`):**
  - Disabled `.ogg` / `.wav` / `.mid` export buttons and SFX pads on compile
    errors, visually marked previous telemetry/waveform as stale (`Stale · last
    render`) so failed edits never appear clean or export stale audio.
  - Added a sticky mobile quick-play bar, bounded editor/diff/cheatsheet pane
    heights, eliminated horizontal overflow across both Playground and Arcade on
    375px viewports, resolved mobile Arcade HUD/biome/SFX feed overlap, and
    fixed bottom-of-file gutter scroll drift when a horizontal scrollbar is
    present.
- **Documentation (`docs/`):**
  - Refreshed `docs/quickstart.md` and `docs/README.md` to cover `install.sh`,
    `maac init`, `std/studio/1.2.0`, `maac analyze`, `maac watch`,
    `maac sync-imports`, DAW plugins (`MaaC Arranger` / `MaaC Listen`), `MaaC
    Studio`, and the Browser Playground & Arcade.

### Performance

- **WebAssembly DSP & Analysis (`web/`, `src/analyze/`):**
  - Compiled core `maac` at `opt-level = 3` inside `web/Cargo.toml` (with
    `wasm-opt -O3` in GitHub Pages deployment) and disabled unnecessary
    multi-port batch copies on single-threaded `wasm32`, cutting WASM render
    times by 26–36% across all starter presets with bit-identical PCM output.

## [0.14.1] — 2026-12-20

Hardening and performance patch release resolving 24 stability, real-time
safety, correctness, and speed issues (`#78`–`#101`) across the core `maac`
compiler/DSP engine, CLI tools, `MaaC Arranger` / `MaaC Listen` DAW plugins,
`MaaC Studio`, and the WebAssembly Playground & Game Arcade. Existing `maac 1`
scores remain 100% backward-compatible with unchanged execution hashes and
bit-identical offline `f64` / WAV renders.

### Fixed

- **Core DSP, Parser, JIT & Playback (`#81`, `#82`, `#83`, `#85`):**
  - Fixed staged host-insert rendering (`render_staged_chunk_with_host`) so v7
    control nodes (`core.lfo/1`, `core.constant/1`) evaluate once per frame,
    events/note-offs scope cleanly to each stage, `core.delay/1` graphs support
    per-node host inserts via causal SCC scheduling, and preview continuations
    across chunk 2+ receive their note-offs cleanly.
  - Enforced `max_nesting_depth` on recursive `parse_record` fields, eliminated
    Cranelift JIT `&mut RuntimeNode` aliasing UB via disjoint state/params
    pointers, and switched JIT ABI struct offsets to `std::mem::offset_of!`.
  - Prevented `synth.bow/1` ring-buffer wraparound OOB panics on tiny negative
    offsets and kept `held_note()` / `bow_changes` ordered when timing jitter
    inverts consecutive onsets.
  - Fixed `Playback` edit-after-error livelock, stale `ring.error` overwrites,
    uncancellable `hold = true` catch-up waits, and sticky `live_tainted`
    checkpoint/loop-cache isolation across live mutes, live params, and host
    inserts.
- **DAW Plugins (`MaaC Arranger` & `MaaC Listen`, `#78`, `#79`, `#86`, `#87`, `#88`, `#101`):**
  - Dispatched OS file dialogs (`rfd`) off `baseview` frame callbacks to avoid
    macOS Cocoa re-entrancy crashes, and eliminated audio-thread drops, locks,
    and capture drops via lock-free `SwapMailbox` / `BoundedQueue` and
    `try_read` / `try_seek`.
  - Fixed `SCR` tempo mode, MIDI block-boundary/overlap handling, full 128-CC
    seek chase, and 88.2/96/192 kHz 2-frame lookahead resampling; fixed
    `MaaC Listen` Master bus labeling, startup TOCTOU, IPC races, async
    reference WAV analysis, and EBU Tech 3342 LRA gating.
  - Hardened Arranger drag-out self-import guards, OFF-channel exclusion,
    multi-file reload watching, DAW state restore, compound-meter display,
    agent dropdown pending selection, subprocess cancellation on unload, and
    offloaded AI prompt audio analysis off the coordinator thread.
- **`MaaC Studio` (`#80`, `#84`, `#99`):**
  - Resolved CLAP/AUv2/VST3 hosting FFI lifetime/alignment crashes, transport
    flags, and off-main-thread native plugin UI destruction via `Drop for
    StudioApp`.
  - Eliminated watcher/AI/project-switch generation races, dirty-edit reload
    clobbering, low-rate WAV import panics, and stale-highlight code-view
    panics.
  - Fixed offline plugin `Freeze` tempo-map evaluation, crossing sustain notes,
    upstream plugin chains, inline PCM budget validation, `ShiftAtSeconds`
    tempo mapping, zero-orphan `.pcm` transaction commits, and muted audio-clip
    silencing in stem exports.
- **CLI & Importers (`#89`, `#90`, `#98`):**
  - Fixed `maac watch` >4 MiB rebuild loops, failed-import watching, flag
    validation, and SIGINT/settle handling.
  - Hardened SF2/SFZ parsing against malformed bag indices, path traversal,
    global-zone inheritance bugs, pitch decimation corruption, and non-atomic
    writes.
  - Fixed `import-midi` / `export-midi`, `sync-imports` `/` root handling,
    `export-sfx` filename collisions and imported-module seeds, and OGG `NaN`
    quality validation.
- **WebAssembly Playground & Arcade (`#91`):**
  - Added checked 32-bit sample-index arithmetic, browser-safe 180s WASM
    `PlanLimits`, pre-render buffer release (`maac_clear_result`), automatic
    WASM trap recovery in `worker.js`, comment-safe SF2 header rewriting with
    kit exclusion and line remapping, Safari/iOS AudioContext gesture resume,
    and hardened Web MIDI / WAM2 cancellation and loop-boundary note-off
    clamping.

### Performance

- **Core DSP & Parallel Rendering (`#92`, `#93`):**
  - Added bit-identical SIMD/SoA layouts and coefficient caching across
    `Bow`, `Modal`, `Reverb`, `EQ`, `Compressor`, `Limiter`, and `Interpolator`.
  - Parallelized heavy polyphonic instrument voices (`synth.bow/1`,
    `synth.modal/1`) and eliminated redundant `DspEngine` builds during session
    startup/edits.
- **CLI & Media Pipelines (`#100`):**
  - Added `--disk-media` bounded private disk snapshots, `Rc` pattern sharing,
    zero-allocation `Dither`, lower-RAM planar OGG encoding, `maac watch`
    stat-stamp caching, and single-prefix SFX variation rendering.
- **DAW Plugins & Workbench (`#96`):**
  - Eliminated 25 Hz UI snapshot clones, enabled in-place mute/solo updates
    without rebuilding `Playback`, batched `MaaC Listen` `StreamingMixMeter` /
    LRA histogram / `ListenIpcCache` updates, and switched score loading to
    single-parse extraction.
- **`MaaC Studio` (`#94`, `#95`):**
  - Fixed audio-callback resampling lock storms and VST3 polling storms, cached
    timeline geometry and coalesced live-code blocks, and added adaptive idle
    ticking.
  - Parsed entry `.maac` once across all 7 Studio extractors, stripped
    clip-only inline PCM from interactive `plan_json` (re-hydrating on demand),
    added a SHA-256 waveform peak cache and pre-stripped `PreviewSkeleton`,
    shared `Arc<SourceBundle>`, and replaced blocking `std::thread::join` /
    sync `rfd` calls with non-blocking async oneshots and `AsyncFileDialog`.
- **WebAssembly & SF2 (`#97`):**
  - Switched `Sf2File` to zero-copy `smpl` borrowing with a `phdr`-only preset
    listing fast path, reduced release WASM bundle size by ~20% via
    `opt-level = "s"` + `WebAssembly.instantiateStreaming`, added batched
    `maac_render_sfx_bank` / `sfx_bank` launch rendering, 4-byte-aligned PCM
    packing, `Rc<Vec<f64>>` cache sharing, worker-cached SF2 uploads, and 60
    fps canvas/HUD reflow fixes.

## [0.14.0] — 2026-12-19

Minor release introducing the **zero-install WebAssembly Browser Playground &
4-Genre Playable Game Arcade** (with in-browser `.sf2` SoundFont loading, live
Web MIDI Out, and WAM2 plugin support), the **`maac sync-imports`** CLI for
one-command SHA-256 pin propagation across shared libraries and seasonal/mood
variants, and reliability fixes for `maac watch` and Linux dev test builds.
Existing `maac 1` scores remain 100% backward-compatible with unchanged
execution hashes and byte-identical WAV renders.

### Added

- **Multi-Variant SHA-256 Pin Sync (`src/sync_imports.rs`, `src/cli.rs`, `tests/sync_imports.rs`):**
  - Added `maac sync-imports [INPUT]... [--check] [--project-root ROOT]`
    (defaults to `.`) to recompute and update SHA-256 `hash` pins for local
    `import`, `sample`, `wavetable`, and `asset` declarations—including empty
    `hash = ""` placeholders on newly added imports.
  - Processes files in bottom-up topological order so transitive library and
    audio asset chains (`song.maac` -> `shared/theme.maac` -> `assets/bell.wav`)
    and multi-variant soundtracks converge in a single pass.
  - Replaces only the parser-located quoted `hash` string spans (preserving
    comments, whitespace, and CRLF line endings byte-for-byte), re-parses every
    edited file, uses two-phase atomic writes so failures leave all files
    untouched, refuses import cycles and project-root escapes, and supports
    `--check` dry-run verification (`E_HASH` on stale pins) alongside `--json`.
- **Zero-Install WebAssembly Browser Playground & 4-Genre Game Arcade (`web/`, `.github/workflows/pages.yml`):**
  - Added `maac-web` (`web/Cargo.toml`) compiling core `maac` with
    `default-features = false` (no filesystem/native dependencies) to
    `wasm32-unknown-unknown` and deploying automatically via GitHub Pages.
  - Added the interactive **MaaC WASM Playground** (`web/site/index.html`) with
    live `.maac` editing, embedded starter templates, seasonal diff toggle,
    in-browser `.mid` import, `maac analyze` LUFS/peak/findings telemetry,
    seamless `--loop-wrap` `.ogg`/`.wav`/`.mid` export, and shareable URLs.
  - Added the **MaaC 4-Genre Game Arcade** (`web/site/demo.html` — Top-Down Cozy
    Town RPG + 0ms Winter Diff, Rainy Midnight Café Lo-Fi Rhythm, Cyber Boss
    Bullet-Hell Shmup, and Citadel JRPG Orchestra Battle) featuring real
    authoring-time Studio DAW plugin loops (Spitfire BBCSO Discover, Dexed,
    Apple DLS) alongside 1-click live WebAssembly synth editing.
  - Added in-browser external instrument routing (`web/site/external_plugins.js`,
    `src/sampler_import/emit_maac.rs`, `src/sampler_import/sf2.rs`): local `.sf2`
    SoundFont parsing and per-track swapping 100% inside WebAssembly, live Web
    MIDI Out streaming to native DAW instruments, and WebAudio Module (WAM2)
    URL loading.

### Fixed

- **Prevented lost edits in `maac watch` (`src/watch.rs`):** snapshotted the
  built input dependency digests before emitting cycle events so edits saved
  during a rebuild are never skipped.
- **Reduced Linux dev test binary size (`Cargo.toml`):** configured
  `debug = "line-tables-only"` in `[profile.dev]` so Linux test executables stay
  comfortably under the 256 MiB link limit.

### Documentation

- Clarified across `README.md`, `docs/plugins.md`, and `web/site/demo.html` that
  `MaaC Arranger` and `MaaC Listen` are authoring-time DAW plugins used to
  bounce standard `.ogg`/`.wav` loops and stems (never shipped inside game
  builds), and highlighted code-level mixing graphs paired with `maac analyze` /
  `MaaC Listen` telemetry.
- Documented `maac sync-imports` in `docs/reference.md`, `README.md`, and
  `skills/maac-audio/SKILL.md`.

## [0.13.0] — 2026-12-16

Minor release completing the end-to-end offline game-audio and creator CLI
workflow: **CLI SoundFont (`.sf2` / `.sfz`) importing (`maac import-soundfont`)**,
**CLI Standard MIDI File importing (`maac import-midi`)**, **built-in project
template scaffolding (`maac init`)**, **live auto-rebuild and mix telemetry
watching (`maac watch`)**, **pure-Rust Ogg Vorbis output (`--format ogg` with
`LOOPSTART`/`LOOPLENGTH` loop comments)**, and a **batch game SFX exporter
(`maac export-sfx`)** with automatic `region` slicing, zero-latency silence
trimming, deterministic AST `seed` variations, and micro-pitch jitter. Existing
`maac 1` scores remain 100% backward-compatible with unchanged execution hashes
and byte-identical WAV renders.

### Added

- **CLI `.sf2` / `.sfz` SoundFont Importer (`src/sampler_import/`, `src/cli.rs`, `tests/import_soundfont.rs`):**
  - Promoted the pure-Rust SoundFont 2 (`.sf2`) and SFZ (`.sfz`) parser and
    MaaC `synth.sample/1` library emitter from `studio/` into core `maac`
    (`maac::sampler_import`), exposing `maac import-soundfont <FILE>` directly
    from the CLI.
  - Supports `--list-presets` (enumerate `(bank, program, name)` presets in an
    `.sf2` file), `--bank` / `--program` / `--name` selection, default inline
    WAV emission (compacted to MaaC's `262,144`-value budget for plain
    `maac build`), and `--disk-media` emission (full-resolution uncompressed
    `pcm_f32le_interleaved/1` samples without decimation or mono downmix for
    `maac build --disk-media`).
  - Validates every emitted library before publication, refuses overwriting
    existing destinations without `--force` (`E_OUTPUT_EXISTS`), and prints
    copy-pasteable `import` and `node` declarations alongside structured
    `--json` summaries.
- **CLI Standard MIDI File Importer (`src/midi_import.rs`, `src/cli.rs`, `tests/workflow_cli.rs`):**
  - Promoted the pure-Rust SMF Format 0/1 parser (PPQ & SMPTE divisions, exact
    rational quantization grid defaulting to `1/48q` preserving 16ths and
    8th/16th triplets, GM program -> `std/studio` / `std/orchestra` /
    `std/acoustic` mapping, and Channel 10 drums) from `maac-workbench` into
    core `maac::midi_import`.
  - Exposed `maac import-midi <MID> -o <MAAC> [--name ID] [--subdiv N] [--no-verify] [--force]`
    compiling and validating the generated `.maac` before atomic publication.
- **Built-In Project Template Scaffolder (`src/templates.rs`, `src/cli.rs`, `tests/workflow_cli.rs`):**
  - Embedded five verified, self-contained starter scores (`game-bgm`,
    `game-stems`, `sfx-pack`, `hello`, `christmas`) directly inside the `maac`
    binary so `cargo install maac` and `install.sh` users can start immediately
    without cloning the repository.
  - Added `maac init [OUTPUT] [-t/--template ...] [--list] [--force]` with
    automatic `<DIR>/main.maac` vs explicit `.maac` path handling and
    template-specific next-step commands.
- **Live Auto-Rebuild & Mix Telemetry Watcher (`src/watch.rs`, `src/cli.rs`, `tests/workflow_cli.rs`):**
  - Added zero-dependency `maac watch [INPUT]` tracking the entry score and its
    entire local import/asset dependency closure via content digests (reliable
    even on sub-second saves).
  - Supports single-file WAV/OGG rebuilds (`-o AUDIO`, auto-inferring OGG from
    `.ogg` extension, with `--loop-wrap`, `--window`, and single-pass
    `--analyze` LUFS / True Peak / Findings output), continuous batch SFX export
    (`--sfx-dir DIR`), check/analyze-only mode, `--once`, `--max-rebuilds`, and
    NDJSON `--json` output while preserving the last valid audio output across
    mid-edit syntax errors.
- **Pure-Rust Ogg Vorbis Export & Loop Tags (`src/ogg_vorbis.rs`, `src/export.rs`, `src/analyze/mod.rs`, `src/cli.rs`, `tests/sfx_and_ogg.rs`):**
  - Added `--format ogg` across `maac build`, `maac render`,
    `maac analyze --write-wav`, `maac export-sfx`, and `maac watch` (including
    `--disk-media` projects), encoded via pure-Rust `oxideav-vorbis` (MIT, zero
    C/FFI) with deterministic stream serialization (`OGG_SERIAL_MAAC`) and exact
    frame counts.
  - Pairing `--format ogg` with `--loop-wrap` folds release/reverb tails onto
    bar 1 and embeds standard `LOOPSTART=0` and `LOOPLENGTH=<frames>` Vorbis
    Comments recognized by Godot, Unity, Unreal, FMOD, RPG Maker, and Wwise.
- **Batch Game SFX Slicer, Trimmer & Variation Exporter (`src/sfx_export.rs`, `src/cli.rs`, `skills/maac-audio/examples/game-sfx-pack.maac`, `tests/sfx_and_ogg.rs`):**
  - `maac export-sfx [INPUT] -o DIR` automatically slices declared `region`s
    (filterable via repeatable `--region ID`, or exports the whole score when no
    regions exist) into individual WAV (`float32` / `pcm16`) or OGG (`ogg`)
    clips in one render per variation.
  - Supports `--trim-silence` (`--silence-threshold-db`, `--pad-ms`, plus a
    click-free 2 ms fade-out when truncated mid-tail), deterministic AST-exact
    `seed = N` rewriting (`--variations 1..=64`, `--seed-stride`),
    deterministic micro-pitch jitter (`--pitch-jitter-cents` via Catmull-Rom
    resampling on variations `2..=N`), `--manifest` (`sfx-manifest.json`), and
    preflight overwrite protection (`E_OUTPUT_EXISTS` unless `--force`).
  - Added named `region`s (`click`, `coin`, `jump`, `hit`) to
    `skills/maac-audio/examples/game-sfx-pack.maac` so `maac export-sfx` slices
    the starter pack out of the box.

### Changed

- Deduplicated `studio/src/sampler_import/` and `crates/maac-workbench/src/midi.rs`
  by lifting the shared pure-Rust SoundFont/SFZ and SMF importers into core
  `maac` (`maac::sampler_import` and `maac::midi_import`) and re-exporting them.
- Synced `README.md`, `docs/reference.md`, and `skills/maac-audio/` (`SKILL.md`,
  `references/syntax-and-instruments.md`, `examples/game-sfx-pack.maac`) with
  `maac init`, `maac watch`, `maac import-midi`, `maac import-soundfont`,
  `maac export-sfx`, and `--format ogg`.

## [0.12.0] — 2026-12-16

Minor release adding **seamless game-audio loop export (`--loop-wrap` + RIFF
`smpl` loop metadata)** across `build`, `render`, `deliver`, and `analyze`,
**single-pass analysis + WAV export (`F43`, `maac analyze --write-wav`)**, and
a **one-line checksum-verified CLI installer (`install.sh`)**. Existing
`maac 1` scores remain 100% backward-compatible with unchanged execution hashes
and byte-identical default offline WAV renders.

### Added

- **Seamless Game-Loop Export & RIFF `smpl` Loop Metadata (`src/export.rs`, `src/production_delivery.rs`, `src/cli.rs`, `tests/loop_wrap.rs`):**
  - `maac build --loop-wrap`, `maac render --loop-wrap`,
    `maac deliver --loop-wrap`, and `maac analyze --write-wav ... --loop-wrap`
    fold the rendered release/reverb tail `[score_frames, total_frames)`
    additively back onto `[0, score_frames)` in exact `binary64` precision so
    loop seams never cut off, trim the output to the exact score duration, and
    embed a standard 68-byte RIFF WAVE `smpl` infinite forward-loop chunk
    (`[0, frames - 1]`) recognized by Godot, Unity, Unreal, FMOD, Wwise, REAPER,
    and Audacity.
  - `maac deliver --loop-wrap` folds every target (master and zero-bleed stems)
    in place to the exact same sample-locked loop length, verifies loudness and
    true-peak limits against the final wrapped WAVs, and records
    `"loop_wrapped": true` in the delivery manifest interval.
  - Added public Rust API helpers `export::score_loop_frames_artifact`,
    `export::write_wav_artifact_loop_wrapped_with_limits`,
    `export::render_wav_to_path_artifact_loop_wrapped_with_limits`, and
    `production_delivery::deliver_artifact_loop_wrapped`.
- **Single-Pass Analyze + WAV Export (`F43`, `src/analyze/mod.rs`, `src/export.rs`, `src/cli.rs`, `tests/loop_wrap.rs`):**
  - `maac analyze --write-wav <WAV> [--format float32|pcm16] [--loop-wrap]`
    writes the project output WAV during the exact same DSP render pass as
    per-section/per-source analysis (streaming in O(1) memory for non-wrapped
    renders and supporting `--window` excerpts and `--loop-wrap`), halving mix
    iteration time.
  - Output WAV bytes match `maac build` byte-for-byte, refuse overwriting
    existing files without `--force` (`E_OUTPUT_EXISTS`) before rendering, and
    report written WAV metadata in both JSON (`analysis.wav`) and human output.
  - Added public Rust API `analyze::AnalyzeWavExport`, `analyze::WrittenWav`,
    and `analyze::analyze_artifact_with_wav`.
- **One-Line CLI Installer & Game-BGM Skill Updates (`install.sh`, `README.md`, `skills/maac-audio/`):**
  - Added POSIX `install.sh` (`curl -fsSL https://raw.githubusercontent.com/tksuns12/maac/main/install.sh | sh`)
    for macOS Apple silicon and Linux x86_64/arm64 with automatic `.sha256`
    verification, quarantine cleanup on macOS, and `MAAC_VERSION` /
    `MAAC_INSTALL_DIR` overrides.
  - Updated `skills/maac-audio/examples/game-bgm-stems.maac` limiter ceiling to
    `-2 dB` so `--loop-wrap` stays safely below `-1 dBTP` when bar-end tails sum
    onto bar 1, and updated `SKILL.md`, `docs/reference.md`, `docs/analyze.md`,
    `docs/ai-producer-guide.md`, and `docs/reports/ai-production-trial-t6.md`
    (marking `F43` fixed).

## [0.11.1] — 2026-12-15

Patch release unifying **built-in synth articulations (`F41`)** with external
DAW keyswitch / UACC `CC32` articulation maps on a single node and track,
hardening the `MaaC Studio` VST3 smoke test for asynchronous sample libraries,
and syncing the `maac-audio` skill and CLI reference docs. Existing `maac 1`
scores remain 100% backward-compatible with unchanged execution hashes and
byte-identical offline WAV renders.

### Added

- **Built-In Articulation Presets Unified with External Keyswitches (`F41`, `src/library.rs`, `src/semantic.rs`, `src/compiler.rs`, `src/articulation.rs`, `tests/builtin_articulation.rs`):**
  - `instrument`, instrument/kit `node`, and `core.sine/1` `node` declarations
    now accept named `articulation <name> { params = { ... }; }` child presets
    (or empty `articulation <name> {}` markers for external-keyswitch-only
    switches), validating control names, units, ranges, and rejecting
    reset-rate controls (`E_CAPABILITY`).
  - `place` and nested `use` now accept optional `articulation = "<name>"`,
    automatically lowering non-reset control overrides into deterministic
    score-clock `step` parameter transitions, restoring node baseline values
    afterward, breaking connected-bow (`synth.bow/1`) joins cleanly across
    articulation boundaries, and diagnosing unknown names (`E_REFERENCE`) or
    overlapping conflicting articulations / manual automations
    (`E_AUTOMATION_WRITER`).
  - `MaaC Arranger` and `maac export-midi` read the exact same authored
    `articulation = "<name>"` field (including nested `use` inheritance) right
    after explicit fixed track pins, so one score drives both built-in offline
    synth previews and external VST3/AU/CLAP sample libraries.

### Fixed

- **Studio VST3 Smoke Test (`studio/src/plugins/vst3.rs`):**
  `vst3_real_plugin_smoke_if_installed` now verifies lifecycle/state roundtrip
  on asynchronous sample libraries (such as Spitfire BBCSO Discover) that output
  silence on an immediate cold-start offline block, then continues scanning
  remaining installed VST3 instruments for audible output and `Freeze -> .maac`
  verification.

### Documentation

- Synced [`skills/maac-audio/SKILL.md`](skills/maac-audio/SKILL.md),
  [`skills/maac-audio/references/syntax-and-instruments.md`](skills/maac-audio/references/syntax-and-instruments.md),
  [`docs/reference.md`](docs/reference.md),
  [`docs/ai-producer-guide.md`](docs/ai-producer-guide.md),
  [`docs/plugins.md`](docs/plugins.md),
  [`MaaC-1-Specification.md`](MaaC-1-Specification.md), and
  [`docs/reports/ai-production-trial-t6.md`](docs/reports/ai-production-trial-t6.md)
  (`F37`, `F41`, `F45`).

## [0.11.0] — 2026-12-15

Minor workflow & DAW-interchange release adding **keyswitch and UACC `CC32`
articulation maps** across **`MaaC Arranger`** (live MIDI Out with
zero-allocation seek chase, `ARTIC / KS` track deck selector, and drag-out
`.mid`) and **`maac export-midi`**, **score-window WAV builds**
(`maac build --window region:ID|bars:FIRST-LAST [--preroll SECONDS]`),
**`velocity_ramp = (from, to)`** on `place` and `use` for exact rational
crescendos/decrescendos, and **`maac calibrate`** for automated custom
instrument loudness calibration. Existing `maac 1` scores remain 100%
backward-compatible with unchanged execution hashes and byte-identical offline
WAV renders.

### Added

- **Keyswitch & UACC `CC32` Articulation Maps (`src/articulation.rs`, `MaaC Arranger`, `maac export-midi`):**
  - Built-in verified orchestral library presets: **`bbcso_strings`** (Spitfire
    BBC Symphony Orchestra Discover `MIDI 0–3`: Long / Spiccato / Pizzicato /
    Tremolo), **`bbcso_winds`** (`MIDI 0–1`: Long / Staccatissimo),
    **`uacc_strings`** / **`uacc_winds`** (standard `CC32` UACC), and
    **`general_strings`** (`MIDI 24–28`, `C1–E1`).
  - Custom JSON articulation maps (`maac.articulation-map/1`) loaded via
    `maac export-midi --articulation-map <PATH>`, dropped/loaded in
    `MaaC Arranger`, or auto-discovered from `<song>.maac-artic.json`, plus
    repeatable `--articulation TRACK=MAP[:TECHNIQUE]` overrides on the CLI.
  - Automatic articulation resolution reads authored `.maac` `label = "pizz"` /
    `label = "art:tremolo"`, whole-token pattern/placement/track names, slurs,
    and short-note durations (`<= 0.5q`), with per-channel deduplication (so
    routing `violins_long` and `violins_spicc` onto one MIDI channel switches a
    single external instrument instance cleanly).
  - Strict sample/tick ordering (`NoteOff < CC/CC32 < Keyswitch NoteOn < Musical
    NoteOn`) and zero-allocation seek/loop chase for both keyswitches and
    `CC32` in **`MaaC Arranger`**, with a new **`ARTIC / KS`** track column
    persisted in the DAW project chunk.
- **Score-Window & Preview WAV Builds (`F57`, `maac build --window` / `--preroll`):**
  - `maac build` (both standard and `--disk-media`) now accepts
    `--window region:ID` / `--window bars:FIRST-LAST` to render exact excerpts
    bit-identical to full renders, and `--preroll SECONDS` for fast reset-state
    previews.
- **Exact Rational `velocity_ramp` on `place` and `use` (`F39`):**
  - Added optional `velocity_ramp = (from, to)` (dimensionless rationals in
    `[0, 4]`, final velocity clamped to `[0, 1]`) on `place` and `use` to ramp
    note/hit velocities linearly across repetitions and spans without separate
    nodes or level curves. `(1, 1)` is omitted from the execution hash (§20.2),
    and `materialize-instance` splits sub-ramps cleanly across materialized
    repetitions.
- **Automated Custom Instrument Calibration (`F42`, `maac calibrate`):**
  - Added `maac calibrate [INPUT] [--instrument ID] [--target-lufs -20.0]
    [--velocity 0.7] [--pitch C4] [--json]` to render custom `instrument`
    declarations on a 4-bar reference phrase, measure ITU-R BS.1770-5
    integrated loudness and 4× true peak, and report the exact gain multiplier
    and recommended `level` control default.
- **`maac-audio` Agent Skill & Starlight Harbor Demo (`skills/maac-audio/`):**
  - Added the installable `maac-audio` skill (`npx skills add tksuns12/maac`)
    with *Starlight Harbor* starter scores (base + additive Christmas `git diff`),
    zero-bleed vertical game stems, and custom synth SFX recipes, plus 3-stage
    and standalone BBCSO Discover audio demos in `README.md`.

### Changed

- Updated `README.md`, `docs/plugins.md`, `docs/ai-producer-guide.md` (adding
  `synth.sine/1` `phase = 0.5` reinforcement for `synth.saw/1`, `F63`),
  `MaaC-1-Specification.md`, and AI production trial reports (`T5`–`T9`) to
  reflect completed `v0.10.0` and `v0.11.0` capabilities.

## [0.10.0] — 2026-12-11

Minor language-completeness release adding **per-piece parallel drum kit output
ports** (`&drums:kick`, `&drums:snare`, … alongside `:out`), **`harmony_offset`**
for mid-progression entry and chord anticipations/suspensions, opt-in
**filter cutoff clamping** (`config.clamp = true`) across both the interpreter
and Cranelift JIT, **instant tempo jumps after a linear ramp**, negative
**`fx.limiter/1` input gain** (`-24..+24 dB`), and complete kit control
unit/rate/port reporting in **`maac instruments`**. Existing `maac 1`
compositions remain 100% backward-compatible with unchanged execution hashes and
byte-identical offline WAV renders.

### Added

- **Drum Kit Per-Piece Parallel Output Ports (`F69`):** Every kit node
  (`kit_instrument`) now exposes isolated per-piece audio output ports
  (`&drums:<piece_id>`, e.g. `&drums:kick`, `&drums:snare`, `&drums:hat`) at
  the kit's channel count alongside `:out`. `:out` always remains the
  bit-identical sum of all pieces, while per-piece ports can feed reverb/delay
  sends, `fx.compressor/1:sidechain`, separate buses, `project.output`, and
  named delivery stems. Piece IDs `out` and `events` are reserved (`E_RANGE`).
  Built-in kits (`std/studio/*`, `std/basic/1.1.0`) gain multi-out automatically
  and `maac instruments` now reports each piece's `:port`.
- **Harmony Phase Offsets & Chord Anticipations/Suspensions (`F36`, `F54`):**
  Added optional `harmony_offset` (in `q` units, default `0q`) on `use`/`place`
  alongside `harmony` (for mid-progression entry) and on `chord` leaves without
  `pitches`/`voicing` (for anticipating the next harmony or suspending the
  previous one). Zero offsets are omitted from normalized execution identity so
  existing hashes are preserved.
- **Opt-In Filter Cutoff Clamping (`F59`):** Added optional boolean
  `config.clamp` (default `false`) to `synth.onepole/1`, `synth.highpass/1`,
  and `synth.svf/1`. When `true`, finite effective cutoffs are clamped to
  `[1 Hz, 0.495 * rate]` in both the interpreter and Cranelift JIT (bit-for-bit
  identical), while nonfinite values still fail with `E_NONFINITE`. Default
  `false` preserves existing strict range checking and execution hashes.
- **Instant Tempo Jump After a Linear Ramp (`F64`):** `tempo.points` now allows
  two adjacent points at the same score position `q` when ending a `linear`
  ramp with `step` and immediately jumping to a different BPM (for example
  `[(0q, 120bpm, linear), (8q, 90bpm, step), (8q, 140bpm, step)]`).

### Changed

- **Negative `fx.limiter/1` Input Gain (`F40`):** Expanded `fx.limiter/1`
  `params.gain` bounds from `0..+24 dB` to `-24..+24 dB` so overly hot buses
  can be attenuated directly before limiting.
- **`maac instruments` Kit Output (`F55`):** `maac instruments <kit>` now prints
  control units and parameter rates for kit controls (matching instrument
  formatting) as well as each piece's parallel output port.

## [0.9.0] — 2026-12-11

Minor release adding full **MIDI Expression Output & CC Chase** to **`MaaC Arranger`**
(real-time and Format 1 `.mid`), the offline **`maac export-midi`** CLI subcommand
with track filtering and per-track stem splitting, and **Before/After Mix Diff**
(`SNAP A` / `DIFF` in **`MaaC Listen`** and `--save-baseline` / `--diff` in
**`maac listen`**). Core `maac` DSP rendering remains strictly offline, free of
GUI and audio-device dependencies, and bit-identical to `0.8.0`.

### Added

- **Expressive MIDI Output & CC Chase (`MaaC Arranger` & `crates/maac-workbench`):**
  - Promoted `MaaC Arranger`'s `MIDI_OUTPUT` to `MidiConfig::MidiCCs` (keeping
    `MIDI_INPUT: MidiConfig::Basic` so VST3/AUv2 hosts see only the 3 real
    global parameters).
  - Maps `.maac` `pressure` curves to `CC1` (Dynamics) and `CC11` (Expression),
    `gain` and track-level `level`/`gain` score automations to `CC11`, `timbre`
    to `CC74` (Brightness), and `pitch`/`slide` glides to 14-bit Pitch Bend
    (±2 semitones), with same-pitch re-articulation gaps, slur legato handoff,
    and sampled tempo ramps in Format 1 `.mid` export.
  - Zero-allocation 3-way live `MidiOutScheduler` (`NoteOff < Control < NoteOn`
    at monotonic sample offsets) with active CC1/CC11/CC74 chase on seek/start
    and Pitch Bend center reset on stop/loop, controlled by a persisted **`EXPR`**
    LED toggle pad (default ON).
- **`maac export-midi` CLI & `maac::midi_export` Module (`src/midi_export.rs`, `src/cli.rs`):**
  - Pure-Rust, zero-dependency Format 1 SMF export (`maac export-midi [INPUT] -o OUTPUT`)
    from `.maac` source bundles or retained plan JSON (`--plan`), matching
    `MaaC Arranger`'s drag-out `.mid` bytes identically.
  - Supports `--no-expression`, repeatable `--track <ID>` filtering,
    `--split-tracks` (writing numbered per-track `.mid` files into an output
    directory), `--force`, `--profile`, and `--json`.
- **Read-Only Plan Accessors (`src/plan_artifact.rs`):**
  - Added `PlanArtifact::tempo()`, `PlanArtifact::score_automations()`
    (`PlanScoreAutomation`), and `PlanArtifact::note_joins()` with zero wire-format
    or renderer changes.
- **Before/After Mix Diff (`MaaC Listen`, `crates/maac-workbench/src/listen.rs`, `maac listen`):**
  - Shared baseline snapshot persistence (`<session_dir>/baseline.json` and named
    `snapshots/<name>.json`, schema `maac.listen-baseline/1`) and structured
    Before -> After diff engine (`maac.listen-diff/1`) computing per-bus
    `Δ LUFS`, `Δ True Peak`, `Δ Crest`, `Δ Correlation`, `Δ Mono Loss`,
    10-octave spectral deltas, bar-by-bar deltas, and **Resolved / New / Persistent**
    masking and mix findings.
  - **`MaaC Listen` plugin UI:** added **`SNAP A`** top-bar keycap, toggleable
    **`BASE A`** baseline curve overlay & per-band `±dB` tags on the 10-octave
    spectrum, and a dedicated **`DIFF`** tab with `RE-SNAP A`, `COPY DIFF`, and
    `CLEAR A` controls synced live with the CLI.
  - **`maac listen` CLI:** added `--save-baseline [NAME]`, `--diff [NAME]`, and
    `--clear-baseline [NAME]` (compatible with `--bars` and `--json`).

### Changed

- Rebalanced [README.md](README.md) and [docs/plugins.md](docs/plugins.md) around
  MaaC's plain-text score language, deterministic offline synthesizer, objective
  mix telemetry, and DAW plugins, and added a 32-second **Homeward × Spitfire BBC
  Symphony Orchestra Discover** external-library comparison clip
  (`docs/assets/audio/homeward-bbcso-discover.m4a`).
- Locked `maac-workbench` CI checks against `plugin/Cargo.lock` and updated
  `serde` from yanked `1.0.229` to `1.0.230` across workspace lockfiles.

### Fixed

- Fixed a coordinator panic in **`MaaC Arranger`** when building miniature piano-roll
  clip previews for scores containing notes right at the end of the timeline
  (`plugin/src/coordinator.rs`).

## [0.8.0] — 2026-12-08

Minor release introducing native **DAW plugins** (**`MaaC Arranger`** and
**`MaaC Listen`** in **CLAP**, **VST3**, and Apple `auval`-validated macOS
**AUv2** formats), the **`maac listen`** CLI telemetry bridge for AI mixing
workflows, and the shared pure-Rust **`crates/maac-workbench`** crate. Core
`maac` rendering and DSP remain strictly offline, free of GUI and audio-device
dependencies, and bit-identical to `0.7.7`.

### Added

- **`MaaC Arranger` DAW Instrument Plugin (`plugin/` — CLAP, VST3, macOS AUv2):**
  - Beat-locked host DAW clock and tempo sync across arbitrary sample rates
    (44.1 / 48 / 88.2 / 96 / 192 kHz) with in-memory host BPM override (`DAW`
    mode) and explicit `.maac` tempo sync (`Sync`).
  - Built-in stereo audio preview (`MON`), exact multi-channel live MIDI Out
    routing (`CH 01–16`) into host DAW instruments, and native macOS MIDI clip
    drag-and-drop (per-track miniature piano-roll clips or `DRAG ALL` Format 1
    `.mid`).
  - Live MIDI melody capture (`CAPTURE MELODY`, `1/16` / `1/8` / `RAW`) with
    Melody Preservation Guard (`GUARD`), zero-stop `.maac` live reload &
    `A BEFORE | B AFTER` diff review, embedded DAW project snapshot backup,
    and an integrated local AI CLI console (`Claude`, `Codex`, `Gemini`, `AGY`).
- **`MaaC Listen` DAW Mixing Analyzer FX Plugin (`plugin/listen/` — CLAP, VST3, macOS AUv2):**
  - Zero-latency, bit-identical stereo/mono pass-through analyzer measuring
    ITU-R BS.1770-5 Momentary / Short-Term / Integrated LUFS, LRA, 4× true
    peak (dBTP), 10-octave RBJ spectrum (`31.5 Hz – 16 kHz`), crest factor,
    stereo correlation, L/R balance, and mono-sum loss bucketed by exact DAW
    musical bar (`Bar 1..N`).
  - Cross-bus masking and clash detection hub (`~/.maac/listen/mix-session.json`,
    overridable via `MAAC_LISTEN_DIR`) pinpointing overlapping octave bands
    across simultaneous `MASTER` and `BUS` instances, loudness-matched genre or
    custom `.wav` reference comparison, Markdown report export, and AI Mix
    Advisor console.
- **`maac listen` CLI Subcommand (`src/cli.rs`):**
  - Read-only terminal bridge (`maac listen [--session-dir <dir>] [--bars <start>-<end>] [--json]`)
    allowing coding agents and scripts to inspect live multi-bus DAW mixing
    telemetry directly.
- **Shared Workbench Crate (`crates/maac-workbench/`):**
  - Extracted pure-Rust MIDI, line diff, local AI CLI agent runner, filesystem
    watcher, score compilation, and streaming mix telemetry logic shared across
    `studio/` and `plugin/`.
- **Cross-Platform Plugin Packaging, CI & Docs (`plugin/scripts/`, `docs/plugins.md`):**
  - Added macOS AUv2 bundling via `clap-wrapper`, Apple `auval` validation in
    CI, release archives with one-click installers (`Install-macOS.command`,
    `install-linux.sh`, `install-windows.ps1`), optional Apple Developer ID
    signing & notarization support, and the [DAW Plugins guide](docs/plugins.md).

## [0.7.7] — 2026-12-04

Feature release adding a **cross-platform built-in self-updater** to
**MaaC Studio** (GitHub Releases background check, cryptographic SHA-256
verification, atomic swap with backup/rollback across macOS `.app`, Linux, and
Windows, unsaved-changes guard, and automatic relaunch back into the open
`.maac` project) with zero new crate dependencies. Core `maac` remains strictly
offline and bit-identical to `0.7.6`.

### Added

- **Built-In Self-Updater (`studio/`):**
  - Silent background check against GitHub Releases on startup (offline-safe;
    disable with `MAAC_STUDIO_NO_UPDATE_CHECK=1`) plus clickable `vX.Y.Z`
    manual check chip on the welcome screen and status bar.
  - Strict download host validation (`github.com/tksuns12/maac/releases`) and
    pure-Rust **SHA-256** verification against each release's `.sha256` file
    before extracting.
  - Atomic swap with backup/rollback across **macOS** (`MaaC Studio.app` with
    automatic `com.apple.quarantine` removal), **Linux** (`maac-studio`), and
    **Windows** (`maac-studio.exe`), guarded against unsaved `.maac` edits and
    relaunching directly back into the active project.

## [0.7.6] — 2026-12-04

Feature release redesigning **MaaC Studio** around an **AI-first Obsidian Studio**
workspace (Cursor/Zed-style AI Co-Producer main panel, 0-to-1 Compose from
Prompt launcher, automatic 3-band spectral telemetry, piano keyboard roll,
matte-black transport LCD, and stereo LED peak metering) alongside refreshed
README showcases highlighting existing DAW compatibility (VST3/CLAP/AUv2
plugins with Freeze → `.maac`, `.mid` MIDI round-trip, `.sf2`/`.sfz` SoundFont
import, and `.wav` clips & takes). Core `maac` DSP and compiler output remain
bit-identical and unchanged from `0.7.5`.

### Added

- **AI-First Co-Producer Workspace (`studio/`):**
  - Promoted **`✦ AI` Co-Producer** to the primary right panel (~31% width,
    default first tab) with auto-measured focused audio telemetry (**RMS, Peak,
    Stereo Width**, plus a visual **3-band Low / Mid / High spectral balance
    bar**), collapsible bar-anchored **Review Pins**, full-height conversation /
    4 clickable musical starter cards (`Arrange`, `Harmony`, `Groove`, `Mix`),
    docked prompt composer, and a `Diff (+N/-M)` button on the zero-stop A/B
    review banner.
  - Added a **0-to-1 `✦ COMPOSE FROM PROMPT`** hero welcome launcher with
    one-click genre chips (`Lo-fi Chill`, `Synthwave Drive`, `Piano Ballad`,
    `Jazz Trio`) and local CLI agent selector (`claude`, `codex`, `gemini`,
    `agy`).
- **Obsidian Studio UI & Tactile Piano Roll (`studio/`):**
  - Unified Obsidian Studio design tokens, matte-black DAW transport LCD (`BPM`,
    bar/clock, exact/sync status), 12-segment stereo LED peak meter, streamlined
    sub-bar (`Code` / `+ Pin` / `Mixer` / collapsible `Tools ▾` drawer), and
    tabbed secondary drawers (`Inspect`, `Arrange`, `Audio`).
  - Added a **44 px clickable piano keyboard gutter** with octave `C` labels,
    black-key row shading, rounded tactile notes, rounded chord pills, and
    gutter rails (`BARS`, `CHORD`, `VEL`, `AUTO`, `AUDIO`, `HITS`).
- **Documentation & Showcase Media:**
  - Upgraded GitHub README hero tour (70s), 5 live MaaC Studio song demos, and
    a new **Bring your own plugins, MIDI & SoundFonts** section with a 28s
    loudness-matched A/B/C comparison (`Built-in Synth` → `Salamander Yamaha C5`
    `.sfz` Grand Piano → CLAP `Dexed` + `Dragonfly Hall Reverb`) and live mixer
    screenshots (`docs/assets/maac-studio-welcome.png`,
    `docs/assets/maac-studio-plugins.png`).

### Fixed

- **Windows CI CRLF Stability:** enforced LF line endings for pinned schema
  JSON fixtures in `.gitattributes` and normalized line endings in `studio`
  takes round-trip tests under Windows `core.autocrlf=true`.

## [0.7.5] — 2026-12-03

Feature release expanding **MaaC Studio** into a complete cross-platform native
MaaC DAW with audio I/O selection, multi-track WAV stems export, native `audio`
clips (waveform lane, direct timeline drag/trim/fades, WAV import/drop, and live
`cpal` mic recording), `maac.takes/1` takes & comping, `harmony`/`voicings`
chord track editing, advanced timing & graph routing (`meter`, `tempo` ramps,
parallel send FX buses, external `fx.compressor/1` sidechain ducking, and
`core.lfo/1` modulation), cross-platform Windows Win32 and Linux X11 native
plugin UI windows, and desktop polish (app icons, Recent Projects, and window
drag-and-drop). Core `maac` DSP and compiler output remain bit-identical and
unchanged from `0.7.4`.

### Added

- **Desktop Polish & Workflow (`studio/`):**
  - Generated native app icons for macOS (`.icns`), Windows (`.ico`), Linux
    (`.png` + `.desktop`), and runtime window icons (`64x64` RGBA).
  - Added persistent **Recent Projects** (welcome screen + top-bar `Open ▾`
    strip) and **window drag-and-drop** for `.maac`, `.wav`, `.mid`/`.midi`,
    and `.sf2`/`.sfz` files.
- **Audio I/O Device Selector & Multi-Track WAV Stems Export:**
  - Interactive footer `Audio ▾` strip to switch output and input audio devices
    live without restarting.
  - One-click **Multi-Track `Stems`** export writing `00_master.wav` plus one
    isolated `01_<track>.wav` per instrument/kit track through the exact mix
    graph.
- **Native MaaC `audio` Clips, Direct Timeline Editing, & Live Mic Recording:**
  - Dedicated `AUDIO CLIPS` timeline waveform lane with stereo/mono peak
    envelopes, fade-in/fade-out ramp overlays, and **direct mouse drag-to-move
    and left/right edge-trimming**.
  - `.wav` dialog & drag-and-drop import plus live `cpal` microphone/line
    recording (`Mic ●`) writing SHA-256 pinned `pcm_f32le_interleaved/1` assets
    (`audio/*.pcm`) and transactional `at`/`gain`/`speed`/`reverse`/`fade_in`/
    `fade_out`/`trim`/delete editing.
- **Native MaaC Takes & Comping (`maac.takes/1`):**
  - Sidebar `TAKES & COMPING` card to promote any audio clip into a take group
    (`→ Takes`), record live `Mic` takes or import alternate `.wav` takes
    matched to the group's format, switch active takes per comp region
    atomically, and `Split` comp regions into adjacent phrase slices.
- **Native MaaC `harmony` / `voicings` Chord Track:**
  - Top **Chord Track** timeline strip below the bar ruler showing every
    `harmony` progression and transposed modulation (`+2` etc.), paired with a
    sidebar `HARMONY · CHORD TRACK` card to swap chord symbols across all linked
    parts simultaneously, split/delete chord slots, or scaffold a starter
    progression (`+ Harmony`).
- **Advanced Timing & Graph Routing UI (`METER · TEMPO RAMPS · ROUTING`):**
  - Transactional editing for `meter` time signatures (`4/4`, `3/4`, `6/8`,
    `5/4`, `7/8`), multi-point `tempo` ramps (`+ Accel` / `+ Rit` with
    `linear`/`step` shape toggles), parallel Reverb/Delay `send` FX buses with
    per-track send toggles, external `fx.compressor/1` sidechain ducking, and
    `core.lfo/1` + `modulate` LFO modulation (`Sin`/`Tri`/`Saw`/`Sq`).
- **Cross-Platform Native Plugin UI Windows:**
  - Extended VST3 (`IPlugView`) and CLAP (`clap.gui`) floating native plugin UI
    hosting beyond macOS Cocoa to **Windows Win32 (`HWND`)** (`user32`/`kernel32`
    FFI) and **Linux X11** (dynamically loaded `libX11.so.6` via `libloading`)
    with zero new crate dependencies.

### Changed

- **MaaC Studio Modularization:** split large monolithic Studio modules
  (`editor.rs`, `mixer.rs`, `timeline.rs`, `view_sidebar.rs`, `app/mod.rs`,
  `update/editing.rs`, `update/playback.rs`) into focused domain submodules.
- Refreshed `docs/assets/maac-studio.png` showcasing the Chord Track, piano
  roll, automation curve, drum strip, and arrangement inspector on "Lantern
  Street".

## [0.7.4] — 2026-12-03

Feature release adding first-class **Windows x86_64** CI and prebuilt release
archives for both the `maac` CLI and **MaaC Studio**, alongside first-class
`chord` voicing/strum editing and MaaC connected-note `slur` / `slide` /
expression authoring in Studio (core `maac` DSP and compiler output remain
bit-identical and unchanged from `0.7.3`).

### Added

- **Windows x86_64 CI & Release Packaging:**
  - Added `Studio Windows checks` (`windows-latest`) to `.github/workflows/ci.yml`,
    `Build x86_64-pc-windows-msvc` (CLI `.zip` + `.sha256`) and
    `Build MaaC Studio (x86_64-pc-windows-msvc)` (Studio `.zip` + `.sha256`) to
    `.github/workflows/release.yml`, and `studio/scripts/bundle_windows.ps1`.
  - Added Windows UTF-8 clipboard support (PowerShell `Set-Clipboard` with
    `clip.exe` fallback) and Windows agent CLI detection (`USERPROFILE` and
    `.exe`/`.cmd`/`.bat` suffixes) in `studio/src/collab.rs`.
- **MaaC Studio (`studio/`) — Chord Editor & Expressive Articulation UI:**
  - **First-class `chord` Inspector:** edit `chord` `pitches` directly in the
    sidebar (remove individual voices, transpose `-1`/`+1` or `-12`/`+12`, invert
    up/down, add interval voices `+m3`/`+M3`/`+P5`/`+m7`/`+M7`/`+8va`) and adjust
    `strum` timing/direction (`Off`, `15ms`, `30ms`, `60ms`, `↓`/`↑`), preserving
    `.maac` formatting and Undo/Redo atomicity.
  - **Connected-note `slur` / `slide` & per-note expression authoring:** toggle
    MaaC `join` (`Off`, `Slur`, `Slide 60ms`, `Slide 140ms`) against the previous
    note in the same pattern, and apply or clear per-note `expressions` curves
    (`Vibrato`, `Pitch Scoop`, `Pitch Fall`, `Gain Swell`, `Clear`).
  - **Timeline expression visualization:** extracts `join` and `expressions`
    from compiled plan events and renders gold slur arcs, cyan slide connector
    lines, and violet expression accent bars directly on the piano roll.

### Fixed

- **MaaC Studio (`studio/Cargo.lock`):** aligned `gpu-allocator 0.27.0` on
  `windows 0.58.0` to match `wgpu-hal 27.0.4`'s DX12 backend, fixing Windows
  MSVC compilation.

## [0.7.3] — 2026-12-02

Feature release turning **MaaC Studio** into a complete from-scratch songwriting,
arrangement, native mixing, and MIDI interchange workstation — now shipping
prebuilt Studio archives for both **macOS Apple silicon** and **Linux x86_64**
(core `maac` DSP and compiler output remain bit-identical and unchanged from
`0.7.2`).

### Added

- **MaaC Studio (`studio/`) — Linux CI & Release Packaging:**
  - Added `Studio Linux checks` (`ubuntu-22.04`) to `.github/workflows/ci.yml`,
    `Build MaaC Studio (x86_64-unknown-linux-gnu)` to `.github/workflows/release.yml`,
    `studio/scripts/bundle_linux.sh`, and Linux clipboard support (`wl-copy` /
    `xclip` / `xsel`) in `studio/src/collab.rs`.
- **MaaC Studio (`studio/`) — From-Scratch Songwriting Workflow:**
  - **`+ Track` stdlib instrument picker:** 14 curated built-in presets across
    `std/studio/1.2.0`, `std/orchestra/1.0.0`, and `std/acoustic/1.0.0` (including
    `studio.drums`), atomically inserting `import`, `node`, `core.sum/1` mix-bus
    `connect`, starter `pattern`, `track`, and `place` with instant audition.
  - **Top-bar BPM editor:** `-5` / inline typed BPM (`✓`/`×`) / `+5` controls
    updating `.maac` `tempo` points atomically (scaling multi-point tempo ramps
    proportionally) with live playback and metronome sync.
  - **Declared `REGIONS` authoring:** create regions directly from the active
    loop (`+ From Loop`) or 4 bars (`+ 4 Bars`) with inline naming and per-region
    `×` deletion.
  - **1-bar metronome count-in (`1-Bar` / `No CI`):** bar-aware accented click
    countdown (`COUNT X/Y` status badge) before seamless `Live ●` MIDI overdub
    capture.
- **MaaC Studio (`studio/`) — Standard MIDI File (`.mid`) Import & Export (`studio/src/midi_file.rs`):**
  - Pure-Rust Format 0/1/2 SMF parser supporting both PPQ and SMPTE timing
    divisions (including core `maac::interchange::export_midi1_smf` 1ms SMPTE
    output), automatic GM Program Change → `std/studio` / `std/orchestra` /
    `std/acoustic` mapping, Channel 10 GM drum kit conversion, and exact `1/48q`
    rationals preserving 16th notes and triplets (`1/3q`).
  - DAW-friendly Format 1 multi-track `.mid` export (480 TPQ, tempo map, time
    signature, track names, GM Channel 10 drums) wired to top-bar `MIDI`,
    Inspector `MIDI FILE`, welcome screen `Import MIDI (.mid)`, and `Open`.
- **MaaC Studio (`studio/`) — Arrangement, Track Delete, & Native `+ MaaC FX` Mixing:**
  - **`ARRANGEMENT` sidebar card:** per-track `place` editor for shifting `at`
    (`-4`/`+4`), adjusting repeat `count`, duplicating sections (`+ Dup`),
    deleting placements (`×`), and resizing `pattern.length` (`-4`/`+4`) with
    automatic `project.score` extension.
  - **Atomic track deletion (`Del Track` / `Del`):** removes a track's `node`,
    `connect`, `modulate`, `automation`, `track`, `place`, and unreferenced
    patterns in one Undo-able transaction (protecting the last remaining track).
  - **Pure-MaaC `+ MaaC FX` chain insertion & removal (`studio/src/mixer.rs`):**
    insert 100% bit-identical native `fx.eq/1` (HPF / Peak / High Shelf),
    `fx.compressor/1`, `fx.reverb/1`, or `fx.limiter/1` serially after any track,
    bus, or Master output (automatically adding `requires = ["maac.production/1"]`
    when needed), and splice serial FX nodes back out cleanly with `Remove FX`.
- **MaaC Studio (`studio/`) — Piano-Roll Authoring Ergonomics:**
  - **Musical Typing (`Keys`):** zero-hardware QWERTY laptop keyboard piano
    (`A–L/;` white, `W E T Y U O P` black, `Z`/`X` octave shift C1–C6, `Esc`
    exit) wired into track audition, `Step ●`, and `Live ●` recording.
  - **Note Copy & Paste (`Cmd+C` / `Cmd+V`)** at the playhead and **atomic
    batch/single-note Quantize (`Q`)** to the active grid.
  - **Scale/Key guide (`Scale`):** 12 roots × 5 modes (`Maj`, `Min`, `Pent`,
    `MinP`, `Dor`) highlighting in-scale piano-roll rows and automatically
    snapping double-click note entry to the active scale.

## [0.7.2] — 2026-12-01

Patch release packaging the **MaaC Studio** performance, recording, and editing
UX upgrades into the prebuilt macOS `MaaC Studio.app` archive (core `maac` DSP
and compiler output remain unchanged from `0.7.1`).

### Added

- **MaaC Studio (`studio/`):**
  - **Track-timbre & plugin audition (`studio/src/preview.rs`, `Aud:Track` /
    `Aud:Synth` / `Aud:Off`):** piano-roll notes, drum hits, and live MIDI
    keyboard playing now audition through the active track's actual MaaC
    instrument / drum kit or mounted AU/CLAP/VST3 instrument via an LRU-cached
    background renderer feeding a zero-allocation 8-voice stereo clip player in
    `AudioEngine`.
  - **Real-time MIDI overdub recording & quantize (`Live ●`):** audio-clock-stamped
    polyphonic MIDI capture during playback with selectable quantize grid
    (`1/16`, `1/8`, `1/4`, `Free`), live piano-roll recording preview overlay,
    and single-transaction atomic commit into `.maac` with full Undo/Redo.
  - **Bar-synchronized metronome (`Click`, shortcut `K`):** allocation-free
    downbeat-accented click synthesizer synced to `MeterMap` bars, seeks, and
    loop wraps.
  - **Piano-roll Velocity Lane (`Vel`, shortcut `V`) & starter project creator
    (`New`):** collapsible vertical velocity stem editor with live drag audition,
    one-click starter `.maac` project creation, and a more compact workspace
    sub-bar layout.

## [0.7.1] — 2026-12-01

Patch release fixing checkpoint preservation across approximate-start loop wraps
and crates.io packaging of `stdlib/studio/`, plus major **MaaC Studio** updates
including `iced 0.14`, piano-roll note audition, MIDI keyboard input, and
prebuilt macOS `MaaC Studio.app` release archives.

### Added

- **MaaC Studio (`studio/`):**
  - 16-voice allocation-free polyphonic preview synth inside `AudioEngine` for
    instant piano-roll note audition on click, vertical pitch drag, double-click
    insert, and arrow-key pitch nudges (`Audition` toolbar toggle).
  - Real-time MIDI keyboard input (`midir 0.11`) for low-latency live playing
    and `MIDI Rec` step-input note authoring at the playhead with automatic beat
    advance and Undo/Redo.
  - Prebuilt macOS Apple silicon `MaaC Studio.app` archive
    (`maac-studio-v<version>-aarch64-apple-darwin.tar.gz`) built and uploaded by
    the release workflow via `studio/scripts/bundle_macos_app.sh`.

### Fixed

- `Playback` catch-up (`src/dsp/playback.rs`): `Chase::Ready` and `Caught::Swap`
  now preserve any `loop_checkpoint` captured while crossing `loop.start` into
  the playback's loop cache, preventing subsequent loop wraps after a mid-loop
  swap from re-entering `start_approximately` when background prerendering is
  paused or slow.
- `Cargo.toml`: anchored `exclude` entries to the package root
  (`["/docs/assets/audio/", "/studio/"]`) so `stdlib/studio/` is always
  included in crates.io source packages.

### Changed

- Migrated `maac-studio` from `iced 0.13` to `iced 0.14` (`wgpu 27`,
  `cryoglyph 0.1`, `lru 0.16.4`, resolving `GHSA-rhfx-m35p-ff5j`) and split
  `studio/src/app/update.rs` into domain submodules (`playback`, `editing`,
  `plugins`, `collab`).

## [0.7.0] — 2026-11-30

Interactive playback and studio release. Adds bit-identical checkpointed and
parallel rendering, live `Playback` sessions with seamless looping and
real-time mute/parameter overrides, an optional Cranelift JIT renderer, and the
companion **MaaC Studio** native GUI in `studio/`.

### Added

- `maac render --preroll-frames K` (with `--start-frame`): a fast, approximate
  preview of an excerpt that renders only `[N - K, M)` from reset state.
  `DspEngine::render_span` and `FrameRange::with_preroll` expose it to library
  callers.
- `DspEngine::render_with_checkpoints`, `DspEngine::restore_from` and
  `Checkpoint`: keep the engine's state at chosen frames of a render and
  continue the render from one, with output bit-identical to the uninterrupted
  render.
- `CheckpointSet`, `Reuse` and `Resumed`: after an edit to notes, hits or
  automation lanes, `CheckpointSet::reuse_for` reports the earliest frame the
  edit can change, and `resume` renders from the last checkpoint before it,
  bit-identical to a full render of the edited plan. Any other kind of edit
  reports `Reuse::Full` with the reason. Not yet used by the CLI.
- `RenderSession`, `SessionPolicy` and `DspEngine::render_span_with_checkpoints`:
  a long-lived exact render that follows edits. `update` records the edited
  plan; `render(start, end, callback)` resumes from the last checkpoint the
  edits allow, renders the range, and lays down fresh checkpoints so the next
  edit starts close by. Checkpoints are kept to a budget (1 GiB by default,
  counted at 8 MiB each) by thinning the ones farthest from the playhead.
  Library only; not used by the CLI.
- `BackgroundSession`: a `RenderSession` with a worker thread that fills in the
  checkpoints from the last one to the end of the plan, after an edit or when a
  plan is first opened. `update` never waits; `render` runs on the caller's
  thread and the worker stops while it runs; work done for an older plan is
  never kept. `DspEngine::render_span_with_checkpoint_sink` hands checkpoints
  on as they are taken. Library only; not used by the CLI.
- `BackgroundSession::play` and `Playback`: sound that keeps coming while the
  plan is edited. A render thread stays a configurable lead ahead of a
  non-blocking `read` (for an audio callback); each frame is a frame of an
  exact render of one plan, and `PlaybackStatus::switches` says where the plan
  changed. An edit that leaves the rendered frames alone takes effect at the
  next chunk; one that changes them is rendered up to the playhead in spare time
  while the old plan keeps playing. `seek` restarts from the nearest checkpoint.
  `DspEngine::render_chunk` and `chunk_checkpoint` render an exact render in
  pieces. Library only; not used by the CLI.
- `PlaybackConfig::preview_preroll_frames`, `PlaybackSwitch::approximate_from`,
  `PlaybackStatus::approximate`, `DspEngine::render_preview_chunk`: when an edit
  changes sound behind the playhead, a playback first plays the new plan
  approximately (rendered cold a short way before the playhead, so notes sounding
  through it restart and reverb tails are missing), within a second, and switches
  to the exact render when that has caught up.
- `PlaybackConfig::approximate_start` (on by default; needs `preview_preroll_frames`
  above 0): when a playback starts, or seeks, more than three prerolls past its
  nearest checkpoint, it plays the song approximately from just before the playhead
  at once and switches to the exact render when that has caught up, instead of
  waiting in silence. On a 128 s song, 3.5 s past a checkpoint, the first sound came
  after 0.56 s instead of 1.83 s.
- `SessionPolicy::render_threads`, `SessionPolicy::prerender_threads` (with
  `with_render_threads` / `with_prerender_threads` builders) and
  `PlaybackConfig::render_threads`: configure per-session, background-worker and
  per-playback thread counts in code instead of relying only on
  `MAAC_RENDER_THREADS` or `DspEngine::set_render_threads`.
- `PlaybackConfig::loop_range`, `Playback::set_loop` and
  `PlaybackStatus::loop_range`: seamless exact looping over a `RenderSpan`
  (`start < end`). The playback caches an exact checkpoint at `loop.start` so
  subsequent wraps restore in under a millisecond with zero silence, bit-identical
  to an exact render of `[start, end)`, and `PlaybackStatus::position` wraps
  accurately across boundaries without allocations or frees on `Playback::read`.
- `PlaybackConfig::edit_debounce`: coalesce rapid edits (such as slider drags)
  until edits stay quiet for the given `Duration` (default `Duration::ZERO`)
  before starting a catch-up or preview, while keeping the ring fed with the
  current plan; `Playback::seek` bypasses the debounce.
- Real-time in-place node mute and live parameter preview on `DspEngine` and
  `Playback` (`set_muted_nodes`, `has_live_mutes`, `set_live_param`,
  `clear_live_params`, `has_live_params`, and
  `Playback::clear_live_params_from_generation`): smooth ~5 ms mute fades and
  live parameter overrides with zero checkpoint invalidation and allocation-free
  `Playback::read`.
- `BundleEditContext::with_compiled_base` and
  `BundleEditContext::take_compiled_artifact`: reuse an already-compiled base
  `PlanArtifact` and return the candidate artifact from `checking_compile` edits
  to avoid redundant full-song compiles during interactive editing.
- Optional `jit` cargo feature (off by default): a Cranelift renderer for
  instrument graphs that produces output bit-identical to the interpreter.
- **MaaC Studio (`studio/`):** a companion native Rust GUI (`maac-studio`, in
  its own workspace so the core `maac` crate stays free of GUI and audio-device
  dependencies) linking `maac` in-process with `iced` and `cpal`. Includes live
  playback with bar-snapped seeking and seamless looping, piano-roll / drum-hit
  / automation-curve / mixer & FX editing over `maac::editing` with undo/redo,
  live `.maac` code and diff views, an AI co-producer collaboration panel with
  review pins, audio telemetry and zero-stop A/B auditioning, external
  AUv2/CLAP/VST3 plugin hosting with floating macOS Cocoa UI windows and
  **Freeze → .maac**, and a pure-Rust SoundFont (`.sf2`) / SFZ (`.sfz`) sample
  instrument importer.

### Fixed

- `BundleEditContext` fx/extension bundle validation now honors the caller's
  configured `PlanLimits` instead of falling back to default limits.
- `Playback::read` freed the buffer of every chunk it finished, on the
  reader's (audio) thread. The buffers now go back to the producer for reuse,
  so a steady-state read neither frees nor allocates memory.
- `BackgroundSession::update` counted a plan after releasing the lock that held
  it, so a playback that took the plan in that instant could name it as the
  previous plan. The plan and its count now go in together.
- A preview (`render --preroll-frames` and `analyze --window --preroll`) no
  longer fails with a note-off or join error when it starts on the frame a
  note ends or a joined note begins, which includes most bar lines, and a note
  it restarts continues its pitch, gain, timbre and pressure curves instead of
  replaying them from the start.

### Changed

- Rendering uses several threads: instruments whose next blocks start together
  render them side by side. The output is the same bit for bit on any number of threads. An
  engine uses up to four threads (the machine's cores, at most four);
  `DspEngine::set_render_threads` or `MAAC_RENDER_THREADS` set the number, and 1
  renders on the calling thread alone. After an edit behind the playhead the
  exact sound returns sooner on a four-core run (Homeward: about 7 s instead
  of 19 s on one thread; Afterlight: 16-20 s against 18 s, little gained but
  nothing lost, no underruns). A batch of blocks goes to other
  threads only when the work besides the costliest instrument's is worth the
  hand-over (`MAAC_PARALLEL_MIN_NANOS`, 100 000 ns).
- `export::FrameRange` has a new public field `preroll_frames`; construct it
  with `FrameRange::new`. A render result with a preroll adds `approximate` and
  `render_start_frame`.
- `Cargo.toml` excludes `studio/` from the published `maac` crate on crates.io.
- Semantic analysis now models pitch forms once (`src/semantic/pitch.rs`) and
  lowers directly in the compiler and editor, with no change to accepted syntax
  or rendered output.
- Development resumed on 2026-11-19; removed the unmaintained notice from the
  README and `Cargo.toml`.

## [0.6.2] — 2026-11-18

MaaC is no longer maintained. This last release has no new features. After a
comparison with Csound, the maintainer concluded that Csound already covers
this ground well and stopped development; the repository is archived after
this release and stays available under Apache-2.0.

### Changed

- The description on crates.io and the README say that the project is
  unmaintained.
- The `E_CAPABILITY` message for the native production processors now says
  what to add: `hint: add requires = ["maac.production/1"]; to the project`.
  Thanks to hffgzktbcc-blip for this fix, the project's first outside
  contribution (#61).
- The AI producer guide now says three things an AI model got stuck on in a
  trial: `maac build`, `compile` and `render` keep an existing output unless
  `--force` is given; a `vary` with `timing` can move a note at the start of
  the score before it and fail `maac check` with `E_INTERVAL`, for most seeds
  on a chord, so use `vary` without `timing` there; and a line of single notes
  on the std/studio `electric_guitar` measured 6 to 12 LU under the level
  scale's reference, so a lead needs a higher `level`.
- The guide also says that `fx.eq/1`, `fx.compressor/1`, `fx.reverb/1` and
  `fx.limiter/1` need `requires = ["maac.production/1"];` in the project, and
  shows how to write one source alone to a WAV with a `stem` target in a
  delivery.

## [0.6.1] — 2026-11-16

A small release after the first public smoke test of the 0.6.0 binaries.
`maac` is also published on crates.io from this version.

### Changed

- The crate on crates.io leaves out the five song renders in
  `docs/assets/audio/`, which are 15 MB of the package and put it over the
  upload limit. They stay in the repository, and the README links to them
  there.
- The README says the Linux binaries need glibc 2.35 or newer, and that the
  same source renders to the same bytes on the same machine and build, not
  across platforms; the audio matches to within floating-point rounding.

### Fixed

- An error from `build`, `render` or another export now prints its code, and
  the path of an existing output, once. `maac build` onto an existing file
  said `E_OUTPUT_EXISTS: E_OUTPUT_EXISTS: destination already exists:
  hello.wav at hello.wav`; it now says `E_OUTPUT_EXISTS: destination already
  exists at hello.wav`. In `--json` output the `message` field no longer
  starts with the code, and for an existing output no longer holds the path,
  which stays in `path`.

## [0.6.0] — 2026-11-15

The sixth experimental release. Effects can feed back, and desk moves
travel with the music: a cycle in an effect's graph may close through a
`synth.delay/1`, so a tape echo that wears and runs away is one effect; a
parameter takes several automations; and an `automation` written in a
`place` follows the placement and its events. "Low Tide", a roots dub from
the T9 trial, joins the examples. An edit now refuses what only a compile
refused before, and an edit context can also check that the final document
compiles (`maac patch --check-compile`). Two renderer crashes are fixed, in
`synth.bow/1` and `synth.pluck/1`. The execution hash of a document that
wrote one of four defaults out changes once, to the hash of the same
document without it. The Rust version is now pinned.

### Added

- Feedback inside effects
  ([effect loops proposal](docs/design/effect-loops-proposal.md), T9's F70).
  A cycle in an effect's graph may close through a `synth.delay/1`'s `in`,
  since a line's output in a frame was written in earlier frames. Each
  repeat of an echo can then pass through a drive and filters again, and a
  loop gain above 1 runs away until the drive holds it. A tape echo that
  wears and runs away is now one effect, which a library can export. Any
  other cycle is still `E_ALGEBRAIC_LOOP`, and the message now names the
  cycle's nodes. `synth.width/1` accepts a width from −4 to 4: a negative
  width mirrors the sides, so −1 swaps left and right. A graph without a
  cycle renders the same samples; a renderer from before this change
  refuses a plan with a loop or a negative width.
- Desk moves that travel with the music
  ([desk moves proposal](docs/design/desk-moves-proposal.md), T9's F68).
  A parameter can have several automations, as long as they do not overlap
  in time, so one curve can serve every drop-out of the same length. An
  `automation` can be written in a `place`, timed from the placement's `at`
  or, with `event`, from the final score onset of one of its events, with
  an optional `at` offset that may be negative. A throw into an echo is
  then written once, with the hit it throws, and follows the placement, its
  groove and its overrides. An overlap is `E_AUTOMATION_WRITER` at the
  later automation, and an `event` that names no event is
  `E_INSTANCE_TARGET`. Edits that rename the event's leaf rewrite the
  `event`, and `materialize-instance` carries it to the copied event. A
  document with one automation per parameter compiles to the same plan
  and renders the same samples; a renderer from before this change refuses
  a plan with several lanes on one parameter.
- "Low Tide" ([`examples/dub/dub.maac`](examples/dub/dub.maac)), a roots dub
  from the [T9 production trial](docs/reports/ai-production-trial-t9.md), the
  first trial on 0.5.0's effects. The desk plays the dub. A sweep runs on the
  drum bus. The tape echo's time is written in beats and changes in beats.
  Its returns swing across the stereo field. A feedback loop darkens each
  repeat and runs away. Version 4 writes its 27 throws in the placements of
  the hits they throw and renders sample for sample as version 3, whose
  throws and drop-outs were points counted by hand in one curve per
  parameter. Version 5 makes the tape echo one effect with the loop inside
  it, where version 4 ran the loop through the project graph with one extra
  frame on each pass.
- `BundleEditContext::checking_compile(limits)`: an edit context that also
  refuses an edit whose final document does not compile under `limits`, with
  the compile's first error. It is for the failures that show only once a
  performance is expanded, such as an onset moved out of the score, two
  automations that overlap or a resource limit. An edit then costs about what
  a compile does. `maac patch --check-compile [--profile default|song]` asks
  for it from the CLI, and writes nothing when it refuses. See
  [the editing kernel](docs/editing-kernel.md#checking-that-the-candidate-compiles).

### Changed

- An edit is refused where only a compile was before, with the compile's
  code and message at the same object and field, in both edit contexts: a
  chord that does not play at an occurrence (§8.2); a use or a placement
  whose repetitions overrun what holds it; an `order` that is not an integer
  or does not fit 32 bits; an override `set` field that the event it names
  does not take; a placement of notes on a track without a `target`; and a
  placement whose destination does not play what it sends, such as notes on
  a kit, a hit with a key the kit lacks, a pressure expression on a voice
  without `synth.pressure/1` or a `slur` on a voice that plays no connected
  notes. A compile reports each of these at its object, and all of them at
  once. Some messages changed with this: a refused `set` field reads
  ``override.set cannot replace `key` of a note``, and a destination's
  refusal names the placement and the node.
- Diagnostics for a wrong `config` on a `synth.*/1` node are worded and
  placed the same way for every processor. A key the processor does not
  have is reported at that key, with the keys it has; before, most
  processors reported it at the node, and `synth.modal/1` and
  `synth.sample/1` left their optional keys out of the list. A required
  key that is missing is named: `synth.svf/1` without a `mode` now says
  `requires config.mode`. A `synth.delay/1` without a `max` is
  `E_UNKNOWN_FIELD`, as every other missing key is; it was `E_RANGE`. No
  other code changes, and the same documents are accepted and refused. In
  a performance plan, a whole number of a node's config outside its range
  is `E_RANGE` with one wording, such as `players must be from 1 to 16`.
- A `groove`'s `ratio` and a `vary`'s `velocity` outside their ranges name
  the range: `groove.ratio must be from 1/2 through 3/4` and
  `vary.velocity must be from 0 to 1/2`, where each said only that the
  field was `outside its valid range`. The code, `E_RANGE`, and the place
  are the same.
- The Rust version is pinned in `rust-toolchain.toml`, at 1.100.0. The
  release binaries are built with it, and a build from source with rustup
  uses it; before, both used the newest stable Rust of the day.

### Fixed

- Writing one of four more defaults out no longer changes the execution
  hash: `delay = 0s` on a `groove`, `velocity = 0` or `timing = 0s` on a
  `vary`, and `after(id, 0q)` for `after(id)`. Each now hashes like leaving
  it out, as §20.2 promises. N(A) expands them like any other default, so an
  edit may expect them, and the execution hash leaves them out at their
  defaults. A document that left them out keeps its hash; only a document
  that wrote one of these defaults out gets a new one, the hash of the same
  document without it.
- A note or hit that a timing check rejects is named, as §23 requires (T9's
  F67). When a `vary`, an offset or a placement moved an event outside the
  score in a document with instruments, kits, audio or a tempo ramp, the
  error was reported at `events`, the plan's event list, with nothing to say
  which note or hit failed. It is now reported at the note or hit that
  produced the event. Each event timing message begins with the event's
  address, such as `drums_intro/0/h1`, which names the placement and the
  repetition.
- A `synth.bow/1` whose output moves a note-on, reset or note-off
  parameter, such as an envelope's `release`, no longer crashes the
  renderer. Those captures evaluated parameters in room for seven, and a
  bowed section has eleven.
- A `synth.pluck/1` with a `hardness` or `position` of its own, and no
  modulation at note-on, no longer crashes the renderer when its voice
  also holds a node with fewer than five parameters, such as a gain. The
  note-on read the string's `hardness` and `position` slots on every node
  of the voice before checking that it was a string. The fault dates from
  0.2.0.
- A performance plan whose `synth.svf/1` or `synth.drive/1` node has a
  channel count other than 1 or 2 is refused at that node's `channels`
  with `E_RANGE`; before, only the connection check caught it, as
  `E_PORT_TYPE`. The same check now names the `channels` field for
  `synth.gain/1`, `synth.onepole/1`, `synth.highpass/1`, `synth.mix/1` and
  `synth.bow/1`. A `synth.delay/1` in a voice graph is refused by every
  graph check, not only an instrument's.

## [0.5.0] — 2026-11-05

The fifth experimental release. Effects move outside instruments: an
`effect` declaration processes the audio at a node's input behind named
controls; `synth.balance/1` and `synth.width/1` lean, narrow or widen a
stereo part; and `synth.delay/1` counts its length in seconds or in beats
of score time, so an echo stays on the beat through tempo changes. "Rain on
the Eaves", a gayageum sanjo from the T8 trial, joins the examples. One
semantic normalization now serves both editing and the execution hash:
`execution_identity` takes only the document, and the execution hash of a
document whose instruments use `synth.adsr/1`, `synth.drive/1`,
`synth.pluck/1`, `synth.modal/1` or `synth.bow/1` changes once, with no
change to the sound.

### Added

- Effects ([effects](docs/instruments.md#effects)): an `effect` declaration
  holds one graph under an instrument's shared-graph rules that processes the
  audio summed at its node's `in`, behind named controls. A node places it
  with `effect = &id`; presets, automation and modulation of its controls
  work as an instrument's, and libraries export it like an instrument. A
  drive on a bus, a filter that a score-clock LFO moves, or a mono part
  panned into stereo is now one node. Part 1 of the
  [effects proposal](docs/design/effects-proposal.md).

- `synth.balance/1` and `synth.width/1`
  ([stereo balance and width](docs/instruments.md#stereo-balance-and-width)):
  a stereo part can lean to one side, or be narrowed or widened, and a
  score-clock LFO can move it, which `core.pan/1` could not do for a stereo
  source. Part 2 of the effects proposal.

- `synth.delay/1` ([delay line](docs/instruments.md#delay-line)), in effects:
  a delay whose length is a parameter, counted in seconds or, with
  `clock = score`, in quarter notes of score time, so an echo lands on the
  beat through tempo ramps. An LFO on its length makes a chorus or a
  flanger; feedback and damping work inside the node. Part 3 of the effects
  proposal; it closes T5's F32, a dotted-eighth echo computed by hand in
  frames.

- "Rain on the Eaves" ([`examples/sanjo/sanjo.maac`](examples/sanjo/sanjo.maac)),
  a gayageum sanjo with janggu from the
  [T8 production trial](docs/reports/ai-production-trial-t8.md), written
  directly in MaaC with no language change: four jangdan in three meters
  that quicken through tempo ramps, and the left hand's trembling and
  bending as shared `vibrato` and curve declarations.

### Changed

- One semantic normalization, `maac::normalization`, computes N(A) (§20.2)
  for both edit preconditions and the execution hash. It replaces two
  hand-written normalizers that had drifted apart, and it needs no compiled
  plan. `production_identity::execution_identity` therefore takes only the
  document, `execution_identity(&document)`, and
  `bundle_execution_identity(&bundle)` gives a bundle composition's, with
  the libraries and assets the bundle resolves.

- N(A) now expands every parameter a graph node's descriptor defines, and the
  config defaults of `synth.modal/1` and `synth.bow/1`. The execution hash of
  a document whose instruments use `synth.adsr/1`, `synth.drive/1`,
  `synth.pluck/1`, `synth.modal/1` or `synth.bow/1` without writing those
  defaults changes once: recompiling it gives a new
  `production.execution_identity`. No sound changes.

### Fixed

- Writing a default out no longer changes the execution hash: `slur = false`
  or `slide = 0s` on a note, `connected = false` on a voice,
  `per_note = false` on `synth.noise/1`, or a node parameter at its default
  such as `q = 707/1000` on `synth.svf/1`, now hashes like leaving it out.
  N(A) expands these like any other default, so an edit may expect them. The
  execution hash leaves out `slur`, `slide`, `connected`, `per_note` and
  `synth.adsr/1`'s `on_join` at their defaults, because the language gained
  them after the hash was defined (§20.2). §8.3 now says that only a true
  `slur` or a nonzero `slide` on a note that joins nothing is `E_INTERVAL`.

- An edit whose precondition names a node built from `synth.delay/1`,
  `synth.balance/1`, `synth.width/1` or `synth.random/1` no longer fails with
  `E_CAPABILITY`.

## [0.4.0] — 2026-11-02

The fourth experimental release. It brings the answers of four production
trials into the language: a vibrato that a pitch expression names,
harmonies and picked chord members, so that a progression is written once;
bowed strings that play connected notes, with a built-in orchestra; and,
from the jazz trial, phrases, notes in succession, a groove's delay, seeded
variation, per-note values in instruments and connected notes on any
instrument, so that a saxophone line can be written by hand. "Afterlight",
"Homeward" and "After the Rain" join the examples. The `song` profile
allows 100 billion work units, and analysis reports move from profile
`maac.analyze.default/7` to `default/10`.

### Added

- "After the Rain" ([`examples/rain/rain.maac`](examples/rain/rain.maac)),
  a medium swing for tenor saxophone, piano, double bass and drums from the
  [T7 production trial](docs/reports/ai-production-trial-t7.md). Version 5
  writes the saxophone directly in MaaC with phrases, `after`, a groove's
  `delay`, a `vary` and a connected voice that slurs; blind, it could not be
  told from the script-written version 4, and its slurs sounded "a bit more
  dynamic".

- Connected notes on any instrument
  ([connected notes](docs/instruments.md#connected-notes)): a voice that
  declares `connected = true` continues its voice into a note that touches
  the one before it. A note without `slur` restarts the envelopes whose
  `config.on_join` is `restart`, from their present level, and `slide`
  moves the pitch in cents. A saxophone can now slur, and tongue without a
  gap. Bowed sections and every other instrument play as before. Part 2B of
  the [phrases, variation and lines proposal](docs/design/performance-proposal.md).

- `synth.random/1`, a voice-only source of one value per note in −1…1,
  drawn from its `seed` and the note's address, and `per_note` for
  `synth.noise/1`, which starts each note's noise from its address
  ([note sources](docs/instruments.md#note-sources)). An instrument can now
  vary from note to note by itself: T7's tongue played the same burst on all
  457 notes. Plans of existing noise nodes do not change. Part 1C of the
  [phrases, variation and lines proposal](docs/design/performance-proposal.md).

- Variation ([§9.4](MaaC-1-Specification.md#94-variation)): a `vary` with a
  `seed`, a `velocity` amount up to 1/2 and a `timing` amount up to 50 ms,
  that a placement names. Each note, chord member and hit moves by an exact
  draw from the seed and its address, so each repetition plays a little
  differently, notes that touch still touch, and nothing else changes when
  an event is added. The compiler lowers it to final velocities and offsets.
  §9 now says that such variation is declared, not left to tools. Part 1B of
  the [phrases, variation and lines proposal](docs/design/performance-proposal.md).

- Notes in succession ([§9](MaaC-1-Specification.md#9-finite-patterns-and-composition)):
  a note or chord may write `at = after(id)` or `at = after(id, rest)` to
  start where another of its pattern ends, after a rest, so a line is
  written without adding up positions. Each note keeps its identity.
  Editing reports the notes that follow an edited one. Part 2A of the
  [phrases, variation and lines proposal](docs/design/performance-proposal.md).

- A groove's `delay` ([§9.2](MaaC-1-Specification.md#92-grooves)), from
  −50 ms to 50 ms: every event the groove moves sits that much behind the
  beat, or ahead of it, as if each `onset_offset` and `release_offset` were
  larger. One line lays a part back. Part 2C of the proposal.

- Phrases ([§9.3](MaaC-1-Specification.md#93-phrases)): a `phrase` in a
  pattern spans part of it, and its score-clock curves shape the events
  under it. `dynamics` multiplies their velocities, and `pressure` and
  `timbre` give its notes one continuous breath and colour, each note
  reading its own slice. A note's own expression takes precedence, phrases
  nest and repeat with their pattern, and the compiler lowers them to each
  note's values, so plans do not change. T7's saxophone needed 457 named
  curves for what its 51 phrases say. Part 1A of the
  [phrases, variation and lines proposal](docs/design/performance-proposal.md).

- `synth.bow/1`, a section of bowed strings: up to 16 players, each a
  bowed waveguide string with its own vibrato, tuning and timing, and a
  violin, viola, cello or bass body of about 50 resonances
  ([Bowed strings](docs/instruments.md#bowed-strings)). `dynamics` sets how
  fast and how hard the bow moves together, so a louder note changes its
  bow rather than a gain. It plays in tune from A0 to B6. Each player costs 33 units of
  work per sample with its body. See the
  [bowed strings proposal](docs/design/bowed-strings-proposal.md).

- `std/orchestra/1.0.0`, a built-in library of `violins` (eight players),
  `violas` (three to a line), `cellos` (five), `basses` (three) and a
  `concert_harp` ([orchestra instruments](docs/orchestra-instruments.md)).
  The strings are `synth.bow/1` sections that play connected lines;
  velocity sets 3/5 of the bow's `dynamics` and pressure 2/5. The harp is
  the T6 trial's accepted modal harp. Each export's reference phrase at
  velocity 0.7 measures −20 LUFS.

- "Homeward" ([`examples/homeward/homeward.maac`](examples/homeward/homeward.maac)),
  an orchestral film cue from the
  [T6 production trial](docs/reports/ai-production-trial-t6.md). Its strings
  and harp are `std/orchestra/1.0.0`'s, with the violins' theme bowed in
  connected lines; its brass, flute and percussion are built in the song.
  In listening rounds the owner heard the prototype's bow change as the
  sound being muted at every separate bow, and the bowed violins, at the
  loudness of the saws they replaced, as background; both were fixed.

- `maac analyze` profile `maac.analyze.default/10`: a connected note with a
  `slide` has its pitch estimated after the slide, from `0.42 × slide +
  60 ms` after its onset, so a section still landing on a slurred note is
  not read as off pitch. In "Homeward" version 2 a violin note read +130
  cents under `default/9`. See [the profile](docs/analyze.md#profile-maacanalyzedefault10-2026-10-21).

- Connected notes ([§8.3](MaaC-1-Specification.md#83-connected-notes)). On
  an instrument with a `synth.bow/1` section, a note that starts where the
  note before it on the track ends, with the same chord member index,
  continues that note's voice instead of starting one, so a line is played
  on one string with one bow. A rest lifts the bow. `slur = true` keeps a
  note in the same bow, and `slide = 120ms` slides into it; on a note that
  joins nothing they are `E_INTERVAL`, and on any other instrument
  `E_CAPABILITY`. A bow change starts 20 ms before the beat and a slide
  into one finishes on the old bow, so the section reads its line half a
  second ahead. The plan records each join, and MIDI export reports it as
  `midi.connected_note`. Every bow change speaks about 5 ms before the
  beat. The bow reverses in 20 ms without stopping: the prototype's change,
  which held the bow still on the string for 30 ms, left a hole at every
  separate bow that the owner heard as the sound being muted.

- A pitch expression can name a `vibrato`
  ([§8.1](MaaC-1-Specification.md#81-per-note-expression)), such as
  `vibrato guitar { rate = 11/2Hz; depth = 38ct; delay = 300ms; rise = 450ms; shape = up; }`.
  `rate` and `depth` set its speed and swing, `delay` when it starts, and
  `rise` how long it takes to reach full depth. `shape` is `up`, `down`,
  `centered` (the default), or a `normalized` curve that draws one cycle:
  a square cycle with `depth = 200ct` is a whole-step trill. A vibrato can
  follow a seconds-clock bend in the same expression, once the bend has
  ended. It compiles to the note's pitch curve, up to the end of its gate,
  so the plan format is unchanged. T4's guitar vibrato and bends shrink from
  12 lines and 180 values to 5 lines and 15. "Lantern Street" now uses it:
  in a blind comparison the owner could barely tell it from the approved
  master, and the README's audio is the new master. See the
  [vibrato proposal](docs/design/vibrato-proposal.md).

- A use or placement can supply a `harmony`, a timeline of chord names such
  as `harmony verse_chords { length = 32q; chords = [(0q, "D"), (4q, "A")]; }`,
  with a part's `voicings`, its voicing for each name
  ([§8.2](MaaC-1-Specification.md#82-chords)). A chord without pitches below
  it plays the part's voicing for the chord sounding at its position, so
  every part reads one progression, and a bass follows with root-and-octave
  voicings. Names are labels, never parsed. It lowers to the same chord
  members, so the plan format is unchanged. "Lantern Street" now writes its
  progression once: its chord parts shrink from 226 to 132 lines, and its
  18 hand-worked bass transpositions go. See the
  [harmony proposal](docs/design/harmony-proposal.md).

- A chord can play chosen members of its pitches by position with `pick`
  ([§8.2](MaaC-1-Specification.md#82-chords)): `pick = 3` plays the third
  pitch, and `pick = [1, 3]` the first and third. Positions count from 1 and
  strictly increase; one beyond the voicing is `E_RANGE`, naming the chord
  and the use or placement that supplied the voicing. Picking from a
  supplied voicing or a harmony lets one arpeggio pattern follow every
  chord. Picked chords lower to ordinary members, so the plan format is
  unchanged. "Afterlight"'s arpeggio, four patterns that restated the
  progression, is now one cell of eight picked chords placed with the
  harmony (46 lines to 15), with the same notes. See the
  [chord pick proposal](docs/design/chord-pick-proposal.md).

- "Afterlight" ([`examples/afterlight/afterlight.maac`](examples/afterlight/afterlight.maac)),
  a 126 bpm progressive-house track from the
  [T5 production trial](docs/reports/ai-production-trial-t5.md). Its kick,
  supersaw, bass, pluck and riser are defined in the song from MaaC's
  synthesis nodes, and the kick pumps the rest of the mix through a keyed
  compressor. The trial asked whether gliding lines need legato: in a
  listening round, a glide that retriggers each note was preferred to a
  legato one, so they do not. It ranks what to build next: room for
  full-length tracks under the song profile, picking chord members so an
  arpeggio follows the harmony, and measuring whether a pump is heard. The
  [AI producer guide](docs/ai-producer-guide.md) adds electronic sound
  design, glides, rolls, pumping and tempo-synced delay, and the
  [README](README.md) links the approved master.

- `std/studio/1.2.0`, whose hats hiss as cymbals do (F35). The 1.1.0 hats
  are six square waves and nothing else, and the 800 Hz square's harmonics
  ring at a pitch: the owner heard "Afterlight"'s open hat as "a triangle,
  not cymbals". 1.2.0 bends the squares through a drive and adds noise, at
  the same loudness; every other export renders bit-identically to 1.1.0.
  "Afterlight" and the README's hello example import it. "Lantern Street"
  and "Morning Ferry" keep 1.1.0 and their approved masters. See the
  [studio delivery report](docs/reports/studio-delivery.md#stdstudio120).

### Changed

- The `song` execution profile allows 100 billion work units, up from 10
  billion (F34). Every production-trial song needed a third to nine tenths
  of the old ceiling, so a three-minute pop song or a five-minute dance mix
  could not be built; a five-minute version of "Afterlight" now builds in
  about two minutes of CPU. The default profile stays at 500 million, and
  when it refuses a plan that `song` would allow, the CLI adds
  `hint: --profile song allows up to 100000000000 units` (in `--json`, a
  `hint` field). See the
  [song budget proposal](docs/design/song-budget-proposal.md).

- `maac analyze` reports how far each source's level dips over the beat
  (F33). `beat_dip_db` folds the level above 300 Hz onto the quarter note,
  per section, and measures its quietest part under its upper quartile, so
  drum hits do not count as a dip. A new `pump_unheard` warning names a
  compressor keyed through its `sidechain` that takes 3 dB or more from a
  section whose output dips under 8 dB. In the T5 trial the owner heard no
  pump in drops that dip about 5 dB and liked one at 12; the trials' songs
  without a pump dip at most 5.6 dB. On "Afterlight" with the lead after
  the pump, as in its first version, both drops are reported. The profile is now
  `maac.analyze.default/9`; see the
  [beat dip proposal](docs/design/beat-dip-proposal.md).

- `maac analyze` checks the pitch of notes with a pitch expression (F29).
  It compares each with its expressed pitch, the written pitch moved by the
  expression's mean over the estimate, and skips one whose expression moves
  more than 50 cents there. On "Lantern Street" the melody's bent and held
  notes are now checked: 149 of 178 notes are pitched, against 115. The
  profile is now `maac.analyze.default/8`; see
  [analyze.md](docs/analyze.md#profile-maacanalyzedefault8-2026-10-14).

- "Lantern Street" ([`examples/lantern/lantern.maac`](examples/lantern/lantern.maac)),
  a 100 bpm pop song with piano, strummed acoustic guitar and an
  electric-guitar melody, from the
  [T4 production trial](docs/reports/ai-production-trial-t4.md). Its acoustic
  guitar is defined in the song, with a pick that brightens with velocity, a
  pick position and body resonances. Its melody bends and adds vibrato note by
  note through pitch curves. The trial ranks what to build next: a simpler
  way to write guitar vibrato and bends, then chord progressions written once
  for every part. Better built-in instruments are out of scope: the libraries
  are a baseline, like a language's standard library. The
  [AI producer guide](docs/ai-producer-guide.md) adds two pitfalls, and the
  [README](README.md) links the approved master.

## [0.3.0] — 2026-10-14

The third experimental release. It adds strummed chords and named voicings
to the language; a lead part and gain reduction per section in
`maac analyze`, whose sections now keep to their own frames and whose pitch
check now covers legato notes; and the owner's verdict, by ear, on every
built-in instrument. Analysis reports move from profile
`maac.analyze.default/4` to `default/7`.

### Added

- A chord leaf can be strummed (spec §8.2): `strum = down` or `up` strikes its
  members in list order or in reverse, `stagger` (default 8 ms) apart, and
  `tilt` changes the velocity linearly from the first string struck to the
  last. A top-level `voicing` names a pitch list, such as a chord shape, that
  chords play with `voicing = &g` instead of `pitches`; `top = n` or
  `bottom = n` keeps the upper or lower `n` strings. A `use` or `place` can
  supply a voicing with `voicing = &d`; a chord with neither `pitches` nor
  `voicing` plays the nearest one, so one strum rhythm serves every chord.
  All of these lower to the notes a written-out chord would list, so the plan
  format is unchanged. T3's draft-4 strums shrink from 35 lines and 388 values
  to 15 lines and 79. See the
  [strum and voicing proposal](docs/design/strum-voicing-proposal.md).
- `maac analyze` reports what each `fx.compressor/1` and `fx.limiter/1` takes:
  a `dynamics` object per section with `reduction_db`, the loudness it takes
  leaving out makeup and drive, and `max_reduction_db`. A top-level
  `master_chain` lists the processors between the last mix point and the
  output. No finding comes with it: in a listening round, a chorus that kept
  none of its lift still sounded fine. The profile is now
  `maac.analyze.default/6`; without a compressor or limiter, reports are
  unchanged. See the
  [gain reduction proposal](docs/design/gain-reduction-proposal.md).
- `maac analyze --lead NODE:PORT` names a part meant to lead. Each of its
  notes gets a margin: its level over the rest of its mix point, in the band
  where it is strongest. A new `lead_under` warning fires when a section's
  median lead note sits 8.5 dB or more under; the owner set that limit in a
  listening round. The profile is now `maac.analyze.default/5`; without
  `--lead`, reports are unchanged. See the
  [lead part proposal](docs/design/lead-part-proposal.md).

### Changed

- The owner approved the `std/studio/1.0.0` exports and the
  `std/acoustic/1.0.0` guitars by ear, in a
  [listening round](docs/reports/showcase-listening.md) of one file per
  instrument from [`scripts/listening_round.py`](scripts/listening_round.py).
  Every std/studio and std/acoustic instrument is now approved. A second
  round, with `--set basic`, approved 20 of the 24 `std/basic/1.1.0`
  instruments. The nylon, steel and muted guitars sound like a bass, and
  `finger_bass` has no pluck. std/basic is frozen and unchanged, so use the
  std/acoustic guitars and the std/studio `bass` for those parts.
- The documentation is split: guides and references stay in `docs/`, indexed
  by [`docs/README.md`](docs/README.md); proposals, decisions and the roadmap
  move to `docs/design/`, and reports, evidence and the AI production trials
  to `docs/reports/`.
- `sha2` 0.11, with digests written by `maac::bundle::lower_hex`; every hash,
  manifest and file name is unchanged.
- The repository has a code of conduct, issue forms for bugs, features and
  instrument sounds, and a pull request template. Dependabot proposes Cargo,
  GitHub Actions and Python checker updates weekly, and its alerts and
  security updates are on; `clap` 4.6.7 and `libc` 0.2.190 came through it.
- A duplicate top-level ID now names the earlier object and its line, such as
  "this node and the import on line 5 share it", and says that imports share
  the one ID namespace (F23).

### Fixed

- `maac analyze` sections no longer take in the start of the next section
  (F24). Values that add up frames, such as peaks, the spectrum and band
  shares, use each section's exact frames; loudness uses the 100 ms blocks
  wholly inside it. A part resting until the verse no longer reads as
  sounding in the intro, or draws `band_dominance` there.
- `maac analyze` checks the pitch of legato notes over the previous note's
  release (F25). The estimate first cancels the pitches still ringing on the
  node; T3's nylon melody went from 68 to all 132 notes checked. The profile
  is now `maac.analyze.default/7`.
- Resetting a `DspEngine` now resets each `fx.limiter/1` as well. Before, a
  second render on the same engine started with the end of the first one
  still in the limiter's lookahead delay, along with its gain. The CLI builds
  a new engine for each render, so its output was not affected.

## [0.2.0] — 2026-10-12

The second experimental release. It adds an electric guitar and an acoustic
piano in `std/studio/1.1.0`, built on new string, drive and resonator
processors; score–audio checks and a noise floor in `maac analyze`; built-in
extension schemas; and prebuilt binaries for macOS on Apple silicon and Linux
on x86_64 and arm64.

### Added

- **Prebuilt binaries.** Each GitHub release carries `maac` for macOS on
  Apple silicon and Linux on x86_64 and arm64, with SHA-256 checksums, built
  by `.github/workflows/release.yml` from the release tag. CI also runs
  Clippy, the tests and the release build on Linux. Windows and Intel Macs
  are untested; build from source there.

- `std/studio/1.1.0` adds `electric_guitar` and `piano`; every 1.0.0 export
  is unchanged and renders bit-identically. The guitar is a plucked string
  with a pick and a pickup into one shared amp whose `drive` holds its
  loudness from clean to lead; the piano is a felt hammer striking two
  `synth.modal/1` banks with a soundboard thump. Both were approved by the
  owner in listening rounds and are calibrated to −20 LUFS at velocity 0.7.
  See the [guide](docs/studio-instruments.md) and the
  [delivery report](docs/reports/studio-delivery.md#stdstudio110). This closes the
  [electric guitar and piano proposal](docs/design/electric-guitar-piano-proposal.md).

- `synth.modal/1`, a voice-only bank of up to 64 decaying resonators at
  stretched harmonics, `n f √(1 + B n²)`, with up to three detuned copies of
  each. An input pulse strikes it; `decay`, `damping`, `position` and
  `detune` shape the ring, and pitch expression bends the whole bank. Modes
  at or above 20 kHz drop out. It is charged one work unit per sample for
  every four resonators. It is the piano's engine, and suits bells, mallets
  and struck drums. See [Modal bank](docs/instruments.md#modal-bank).

- `synth.pluck/1` gains `hardness` (pick brightness, captured at note-on),
  `position` (pluck point, captured at note-on) and `pickup` (pickup point).
  A softer pick darkens the excitation without lowering its level; a pluck or
  pickup point removes the harmonics at its nodes, at 1/5 the 5th, 10th and
  15th. Velocity can modulate `hardness`. `synth.drive/1` gains `reference`,
  which keeps a signal's peaks at the same level as `drive` changes (F22 of
  the [T3 trial](docs/reports/ai-production-trial-t3.md)). All four default to the
  previous sound bit for bit. See the
  [proposal](docs/design/electric-guitar-piano-proposal.md#results-part-1).

- `maac analyze` compares the score with the audio. Each note or hit is
  measured on its target: `silent_note` when it makes no sound, `buried_note`
  when its part holds −20 dB or less of its strongest band at its mix point,
  and `pitch_mismatch` when a lone, clearly pitched note sounds more than 50
  cents from its written pitch (±1200 for an octave). Findings are grouped per
  part and section and name the worst note in a new `event` field. Every
  source that receives events gets a `notes` summary, and `--notes` lists each
  note. Inharmonic sounds such as bells and toms read `unpitched` and are not
  checked, and sub-octave layers read at the written pitch. Every example gives
  no silent or mistuned note. The profile is now `maac.analyze.default/4`. See
  the [proposal](docs/design/perception-gaps-proposal.md#results-part-b) and
  [analyze.md](docs/analyze.md#profile-maacanalyzedefault4-2026-10-11).

- `maac analyze` measures the noise floor (finding F13 of the
  [production trial](docs/reports/ai-production-trial.md)). Every source and section
  reports `floor_lufs`, the loudness of its quietest blocks; `block_range_lu`,
  how steady it is; and `floor_bands_db`, the spectrum of the floor. The new
  `exposed_noise` warning names a steady stem that no note plays when it fills
  a band at its mix point in the quietest passages and can be heard at the
  output. The trial's vinyl hiss, restored in "Late Window", fires in every
  region; the released mix and every other example fire nothing. The profile
  is now `maac.analyze.default/3`; the report schema is unchanged. See the
  [proposal](docs/design/perception-gaps-proposal.md) and
  [analyze.md](docs/analyze.md#profile-maacanalyzedefault3-2026-10-11).

- **Built-in extension schemas** (finding F11 of the
  [production trial](docs/reports/ai-production-trial.md)). A descriptor asset can
  name the schema that the host embeds instead of a copied, hash-pinned file:
  `asset schema { kind = descriptor; builtin = "maac.production/1"; }`. This
  works for `maac.production/1`, `maac.takes/1` and `maac.takes/2`. Both forms
  record the same schema hash and render identically; the copied form stays
  valid. The resolved identity is `@builtin/schema/<namespace>.json`, which
  archives list under `builtins`. See [§14.1](MaaC-1-Specification.md#141-immutable-assets)
  and the [proposal](docs/design/delivery-schema-proposal.md).

- "Morning Ferry" ([`examples/ferry/ferry.maac`](examples/ferry/ferry.maac)),
  a 72 bpm rock ballad with an inline overdriven electric guitar, from the
  [T3 production trial](docs/reports/ai-production-trial-t3.md). The trial ranks what
  to build next: an electric guitar and piano, a lead role in the analysis,
  and a strum shorthand. The [AI producer guide](docs/ai-producer-guide.md)
  now covers `transpose` on `use` and two more pitfalls.

### Changed

- The [README](README.md) is rewritten for newcomers: what MaaC is, demo
  audio and analysis images, a complete example score
  ([`examples/hello.maac`](examples/hello.maac)), install steps and a quick
  start. The previous feature catalogue is the
  [feature tour](docs/features.md).
- The repository's top level is tidier. The grammars, syntax-tree schema and
  smoke checker are in `spec/`, the JSON schemas in `schemas/`,
  `check_production.py` in `scripts/`, its fixtures in `conformance/`,
  `evening-window.maac` in `examples/` and the logo in `docs/assets/`.
  Commands that named these files at the top level use the new paths, and
  the production and take examples name their schemas under `schemas/`.

- "Morning Ferry" plays the std/studio/1.1.0 electric guitar, imported from
  the library; its master is unchanged. Its lead no longer needs a level automation
  beside the drive automation. The owner's verdict: the Game Boy quality is
  "definitely mostly gone". See the
  [proposal](docs/design/electric-guitar-piano-proposal.md#results-part-3).

- "Late Window" ([`examples/lofi/lofi.maac`](examples/lofi/lofi.maac)) and the
  [AI producer guide](docs/ai-producer-guide.md) use the built-in production
  schema; the example no longer carries a copy of `production.schema.json`.
  Its delivered WAV is byte-identical.

## [0.1.0] — 2026-10-08

The first public source release, experimental. It publishes the MaaC/1
language specification as a design draft and the Rust `maac` library and
command that implement its documented foundation subset. There are no binary
or rendered-audio release artifacts: build the executable from source.

### Added

- `maac analyze --window region:ID|bars:A-B` measures one section. It
  renders from the start but stops at the window's end, so the measured
  frames are exactly the full render's; `--preroll SECONDS` instead starts
  that many seconds before the window from reset state, for fast,
  approximate previews marked `"approximate": true`. Sections, findings,
  images and positions follow the window. In Rust, `RenderSpan` and
  `render_ports_artifact_span_with_limits` render a span of frames. See
  [windows](docs/analyze.md#windows-2026-10-07).
- "Late Window" ([`examples/lofi`](examples/lofi/)) plays `std/studio`, part 4
  and the end of the [instrument palette](docs/design/instrument-palette-proposal.md).
  Its electric piano, bass, kick and hats, snare and pad are std/studio
  instruments, and the notes are unchanged. Each part's loudness matches the
  previous master within 0.02 LU. The master measures −14.76 LUFS at
  −1.10 dBTP, against −14.73 LUFS before, and `maac deliver` passes. The
  render takes 45.6 s, 1.7 times the earlier 26.7 s and within the proposal's
  2× limit. The [AI producer guide](docs/ai-producer-guide.md) now starts
  from std/studio, and the [T2 report](docs/reports/ai-production-trial.md) marks F14
  addressed and F15 fixed within std/studio.
- `std/studio/1.0.0`, part 3 of the
  [instrument palette](docs/design/instrument-palette-proposal.md): an electric
  piano, a bass, a pad and an eight-piece `drums` kit built from the palette
  processors. Velocity changes each instrument's sound, not only its level:
  harder electric-piano notes bark through an asymmetric pickup drive,
  harder bass notes open the filter, and every drum gets brighter. Every
  default level is calibrated so a reference phrase at velocity 0.7 measures
  −20 LUFS (F15), and the kit keeps the std/basic/1.1.0 keys, gates and hat
  choke. The library is accepted on measurements only; no one has approved
  its sound by ear. See the [guide](docs/studio-instruments.md), the
  [delivery report](docs/reports/studio-delivery.md) and
  [`examples/studio`](examples/studio/). `scripts/studio_auditions.py`
  renders std/basic and std/studio on the same notes at matched loudness,
  and with `--calibrate` measures the reference phrases.
- A resonant filter and saturation, part 2 of the
  [instrument palette](docs/design/instrument-palette-proposal.md).
  `synth.svf/1` is a trapezoidal state-variable filter with low-pass,
  band-pass and high-pass modes, `q` from 1/10 to 40, and key tracking
  through `ratio`, stable when its cutoff moves every sample.
  `synth.drive/1` is `tanh` saturation with `drive`, an asymmetry `bias` and
  `level`, using first-order antiderivative anti-aliasing. Both work in voice
  and shared graphs. See the [resonant filter](docs/instruments.md#resonant-filter),
  [saturation](docs/instruments.md#saturation) and
  [`examples/resonant-drive.maac`](examples/resonant-drive.maac).
- Note sources and curved envelopes, part 1 of the
  [instrument palette](docs/design/instrument-palette-proposal.md).
  `synth.velocity/1` and `synth.key/1` are voice-only graph sources: the
  note's velocity, and its base frequency in octaves from C4, following
  per-note pitch. Through ordinary modulation, harder notes can be brighter
  and higher notes can decay sooner; amplitude still scales by velocity
  once. `synth.adsr/1` gains `curve` (default 0, up to 16), captured at
  note-on: a positive curve shapes decay and release as a normalized
  exponential that still ends at the same instants, so voices retire on the
  same frames. `curve = 0` and every existing graph render bit-identically.
  See [note sources](docs/instruments.md#note-sources) and
  [`examples/note-sources.maac`](examples/note-sources.maac).
- Kit instruments: an `instrument` with `piece` children plays other
  instruments by `hit` key. Each piece has a key, a physical gate, an
  optional pitch, voices and choke group, and kit controls expose piece
  controls. A kit renders exactly like its pieces as separate nodes playing
  notes with the same gates. `std/basic/1.1.0` adds the `drums` kit of its
  eight drums, with `<piece>_level`, `_pan` and `_brightness` controls and
  open and closed hats in one choke group. "Late Window" plays its kick and
  hats from it. See [kits](docs/instruments.md#kits).
- Grooves: `groove lazy { grid = 1/2q; ratio = 2/3; }` declares an exact,
  bar-aligned swing map, and a placement opts in with `groove = &lazy`.
  Authors write straight positions; note onsets and gate ends, hits and
  messages move, while overrides, inserts and audio leaves keep their
  positions. A bar the grid does not divide is `E_RANGE`. See
  [grooves](MaaC-1-Specification.md#92-grooves).
- `chord` pattern leaves: simultaneous notes with one onset and gate, written
  as `pitches = [A3, C4, E4, G4]`. Velocities and offsets take one value or a
  list with one entry per pitch, so strums are explicit. Members compile to
  ordinary notes, are addressed individually as `down.2`, and edits that would
  shift an overridden member are refused. "Late Window" now writes its chords
  this way: the same 629 events in 270 lines instead of 330. See
  [chords](MaaC-1-Specification.md#82-chords) and the
  [authoring density proposal](docs/design/authoring-density-proposal.md).
- A native true-peak limiter, `fx.limiter/1`, in the production extension. It
  drives its input by `gain` into a `ceiling` and looks ahead (1.5 ms by
  default, declared as technical latency) with the delivery analyzer's
  four-times true-peak interpolator. Output sample peaks never exceed the
  ceiling, and tests hold the true-peak overshoot under 0.1 dB. "Late Window"
  now masters with one limiter in place of two compressors and a calculated
  gain. See [the limiter contract](docs/production.md#6-limiter--fxlimiter1).
- An AI producer guide and the T2 trial report: an AI wrote, mixed, mastered
  and delivered "Late Window" ([`examples/lofi`](examples/lofi/)), a 75-second
  lo-fi track, and recorded each point of friction with a ranked list of what
  to build next. See [the guide](docs/ai-producer-guide.md) and
  [the trial](docs/reports/ai-production-trial.md).
- `maac analyze`, listening tools for AI producers. One render measures the
  project output and every source port that reaches it, per region or bar
  block: BS.1770-5 loudness, peaks with clipping positions, octave bands,
  stereo balance, correlation and mono loss, activity, and band shares. The
  report leads with findings from the `maac.analyze.default/1` profile, names
  sources and sections by their authored IDs, and can write spectrogram and
  piano-roll PNGs for a multimodal model. See [the tool notes](docs/analyze.md).
- Pitched sample instruments: library `sample` declarations and the voice-only
  `synth.sample/1` processor play recordings at their recorded rate from a
  12-TET root key, with forward sustain loops, overlapping key zones, velocity
  layers, and linear or equal-power key and velocity crossfades. Samples may be
  mono or stereo. They come from an embedded WAV, a core PCM file carried as a
  plan audio asset (inline or with `--disk-media`), or a composition audio
  asset shared with clips and kits. See [samples](docs/instruments.md#samples).
- Audio clips inside patterns: `audio` leaves in patterns and placement
  inserts repeat, nest and stretch with their pattern. A placement exposes an
  explicit `out` port, and overrides may delete an occurrence or change its
  timing, gain or fades. Each placement is one plan node however many
  occurrences it holds. See the [pattern audio contract](docs/pattern-audio.md).
- Arranged audio: top-level `audio` clips in `rate` mode (speed, reverse,
  musical or physical placement, gain, linear or equal-power fades) and
  tempo-aware `warp_rate`, plus `warp_preserve` through the core
  `core.stretch.ola/1` reference stretch. Plan versions 5 and 6 carry them. See
  the [audio clip](docs/audio-clips.md) and [warp](docs/warp-rate.md) contracts.
- Core control modulation: `modulate`, `core.lfo/1` and `core.constant/1`,
  with additive contributions, event-rate and reset-rate capture, and
  instrument graph modulation including ADSR, voice phase and shared-LFO reset
  capture. Plan version 7 carries controls. See the
  [modulation contract](docs/core-modulation.md).
- Core processors `core.fader/1` (decibel level), `core.matrix/1`,
  `core.delay/1` (explicit delays permit causal feedback) and the
  counter-derived reference `core.noise/1`. See [fader](docs/core-fader.md),
  [matrix](docs/core-matrix.md), [delay](docs/core-delay.md) and
  [noise](docs/core-noise.md).
- Message events resolve into retained transport events with exact protocol
  bytes, certified frames and §6.1 ordering. Hosts dispatch them through
  `PlanArtifact::performance_dispatches`; the built-in renderer has no
  raw-message adapter.
- Protocol 2 transactional editing through `maac::editing` and `maac patch`:
  source-preserving atomic edits with inverses, bounded edit impact, edits of
  local and built-in imports and library sources with atomic repinning, and
  diagnostics carrying original-source byte ranges. See the
  [editing kernel](docs/editing-kernel.md) and
  [editing diagnostics](docs/editing-diagnostics.md).
- `maac materialize-instance` copies a placement into independently editable
  patterns with a complete source-address mapping. See the
  [materialization contract](docs/materialize-instance.md).
- `maac query-events` and `PlanArtifact` score-window queries return complete
  events intersecting an exact half-open window. See
  [event queries](docs/windowed-event-query.md).
- Reusable musical declarations: pinned pattern, curve and tuning exports
  resolve in their declaring library, and `maac module` exports, validates and
  unpacks `maac.module-source/1` source modules. See
  [reusable declarations](docs/instruments.md#reusable-musical-declarations)
  and the [module artifact](docs/musical-module-artifact.md).
- Generic interchange: canonical generic Locked Render lock generation and
  verification, rendering a verified lock for built-in plans, and strict
  external processor descriptors with host-policy checks. See
  [generic interchange](docs/generic-interchange.md).
- MIDI 1.0 SMF export with explicit loss reports. See
  [loss reporting](docs/interchange-loss-report.md).
- `maac render` accepts reset-origin frame bounds for exact WAV excerpts that
  still execute the complete plan. See [range rendering](docs/render-range.md).
- Opt-in disk media: `check`, `build` and `patch` accept `--disk-media` to use
  hash-pinned native PCM up to 1 GiB through private snapshots. See the
  [disk-media contract](docs/disk-media.md).
- `maac import-wav` and `maac verify-import` import whole mono or stereo WAVs or
  frame crops (PCM16/24/32 and float32) into a relocatable project with
  provenance, optionally retaining the original file. See
  [WAV import](docs/media-import.md).
- Native composition archives: `maac archive create/patch/verify/unpack`
  capture exact source and media closures. Versions 2–12 add checkpoints,
  retained WAV imports, verified output and native-effect freezes with explicit
  reuse, journaled entry, library and shared-source edits, and retained native
  processor context. See the [archive contract](docs/editable-archive.md).
- Takes and comping through `maac.takes/1` and grouped microphone lanes through
  `maac.takes/2`. See [takes](docs/takes-and-comping.md) and
  [grouped takes](docs/grouped-takes.md).
- Language conformance evidence: the specification adds edit protocol 2 with
  authored revision identity, timing coordinates, tuning and processor input
  contracts, generic interchange, and bounded L1–L5 quantitative conformance
  corpora. The [evidence map](docs/reports/document-performance-evidence.md) records
  public tests, including a grammar-driven lexical corpus checked against
  `grammar.lark`, spec-derived structure and value-type inventories, the L1
  metadata-role fragment run through the execution projection, a §23
  diagnostic catalog and region vectors.
- A sampler, warp and stereo [feature showcase](examples/showcase/) with
  recorded informal [listening approvals](docs/reports/showcase-listening.md).

- Native hits and `core.kit/1` one-shot mono/stereo sample playback using existing
  syntax. Pinned raw float32 assets retain their original rate and exact bytes;
  version 4 plans embed them for standalone rendering and named deliveries.
  Additive opaque artifact APIs preserve existing public plan and processor
  types. See the [kit contract](docs/core-kit.md).

- Linear-in-score tempo ramps using existing MaaC/1 syntax, with certified
  scheduling, inverse-clock automation, standalone version 3 plans, and named
  deliveries. Additive versioned Rust APIs preserve the legacy plan types and
  step-only entry points. See the [tempo contract](docs/tempo-ramps.md).

- Per-note pressure for custom voice graphs declaring `synth.pressure/1`.
  Independent exact 0…1 curves use authored graph mappings and hold through
  release. Pitch, gain, timbre, and pressure can coexist on opted-in notes.
  Optional strict `pressure_expression` payloads preserve absent-field JSON
  and plan version 2; frozen libraries remain unchanged. See the
  [pressure guide](docs/pressure-expression.md) and standalone example.

- Per-note timbre for custom graphs declaring voice-only `synth.timbre/1`.
  Exact 0…1 curves map through existing signed-depth modulation, coexist with
  pitch and gain, and hold through release. Optional `timbre_expression` note
  payloads preserve absent-field JSON; graph plans remain version 2. Frozen
  basic/acoustic libraries do not opt in. See the [timbre guide](docs/timbre-expression.md).

- Per-note pitch on reusable mono/stereo instruments, including basic, acoustic,
  and custom graphs. Independent cents curves preserve oscillator and string
  state, coexist with gain, and reuse existing source and plan fields. See the
  [instrument pitch guide](docs/instrument-pitch.md) for live frequency limits.

- Per-note gain on reusable mono/stereo instruments, including basic, acoustic,
  and custom graphs. Gain follows the complete voice contribution and precedes
  shared effects; zero gain preserves DSP and voice lifecycle. Existing curve
  syntax and plan fields are reused, with a bounded additional execution-work
  charge. See the [instrument gain guide](docs/instrument-gain.md).

- Per-note gain expression on `core.sine/1`, with nonnegative amplitude curves,
  step/linear/exponential interpolation, and simultaneous pitch expression.
  Zero gain preserves voice state. Optional `gain_expression` extends plan
  versions 1 and 2; absent gain retains previous JSON and audio behavior.
  See the [gain guide](docs/gain-expression.md).
- Per-note pitch expression on `core.sine/1`, with cents-based step/linear
  curves on normalized, seconds, or score clocks and independent release
  holding. Optional note payloads extend plan versions 1 and 2 while preserving
  expression-free JSON. See the [authoring guide](docs/pitch-expression.md).
- Experimental native `fx.eq/1`, `fx.compressor/1`, and `fx.reverb/1`, with
  strict source and retained-plan validation, sample automation, reset replay,
  external sidechains, and bounded complete-graph master/stem capture.
- Named `maac deliver` source/retained-plan workflows with 44.1/48/96 kHz
  resampling, Float32/PCM24/PCM16 WAV, explicit deterministic TPDF dither,
  final-artifact analysis, manifests, and retained audio after failed limits.
  Native tags and optional `Plan.production` extend plan versions 1 and 2;
  existing valid JSON remains unchanged. New Rust struct fields require
  exhaustive literal updates. The [specification](docs/production.md), pinned
  schema, examples, and bounded fixture checker remain distinct from renderer
  acceptance. The [metering audit](docs/reports/production-metering-evidence.md) records
  applicable current 4× fixtures and historical 16× failures. Analyzer identity
  `maac.analysis.bs1770-5/2` selects the approved single-stage Annex 2 profile
  `maac.truepeak.bs1770-5.annex2-4x/1`; rendered audio is unchanged by this
  analysis revision. No full ITU/EBU or professional sound-quality claim is made.
- A Rust library and `maac` CLI for checking source, compiling a standalone
  versioned performance plan, rendering an imported plan, and building source
  directly to WAV.
- Exact rational source timing, explicit routing, stable event identities,
  finite pattern expansion, global automation, and the four documented
  foundation processors.
- Float32 WAV export by default and overload-rejecting PCM16 export, with
  atomic output publication and overwrite protection.
- Independent validation of imported plans, bounded inputs and collections,
  deterministic repeat-render checks within one executable and environment,
  and the asset-free `example.maac` and `evening-window.maac` examples.
- A Python syntax and selected-semantics smoke checker plus an offline installed
  CLI acceptance runner.
- Reusable local sound libraries with pinned imports, typed controls, presets,
  and independent polyphonic voice/shared graphs. The synthesis palette adds
  basic oscillators, ADSR, LFO, feed-forward FM, explicit morphing wavetables,
  gain, one-pole filtering, mixing, and panning.
- In-memory bundle APIs, library-export checking, a read-only `maac hash`
  helper, and standalone version 2 plans with embedded graph/data/provenance.
  Version 1 rendering remains supported.
- A shared FM bell, wavetable pad, and bass library, reusable presets, and a
  four-instance composition, with analytic and spectral regression fixtures.

### Changed

- Rendering is about three times faster, with byte-identical output. Nodes
  whose parameters cannot change are evaluated once per render instead of
  every frame; per-frame clones and allocations are gone; voice nodes
  recompute their parameters only when a control changes; and the reverb,
  curved envelopes and drive reuse values computed from unchanged inputs.
  An instrument with fixed parameters now renders ahead to its next event,
  each voice graph node by node over the block, with errors reported at the
  same frame as before. Measured together on one machine, "Late Window" went
  from 113.9 to 36.5 billion CPU cycles (3.12 times fewer) and from 48.5 s to
  14.8 s of CPU time. See [render speed](docs/reports/render-speed.md).

- `maac analyze` uses the `maac.analyze.default/2` findings profile, from the
  T2 trial:
  - sources have graph roles (`output`, `bus`, `stem`, `chain`), so a
    generator before its gain stage is no longer a mix source;
  - `stereo_imbalance` applies to the output and buses only;
  - loudness maxima below -70 LUFS are unmeasured;
  - a new `groove_mismatch` warning reports parts that mix swung and
    straight off-beats;
  - single-pitch drum parts get their own piano-roll lanes.
- The specification states rules that were implemented but unwritten: the
  `maac` keyword and pitch tokens end at an identifier boundary (§2); the
  library extension's sample forms (§1.3); where diagnostics are located,
  including compiled-graph extension checks and failures in other sources
  (§23); and the codes for unsupported or unrequired extension namespaces
  (§26).
- Source validation is stricter where it was more lenient than the
  specification. A `use` requires `at`; objects nested in a `project` or a core
  processor `node` are refused instead of ignored; lowercase pitch spellings
  such as `c4`, a nonintegral `key()` and a nonpositive `ratio()` are refused;
  and a warp anchor with the wrong unit is `E_UNIT` rather than `E_RANGE`.
  Sources that relied on the old behavior now fail validation.
- Diagnostics report §23 locations: object paths contain only authored IDs, and
  field paths name the field and list position, such as `["points", "1"]`,
  `["set", "at"]` or `["params", "level"]`. Codes are unchanged except for the
  warp anchors above. Tools that matched the earlier labels see new paths.
- In `grammar.lark`, the `maac` keyword and pitch tokens end at an identifier
  boundary, matching the Rust parser: `maac1;` is not a header and `C4x` is one
  symbol.
- Global `bar(b,u)` positions are lowered through the project meter during
  source validation, so reversed or out-of-score bar spans fail before
  compilation.
- A placement on a track without an event target is accepted when it expands
  only audio leaves.
- A caller-tightened channel limit is reported as `E_RESOURCE_LIMIT`;
  unsupported channel capabilities remain `E_CAPABILITY`.
- Project `bar(...)` crop coordinates now resolve against the declared meter
  before compilation; a 3/4 bar interval matches its exact q spelling and
  normalized execution identity.
- Delivery filenames now preserve distinct uppercase/lowercase IDs on
  case-insensitive filesystems and bound long components with stable SHA-256
  suffixes. Duplicate destination names fail before rendering, including when
  overwrite is authorized; ordinary lowercase names retain their spelling.
- Project branding, the Rust crate, the installed command, source-file extension,
  and document header use MaaC naming (`maac` / `.maac` / `maac 1;`).
- The draft `core.noise/1` hash prefix is now `maac-noise-1`, changing its
  deterministic reference values.

### Removed

- The macOS host tools `maac play`, `maac inputs` and `maac record` (with
  live monitoring), the microphone permission bridge, and the native plug-in
  execution host (`maac::external_host`, `maac::external_native`, the
  `maac.native-c-abi/1` ABI and the single-generator external render bridge).
  They were never released. Device capture, playback and plug-in hosting are
  out of scope for MaaC, so the build no longer needs Xcode or links Apple's
  audio frameworks. External processor descriptors and lock checks (§17) and
  the MIDI export remain. Deferred host and product roadmaps were removed from
  the documentation.

### Fixed

- The plan's execution-work and history bounds now count `fx.limiter/1`:
  its per-frame detection and its lookahead delay were missing from them.
- Dependency failures in the entry source (`import`, `sample`, `wavetable` and
  audio `asset` path, hash, missing-file and built-in errors) are reported at
  the declaration's field, for example `tone` / `hash` for a changed WAV, in
  both in-memory and filesystem loading. A failure inside an imported source
  is located in that source, and its message begins by naming it, as that
  source's syntax and validation failures already were.

- Production and takes diagnostics now report the authored object, field path
  and offending text (§23), for example
  `deliveries` / `data.deliveries.release.targets.main.encoding`, instead of
  internal paths such as `production.encoding`, `project.requires` or `takes`
  that named no source object. The engine-rate requirement is reported at
  `project.rate` while preparing the source. Codes are unchanged.

- Unknown extensions are reported at their own `namespace` field everywhere:
  `E_CAPABILITY` for an unsupported namespace and `E_REFERENCE` for any
  namespace that `project.requires` does not list. Bundle checks previously
  reported them at a production path, and production and takes reported an
  unlisted namespace with `E_CAPABILITY`. `execution_identity` refuses
  documents with an unsupported extension namespace instead of hashing them,
  and `maac::extensions::SUPPORTED` lists the supported identifiers.

- Omitted required `config` on `core.sum/1` and `core.onepole/1` is refused
  during source validation, not only at compilation.
- Same-sample graph cycles are refused before an edit commits or `maac patch`
  publishes source.
- Execution identity now normalizes expression children and message events, so
  production compilation accepts them.
- Sine envelopes stay finite when an attack or release product overflows the
  frame duration.
- `maac module unpack` refuses members that collide on the host filesystem and
  never replaces a destination that appears during publication.
- Library-extension objects (`library`, `wavetable`, `sample`, `instrument`,
  `voice`, `connect`, `modulate`, `control`, `preset`, instrument `node`) and
  `import` accept §4's optional string `label` instead of refusing it, and
  refuse other label values with `E_UNIT`.

### Limitations

- The Rust implementation is a foundation subset; it does not claim full
  Document, Performance, Core Audio, or Locked Render conformance.
- The built-in renderer has no raw-message adapter, so rendering message
  events fails with `E_CAPABILITY`. Module-asset stretchers, executing
  external processors, and unknown extension semantics are outside the
  implementation and fail explicitly with `E_CAPABILITY`.
- MaaC is a language and offline toolchain. It does not record, play or
  monitor audio devices, host plug-ins, or provide a GUI or real-time
  transport; those belong to separate applications that read and write MaaC.
- The normative specification remains a design draft and needs
  implementation-driven review before stabilization.
- Automated finite, non-silent sample measurements and repeatability checks do
  not establish cross-platform bit identity or human listening quality.
  Informal owner approvals of the mono and stereo showcase renders are
  recorded; a broader listening review is pending.
- This is a source-only preparation; generated binaries and rendered audio are
  not included. The starter library includes its small authored wavetable WAV.
