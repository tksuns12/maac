# Full-Song & Hybrid Production Workflow (Staged Gates)

Use this playbook for **full-length tracks, multi-section arrangements,
user-melody co-production, and hybrid external-plugin / mastering deliveries**.
Skip it for one-shot SFX or small 8–32 bar loop tweaks (follow the direct
workflow in [SKILL.md](../SKILL.md) instead).

**Core rule — separate concerns across stages:** never combine melody/harmony
rewrites, instrument/plugin swaps, and mastering adjustments in the same turn.
Lock each stage's exit gate before advancing so listening feedback maps cleanly
to one cause and the per-node stem cache stays warm.

---

## Stage 0: Lock Scope, Form & Deliverables

Before writing notes, fix these invariants up front:

1. **Form & clock:** tempo, meter, key, and every section as a named `region`
   (`intro`, `verse1`, `pre1`, `chorus1`, `interlude`, `solo`, `final_chorus`,
   `outro`) so `maac analyze --section regions` and `--window region:<id>` work
   throughout production.
2. **One rhythmic grid:** declare one shared `groove` (or keep all parts
   straight); never mix hand-swung notes with a swing `groove`.
3. **Deliverable split:** decide early whether the user needs a single master,
   looped stems, or a **Guide + MR pair** (vocal/melody guide mix + backing MR
   without the guide voice).
4. **Sound tier:** start on portable offline tools first (Tier 1 built-in or
   Tier 2 `.sf2`/`.sfz` + IRs). Plan Tier 3 (`maac-rack` external AUv2/CLAP/VST3
   plugins) only if `maac-rack` and local plugins are actually installed on the
   user's machine.

---

## Stage 1: Bare Melody & Tempo Lock (User-Melody Gate)

*Run whenever the user supplies their own melody (notes, solfège, MIDI, or rough
recording). Skip if composing an original track from scratch.*

1. Transcribe or import (`maac import-midi`) into a dedicated melody pattern
   (`p_melody`) with a simple neutral instrument plus a light beat click.
2. Render a quick audition clip (`maac build` or `maac analyze --write-wav`) and
   ask the user to confirm **pitch, octave, rhythm, and BPM**.
3. **Exit Gate:** once confirmed, treat `p_melody` as **strictly immutable**
   across all later turns unless the user explicitly asks to edit notes.
   - Place counter-lines, fills, and harmonies on separate tracks.
   - If vocal/lead phrases overlap, route the entering voice to a second lead
     node (`melody_overlap`) summed into the lead bus so distorted amps never
     intermodulate.

---

## Stage 2: Hook / Chorus Prototype (Arrangement Gate)

*Never expand to 100+ bars before the core hook feels right.*

1. Arrange **only the core 8–16 bar chorus/hook** using shared `harmony` +
   per-instrument `voicings`, calibrated `std/studio/1.2.0` /
   `std/orchestra/1.0.0`, and velocity variation.
2. Match lead sustain to the melody: `std/studio/1.2.0` `electric_guitar` is
   plucked and decays on high sustained notes (`C5+`); use a sustained lead
   (e.g., `std/basic/1.1.0` `synth_lead` warmed to `brightness = 2800–3200Hz`,
   calibrated via `maac analyze --lead`) when long notes must carry over a full
   band.
3. Run `maac check` + `maac analyze --lead <lead:out> --write-wav chorus.wav --force --profile song`.
4. **Exit Gate:** user approves harmonic direction (chord mood, bass motion),
   groove feel, and lead audibility on the hook before expanding the rest of the
   song.

---

## Stage 3: Full-Song Expansion & Section Expression

1. **Expand form cleanly:** build out every `region` (Intro → Verse → Pre-Chorus
   → Chorus → Interlude/Solo → Final Chorus → Outro) with deliberate dynamic
   contrast across sections so the final chorus has musical and energetic lift.
2. **Guide vs. MR split (when needed):** keep a clean separation between the
   Guide score (includes vocal guide lead) and the MR score (backing only) via
   shared `library` imports (`maac sync-imports .`) or minimal isolated diff, so
   edits to arrangement/drums/bass stay identical across both versions.
3. **Iterate by window, not full song:** when polishing a solo, intro, or chorus
   transition, always render and analyze only that section with preroll:
   ```sh
   maac analyze song.maac --window region:solo --preroll 4 --lead lead:out --write-wav solo_preview.wav --force --profile song
   ```
   Leave the incremental per-node stem cache enabled (default; override path
   with `--cache-dir <DIR>`, avoid `--no-cache` unless debugging) so unchanged
   tracks reuse bit-identical cached `f64` stems.
4. **Performance expression pass:**
   - Shape arcs with `phrase` (`dynamics`, `pressure`), not per-note gain hacks.
   - Add `vary` humanization (negative `timing` draws at `0q` clamp cleanly to
     `0s` as of `v0.15.0`; still watch notes placed within `timing` ms *after*
     `0q`).
   - Add per-note `vibrato`, bends, `slur`/`slide` (strings/connected winds),
     `articulation` switches, and `velocity_ramp` builds.
   - For wide doubled guitars/synths, vary timing/voicing/timbre between L and R
     so `maac analyze` does not flag `unison_stereo_clone`.
5. **Exit Gate:** full-song structure, transitions, and expressive lines are
   approved before swapping sound sources or doing final mastering.

---

## Stage 4: Sound-Source Upgrade (Optional Tiered Step)

*Perform only after Stage 3 locks the notes and form, so timbre swaps don't hide
arrangement issues.*

- **Tier 1 — Built-in + Convolution IR (100% portable CLI):**
  - Keep `std/studio/1.2.0` / `std/orchestra/1.0.0` / custom `synth.*` graphs.
  - Add cabinet/body IRs inside `shared`/`effect` graphs with `synth.convolve/1`
    (48 kHz, up to 8,192 frames) and real room/hall/plate IRs on send buses with
    `fx.convolve/1` (48 kHz, mono/stereo/true-stereo pair, up to 10 s; keep
    `project.tail` >= IR + `predelay` to avoid `convolve_tail_clipped`).
- **Tier 2 — Offline Multi-Sampled `.sf2` / `.sfz` (100% portable CLI):**
  - Import local CC0/licensed `.sf2` or `.sfz` libraries with
    `maac import-soundfont ... --disk-media -o .` (packs into a single shared
    PCM atlas with `slice` references, preserving SFZ round-robin `rr_group` and
    `trigger = release` layers). Set `interpolation = cubic` or `sinc8` when
    transposing samples wide.
- **Tier 3 — Local External AUv2 / CLAP / VST3 Plugins (`maac-rack`, optional):**
  *Only use if `maac-rack` (from `studio/`) and local plugins are installed.*
  1. Discover and inspect installed plugins before writing rack JSON:
     ```sh
     maac-rack scan --kind inst
     maac-rack scan --kind fx
     maac-rack params "<plugin-id-or-name>" --filter cutoff
     ```
  2. Probe each candidate instrument with one test note to verify it produces
     audible audio, responds to CC1/keyswitches, and finishes async sample
     preloading within `--warmup-ms`:
     ```sh
     maac-rack probe "<plugin>" --note C4 --velocity 0.85 --cc1 96 --warmup-ms 1500
     ```
  3. Optionally freeze custom parameter state via `maac-rack save-state` and
     define `<song>.maac-rack.json` (`TrackInstrument`, `NodeInsert`,
     `MasterInsert`, `state_file`, `named_params`, `articulation_map`,
     `cc1_from_velocity`, `pitch_bend_range`, `gain_db`, `role: "lead"`,
     `param_automations`) while keeping `.maac` files pure and portable.
  4. Re-balance levels after every instrument swap — equal LUFS is not equal
     presence; re-verify `--lead` margins and per-section levels.
  5. Keep `maac-rack render`'s `rack-stems/` cache warm (pass
     `--no-plugin-cache` only when forcing a fresh plugin bounce).

---

## Stage 5: Diagnostics & Section A/B Mix Polish (Mix Gate)

Run a full-song measurement pass:

```sh
# Pure MaaC CLI:
maac analyze song.maac --section regions --lead lead:out --profile song --json > report.json

# Or hybrid external-plugin render + single-pass analyze:
maac-rack render song.maac -o mix_f32.wav --analyze --section regions --lead melody_lead --profile song --force
```

1. **Clear every actionable finding** (see triage table in
   [syntax-and-instruments.md](./syntax-and-instruments.md)):
   - Integrity & balance: `silent_note`, `pitch_mismatch`, `groove_mismatch`,
     `lead_under`, `exposed_noise`, `pump_unheard`, `true_peak_over`.
   - Arrangement & mix safety (`v0.15.0+`):
     - `automation_cuts_note`: downstream gain automation muted a sustaining note
       abruptly — smooth the fade or shorten the note.
     - `unison_stereo_clone`: opposite-panned tracks playing identical notes at
       0 ms spread — differentiate timing, voicing, or timbre.
     - `low_end_stereo`: excess sub-120 Hz side energy or poor bass phase
       correlation — mono/center sub-bass and kick, high-pass wide pads/guitars.
     - `convolve_tail_clipped`: `fx.convolve/1` IR + predelay exceeds
       `project.tail` — extend `project.tail`.
     - `climax_below_peak` (`info`): final chorus sits quieter than an earlier
       chorus — lift final-chorus arrangement density or level unless an
       anti-climax ending is intentional.
2. **Targeted section A/B listening:** when polishing a specific section (intro,
   solo, final chorus), render short **before vs. after** clips via
   `--window region:<id> --preroll 4` instead of making the user re-listen to
   the entire 3–4 minute track.
   - For blind A/B comparisons, send two pairs with swapped labels to eliminate
     order bias toward the second clip.
   - Do not enter unrequested timbre-tuning loops once the user approves the
     sound or no measurable fault remains.
3. **Exit Gate:** zero unresolved errors/warnings and user sign-off on problem
   sections.

---

## Stage 6: Final Mastering & Multi-Deliverable Export (Release Gate)

Choose the mastering path matching your render tier:

- **Pure MaaC (`maac deliver`):**
  - Place `fx.limiter/1` at `project.output` with `ceiling = -1.2dB` (leaving
    ~0.2 dB headroom below a `-1.0 dBTP` delivery limit so dither/PCM
    quantization never clips; use `-2.0dB` with `--loop-wrap`).
  - Define a `maac.production/1` delivery (`wav_pcm24le` or `wav_pcm16le` +
    explicit `dither`) and run:
    ```sh
    maac deliver song.maac --delivery release --output-dir out/ --profile song
    ```
  - Confirm `check_status: pass` in the delivery manifest.
- **Hybrid external-plugin mastering (`maac-rack render`):**
  - Export 24-bit mastered PCM directly using the built-in 4× oversampled
    ITU-R BS.1770-4 lookahead true-peak limiter:
    ```sh
    maac-rack render song_mr.maac -o out/song_mr.wav --format pcm24 --target-lufs -14.0 --ceiling-dbtp -1.0 --analyze --section regions --profile song --force
    maac-rack render song_guide.maac -o out/song_guide.wav --format pcm24 --target-lufs -14.0 --ceiling-dbtp -1.0 --analyze --section regions --lead melody_lead --profile song --force
    ```
  - Adjust `--target-lufs` to genre (`-16` to `-14` streaming pop/rock, `-18` to
    `-15` calm/acoustic/vlog, `-12` to `-11` loud electronic).

**Final Release Checklist:**
- Integrated LUFS within target range and `true_peak <= ceiling` (typically
  `<= -1.0 dBTP`).
- Every delivered variant (**MR** and **Guide**, or all game stems) independently
  verified with zero unexpected findings.
- Report final integrated LUFS, true peak, section loudness progression, and
  deliverable paths cleanly to the user.
