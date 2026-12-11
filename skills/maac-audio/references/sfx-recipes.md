# Custom Game & Video SFX Recipes in MaaC

MaaC synthesizes crisp, deterministic game and video sound effects directly from
`synth.*` voice graphs — no sample library downloads required, and every timing,
pitch sweep, and decay curve can be tweaked in plain text.

See [game-sfx-pack.maac](../examples/game-sfx-pack.maac) for a complete runnable
showcase combining four SFX instruments.

## Core SFX Building Blocks

| Effect Type | Synthesis Recipe | Key Parameters to Tweak |
| --- | --- | --- |
| **UI Click / Hover / Toggle** | Short `synth.triangle/1` (`decay = 15–25ms`, `curve = 2`) + bandpass-filtered `synth.noise/1` transient (`8ms`, `2.5–4 kHz`) | Pitch (`G5–D6` for confirm, `C5` for cancel), `decay` |
| **Coin / Pickup / Notification** | Clean `synth.sine/1` + 2nd harmonic (`ratio = 2`, `level = 0.2`) playing a fast rising interval (`B5 → E6` or `C6 → G6` over `1/8q`) | Interval width, `decay` (`180–350ms`) |
| **Jump / Power-Up / Whoosh** | `synth.triangle/1` or `synth.saw/1` → `synth.svf/1` (`lowpass`, `clamp = true`, `ratio = 3`) + seconds-clock rising `pitch` curve (`0ct → +1200ct`) | Sweep duration (`100–250ms`), end cents (`+700ct` to `+1900ct`) |
| **Hit / Damage / Explosion** | Pitch-dropping `synth.sine/1` (`+500ct → -900ct` over `75ms`) + low-passed `synth.noise/1` (`cutoff = 600–1200Hz`, `decay = 60–300ms`) → `synth.drive/1` | Noise `decay` (short = punch, `400ms+` = explosion), `drive` |
| **Laser / Sci-Fi Zap** | `synth.saw/1` → resonant `synth.svf/1` (`lowpass`, `q = 3.5`, `clamp = true`) + fast downward `pitch` curve (`+1800ct → -1200ct` in `120ms`) | Start pitch, `q`, drop speed |
| **Level-Up / Victory Jingle** | Short 4-note rising arpeggio (`C5 → E5 → G5 → C6`) on `std/studio/1.2.0` `piano` or `electric_piano` + light `fx.reverb/1` | Tempo, final note hold + `tail = 1.5s` |

## Exporting Individual Game SFX Assets

1. **One `.maac` file per SFX (cleanest for Git & game build scripts):**
   - Set a tight `score = [0q, 1q];` (or `[0q, 2q]` for longer decays) and
     `tail = 1/2s;` so the WAV ends cleanly with no wasted silence.
   - Render directly to compact 16-bit WAV for Godot/Unity/Unreal:
     ```sh
     maac build sfx/coin.maac --format pcm16 --force -o assets/sfx/coin.wav
     ```
2. **Fast variation generation (footsteps, hits, clicks):**
   - Use `config = { seed = 11; per_note = true; }` on `synth.noise/1` so every
     note gets a deterministic, non-identical noise burst.
   - Create `hit_1.wav`, `hit_2.wav`, `hit_3.wav` by changing only `seed` or
     transposing the note by ±100 cents so repeated combat impacts never sound
     robotic.

## Tips for Clean SFX

- Always add `clamp = true;` to `synth.svf/1` / `synth.onepole/1` /
  `synth.highpass/1` inside SFX instruments — steep pitch curves (`+1800ct`) with
  filter key-tracking (`ratio > 0`) can otherwise push cutoff over Nyquist.
- Keep `attack = 1ms` to `3ms` (never `0ms` on pure tones) to avoid harsh DC
  clicks unless a sharp transient snap is intentional.
- Put `fx.limiter/1` (`ceiling = -1.2dB`, `gain = 0dB`) on the output when
  stacking noise + drive so `--format pcm16` never trips overload protection.
