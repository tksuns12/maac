# AI producer guide

How an AI can produce a finished track with MaaC: write source, render it,
perceive it through measurements and images, revise, master and deliver.
Every step below was used in the [T2](reports/ai-production-trial.md),
[T3](reports/ai-production-trial-t3.md), [T4](reports/ai-production-trial-t4.md),
[T5](reports/ai-production-trial-t5.md) or [T6](reports/ai-production-trial-t6.md)
production trial, and the pitfalls are ones those trials hit.

You cannot hear your own render. `maac analyze` is your measurement of what
you would otherwise hear, and the person you work for is the final judge of
anything a number cannot settle: timbre, annoyance and feel. Ask them to
listen before you call a track finished.

## 1. Plan before writing

- **Instruments.** Start from `std/studio/1.2.0`
  (`maac instruments --library std/studio/1.2.0`): its electric piano,
  acoustic piano, electric guitar, bass, pad and `drums` kit change timbre
  with velocity, and their levels share one calibrated scale. Use the
  `std/acoustic/1.0.0` guitars for picked acoustic parts; for strums, see
  the pitfalls below. For a guitar lead, set the electric guitar's
  `pickup = 0.3` and `tone = 3200Hz`, and automate its `drive` alone: the
  level holds. Leave its `vibrato` control at 0 and give held notes a
  `vibrato` of their own (see section 2).
  std/basic covers other roles, such as organ, strings, flute, bell and
  leads, with older synthesized timbres that ignore velocity except for
  loudness. Its guitars sound like a bass and its `finger_bass` has no
  pluck, so play those parts on std/acoustic and on std/studio's `bass`.
  For electronic music, build the sounds in the song from synthesis nodes,
  as [`examples/afterlight/afterlight.maac`](../examples/afterlight/afterlight.maac)
  does in 30 to 55 lines each: a kick from a sine with a fast pitch drop, a
  click and a drive; a supersaw from seven saws detuned by up to 30 cents
  and spread across the stereo field; a saw bass over a sub; a pluck whose
  low-pass snaps shut; and a noise riser.
- **Form.** Fix the tempo, the meter and the form in bars. Declare each
  section as a `region`, so the analysis reports per section by name.
- **Groove grid.** Choose one grid, straight or swung, for every part. For
  swing, declare one `groove`, such as `groove lazy { grid = 1/2q; ratio = 2/3; }`,
  write every part on straight positions, and give each placement
  `groove = &lazy`. The groove then moves an off-beat eighth at `x + 1/2q` to
  `x + 2/3q` and a sixteenth at `x + 3/4q` to `x + 5/6q`. At 90 bpm swung and
  straight eighths are 111 ms apart, which is plainly audible; mixing them was
  the trial's worst mistake.

## 2. Write compactly

- Write each chord as one `chord` leaf:
  `chord down { at = 0q; dur = 7/5q; pitches = [A3, C4, E4, G4]; velocity = [0.5, 0.45, 0.45, 0.42]; }`.
  Give `velocity` a list to voice it.
- Strum with `strum = down` or `strum = up`, not with offset lists. The
  strings are 8 ms apart unless `stagger` says otherwise, and `tilt` is the
  velocity change from the first string struck to the last:
  `strum = down; velocity = 0.78; tilt = -0.12;`.
- Name each guitar shape once as a `voicing`, such as
  `voicing d { pitches = [D3, A3, D4, F#4]; }`, and write the strum rhythm
  once. Chords without `pitches` play the voicing their `use` or `place`
  names: `use b2 { pattern = &strum_bar; at = 4q; voicing = &d; }`. `top = 4`
  keeps the upper four strings, as an upstroke catches them.
- Write each section's chords once, as a `harmony`, and each part's voicing
  for every chord once, as its `voicings`:
  `harmony verse_chords { length = 32q; chords = [(0q, "D"), (4q, "A"), (8q, "Bm"), (12q, "G")]; }`
  and `voicings piano_voicings { chords = [("D", &pno_d), ("A", &pno_a), ("Bm", &pno_bm), ("G", &pno_g)]; }`.
  Then place a one-bar rhythm of chords without pitches with `count`, the
  harmony and the part's voicings:
  `place piano_verse { pattern = &pno_pulse; track = &piano_notes; at = 16q; count = 8; harmony = &verse_chords; voicings = &piano_voicings; }`.
  Each chord plays the voicing for the chord sounding at its own position,
  and every part reads the same harmony. Use `harmony_offset = 16q` on a
  `place` or `use` to enter mid-progression, and `harmony_offset = 1/2q` (or
  negative) on an individual `chord` leaf for syncopated anticipations or
  suspensions. A rhythm that changes within a
  section is a short pattern of `use` lines. Name these objects by role,
  such as `verse_chords` and `piano_voicings`: a harmony called `bridge`
  clashes with a region of that name, and voicings called `piano` with the
  node.
- Give a melody vibrato and bends per note. Declare the vibrato once and
  name it from each held note's pitch expression, after a bend if the note
  has one:
  `vibrato guitar { rate = 11/2Hz; depth = 38ct; delay = 300ms; rise = 450ms; shape = up; }`,
  then `expression vib { kind = pitch; vibrato = &guitar; }`. `shape = up`
  only rises from the pitch, as a guitarist's does; voices and strings use
  the default `centered`. A bend is a seconds-clock curve that ends by the
  vibrato's delay: `points = [(0ms, -200ct, step), (40ms, -200ct, linear), (170ms, 0ct, step)]`
  picks a whole step low and pushes up. See
  [vibrato](pitch-expression.md#vibrato).
- Glide a synthesizer from note to note the same way: a seconds-clock curve
  that starts at the previous note's pitch, such as
  `curve glide_up_third { clock = seconds; points = [(0ms, -300ct, linear), (5/42s, 0ct, step)]; }`
  on a note a minor third above the one before. Give it about a sixteenth,
  here 5/42 s at 126 bpm: at 80 ms the listener heard no slide. Each note
  still starts its own voice. In a listening round that glided better than
  one long note bending through both pitches, so there is no need to merge
  notes for legato.
- Write orchestral strings for [std/orchestra](orchestra-instruments.md),
  whose sections play notes that touch as one line. Let the notes of a
  phrase touch, and a rest lifts the bow. Slur a short note into the bow of
  the long one before it with `slur = true`, and slide on the leaps and the
  falls with `slide = 80ms` to `200ms`:
  `note m4 { at = 11/2q; dur = 1/2q; pitch = A4; velocity = 0.7; slur = true; slide = 100ms; }`.
  The T6 violins had slides into ten of a phrase's eleven changes. Bow a
  pad two bars to a stroke, with the second chord slurred; chords join
  member by member. Velocity and pressure set the bow's dynamics, so swell
  a held note with a pressure curve. A pattern with `slur` or `slide` only
  plays on a bowed section: give the strings their own patterns.
- Write a melody as a line: give the first note of each phrase its `at`, and
  each later note `at = after(previous)`, or `after(previous, 1/2q)` after a
  rest:
  `note s2 { at = after(s1); dur = 1/2q; pitch = F3; velocity = 0.66; }`.
  No position needs adding up, and lengthening one note moves the rest of
  the phrase. In T7 a script computed all 2069 positions, and its own bug
  scooped 383 notes. A walking bass, a note a beat, writes the same way.
- Lay a part back with its groove, not with offsets on every note: give it a
  groove of its own with `delay`, such as
  `groove sax_feel { grid = 1/2q; ratio = 3/5; delay = 18ms; }`, and keep
  the band on one without. T7's saxophone sat 18 ms behind.
- Let a wind or a lead play its lines as lines. Give its voice
  `connected = true`, so notes that touch continue one voice, and give the
  envelopes of its attack, such as a tongue's noise, `on_join = restart`:
  a note without `slur` is tongued without a gap, and a slurred note only
  changes pitch. `slide = 60ms` glides into a note. Lay a phrase's notes end
  to end with `after`, and a rest breaks the line.
- Write rolls and risers with `count`, `stretch`, and `velocity_ramp`.
  `use sixteenths { pattern = &snare_once; at = 16q; count = 32; stretch = 1/4; velocity_ramp = (1/4, 1); }`
  plays a one-beat snare pattern 32 times, a sixteenth apart, ramping velocity
  linearly in exact rationals across the span (and you can also automate level
  on a bus: thirty-second notes pile up, and T5's first build was 5.6 LU louder
  than its drop). One riser note under a `normalized` gain curve can be
  stretched to every build.
- Calibrate custom instruments in one step with `maac calibrate song.maac`
  (default target `-20.0 LUFS` at velocity `0.7`, matching `std/studio`; pass
  `--pitch C2` for bass instruments or `--json` for multipliers).
- Audition one section quickly as WAV with
  `maac build song.maac -o chorus.wav --window region:chorus --preroll 4 --profile song`.
- Switch built-in and external articulations on a single node/track without
  splitting instruments: declare `articulation spiccato { params = { attack = 10ms; release = 180ms; vibrato = 0; }; }`
  inside the `node` (or `instrument`) and put `articulation = "spiccato";` on
  `place` or `use`. Connected bow joins break automatically at articulation
  boundaries, and `MaaC Arranger` / `maac export-midi` read the same field for
  keyswitches and UACC `CC32`.
- Let the bass follow the harmony too. Give it a voicing per chord of the
  root and its octave, such as `voicing bs_a { pitches = [A1, A2]; }`, and
  write its rhythm as chords with `bottom = 1` for the root and `top = 1`
  for the octave. The register stays yours, and no transposition needs
  working out.
- Arpeggiate with `pick`, which plays members by their position in the
  voicing, counted from 1. Give the arpeggio a voicing per chord, such as
  `voicing arp_fm { pitches = [F4, Ab4, C5, F5]; }`, write one cell of
  chords that pick, such as
  `chord n3 { at = 1/2q; dur = 1/4q; pick = 3; velocity = 0.58; }`, and
  place it with the harmony and the arpeggio's `voicings`. Each chord change
  then reaches the arpeggio too. `pick = [1, 3]` plays two members together.
  Give every voicing as many pitches as the highest pick; `maac check`
  names the chord and the voicing that falls short. A picked guitar part
  can follow the harmony the same way.
- Reuse a line at other pitches with `transpose` on `use`, in cents:
  `use d_bar { pattern = &g_bar; at = 4q; transpose = 700ct; }` plays a G
  pattern as D. Mind the range: a transposed shape keeps its spread, so a G
  shape from G2 moved down a fourth plays D2, below a guitar's low E (E2).
  "Morning Ferry"'s picking does this in its D and C bars; pick from a
  voicing per shape instead.
- Play drums from one kit node: import `std/studio/1.2.0`, add
  `node drums { instrument = &studio.drums; }`, and write `hit` leaves such as
  `hit k1 { at = 0q; key = "kick"; velocity = 0.85; }`. Keys are `kick`,
  `snare`, `clap`, `hat`, `open_hat`, `low_tom`, `high_tom` and `crash`; set
  each drum with `kick_level`, `hat_pan` and so on. Alongside `&drums:out`
  (the full mix), every kit also exposes per-piece parallel output ports such as
  `&drums:snare` and `&drums:kick` — tap `&drums:snare` straight into a reverb
  or delay send, route `&drums:kick` straight into a compressor `:sidechain`, or
  split pieces onto separate buses without splitting the kit into separate
  nodes.
- Connect everything to an explicit stereo `core.sum/1` bus.
- Name nodes by their role, such as `strum` or `picking`, not after an
  instrument library. Imports, nodes and every other top-level object share
  one ID namespace, so `node acoustic` next to `import acoustic` is
  `E_DUPLICATE_ID`.
- Vary velocity. On std/studio a harder note is brighter as well as louder,
  so accents and ghost notes change the sound; a part at one velocity sounds
  like a machine.
- Let a melody's repeats differ with a `vary`, not with copies of the
  pattern: `vary loose { seed = 7; velocity = 3/50; timing = 8ms; }` and
  `vary = &loose` on its placements. Every note moves by its own small
  amount, and each repetition differently; the same seed always gives the
  same performance. Write the accents you mean as velocities and let the
  variation scatter around them. In T7 velocities set by rule were heard as
  "too uniform". Change `seed` for another take. With `timing`, a note at the
  very start of the score can move to before it, and `maac check` then fails
  with `E_INTERVAL` ("resolved onset lies outside score interval"). Each note
  of a chord gets its own draw of plus or minus `timing`, so for a chord at the
  start most seeds fail (17 of 20 in a test, with `timing` at 20 ms and at
  2 ms alike): changing the seed or the amount does not help. Give the
  placement that starts the score a `vary` with `velocity` and no `timing`.
- Shape each phrase of a melody with a `phrase`, not a curve per note. Its
  `dynamics` curve multiplies the velocities written under it, and its
  `pressure` curve is one breath that every note reads in turn:
  `phrase p3 { at = 8q; length = 6q; dynamics = &arc; pressure = &rise_fall; }`
  with `curve arc { clock = score; points = [(0q, 0.92, linear), (4q, 1.08, linear), (6q, 0.95, step)]; }`.
  The curves count from the phrase's `at`, in the score clock, with `step`
  and `linear` segments. In T7 a breath per note sounded artificial and a
  breath through the phrase "less artificial"; arcs over each phrase won
  over velocities set by rule. Share a few curves among the phrases, and
  swell a held note within the phrase's own curve. A phrase around a `use`
  of a roll makes the crescendo across its repetitions. See
  [phrases](../MaaC-1-Specification.md#93-phrases).
- Mind the level scales. Every std/studio default puts a typical phrase at
  velocity 0.7 at −20 LUFS, so its instruments start balanced against each
  other. std/basic and std/acoustic use other scales: in the trial, the nylon
  guitar needed `level = 0.7` to match a std/basic electric piano at `0.11`.
  A line of single notes sits lower than the reference phrases, which are
  mostly chords. In tests with the std/studio `electric_guitar` at its
  defaults, eighth-note lines at velocity 0.7 measured 6 to 8 LU under the
  −20 LUFS reference, and a two-bar melody at velocities 0.5 to 0.62
  measured 12 LU under. Raise a lead's `level` (the default is 53/50 and the
  maximum 16; `level = 4` brought that melody to −20 LUFS), name it with
  `--lead` and let `lead_under` confirm the balance.
- Run `maac check` after each edit. Diagnostics name the object and field at
  fault; fix that field.
- Render with `maac build main.maac --profile song -o out.wav`. `build`,
  `compile` and `render` keep an existing output and fail with
  `E_OUTPUT_EXISTS`; pass `--force` to replace it.

## 3. Listen through measurements

```sh
maac analyze main.maac --section regions --lead melody:out --json > analysis.json
maac analyze main.maac --section regions --lead melody:out --write-wav out.wav --force --profile song   # measure + render WAV in one pass
maac analyze main.maac --source master:out --json   # faster, for loudness passes
maac analyze main.maac --images analysis/           # spectrogram and piano roll
maac analyze main.maac --window region:b --json     # one section, exact
maac analyze main.maac --window region:b --preroll 4 --json   # quick, approximate
```

- **Work section by section.** While you change one section, analyse it with
  `--window`; add `--preroll 4` for fast iterations. A preroll result is
  marked `approximate`, so finish with a whole-piece analysis.

- **Findings first.** Read `findings` before anything else. Fix every `error`
  and `warning`, or decide that one is intended. For example, a deliberately
  hard-panned mix triggers `stereo_imbalance`.
- **Balance.** Name the melody's node output with `--lead`. A `lead_under`
  warning means the median lead note sits 8.5 dB or more under the rest of
  its mix point, in the octave band where the lead is strongest. Raise the
  lead, or lower the parts that share its register. The lead source's `lead`
  object gives the margin per section: the trials' approved mixes sit at −2
  to +3 dB, and in a listening round the lead was buried at −10 dB. For the
  other parts, compare `max_short_term_lufs` of each `stem` per region.
- **Groove.** A `groove_mismatch` warning means parts disagree about swing.
  Usually a placement lacks the shared `groove` reference, or a part was
  written at hand-swung positions under a groove that swings them again.
- **Images.** Look at the PNGs. The piano roll shows form and register; the
  spectrogram shows density, low-end build-up and sections.
- **Duration.** Rendering runs at roughly real time, so batch several edits
  into one measurement pass. Dense synthesis costs execution work: T5's
  seven-saw supersaws used 8.7 billion units in 2:40. The default profile
  allows 500 million, so pass `--profile song`, which allows 100 billion, to
  every command on a whole song.
- **Excerpts for the listener.** To compare one change, compile each variant
  with `maac compile --profile song` and render the same section of each with
  `maac render --start-frame N --end-frame M`; a short clip per variant is
  quicker to judge than a whole track. An exact excerpt still executes the
  whole plan, so for quick listening add `--preroll-frames` (about two
  seconds or more than the longest reverb tail); it renders only the clip and
  is approximate.

## 4. Mix and master

- **Required capability.** `fx.compressor/1`, `fx.eq/1`, `fx.reverb/1` and
  `fx.limiter/1` are native production processors. The `project` must list
  `requires = ["maac.production/1"];`, or `maac check` fails with
  `E_CAPABILITY: native production processors require maac.production/1; hint:
  add requires = ["maac.production/1"]; to the project at <node>.type`.
- **Routing.** Use `send` buses into `fx.reverb/1` with `mix = 1`, plus a
  return gain.
- **Pumping.** Key an `fx.compressor/1` from the kick:
  `config = { channels = 2; detector = external; sidechain_channels = 2; }`
  and `connect kick_key { from = &kick:out; to = &pump:sidechain; }`. Run
  everything that should breathe through it, the lead included: in T5 a
  pump taking 4.3 dB on average went unheard under an unpumped lead and
  drums. A threshold of −32 dB, ratio 8, 1 ms attack and 220 ms release
  pleased the listener. Check the output's `beat_dip_db` in each section
  the pump should drive: the listener heard no pump at a dip of 5 dB and
  liked one at 12. A `pump_unheard` warning names a section under 8 dB; if
  the compressor's own output dips deep there, route more of the mix
  through it, and if not, deepen it. A pump lowers a drop's average level, so lower the
  breakdowns under it rather than push the limiter.
- **Effects.** Processing that the mix needs beyond EQ, compression,
  reverb and limiting is an [effect](instruments.md#effects): a graph of
  `synth.*` nodes placed as one node, whose `in` sums whatever feeds it.
  A drive on a drum bus, a filter, a chorus, a stereo part that leans or
  widens, all are effects. On a drive, set `reference` near the signal's
  peaks, about 1/4 for a kit at −20 LUFS; at 1 a quiet bus comes out up to
  `drive` times louder.
- **Tempo-synced delay.** Use a [`synth.delay/1`](instruments.md#delay-line)
  in an effect with `clock = score` and `time` in quarter notes, `3/4q` for
  a dotted eighth: it stays on the beat when the tempo changes, which a
  `core.delay/1` in frames does not. Give it `feedback` and `damping` for
  repeats that darken, and a `synth.onepole/1` after it to darken the first
  echo too. Return only the echoes and mix them in, as a send.
- **Echo loops.** For repeats that each get dirtier, thinner and darker,
  as a tape echo's do, feed the line's output back to its `in` through a
  drive and filters inside the effect: a
  [loop through the delay line](instruments.md#loops-through-a-delay-line).
  A `synth.width/1` of −1/2 in the loop makes each repeat cross the field.
  A loop gain above 1 runs away until the drive holds it, so automate it
  up for a swell and back down below 1. "Low Tide"'s `tape_echo` is one.
- **Desk moves.** Write each drop-out, ride or throw once, where the music
  is. A parameter can have several automations as long as they do not
  overlap, so one curve serves every drop of the same length:
  `automation bass_out_dub_1 { target = &bass_fader.params.gain; curve = &out_2_bars; at = 64q; }`.
  Write a throw into an echo in the placement of the hit it throws, naming
  the hit: in `snare_main`,
  `automation bar_14 { event = "9/s"; target = &snare_send.params.gain; curve = &snare_throw; }`
  opens the send on repetition 9's `s`. It moves with the placement, its
  groove and its overrides, and its level is its curve's, so raising every
  throw is one number. A negative `at`, such as `-1/8q`, opens the send
  before the hit. In T9 a dub's 27 throws were points counted by hand.
- **Master.** End the chain with an optional glue `fx.compressor/1` (ratio
  2–3, attack about 20 ms), then `fx.limiter/1` as the project output. Its
  `gain` sets the loudness and its `ceiling` caps the true peak. Raising the
  gain by 1 dB raises the integrated loudness by just under 1 dB until the
  limiter works hard, so measure, adjust and measure again. `maac analyze`
  reports what each compressor and limiter takes per section in its
  `dynamics` object.
- **Ceiling margin.** Set the ceiling about 0.1 dB under the delivery's
  true-peak limit. Dither and integer encoding can lift peaks by a hair: on
  "Late Window" a −1 dB ceiling measured −0.99999 dBTP and failed a −1 dBTP
  limit.
- **Lookahead latency.** The limiter delays its output by its lookahead (1.5
  ms by default). On the master this is harmless if the `tail` covers it. A
  stem that must stay aligned with the limited master needs a matching
  `core.delay/1`.
- **Noise.** Steady broadband noise, such as hiss, is far more noticeable than
  its loudness suggests, especially after compression. In the trial, hiss 27
  dB under the music still annoyed the listener, so leave it out unless asked.
  `exposed_noise` reports a steady stem that no note plays when it fills a
  band in the quietest passages.
- **Target.** About -16 to -14 LUFS integrated at no more than -1 dBTP suits
  streaming; calm genres can sit lower and dance music higher, about -11.

## 5. Deliver

Add a `maac.production/1` extension with a delivery and its limits. Its schema
is built in, so no file is copied:

```maac
asset schema { kind = descriptor; builtin = "maac.production/1"; }
```

[`examples/lofi/lofi.maac`](../examples/lofi/lofi.maac) shows the shape. Then run:

```sh
maac deliver main.maac --delivery release --output-dir out --profile song
# For seamless game-audio loops (folds reverb/release tail onto bar 1 + embeds RIFF smpl chunk):
maac deliver main.maac --delivery layers --loop-wrap --output-dir out --profile song
```

The manifest's `check_status` must be `pass`. Give the listener the WAV and
ask for a verdict.

To get one source alone as a WAV, to check a melody's pitches or to give the
listener one part, add a `stem` target to the delivery. Each delivery has one
`master` and any number of stems; a stem is exactly the output port it names,
and `maac deliver` writes `<delivery>.<target>.wav` beside the manifest:

```maac
extension deliveries {
  namespace = "maac.production/1"; schema = &schema; render_affecting = true;
  data = { deliveries = { solo = {
    rate = 48000Hz; resampler = "maac.src.kaiser/1";
    targets = {
      master = { role = master; output = &master:out; encoding = wav_pcm24le; dither = { type = none; }; };
      lead_stem = { role = stem; output = &lead:out; encoding = wav_pcm24le; dither = { type = none; }; };
    };
  }; }; };
}
```

`maac deliver main.maac --delivery solo --output-dir out --profile song` then
writes `out/solo.master.wav` and `out/solo.lead_stem.wav`. An AI model that
needed the melody alone once copied it into a second source file instead; a
copy does not prove that the song plays the same notes.

## 6. Pitfalls from the trial

| Symptom from the listener | Cause | Detection |
| --- | --- | --- |
| "The melody and the beat keep missing each other" | Some parts swung, others straight | `groove_mismatch`; count onset fractions from `query-events` |
| "A constant sssss in the background" | Low-level steady noise lifted by compression | `exposed_noise`; the source's `floor_lufs` and `block_range_lu` |
| A note never sounds, or a part is lost under another | A zero velocity or level; a part far under another in its register | `silent_note`, `buried_note`; `--notes` for each note |
| A part sounds out of tune | A sample's `root`, a detuned oscillator, a wrong transposition | `pitch_mismatch` gives the cents; ±1200 is an octave |
| "The instruments sound tacky" | std/basic synthesized timbres that ignore velocity | Not measurable; use std/studio and std/acoustic, and vary velocity |
| Lead melody gets lost | Melody 6 dB under the comping | `lead_under` with `--lead`; `buried_note` does not catch it |
| Lead drops in the quiet sections | Less amp `drive` also means less amp output | `lead_under` in those sections; give `synth.drive/1` a `reference`, or automate the level with the drive |
| The chorus does not lift | Glue and limiter flatten the louder section | Compare the master's `max_short_term_lufs` per region. Each processor's `dynamics.reduction_db` in the chorus minus the verse is what it takes from the lift. A flattened level alone is not the fault: in a listening round, a chorus that kept none of its lift still sounded fine because its arrangement built |
| "The acoustic guitar sounds cheap" | The std/acoustic/1.0.0 guitars start every string from the same full-band noise burst, at any velocity. Strummed in a full mix, they sound like a cheap synthesizer | Not measured. Define the guitar in the song, with velocity on the pluck's `hardness`, a pick `position` and body resonances, as [`examples/lantern/lantern.maac`](../examples/lantern/lantern.maac) does |
| "The guitar melody sounds like a synthesizer" | The electric guitar's `vibrato` control is one LFO on every note from note-on | Not measured. Set the control to 0; give held notes a `vibrato` with `delay` and `shape = up`, and bend some notes up from a whole step below (section 2). `pitch_mismatch` checks these notes against their expressed pitch at the pick |
| "It doesn't feel pumped" | The keyed compressor works, but the parts that carry the drop, such as the lead and drums, bypass it | `pump_unheard`; the output's `beat_dip_db` per section. `dynamics` gives what the compressor takes, not what the mix does. Route the lead through the pump; in T5 the output's dip went from 5 to 12 dB |
| "The violins sound like a keyboard" | Detuned saws through a filter, with each note its own voice | Not measured. Use the std/orchestra sections and write the lines connected (section 2). In T6 the connection between notes, a bow change and a slide, decided whether a line sounded played or electronic |
| "The harp sounds like a guitar", "metallic" | A harp built on `synth.pluck/1`, the guitar string; a `synth.modal/1` harp with `stretch` above 0, which rings like a bell | Not measured. Use `concert_harp` from std/orchestra, or a modal bank with `stretch = 0` |
| The balance changed after swapping instruments | A new instrument's calibrated level differs from the old one's in the song | Analyze both versions with `--section regions` and a `--source` for each part, and set each part's level so its sections read as before; in T6 the violins came out 7.5 dB louder. Then check the melody with `--lead`: equal loudness is not equal presence. T6's bowed violins, as loud as the saws they replaced, sat 6 dB under the accompaniment and sounded like background until they were raised 6 dB |
| `E_DUPLICATE_ID` on a node | Imports, instruments, nodes and the project share one namespace | Name nodes by role (`violins`) and import aliases apart (`orch`); T6 hit this with `flute`, `orchestra` and the project |
| "The glide doesn't slide" | The glide is too short: 80 ms at 126 bpm | Not measured. Give it about a sixteenth |
| True peak over the limit after a sound change | Plucked attacks through compressors standing in for a limiter | `true_peak_over`; master through `fx.limiter/1` with its ceiling under the limit |
| "Too uniform", "it gets louder and softer in a pattern" | Velocities set by rule, one envelope on every note, repeats played verbatim | Not measured. Accent by hand, shape each `phrase`, and give the part a `vary` |
| Fundamental drops when layering `synth.sine/1` onto `synth.saw/1` | `synth.saw/1`'s harmonics are `-2/(pi*k)` while `synth.sine/1` is `+1`, so at `phase = 0` they oppose | Set `phase = 0.5` on `synth.sine/1` to reinforce the saw's fundamental (T7 F63) |
| b wins every blind pair | The second clip heard is favoured: in T7 b won 11 of 13, and later both pairs of the same two versions with the letters swapped | Send each comparison as two excerpts with the letters swapped, and ask the listener to play each pair both ways round |
