---
name: maac-audio
description: >-
  Compose, arrange, co-produce around a user's fixed melody, iterate, mix, and
  export custom songs, game BGM, interactive stems, sound effects (SFX), and
  YouTube/video background music in plain-text MaaC (.maac) using the offline
  maac CLI. Use when a user asks to arrange/produce around their own melody,
  write or modify background music, seasonal/mood variations (e.g. adding sleigh
  bells, ducking a narration section, creating night/combat variants), game
  audio stems, custom synth SFX, or MIDI exports with MaaC.
---

# MaaC Audio: Game BGM, Video Music & SFX Workflow

Compose and iterate original, version-controlled audio offline with zero extra
subscriptions, zero credit limits, and zero stem bleed. Every edit is a surgical
plain-text diff that compiles deterministically to WAV, synchronized stems, or
expressive Format 1 MIDI.

## Prerequisites

Verify `maac` is installed (latest `0.16.0+` release recommended for `maac init`
embedded starter templates, `maac sync-imports` multi-variant SHA-256 pin sync,
`maac watch` live auto-rebuild & telemetry,
`maac import-midi` `.mid` -> `.maac` import, `maac import-soundfont` single-atlas
`.sf2`/`.sfz` CLI import with round-robin & release triggers,
zero-latency `fx.convolve/1` & `synth.convolve/1` IR convolution,
incremental per-node stem cache (`--cache-dir`),
`maac export-sfx` batch region slicing/trimming/variations,
pure-Rust `--format ogg` with `LOOPSTART`/`LOOPLENGTH` loop tags, `--loop-wrap`
seamless game-loop export with RIFF `smpl` metadata, single-pass
`maac analyze --write-wav` with arrangement/M-S/low-end diagnostics,
built-in/external unified `articulation` presets,
`velocity_ramp`, `maac build --window/--preroll`, `maac calibrate`,
keyswitch/UACC articulation maps, per-piece drum kit outputs, `harmony_offset`,
filter `config.clamp`, and tempo jumps):

```sh
maac --version
```

If missing, install in one line (macOS Apple silicon / Linux x86_64 & arm64):

```sh
curl -fsSL https://raw.githubusercontent.com/tksuns12/maac/main/install.sh | sh
```

Or install with `cargo install maac --locked` or download a Windows/macOS/Linux
archive from `https://github.com/tksuns12/maac/releases/latest`.

## Core Workflow

### Route by Task Scope

Pick the lightest workflow that fits the request — do not force full-song
ceremony onto quick SFX or short loop edits:

| Request Type | Workflow to Follow |
| --- | --- |
| **Game / UI SFX or one-shot pack** | Write directly using [sfx-recipes.md](./references/sfx-recipes.md) + `maac export-sfx` |
| **Short BGM loop (8–32 bars) or surgical tweak to an existing `.maac`** | Follow Steps 1–4 below directly (`maac check` → `maac analyze --write-wav` → export) |
| **Full-length song, user-melody co-production, multi-section arrangement, or hybrid plugin/mastering delivery** | Read [production-workflow.md](./references/production-workflow.md) first and follow its 6 staged exit gates (Bare Melody → Hook Prototype → Full Form & Expression → Optional Sound Upgrade → Mix/Diagnostics A/B → Final Master) |

### 1. Choose a starting point

- **Scaffold directly from the binary (works anywhere, no repo clone needed):**
  `maac init my-bgm --template game-bgm` (templates: `game-bgm`, `game-stems`,
  `sfx-pack`, `hello`, `christmas`; see `maac init --list`).
- **Import an existing MIDI melody/sketch:**
  `maac import-midi melody.mid -o song.maac` (converts Format 0/1 `.mid` into
  exact rational `.maac` with GM -> `std/studio` / `std/orchestra` /
  `std/acoustic` mapping and Channel 10 drums).
- **New game/video BGM:** copy [game-bgm-base.maac](./examples/game-bgm-base.maac).
- **Vertical-remixing game stems (explore / combat / lead / kick):** copy
  [game-bgm-stems.maac](./examples/game-bgm-stems.maac).
- **Custom game/UI SFX (click, coin, jump, impact, jingle):** copy
  [game-sfx-pack.maac](./examples/game-sfx-pack.maac) and see
  [sfx-recipes.md](./references/sfx-recipes.md).
- **Editing an existing `.maac` track:** read the existing score first; never
  rewrite untouched parts from scratch.
- **Full-song / user-melody co-production:** follow
  [production-workflow.md](./references/production-workflow.md) — verify the
  bare melody + tempo first, keep `p_melody` strictly immutable once approved,
  and lock the chorus/hook prototype before expanding to full form.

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
- **Shared theme across multiple variant files (`library` + `import`):** put
  reusable patterns/instruments in `shared/theme.maac` (`library`) and import it
  from `town_morning.maac`, `town_winter.maac`, `town_night.maac` (new imports
  can start with `hash = ""`). Whenever you edit the shared theme or a local
  audio asset, run `maac sync-imports .` to refresh all pinned SHA-256 hashes
  bottom-up across every variant in one pass (use `maac sync-imports --check .`
  for a dry-run check).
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
- **Use real acoustic sample instruments offline from CLI (`.sf2` / `.sfz`):**
  when a track needs realistic acoustic piano, strings, woodwinds, or drums
  without opening a DAW, import any local CC0/public SoundFont (`.sf2`) or
  `.sfz` library straight into a SHA-256 pinned MaaC library:
  ```sh
  maac import-soundfont library.sf2 --list-presets
  maac import-soundfont library.sf2 --bank 0 --program 0 -o .                # inline WAV (plain `maac build`)
  maac import-soundfont library.sf2 --bank 0 --program 0 --disk-media -o .   # full uncompressed PCM (`maac build --disk-media`)
  maac import-soundfont piano.sfz --disk-media -o .
  ```
  The CLI prints the exact copy-paste `import` and `node` declarations.
- **Calibrate custom instruments before mixing:** run `maac calibrate song.maac`
  (add `--pitch C2` for bass patches) to get the exact `-20 LUFS` gain
  multiplier and `control level` default automatically.
- **Per-piece drum processing without splitting the kit:** tap `&drums:snare`
  straight into a reverb send or `&drums:kick` straight into an
  `fx.compressor/1` `:sidechain` while keeping `&drums:out` as the full kit mix.

### 3. Check, measure, and iterate

Always run `maac check` immediately after editing, then verify the mix and
render the audition WAV in **one single pass** via `maac analyze --write-wav`
before handing WAVs to the user:

```sh
maac check song.maac --profile song
maac analyze song.maac --lead lead:out --section regions --write-wav song.wav --force --profile song
```

(Add `--loop-wrap --format pcm16` to `--write-wav` when iterating on a looping
game BGM track so you measure the mix and export a ready-to-drop loop in one
render.)

Check these numbers first:
1. **`findings`:** resolve every `error` and `warning` (`silent_note`,
   `pitch_mismatch`, `lead_under`, `true_peak_over`, `groove_mismatch`,
   `exposed_noise`, `pump_unheard`, `automation_cuts_note`,
   `unison_stereo_clone`, `low_end_stereo`, `convolve_tail_clipped`) and check
   `climax_below_peak`. See the triage table in
   [syntax-and-instruments.md](./references/syntax-and-instruments.md).
2. **Loudness & headroom:** target `-16` to `-13 LUFS` integrated (or `-18` to
   `-15 LUFS` for calm/vlog beds) with `true_peak <= -1.0 dBTP`. Set
   `fx.limiter/1` `ceiling = -1.2dB` (or `-2dB` when using `--loop-wrap`, since
   folding bar-end reverb/release tails onto bar 1's downbeat adds ~0.5–1 dB at
   the loop seam).
3. **Lead clarity:** aim for `lead` median margin around `+1` to `+4 dB` over
   the rest of the mix bus.

For fast iteration on one section, analyze and export only that region in one pass:

```sh
maac analyze song.maac --window region:section_b --preroll 4 --lead lead:out --write-wav section_b.wav --force --profile song
```

### 4. Render final WAV / OGG, seamless game loops, batch SFX, stems, or MIDI

- **Single stereo WAV or Ogg Vorbis (`--format float32` default, `--format pcm16`, or `--format ogg`):**
  ```sh
  maac build song.maac --profile song --force -o song.wav
  maac build song.maac --format ogg --profile song --force -o song.ogg
  ```
- **Seamless looping game BGM (`--loop-wrap`):** folds the `tail` (reverb and
  instrument release tails after `score_end`) additively back onto bar 1 so the
  seam never cuts off, trims the file to exact score length, and embeds a
  standard RIFF `smpl` forward-loop chunk (WAV) or `LOOPSTART=0` /
  `LOOPLENGTH=<frames>` Vorbis Comments (OGG) recognized by Godot, Unity,
  Unreal, FMOD, RPG Maker, and Wwise:
  ```sh
  maac build song.maac --loop-wrap --format pcm16 --profile song --force -o bgm_loop.wav
  maac build song.maac --loop-wrap --format ogg --profile song --force -o bgm_loop.ogg
  ```
- **Batch game SFX slicing, zero-latency silence trimming & deterministic variations (`maac export-sfx`):**
  declare one `region` per sound effect (see
  [game-sfx-pack.maac](./examples/game-sfx-pack.maac)) and export individual
  WAV or OGG clips with trimmed dead air, deterministic `seed` rewrites,
  optional micro-pitch jitter (`--pitch-jitter-cents`), and `sfx-manifest.json`:
  ```sh
  maac export-sfx game-sfx-pack.maac -o out/sfx/ --format ogg --trim-silence --variations 3 --pitch-jitter-cents 35 --manifest --profile song
  maac export-sfx game-sfx-pack.maac -o out/sfx/ --region hit --format pcm16 --trim-silence --profile song
  ```
- **Synchronized zero-bleed game/video stems in one render:** define an
  `extension deliveries` block (see
  [game-bgm-stems.maac](./examples/game-bgm-stems.maac)) and run (add
  `--loop-wrap` so every vertical-remixing layer wraps its reverb tail cleanly
  to the exact same loop length):
  ```sh
  maac deliver song.maac --delivery layers --loop-wrap --output-dir out/ --profile song
  ```
  Confirm the manifest reports `artifacts: complete, checks: pass`.
- **Upgrade timbres with real external instrument plugins (no MIDI export
  needed):**
  - *Live DAW routing:* load the **`MaaC Arranger`** DAW plugin (CLAP / VST3 /
    macOS AUv2, available in the GitHub Releases plugin archive) in REAPER,
    Logic Pro, Ableton Live, FL Studio, Bitwig, or Cubase, point it at
    `song.maac`, and route its live 16-channel MIDI + `CC1`/`CC11`/`CC74`/Pitch
    Bend + keyswitch/UACC `CC32` output (`ARTIC / KS` deck selector with
    built-in **BBCSO Strings/Winds**, **UACC**, and **General Strings** presets,
    or custom `<song>.maac-artic.json`) straight into BBC Symphony Orchestra
    Discover, Kontakt, Serum, Vital, or any installed synth. Every text edit
    hot-reloads on the next loop without stopping playback.
  - *Headless offline hybrid render & mastering (optional, requires `maac-rack`
    from `studio/` and local AUv2/CLAP/VST3 plugins):* scan/probe plugins and
    render `<song>.maac-rack.json` directly inside MaaC's mix graph with
    `--analyze` and `--format pcm24 --target-lufs ... --ceiling-dbtp ...`; see
    [production-workflow.md](./references/production-workflow.md#stage-4-sound-source-upgrade-optional-tiered-step).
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
- **`fx.*` requires capability declaration, strict EQ params & tail margin:**
  any `fx.eq/1`, `fx.compressor/1`, `fx.reverb/1`, `fx.limiter/1`, or
  `fx.convolve/1` requires `requires = ["maac.production/1"];` in `project`. On
  `fx.eq/1`, the bell mode is `peak` (not `peaking`), `high_pass`/`low_pass`
  reject `gain`, and `low_shelf`/`high_shelf` reject `q` (`E_UNKNOWN_FIELD`).
  For `fx.convolve/1`, set `project.tail` >= IR length + `predelay` so tails
  are not clipped (`convolve_tail_clipped`).
- **`vary` with `timing` right after `0q` can fail (`E_INTERVAL`):** negative
  `timing` draws at `0q` (`score_start`) clamp safely to `0s` (`v0.15.0+`), but
  notes placed slightly after `0q` (within `timing` ms of `0s`) can still be
  pulled before `0s` and fail with `E_INTERVAL`. Keep `timing` smaller than the
  earliest non-zero onset (or apply velocity-only `vary` on bar 1).
- **Modulated custom filters:** set `config = { ...; clamp = true; }` on
  `synth.svf/1`, `synth.onepole/1`, or `synth.highpass/1` whenever an LFO or
  envelope modulates `cutoff`, so extreme swings clamp safely to
  `[1 Hz, 0.495 * rate]` instead of aborting with `E_NONFINITE`.
- **Avoid harsh metallic ringing in percussion/bells:** prefer `std/studio/1.2.0`
  `drums` hats and high-passed filtered noise bursts over bare square waves or
  sparse inharmonic partials.
- **Always pass `--profile song`** on multi-bar tracks so execution work limits
  do not trip on dense polyphony or reverb.
