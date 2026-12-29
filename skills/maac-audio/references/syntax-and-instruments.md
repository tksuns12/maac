# MaaC 1 Syntax, Built-In Libraries & Analysis Reference

Compact reference for `maac 0.12.0+`. For full language rules, run
`maac instruments <name> --library <id>` or consult `MaaC-1-Specification.md`.

## Minimal Project Skeleton

```maac
maac 1;
project track_name {
  score = [0q, 16q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  tail = 2s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
```

- **Time units:** exact rationals — quarter notes (`0q`, `1/2q`, `7/2q`, `16q`),
  seconds (`1/2s`, `2s`), milliseconds (`15ms`, `120ms`).
- **Pitches:** `C4`, `F#5`, `Bb2`, `A4`.
- **Tempo ramps & instant jumps (`v0.10.0`):**
  ```maac
  // Slow down from 120 to 90 bpm over 8q, then snap immediately to 140 bpm at 8q
  tempo clock { points = [(0q, 120bpm, linear), (8q, 90bpm, step), (8q, 140bpm, step)]; }
  ```

## Built-In Libraries & Calibrated Defaults

### `std/studio/1.2.0` (Recommended default — velocity-responsive, `-20 LUFS` calibrated)

| Export | Default `level` | Key Controls | Notes |
| --- | --- | --- | --- |
| `piano` | `259/100` (`2.59`) | `level`, `brightness` (`1500Hz`), `hammer`, `release`, `tuning_spread`, `width` | Acoustic piano; start near `2.0–2.6` |
| `electric_piano` | `11/50` (`0.22`) | `level`, `brightness` (`900Hz`), `bark`, `tremolo_depth`, `tremolo_rate`, `pan`, `release` | **Watch scale!** Single-note lead sits well at `0.30–0.42`; avoid `> 1.0` |
| `electric_guitar` | `53/50` (`1.06`) | `level`, `drive` (`4`), `tone` (`4500Hz`), `mute`, `pickup`, `vibrato` (`0`), `pan`, `release` | Good for riffs/leads; single notes may need `level = 1.5–4.0`. Plucked string decays faster on high sustained notes (`C5+`), and voices on one node share one amp (split overlapping dual leads across two nodes) |
| `bass` | `139/100` (`1.39`) | `level`, `brightness` (`80Hz`), `growl`, `pan`, `release` | Warm electric bass; `brightness = 150–300Hz` adds presence |
| `pad` | `399/1000` (`0.399`) | `level`, `brightness` (`500Hz`), `attack` (`450ms`), `motion`, `release` (`1600ms`) | Lush stereo bed; keep `0.25–0.40` under a mix |
| `drums` (kit) | per piece | `<piece>_level`, `<piece>_pan`, `<piece>_brightness` | Plays `hit` leaves; exposes `:out` + per-piece ports below |

**`std/studio/1.2.0` `drums` kit pieces & parallel output ports (`v0.10.0`):**

| Hit `key` | Output Port | Default `level` | Choke Group |
| --- | --- | --- | --- |
| `"kick"` | `&drums:kick` | `0.937` | — |
| `"snare"` | `&drums:snare` | `1.63` | — |
| `"clap"` | `&drums:clap` | `2.85` | — |
| `"hat"` | `&drums:hat` | `0.459` | `hats` |
| `"open_hat"` | `&drums:open_hat` | `0.629` | `hats` |
| `"low_tom"` | `&drums:low_tom` | `0.858` | — |
| `"high_tom"` | `&drums:high_tom` | `0.797` | — |
| `"crash"` | `&drums:crash` | `0.583` | — |

Use `&drums:out` for the full kit sum, and tap `&drums:snare` into a reverb send
or `&drums:kick` into `fx.compressor/1:sidechain` without splitting the kit into
separate nodes.

### Other Built-In Libraries

- **`std/orchestra/1.0.0`:** `violins`, `violas`, `cellos`, `basses` (support
  connected notes with `slur = true;` / `slide = 120ms;` when notes touch on a
  track), `concert_harp`. Calibrated to `-20 LUFS`.
- **`std/acoustic/1.0.0`:** `steel_guitar`, `nylon_guitar`, `muted_guitar`.
- **`std/basic/1.1.0`:** 24 lightweight synth sounds (`bell`, `flute`, `organ`,
  `synth_lead`, `synth_bass`, `sub_bass`, `warm_pad`, `bright_piano`, etc.) plus
  a basic `drums` kit. Levels are not unified — check with `maac instruments`
  and verify in-mix with `maac analyze --lead` (e.g. `synth_lead` holds full
  sustain for long vocal-guide notes at `brightness = 2800–3200Hz`, typically
  needing `level = 1.5–2.0` against a full `std/studio` band).

## Harmony, Voicings & `harmony_offset` (`v0.10.0`)

Share one progression across piano, pad, bass, arpeggios, and seasonal layers:

```maac
harmony prog { length = 16q; chords = [(0q, "C"), (4q, "G"), (8q, "Am"), (12q, "F")]; }
voicing v_c { pitches = [C3, E3, G3, B3]; }
voicing v_g { pitches = [B2, D3, G3, A3]; }
voicings key_v { chords = [("C", &v_c), ("G", &v_g), ...]; }

pattern comp {
  length = 4q;
  chord c1 { at = 0q; dur = 2q; velocity = 0.65; strum = down; }
  // Anticipate the next bar's chord an eighth note early:
  chord push { at = 7/2q; dur = 1/2q; velocity = 0.58; harmony_offset = 1/2q; }
}
// Enter mid-progression at bar 3 (8q) using place.harmony_offset:
place chorus_keys { pattern = &comp; track = &t_keys; at = 16q; count = 4; harmony = &prog; voicings = &key_v; harmony_offset = 8q; }
```

Use `pick = 1;` (1-based index into the chord's pitches) to write bass lines and
arpeggios that automatically follow every chord change.

## Native Mixing & Production Nodes (`requires = ["maac.production/1"];`)

- **`core.sum/1`:** `config = { channels = 2; };` — explicit summing bus.
- **`core.gain/1`:** `config = { channels = 2; }; params = { gain = 0.5; };` — linear gain (`>= 0`).
- **`core.fader/1`:** `config = { channels = 2; }; params = { level = -6dB; };` — dB fader.
- **`fx.eq/1`:** `config = { channels = 2; mode = high_pass | low_pass | low_shelf | high_shelf | peak; };`
  - **Strict mode-specific params (inapplicable params fail with `E_UNKNOWN_FIELD`):**
    - `high_pass` / `low_pass`: `frequency`, `q` only (forbids `gain`).
    - `low_shelf` / `high_shelf`: `frequency`, `gain` only (forbids `q`).
    - `peak`: `frequency`, `q`, `gain` (note: mode is `peak`, never `peaking`).
- **`fx.compressor/1`:**
  - Internal: `config = { channels = 2; detector = internal; };`
  - External sidechain: `config = { channels = 2; detector = external; sidechain_channels = 2; };` with `connect sc { from = &drums:kick; to = &comp:sidechain; }`
  - Params: `threshold` (`-60..0dB`), `ratio` (`1..20`), `knee` (`0..24dB`), `attack` (`0.1..200ms`), `release` (`5..2000ms`), `makeup` (`-12..24dB`).
- **`fx.reverb/1`:** `config = { channels = 2; }; params = { decay = 1.5s; mix = 1.0; };` (use `mix = 1.0` on a parallel send bus + return gain).
- **`fx.limiter/1`:** `config = { channels = 2; }; params = { gain = 0dB; ceiling = -1.2dB; release = 100ms; };`
  - `v0.10.0`: `gain` accepts **`-24..+24dB`** (negative values attenuate a hot bus cleanly before limiting).

## Custom Voice/Effect Graph Filter Clamping (`v0.10.0`)

Inside custom `instrument` or `effect` graphs, add `clamp = true;` to filter
configs when modulation could push cutoff below `0 Hz` or above Nyquist:

```maac
node filt {
  type = "synth.svf/1";
  config = { channels = 1; mode = lowpass; clamp = true; };
  params = { cutoff = 800Hz; ratio = 2; q = 1.5; };
}
```

Supported on `synth.onepole/1`, `synth.highpass/1`, and `synth.svf/1`. Finite
effective cutoffs clamp to `[1 Hz, 0.495 * rate]`; nonfinite values still fail
with `E_NONFINITE`.

## Velocity Ramps, Built-In Articulations & Calibration (`v0.11.0+`)

- **Linear velocity ramp across a span (`place` / `use`):**
  ```maac
  use snare_roll { pattern = &hit_1q; at = 16q; count = 16; stretch = 1/4; velocity_ramp = (1/4, 1); }
  ```
- **Unified built-in + external DAW articulations on one node/track:**
  ```maac
  node vln {
    instrument = &orch.violins;
    params = { level = 0.25; attack = 80ms; release = 1500ms; vibrato = 12; };
    articulation spiccato { params = { attack = 10ms; release = 180ms; vibrato = 0; }; }
    articulation pizz {} // external keyswitch marker only
  }
  place intro { pattern = &theme; track = &t_vln; at = 0q; }
  place chase { pattern = &ostinato; track = &t_vln; at = 16q; articulation = "spiccato"; }
  ```
  Controls switch via deterministic step automation and connected bow joins break
  cleanly at articulation boundaries; `MaaC Arranger` and `maac export-midi`
  resolve the same `articulation = "..."` (and `label = "pizz"`) into keyswitches
  or UACC `CC32`.
- **Custom instrument calibration, single-pass analyze+WAV, and seamless game-loop export:**
  ```sh
  maac calibrate song.maac --target -20 --pitch C4 --profile song
  maac build song.maac --window bars:9-16 --preroll 4 --profile song --force -o excerpt.wav
  maac build song.maac --loop-wrap --format pcm16 --profile song --force -o bgm_loop.wav
  maac build song.maac --loop-wrap --format ogg --profile song --force -o bgm_loop.ogg
  maac deliver song.maac --delivery layers --loop-wrap --output-dir out/ --profile song
  maac analyze song.maac --lead lead:out --write-wav bgm_loop.ogg --loop-wrap --format ogg --force --profile song
  maac export-sfx game-sfx-pack.maac -o out/sfx/ --format ogg --trim-silence --variations 3 --pitch-jitter-cents 35 --manifest --profile song
  maac init my-bgm --template game-bgm
  maac import-midi melody.mid -o song.maac
  maac watch song.maac -o assets/audio/bgm.ogg --loop-wrap --analyze --profile song
  maac import-soundfont library.sf2 --list-presets
  maac import-soundfont library.sf2 --bank 0 --program 0 --disk-media -o .
  ```

## `maac analyze` Findings Triage

| Finding | Cause | Fix |
| --- | --- | --- |
| `true_peak_over` | Output exceeds `-1.0 dBTP` | Route mix through `fx.limiter/1` with `ceiling = -1.2dB` |
| `lead_under` | Melody buried under accompaniment | Raise lead `level`, lower competing keys/pad, or carve 1–3 kHz with `fx.eq/1` |
| `silent_note` | Zero velocity/level, or unrouted node | Check node connection to `mix_bus` and nonzero `level`/`velocity` |
| `buried_note` (info) | Quiet ghost notes or soft backing voices | Safe to ignore on deliberate ghost hats; fix if it flags a melody note |
| `pitch_mismatch` | Wrong tuning/detune or aggressive bend | Check `ratio`, pitch curve cents, or `sample.root` |
| `groove_mismatch` | Mixed swung and straight placements | Share the same `groove = &g;` across all rhythmic placements |
| `stereo_imbalance` | Heavy L/R pan skew | Balance complementary `pan` values (e.g. keys `-1/6`, lead `+1/8`) |
| `exposed_noise` | Audible steady noise floor in quiet bars | Reduce steady noise oscillators or gate noise with `synth.adsr/1` |
