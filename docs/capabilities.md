# Implemented capability set

The foundation implements a bounded subset of MaaC/1. It does **not** claim
full Document, Performance, Core Audio, or Locked Render conformance. The language
specification remains authoritative; this page describes the implementation scope.

This inventory includes language behavior, reference-runtime algorithms, and
authoring and delivery tools. Its rows are not a language-completeness checklist.
The [language specification and conformance plan](design/language-specification-plan.md#current-priorities)
owns active priorities. Device capture, monitoring, playback and plug-in
hosting are outside MaaC.

The [Core Audio conformance audit](reports/core-audio-conformance-audit.md) records
processor coverage, confirmed discrepancies, and remaining profile obligations.
Coverage of every reference processor identifier is not a full-profile claim.
The [Document/Performance evidence map](reports/document-performance-evidence.md)
records scoped language obligations, public boundaries, and fixed test cases;
its execution record distinguishes inspected evidence from freshly run gates.

**Supported extension identifiers (§1.2):** `maac.production/1`, `maac.takes/1`, `maac.takes/2`

**Built-in schemas (§14.1):** each supported extension's schema is embedded. A
descriptor asset names it with `builtin = "<namespace>"` instead of a copied,
hash-pinned file; its identity is `@builtin/schema/<namespace>.json`, and
archives list it under `builtins` rather than as a member.

An `extension` with any other namespace, or a namespace that
`project.requires` does not list, is preserved for Document-only inspection
(parsing, the authored tree and its revision hash) and refused elsewhere, at its
`namespace` field: `E_CAPABILITY` for an unsupported namespace and `E_REFERENCE`
for one missing from `project.requires`. No execution identity is computed for
it. See the [unknown-extension decision](design/unknown-extensions-proposal.md).

| Feature | Foundation scope |
| --- | --- |
| Source | UTF-8, span-aware parsing, exact rational quantities, comments and source text retained in the parsed document |
| Patterns | Finite notes, [chords](../MaaC-1-Specification.md#82-chords), hits, messages and [audio leaves](pattern-audio.md), nested uses, repetition, stretching, cents transposition for notes, cut and spill. A chord member is addressed and overridden individually as `chord.k`. A chord can be strummed down or up, and can play a named `voicing`, its own or one that a use or placement supplies; a use or placement can instead supply a `harmony`, a timeline of chord names, with a part's `voicings` for each name, plus optional `harmony_offset` on `use`/`place` (entering mid-progression) and on `chord` leaves (harmonic anticipations and suspensions). `pick` plays chosen members of the pitches by position, so one arpeggio pattern follows every chord of a harmony. A pitch expression can add a named `vibrato`, a cycle repeated at a rate and depth after a delay, which compiles to the note's pitch curve. On an instrument with a bowed section, or whose voice declares `connected = true`, notes that touch on a track are [connected](../MaaC-1-Specification.md#83-connected-notes): a note continues the voice of the one before it, slurred or re-articulated, optionally sliding into it; envelopes with `on_join = restart` restart from their level on a re-articulated note. A note or chord can start `after` another, after an optional rest, so a line is written without adding up positions. A [phrase](../MaaC-1-Specification.md#93-phrases) shapes the events under it: its curves multiply their velocities and give its notes one continuous pressure and timbre, compiled to each note's own values |
| Arrangement | Explicit tracks and placements, stable occurrence addresses, final-state overrides, deletion and inserts. A placement may reference a named [groove](../MaaC-1-Specification.md#92-grooves), an exact bar-aligned swing map that can also lay the part back or push it ahead by up to 50 ms, and a named [`vary`](../MaaC-1-Specification.md#94-variation) that moves each event's velocity and timing by a seeded draw from its address, so repeats differ and the same seed always plays the same |
| Event query | [Exact score-window selection](windowed-event-query.md) on validated resolved artifacts, returning complete note gates or point events with source addresses, payloads, physical offsets and scheduled frames; source queries use full bounded compilation |
| Instance materialization | Explicit [private copies of a whole placement](materialize-instance.md), including repeated/nested occurrences and curve/tuning dependencies; complete event/source correspondence, atomic edits and inverses; structural identity changes are reported |
| Time | Step and linear-in-score tempo maps (including instant tempo jumps terminating a linear ramp), meter maps, global `bar` positions, independent physical offsets, certified ceiling scheduling |
| Pitch | Letter pitches, `key`, `degree`, `ratio`, Hz/kHz, explicit tunings |
| Per-note pitch | `core.sine/1` and reusable mono/stereo instruments (basic, acoustic, custom); cents curves; normalized, seconds and score clocks; step/linear interpolation and gate-end release holding |
| Per-note gain | `core.sine/1` and reusable mono/stereo instruments (basic, acoustic, custom); nonnegative amplitude curves on all three clocks; step/linear/exponential interpolation; simultaneous independent pitch |
| Per-note timbre | Voice graphs explicitly declaring `synth.timbre/1`; exact 0…1 curves on all three clocks; step/linear/exponential interpolation; independent pitch/gain coexistence and release holding |
| Per-note pressure | Voice graphs explicitly declaring `synth.pressure/1`; exact 0…1 curves on all three clocks; step/linear/exponential interpolation; independent pitch/gain/timbre coexistence and release holding |
| Automation | Global score/seconds clocks; step, linear and exponential interpolation; sample/event parameter rates; several automations per parameter that do not overlap; automations in a placement, timed from the placement or one of its events |
| Routing | Explicit mono/stereo audio graph and note/hit targets; no implicit channel conversions or mixers |
| Processors | `core.sine/1`, `core.kit/1`, `core.onepole/1`, `core.pan/1`, `core.sum/1`, `core.gain/1`, `core.fader/1`, `core.matrix/1`, `core.delay/1`, `core.noise/1` (mono/stereo); explicit delays permit causal feedback |
| Sample kits | Pinned raw float32 mono/stereo assets, native-rate one-shot playback, linear interpolation, natural tails and sample-rate level automation |
| Arranged audio | Top-level rate, warp-rate, and preserve-pitch warp clips (core `core.stretch.ola/1` reference stretch; module-asset stretchers refused); source-frame slicing, musical warp anchors, rate-mode speed/reverse/physical placement, gain, linear/equal-power fades, explicit routing and tempo-aware tails |
| Takes and comping | Required `maac.takes/1` or `maac.takes/2`: alternate mono/stereo assets, shared physical origins, disjoint frame regions validated against explicit rate-mode clips, atomic Protocol 2 selection edits and inverse history, and archived inactive alternates. V2 synchronizes named microphone-file lanes with individual source origins and one selection. MaaC does not capture from devices; takes are imported files. |
| WAV import and disk media | `maac import-wav` imports whole mono/stereo RIFF WAVs or nonempty frame crops from PCM16/24/32 and IEEE float32 into a relocatable source project with native float32 PCM and source/conversion provenance; `--retain-original` preserves the snapshotted WAV and `maac verify-import` checks it, the crop, and the current project closure. Opt-in `import-wav --disk-media` and `verify-import --disk-media` handle selected native PCM crops up to 1 GiB through private files. `check` and `build` accept `--disk-media` to verify and render hash-pinned native PCM beyond inline limits from private snapshots. `patch --disk-media [--profile song]` edits source against captured PCM with the existing Protocol 2 conflicts and inverses. The artifact DSP engine also supports opt-in disk-backed sampling of already-embedded PCM. |
| Reusable instruments | Named libraries, typed public controls, presets, independent polyphonic instances, voice and shared graphs; [kit instruments](instruments.md#kits) that play other instruments by hit key, with gates, choke groups, and parallel per-piece audio output ports (`:<piece_id>`) alongside `:out` |
| Effects | [Effects](instruments.md#effects): one shared-stage graph of `synth.*` nodes that processes the audio summed at a node's `in`, behind typed public controls with presets, automation and modulation; mono or stereo input and output; declared locally or exported by libraries and imported with a pin. Effects alone may hold a [delay line](instruments.md#delay-line) whose length is a parameter, counted in seconds or in quarter notes of score time, interpolated linearly, with feedback and damping inside the node, and a graph cycle may [close through its `in`](instruments.md#loops-through-a-delay-line), so a loop can hold a drive and filters; [balance and width](instruments.md#stereo-balance-and-width) work in effects and shared graphs, and a negative width mirrors the sides |
| Sound graphs | Versioned sine/saw/square/triangle/wavetable oscillators, zoned pitched sample playback with sustain loops (`synth.sample/1`), deterministic noise and recirculating plucked strings with pluck position, pick hardness and a pickup, a struck modal resonator bank with stretched, detuned partials, a bowed string section with its players and bodies (`synth.bow/1`), ADSR with linear or curved decay and release, note velocity and key sources, a constant per note drawn from its address (`synth.random/1`) and noise that starts afresh on each note, sine LFO, gain, low/high-pass one-pole filtering, a resonant key-trackable state-variable filter, anti-aliased `tanh` saturation with optional level compensation, mixing and panning |
| Modulation | Top-level typed control modulation of continuous sample-rate, note-on/note-off, and instrument reset parameters, score/seconds LFOs and automated constants; instrument feed-forward graph modulation, ADSR, voice phase, and shared-LFO reset capture, and sample-wise through-zero linear FM; no oversampling |
| Built-in instruments | 24 stereo exports in `std/basic/1.0.0` with four common controls, and the same plus the `drums` kit in `std/basic/1.1.0`; three separate `std/acoustic/1.0.0` guitars with six controls; `std/studio/1.0.0` electric piano, bass, pad and an eight-piece `drums` kit whose sound follows velocity, with levels calibrated to −20 LUFS, and the same plus an electric guitar and an acoustic piano in `std/studio/1.1.0`, with hissing hats in `std/studio/1.2.0`; `std/orchestra/1.0.0` violin, viola, cello and bass sections on `synth.bow/1` and a concert harp, calibrated to −20 LUFS; exact-version CLI/Rust discovery |
| Local dependencies | Explicit namespace aliases, transitive declaring-file resolution, SHA-256 source/WAV pins, project containment |
| Musical library reuse | Pinned pattern, curve, and tuning exports resolve in their declaring library and retain alias-qualified source provenance; caller tempo, placement, and global automation remain explicit. `maac.module-source/1` packages their source/asset closure. See the [musical contract](instruments.md#reusable-musical-declarations) and [scoped evidence](reports/musical-library-contract-validation.md). |
| Wavetables | Explicit mono WAV cycles, cyclic interpolation, adjacent-frame morphing and harmonic-limited banks |
| Pitched samples | `sample` declarations (up to 2,048): mono or stereo WAV (embedded within the shared 262,144-value budget) or mono or stereo core PCM carried as a plan audio asset, inline or `--disk-media` up to 1 GiB, or a composition/library private PCM atlas asset with optional `slice = [start frame, end frame]`; mono or stereo `synth.sample/1` nodes (up to 2,048 zones, 16 simultaneous active layers per note) with `linear`, `cubic`, or band-limited `sinc8` interpolation, note-on `offset`, optional forward sustain loop with `loop_crossfade`, velocity layers, deterministic round-robin (`rr_group`/`rr_index`/`rr_count`), release-trigger samples (`trigger = release`), connected-note zone crossfade (`on_join = crossfade`, `join_fade`), and linear or equal-power crossfades |
| Regions | Named score intervals retained as non-rendering metadata |
| Render | Reset-state offline rendering at 48 kHz, score-end releases, explicit tail, and reset-correct WAV excerpts that still execute through the complete plan |
| Export | Legacy build/render: Float32 WAV or overload-rejecting PCM16; `render` accepts paired reset-origin frame bounds for exact payload slices; production delivery also adds PCM24 and explicit seeded TPDF |
| Analysis for AI producers | [`maac analyze`](analyze.md) renders once and reports, per region or bar block and per source port, BS.1770-5 loudness, peaks and clipping positions, octave bands, stereo balance, correlation and mono loss, activity and shares of the output, and the noise floor and block range; per-note checks that each note sounds, is not buried in its band and, for lone notes, sounds at its written pitch; for each part named with `--lead`, its margin over the rest of its mix point; for each compressor and limiter, the gain it takes per section, and the master chain; how far each source's level dips over the beat, and whether a keyed compressor's pump reaches the output; a findings list from a versioned profile; and spectrogram and piano-roll PNGs |
| Native production | Project-level EQ, linked peak compression with external sidechains, eight-delay reverb; required `maac.production/1` |
| Named deliveries | Complete-graph master/stem capture; 44.1/48/96 kHz conversion; final-artifact loudness/sample-peak/experimental true-peak analysis |
| Interchange | Independently validated standalone plans: version 1 legacy, version 2 embedded graph/data/provenance, version 3 exact ramp timing recipes, version 4 embedded audio assets and kit nodes, version 5 rate clips, version 6 warp-rate clips, version 7 core control modulation |
| Native archive | `maac archive create/patch/verify/unpack` captures exact source/media closures. Versions 2–3 add linear checkpoints and retained original WAV imports; version 4 retains and explicitly reuses a verified whole-output freeze; version 5 journals an explicit entry edit and inverse; version 6 retains multiple WAV imports; version 7 journals a direct library edit; version 8 freezes and explicitly substitutes one native effect output, allowing bounded gain/pan edits on branches that cannot feed it in new freezes; version 9 groups independent native effect outputs, with opt-in partial reuse of eligible members; version 10 journals a bounded group of direct library edits with one generated entry repin transaction; version 11 journals edits to shared and transitive local sources with exact pin propagation; version 12 optionally retains verified native processor context. Older versions remain readable. External processor dependencies/state, broader invalidation, and overlapping frozen graph branches are not implemented. |

The normative [generic interchange v1 field contract](generic-interchange.md),
[generic schema](../schemas/interchange.schema.json), and [L4 corpus](../conformance/l4/)
define an additive lock/configuration/render-input family. The existing
production and instrument identity formats remain unchanged. The static
checker and focused tests cover the fixed schema/corpus relationships, and
independent semantic and harness reviews are complete for this bounded slice.
Generic Locked Render generation and verification are exposed through
`maac::generic_lock_normalization` and `maac::generic_lock` for the v1 lock family.
The single generator, `generate_generic_lock`, deterministically constructs
canonical Config, RenderInput, render-key, and Lock artifacts from typed caller-resolved
context and exact bytes, keeping optional evidence outside the render key; the verifier
independently validates the complete lock envelope without guessing unknown contracts.
Strict external descriptor parsing and owner-scoped locked dependency discovery are
implemented by `maac::external`.
`maac::generic_render` can execute a verified lock against an already-resolved built-in/core `Plan`; it requires the renderer's concrete engine identity, rejects non-null block schedules and external/state-pinned processors with `E_CAPABILITY`, renders from reset through the full locked interval, then applies crop/channel order and returns raw `pcm_f32le_interleaved/1` evidence. MaaC does not execute external processors, so this is not full Locked Render conformance.
Section 25 loss reporting and the initial MIDI 1.0 SMF adapter are implemented through
`maac::interchange`.

Message performance is resolved into retained transport events, including exact protocol/bytes, certified frames, and §6.1 dispatch ordering. Hosts must explicitly advertise a matching protocol for each target through `PlanArtifact::performance_dispatches`; the built-in Core Audio renderer has no raw-message adapter and therefore still returns `E_CAPABILITY`. Other recognized deferred execution features fail with `E_CAPABILITY`:
other processors, module-asset stretchers and other extensions. The bounded
MIDI 1.0 SMF adapter is an offline interchange export, not live MIDI transport.
Protocol 2 transactional editing is implemented through `maac::editing` and `maac patch` for
core compositions, hash-pinned local/built-in imports, reusable library sources and the recognized
production and take extensions. Candidate import edits are re-resolved and repinned atomically, and editing
preconditions use label-retaining N(A) with library/production descriptor defaults. Contracts for
external processors that the runtime itself does not implement still fail explicitly rather than
being approximated.
No deferred feature is approximated silently.

The [kit contract](core-kit.md) defines native hit scheduling, raw sample assets,
voice capacity, interpolation and standalone replay. The additive `*_artifact`
Rust APIs support versions 1–7 through opaque `PlanArtifact`; existing APIs keep
their supported versions. The bounded [WAV importer](media-import.md) reuses
ordinary audio-asset and clip contracts; reusable sample-kit library exports
remain outside this slice.

The [disk-media contract](disk-media.md) defines the opt-in process-local
profile and its separate native PCM byte budget. The [audio clip contract](audio-clips.md) defines rate-mode transport through
the same clock and graph. Clips remain independent of pattern note/hit events.
Tracks may group clips without an event target; grouping creates no routing.
The [warp-rate contract](warp-rate.md) adds ordered musical source-frame anchors
through the full tempo map, including the tail. Preserve-pitch warping uses the
core reference stretch. [Pattern audio leaves](pattern-audio.md) place rate and
warp clips inside patterns, summed at an explicit placement `out` port. Each
placement is one plan node, however many occurrences it holds.
The [native archive contract](editable-archive.md) defines portable source
closure capture and verification for current and selected historical
checkpoints. It preserves authored text and local dependencies, including
large native PCM, while requiring a matching built-in registry for built-in
imports.

The [core modulation contract](core-modulation.md) implements explicit control
edges, `core.lfo/1`, and `core.constant/1`. Score LFOs follow tempo and hold at
score end; seconds LFOs continue through the tail. Additive contributions follow
modulation-ID order and the target's final range policy. Controls remain distinct
from audio outputs. Event-rate targets capture the combined value at note-on or
note-off; instrument reset controls capture during preparation. Direct reset-control
automation and same-sample cycles are rejected.

The [tempo ramp contract](tempo-ramps.md) defines linear BPM in score position,
inverse-clock automation, and version 3 interchange. The CLI automatically
selects the plan version. Existing Rust entry points retain their step-only
contracts; additive `*_versioned` entry points support ramps. Exponential tempo
shapes remain invalid. Timing certification can fail with `E_TIME_PRECISION`
or `E_RESOURCE_LIMIT` instead of guessing a frame boundary.

The [per-note pitch guide](pitch-expression.md) defines the supported receivers,
curve clocks, instance transformations, and standalone-plan compatibility.
The [gain guide](gain-expression.md) adds independent swells and fades while
preserving voice state at zero gain. The [instrument gain guide](instrument-gain.md)
covers reusable graphs and the additional execution-work charge. The
[instrument pitch guide](instrument-pitch.md) explains bends, vibrato, and
base versus live node frequency validation; a [`vibrato`](pitch-expression.md#vibrato)
writes a periodic pitch shape in a few values. The [timbre guide](timbre-expression.md)
defines explicit graph opt-in and authored mappings; `core.sine/1`, graphs without
a source, and the frozen basic/acoustic libraries reject timbre with `E_CAPABILITY`.
The [pressure guide](pressure-expression.md) adds independent authored pressure
mappings with separate `synth.pressure/1` opt-in. All four expression kinds may
coexist when the graph declares both sources; frozen libraries remain unchanged.


The [take and comp contract](takes-and-comping.md), required capability
`maac.takes/1`, preserves explicit alternate membership and selection in source.
Selected regions must agree exactly with ordinary audio clips; saved plans
retain their resolved audio. [`maac.takes/2`](grouped-takes.md) adds complete
named microphone lanes, individual source origins, and atomic selection across
all lanes. V1 schema bytes remain unchanged; both versions may coexist. All
alternate assets remain pinned in source archives. Both capabilities coexist
with native production deliveries and use existing editing, conflict, inverse,
and disk-media paths.

The [native production contract](production.md), required capability
`maac.production/1`, has an **experimental implementation**. Native `fx.eq/1`,
`fx.compressor/1`, `fx.reverb/1`, `fx.convolve/1` (zero-latency partitioned
convolution IR up to 10 s, mono/stereo/true-stereo pair, plan version 8), and
the lookahead true-peak limiter `fx.limiter/1` support mono/stereo project-level
nodes, sample automation, private reset state, and explicit tails. The limiter
declares its lookahead as technical latency; `fx.convolve/1` has 0 frames
technical latency. Named master/stem
outputs retain sidechain and shared-effect context. Delivery supports 44.1/48/96
kHz, Float32/PCM24/PCM16 WAV, explicit none/seeded TPDF dither, and measurements
of the reconstructed final artifact. Failed requested limits retain completed
audio and produce a failed check result; they do not trigger automatic gain.

Analyzer `maac.analysis.bs1770-5/2` uses the approved single-stage four-times
Annex 2 true-peak profile. The [metering evidence](reports/production-metering-evidence.md)
records applicable current fixtures and the historical 16× profile comparison.
These results do not establish full ITU/EBU compliance or listening acceptance.
`scripts/check_production.py` remains a separate syntax/schema/arithmetic smoke checker;
Rust tests and external metering/SRC gates provide separate implementation
evidence. The [production delivery report](reports/production-delivery.md) records the
installed source/retained-plan, selection, publication, and failed-check audio
retention boundary. Native production leaves Core Audio obligations, grammar,
and the generic syntax-tree schema unchanged. Tempo ramps separately introduce
performance-plan version 3.

The implemented [project-entrypoint extension](project-entrypoint.md) adds
conventional `main.maac` discovery for source commands and explicit default/song
execution profiles. All 323 integrated tests and the installed entrypoint
checks passed. Full native song build and source-free retained rendering
produced identical WAV bytes; the [delivery report](reports/project-entrypoint-delivery.md)
records the evidence. It changes no import or source grammar
rules. The existing normative `core.gain/1` algorithm is implemented for
visible mono/stereo master gain. Its parameter is `gain`, not `level`; finite
gains above 1 are valid, subject to finite output and separate export headroom checks.

The [plucked-string contract](plucked-string.md) defines mono voice-only
`synth.pluck/1` and the separate three-guitar `std/acoustic/1.0.0` collection.
The [acoustic guide](acoustic-guitars.md) records authoring behavior and the
[delivery report](reports/acoustic-delivery.md) records numerical and installed checks.
Its private delay state does
not permit feedback edges in public audio or modulation graphs.

## Resource bounds

The baseline hard limits are 4 MiB per source or plan input, 64 nesting levels,
100,000 expanded note/hit events, 256 nodes, 4,096 bits per rational component, and 30 minutes
of rendered duration including tail. The engine supports 48 kHz and one or two
audio channels. Exceeding a bound is an explicit `E_RESOURCE_LIMIT` (unsupported
rates/channel capabilities use `E_CAPABILITY`). Additional bounds are:

| Resource | Limit |
| --- | --- |
| Source/aggregate plan objects | 200,000 |
| Audio connections and top-level modulation edges | 4,096 combined |
| Tempo points | 4,096 |
| Global automation, expanded per-note pitch/gain/timbre/pressure points, and warp anchors | 65,536 combined |
| Warp anchors per clip | 4,096 |
| Regions | 16,384 |
| Additional source mappings | 100,000 |
| Identifier | 128 ASCII bytes |
| Individual plan metadata string | 4,096 bytes |
| Aggregate plan strings | 4 MiB |
| Declared voices per sine node | 1,000,000 |
| Sum of target voice capacities over note/hit events | 5,000,000 |
| Pattern expansion work | 20,000,000 visits/repetitions |
| Bar, pitch and tuning indices | Signed 64-bit integers |
| Event `order` | Signed 32-bit integer |

The byte and aggregate limits apply together; reaching a note-count limit does
not guarantee that its serialized plan fits the file-size limit. Oversized
unreduced numeric operands are rejected before expensive integer parsing, even
when they would later cancel. The rational limit also applies during exact
arithmetic. `PlanLimits` permits callers to tighten the foundation limits.

The [instrument extension](instruments.md) additionally limits each source or
WAV file to 4 MiB, aggregate source bytes to 16 MiB, aggregate asset bytes to
16 MiB, source files and assets to 64 each, and import depth to 32. The source
object limit applies across the bundle. Embedded built-in source bytes, files,
objects and import depth count toward these limits; the reserved `@builtin/`
namespace cannot be supplied or shadowed by the caller.
Path keys and references are limited to 4,096 UTF-8 bytes; library version,
creator, and license metadata each have the same byte limit.

| Instrument resource | Limit |
| --- | --- |
| Reusable programs | 128 |
| Nodes / audio-plus-modulation edges per graph | 64 / 256 |
| Public controls per instrument | 64 |
| Aggregate graph nodes / edges | 1,024 / 4,096 |
| Embedded wavetables / raw samples | 64 / 262,144 |
| Cycle length / frames per table | Power of two, 8–2,048 / 1–32 |
| Voice capacity per instrument instance | 4,096 (default 64) |
| Aggregate declared voice graph node states | 262,144 |
| Conservative execution work | Default 500,000,000 normalized units; explicit song profile maximum 100,000,000,000 |
| Pluck delay cells | 8,388,608 f64 cells / 64 MiB payload; 2402 cells per pluck voice-node |
| Instrument expression execution charge | `17 + ceil(log2(point_count))` units per active voice frame for each attached pitch, gain, timbre, or pressure curve, additive when combined, including conservative release |
| Pluck execution charge | 16 units per sample visit plus 2402 initialization units per note per pluck node |
| Resonant filter and drive execution charge | 2 units per sample visit for each `synth.svf/1` or `synth.drive/1` node; every other graph node is 1 |
| Effect execution charge | An effect's graph for every frame of the render, at the graph charges above plus 2 units per input channel; a `synth.delay/1` is 1 unit per sample visit, or 2 on the score clock, and its line of `ceil(48000 · max) + 2` frames per channel counts against the production delay-cell limit |
| Modal bank execution charge | `ceil(modes × strings / 4)` units per sample visit for each `synth.modal/1` node; at most 64 modes and 3 strings |
| Bowed section execution charge | 23 units per sample visit for each player of a `synth.bow/1` node, and 10 more for each player's body; at most 16 players, and 16,777,216 string cells per instance |
| Pitched sample execution charge | 1 unit per sample visit for `synth.sample/1` with `linear` interpolation, 2 with `cubic`, and 4 with `sinc8`; at most 2,048 declarations/zones and 16 simultaneous active layers per note |
| Convolution IR execution charge | Zero-latency partitioned convolution (`synth.convolve/1` and `fx.convolve/1`) charges `ceil(paths × min(L, 128) / 16) + 2 × paths × tail_partitions` units per frame (`paths` = 1 mono, 2 stereo/broadcast, 4 true-stereo); at most 64 `impulse` declarations, 8,192 frames per `synth.convolve/1`, 480,000 frames (10 s) per `fx.convolve/1`, and 4,194,304 aggregate IR channel-frames (`max_convolution_ir_cells`) |

The filter and drive charges come from a release-build benchmark on an Apple
M1: 40 chained nodes of one kind in 16 held voices for 20 s. Per added node
and sample, including the engine's per-node overhead, gain took 19 ns, a one-pole filter
48 ns, a sine oscillator 146 ns, the resonant filter 208 ns and the drive
278 ns. The one-unit scale already spans gain to oscillators, so the new
charges round 1.4 and 1.9 times an oscillator up to 2. These times predate
the [render-speed pass](reports/render-speed.md), which removed much of the fixed
per-node cost; the charges are unchanged.

Execution work includes every note's gate and maximum possible release, bounded
by the render endpoint, plus shared effects throughout the full output. Caller
`PlanLimits` can tighten graph, table, state, and work limits. The 4 MiB plan
artifact limit applies alongside embedded-sample limits.

Core audio assets share the 4 MiB per-file, 16 MiB aggregate asset and 64-asset
bounds. Raw bytes count toward structural work; mapped assets and keys count
toward object/string limits. Kit execution charges each node for the complete
render interval and each hit for its natural lifetime clipped at render end,
including silent hits. See the [exact accounting](core-kit.md#kit-playback).

For source `check` and `build`, `--disk-media` permits hash-pinned native PCM
up to 1 GiB per file and 1 GiB aggregate, with at most 64 assets. It scans
every sample before rendering and reads a private snapshot through bounded
pages. The normal source, graph, duration, output, and plan limits remain in
force; the saved plan format does not gain external media references. See the
[disk-media contract](disk-media.md).
The opt-in `import-wav --disk-media` path uses the same PCM byte cap for its
selected decoded crop, and `verify-import --disk-media` rechecks retained
imports through bounded private files. Ordinary import and verification keep
the embedded asset limit.

The explicit song profile changes only execution work. Plan bytes, duration,
events, channels, rate, graph/voice states and pluck memory retain their existing
bounds. Composition checks validate the chosen work budget. No source/plan field
can elevate it, and retained plans require caller selection again. Execution
profiles are resource policies, not the language's conformance profiles.

Pluck memory counts declared instance voice capacities, including unconnected
pluck nodes, and is checked before runtime/ring allocation. Direct runtimes
independently enforce the same per-runtime ceiling. Muting does not discount
memory, initialization, or sample work. The new
`PlanLimits::max_pluck_delay_cells` field can tighten the ceiling and is not
serialized into plans; exhaustive Rust struct literals need the new field or
`..PlanLimits::default()`. Existing processor work weights remain unchanged.

## Production resource bounds

Native DSP uses the existing execution-work allowance. Per frame, EQ charges
`32 + 10*C` units, compression `24 + C + detector_channels`, and reverb
`96 + 40*C`, where `C` is the main width. Internal detection uses `C` detector
channels. Charges include every node throughout the complete interval and tail.
Reverb history is `15562 + C*(predelay_frames + 360) + 8` binary64 cells per
node. `fx.convolve/1` predelay (`0..=12,000` frames per channel) also counts
against `PlanLimits::max_production_delay_cells`, and aggregate IR storage
across all `synth.convolve/1` and `fx.convolve/1` instances is bounded by
`PlanLimits::max_convolution_ir_cells` (default 4,194,304 channel-frames). Core
delay adds `channels * frames` history cells and `2 * channels`
execution units per frame. `PlanLimits::max_production_delay_cells` defaults to
at most 4,194,304 cells (32 MiB payload) across all reverbs and core delays and
may be tightened by the caller.

Explicit multi-port capture accepts at most 256 port selections, including
duplicates, and charges `total_frames * sum(selected_channel_counts)` additional
copy-work units against the selected plan allowance before allocating capture
buffers. The ordinary single-master render API retains its existing budget
behavior. Production records allow at most 64 deliveries, 256 targets per
delivery, and 1024 targets in total. Production data participates in aggregate
plan object/string bounds and selected rational/identifier limits; source
identity evidence has a separate bounded payload within the plan byte budget.

`DeliveryLimits` separately defaults to two billion conversion/analysis work
units; `song` permits at most 100 billion. Both profiles retain 256 selected
targets, 2 GiB of spool data, 4 GiB aggregate disk use, and the 30-minute,
96-kHz maximum output-frame bound. Source/plan data cannot authorize larger
budgets. `--profile song` selects both the plan and delivery work allowances.

## Fidelity

Source timing and frame ceilings use exact rational arithmetic. DSP uses
binary64 values; WAV conversion is a separate export step. Determinism is tested
within one executable and environment. Cross-platform bitwise identity is not
claimed. Finite, non-silent samples are automated checks and do not substitute
for a listening review. The basic instrument names describe synthesized musical
roles, not recorded acoustic instruments. Noise uses a fixed, independently
reset per-voice xorshift32 sequence; see the [processor contract](instruments.md).
