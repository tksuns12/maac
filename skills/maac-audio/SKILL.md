---
name: maac-audio
description: >-
  Compose, iterate, tweak, mix, and export custom game BGM, interactive stems,
  sound effects (SFX), and YouTube/video background music in plain-text MaaC
  (.maac) using the offline maac CLI. Use when a user asks to write or modify
  background music, seasonal/mood variations (e.g. adding sleigh bells, ducking
  a narration section, creating night/combat variants), game audio stems, custom
  synth SFX, or MIDI exports with MaaC.
---

# MaaC Audio: Game BGM, Video Music & SFX Workflow

Compose and iterate original, version-controlled audio offline with zero extra
subscriptions, zero credit limits, and zero stem bleed. Every edit is a surgical
plain-text diff that compiles deterministically to WAV, synchronized stems, or
expressive Format 1 MIDI.

## Prerequisites

Verify `maac` is installed (version `0.11.1+` recommended for built-in/external
unified `articulation` presets, `velocity_ramp`, `maac build --window/--preroll`,
`maac calibrate`, keyswitch/UACC articulation maps, per-piece drum kit outputs,
`harmony_offset`, filter `config.clamp`, and tempo jumps):

```sh
maac --version
```

If missing, install with `cargo install maac --locked` or download a prebuilt
binary from `https://github.com/tksuns12/maac/releases/latest`.

## Core Workflow

### 1. Choose a starting point

- **New game/video BGM:** copy [game-bgm-base.maac](./examples/game-bgm-base.maac).
- **Vertical-remixing game stems (explore / combat / lead / kick):** copy
  [game-bgm-stems.maac](./examples/game-bgm-stems.maac).
- **Custom game/UI SFX (click, coin, jump, impact, jingle):** copy
  [game-sfx-pack.maac](./examples/game-sfx-pack.maac) and see
  [sfx-recipes.md](./references/sfx-recipes.md).
- **Editing an existing `.maac` track:** read the existing score first; never
  rewrite untouched parts from scratch.

To inspect exact control names, ranges, default levels, and drum kit output
ports before editing:

```sh
maac instruments --library std/studio/1.2.0
maac instruments drums --library std/studio/1.2.0
```

### 2. Compose or make surgical variations

Prefer `std/studio/1.2.0` (`piano`, `electric_piano`, `electric_guitar`, `bass`,
`pad`, `drums`) and `std/orchestra/1.0.0` (`violins`, `violas`, `cellos`,
`basses`, `concert_harp`) over `std/basic` because their timbres respond naturally to
velocity and start level-calibrated to `-20 LUFS`. See
[syntax-and-instruments.md](./references/syntax-and-instruments.md) for exact
default levels and syntax.

Common non-destructive tweak patterns:

- **Seasonal / mood layer (e.g., Christmas bells over a channel theme):** keep
  all original patterns and placements untouched; add a new instrument node,
  connect it to `mix_bus`, and place a pattern reading the existing `harmony`
  with its own `voicings`. Compare
  [game-bgm-base.maac](./examples/game-bgm-base.maac) vs
  [game-bgm-christmas.maac](./examples/game-bgm-christmas.maac).
- **Clear space for video narration / dialogue (e.g., bars 5–8):** split a
  `place` around the dialogue window (or omit drums/lead during those bars) or
  automate a bus `core.gain/1` down during `[16q, 32q]`.
- **Combat / night / boss game variants:**
  - *Combat layer:* route calm parts to `explore_bus` and drums/bass to
    `combat_bus`, then export both synchronized stems via `maac deliver`.
  - *Night / calm variant:* lower `tempo`, lower `brightness` controls, and drop
    kick/snare placements while keeping the exact same `harmony` and melody.
  - *Mid-progression entry or syncopated chord push:* use `harmony_offset = 8q`
    on `place`/`use` or `harmony_offset = 1/2q` on a `chord` leaf.
- **Rolls, risers, and crescendos without splitting tracks:** use
  `velocity_ramp = (1/4, 1)` on `place` or `use` for exact rational linear
  velocity scaling across repetitions.
- **Switching articulations on one node/track (`long`, `spiccato`, `pizz`):**
  declare `articulation spiccato { params = { attack = 10ms; release = 180ms; vibrato = 0; }; }`
  inside the `node` (or `instrument`) and tag placements/uses with
  `articulation = "spiccato";`. The same authored field switches built-in
  synth controls (breaking connected bow joins cleanly) **and** drives external
  DAW keyswitches / UACC `CC32` in `MaaC Arranger` and `maac export-midi`.
- **Calibrate custom instruments before mixing:** run `maac calibrate song.maac`
  (add `--pitch C2` for bass patches) to get the exact `-20 LUFS` gain
  multiplier and `control level` default automatically.
- **Per-piece drum processing without splitting the kit:** tap `&drums:snare`
  straight into a reverb send or `&drums:kick` straight into an
  `fx.compressor/1` `:sidechain` while keeping `&drums:out` as the full kit mix.

### 3. Check, measure, and iterate

Always run `maac check` immediately after editing, then verify the mix through
`maac analyze` before handing WAVs to the user:

```sh
maac check song.maac --profile song
maac analyze song.maac --lead lead:out --section regions --profile song
```

Check these numbers first:
1. **`findings`:** resolve every `error` and `warning` (`silent_note`,
   `pitch_mismatch`, `lead_under`, `true_peak_over`, `groove_mismatch`,
   `exposed_noise`). See the triage table in
   [syntax-and-instruments.md](./references/syntax-and-instruments.md).
2. **Loudness & headroom:** target `-16` to `-13 LUFS` integrated (or `-18` to
   `-15 LUFS` for calm/vlog beds) with `true_peak <= -1.0 dBTP`. Set
   `fx.limiter/1` `ceiling = -1.2dB` (leaving ~0.2 dB margin for integer WAV
   encoding).
3. **Lead clarity:** aim for `lead` median margin around `+1` to `+4 dB` over
   the rest of the mix bus.

For fast iteration on one section, analyze or audition only that region:

```sh
maac analyze song.maac --window region:section_b --preroll 4 --lead lead:out --profile song
maac build song.maac --window region:section_b --preroll 4 --profile song --force -o section_b.wav
```

### 4. Render final WAV, stems, or MIDI

- **Single stereo WAV (48 kHz float32, or `--format pcm16` for smaller game assets):**
  ```sh
  maac build song.maac --profile song --force -o song.wav
  ```
- **Synchronized zero-bleed game/video stems in one render:** define an
  `extension deliveries` block (see
  [game-bgm-stems.maac](./examples/game-bgm-stems.maac)) and run:
  ```sh
  maac deliver song.maac --delivery layers --output-dir out/ --profile song
  ```
  Confirm the manifest reports `artifacts: complete, checks: pass`.
- **Upgrade timbres with real external instrument plugins (no MIDI export
  needed):** load the **`MaaC Arranger`** DAW plugin (CLAP / VST3 / macOS AUv2,
  available in the GitHub Releases plugin archive) in REAPER, Logic Pro, Ableton
  Live, FL Studio, Bitwig, or Cubase, point it at `song.maac`, and route its
  live 16-channel MIDI + `CC1`/`CC11`/`CC74`/Pitch Bend + keyswitch/UACC `CC32`
  output (`ARTIC / KS` deck selector with built-in **BBCSO Strings/Winds**,
  **UACC**, and **General Strings** presets, or custom `<song>.maac-artic.json`)
  straight into BBC Symphony Orchestra Discover, Kontakt, Serum, Vital, or any
  installed synth. Every text edit hot-reloads on the next loop without stopping
  playback.
- **Offline MIDI export (optional, when working without the DAW plugin):**
  ```sh
  maac export-midi song.maac --articulation violins=bbcso_strings --profile song --force -o song.mid
  maac export-midi song.maac --split-tracks --profile song --force -o midi_tracks/
  ```

## Critical Gotchas

- **Do not guess `std/studio` `level` values:** calibrated `-20 LUFS` defaults
  differ dramatically by instrument (`electric_piano` is `0.22`, `pad` is
  `0.399`, `bass` is `1.39`, `piano` is `2.59`). Start near defaults and adjust
  by ear/measurements.
- **Single top-level ID namespace:** imports, nodes, patterns, tracks, regions,
  and harmonies share one namespace (`node studio` beside `import studio` fails
  with `E_DUPLICATE_ID`). Name by role (`keys`, `t_keys`, `p_keys`, `v_c`).
- **`fx.*` requires capability declaration:** any `fx.eq/1`, `fx.compressor/1`,
  `fx.reverb/1`, or `fx.limiter/1` requires `requires = ["maac.production/1"];`
  in `project`.
- **`vary` with `timing` at `0q` fails (`E_INTERVAL`):** negative random timing
  jitter can push a bar-1 onset before `0q`. Use a velocity-only `vary` on bar 1
  (`at = 0q`) and apply timing jitter starting from bar 2 (`at = 4q`).
- **Modulated custom filters:** set `config = { ...; clamp = true; }` on
  `synth.svf/1`, `synth.onepole/1`, or `synth.highpass/1` whenever an LFO or
  envelope modulates `cutoff`, so extreme swings clamp safely to
  `[1 Hz, 0.495 * rate]` instead of aborting with `E_NONFINITE`.
- **Avoid harsh metallic ringing in percussion/bells:** prefer `std/studio/1.2.0`
  `drums` hats and high-passed filtered noise bursts over bare square waves or
  sparse inharmonic partials.
- **Always pass `--profile song`** on multi-bar tracks so execution work limits
  do not trip on dense polyphony or reverb.
