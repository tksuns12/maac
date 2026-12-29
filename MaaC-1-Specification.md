# MaaC/1
## Declarative music and production language — proposed specification, draft 1.0

**Status:** Original design proposal, 7 September 2026. This is not an existing standard, shipping product, or claim of compatibility with an existing renderer. MaaC is a working name. Normative language defines the proposed behavior; it does not imply that a complete implementation accompanies this document.

**Purpose:** Describe a finite musical performance and its production state as inspectable, typed, addressable source. A human, visual editor, or language model may author the same document. No model is required to interpret or execute it.

**Central rule:** Every render-affecting value must be an explicit value, a formally defined transformation, or a reference to an identified implementation or immutable asset. Subjective instructions are not executable language constructs.

**Design guidance:** The [project design principles](docs/design/design-principles.md)
guide future evolution of the musical core, libraries, engine extensions, and
tools without changing this specification's existing conformance requirements.

---

## 1. Scope and terminology

MaaC represents notes, timed triggers, expression, reusable patterns, arrangement, recorded audio, automation, modulation, instruments, processing, and routing. It does not require a piece to be electronic, tonal, repetitive, or in twelve-tone equal temperament.

`MUST` is a conformance requirement; `SHOULD` allows a documented exception; `MAY` is optional. The statements in sections 2–26 are normative unless marked otherwise. Examples are illustrative unless designated as conformance vectors.

The language is declarative data with finite composition operations. It has no arbitrary JavaScript, network access, unbounded loops, implicit humanization, natural-language effects, or model calls. An external program may generate a document; its generated document, not that program's intention, is what MaaC executes.

There are three distinct representations:

1. **Source graph:** Named definitions and instances, including reusable patterns and explicit overrides. This is the editable authority.
2. **Resolved performance:** A finite set of scheduled events, expression functions, audio transports, and a processing graph. This is a derived, queryable view with source addresses.
3. **Render artifacts:** Audio, analysis, or exported interchange files, accompanied by a manifest. These are derived from a source graph, dependencies, and an execution environment.

A source-preserving editor also maintains a concrete syntax tree for comments and formatting. It MUST NOT flatten an entire source document merely to display or edit one note.

### 1.1 Deliberate exclusions

The core does not standardize engraving, lyric typography, interactive clip-launching decisions, arbitrary synthesis algorithms, or every manufacturer's plug-in parameters. Recorded performances and any decisions made during live use must be captured into finite events or audio to become a closed MaaC performance.

These exclusions do not mean that a project cannot use complex synthesis, time stretching, or a plug-in. Those are represented through the typed processor interface in section 17, with explicitly identified dependencies. The core defines several fully specified reference processors in section 18.

Labels such as `chorus` may name a region. A label has no acoustic behavior. Fields such as `mood`, `energy`, `make_better`, and `genre` are not accepted by any core object.

### 1.2 Conformance profiles

- **Document:** Parse, preserve, validate, normalize, and edit all core document types. Unsupported required extensions must be reported.
- **Performance:** Additionally resolve finite pattern instances, pitches, timing, expression, and automation. No audio engine is required.
- **Core Audio:** Additionally execute every reference processor in section 18 and the core audio-asset/transport profile.
- **Locked Render:** Additionally verify the dependency and execution manifest. This is an environment-qualified reproducibility claim, not a promise that arbitrary platforms produce identical bytes.

An implementation states its profiles and its supported extension identifiers. A Document implementation MUST NOT advertise audio rendering merely because it can store an opaque processor state.

### 1.3 Implemented local sound-library extension

The normative [reusable library and instrument contract](docs/instruments.md)
defines this repository's local-library extension: library documents,
hash-pinned imports, reusable patterns, curves and tunings, instruments,
kit instruments played by hit key, effects that process the audio at a node's
`in`, presets, explicit WAV wavetables, zoned pitched samples (mono or stereo WAV,
core PCM files, or a composition's own audio asset) with velocity layers and
key/velocity crossfades, and versioned `synth.* /1` voice/shared
processors, including note velocity and key sources and curved envelopes. It specifies declaration and namespace rules, musical reference
ownership, public control interfaces, synthesis behavior, and resource limits.
Importing musical definitions retains the consuming composition's tempo,
meter, placement, and target bindings. These declarations opt into the
extension; they do not change existing core processor behavior. The
[capability matrix](docs/capabilities.md) identifies the implemented subset,
and [performance-plan versions 1, 2 and 3](docs/performance-plan.md) define the
separate rendering interchange format.

The normative [plucked-string implementation contract](docs/plucked-string.md)
adds the approved `synth.pluck/1` internally stateful string processor and the
separate `std/acoustic/1.0.0` guitar library. It fixes excitation, fractional
delay, live tuning, decay, strict plan fields, and memory/work accounting before
implementation. It preserves source grammar, core processor and plan versions,
public graph DAG rules, and frozen basic-library bytes. Numerical verification
and user listening acceptance remain separate from this design approval.

The separate `std/studio/1.0.0` library builds an electric piano, bass, pad
and drum kit from the instrument contract's velocity and key sources, curved
envelopes, resonant filter and drive. `std/studio/1.1.0` adds an electric
guitar and an acoustic piano built on the plucked string's excitation and
pickup, the drive's level compensation and the `synth.modal/1` resonator
bank. `std/studio/1.2.0` gives the two hats a drive and noise so that they
hiss instead of ringing at a pitch. It is reusable library content under
the same extension and changes no core semantics.

### 1.4 Native production extension

The normative [native mixing and delivery contract](docs/production.md) defines
the explicitly required capability `maac.production/1`: native `fx.eq/1`,
`fx.compressor/1`, `fx.reverb/1`, and `fx.limiter/1` nodes, plus named
master/stem deliveries,
resampling, encoding, and final-artifact loudness analysis. These processors
use existing `node` syntax and require no external executable implementation
asset. Named deliveries use an existing render-affecting `extension` object
with a self-contained [schema](schemas/production.schema.json), either hash-pinned or
named as a built-in descriptor (§14.1).

This capability preserves `maac 1` semantics and all Core Audio conformance
obligations; supporting it does not establish Core Audio conformance. The
grammar, generic syntax-tree schema, and implemented performance-plan versions
remain unchanged. An **experimental Rust implementation** and runnable
[example](examples/production.maac) are available. The bounded
[fixtures](conformance/production-conformance.json) remain specification evidence; they do
not establish rendering or listening conformance. Analyzer
`maac.analysis.bs1770-5/2` selects the approved single-stage four-times Annex 2
true-peak profile. See the applicable fixture evidence and historical 16×
comparison in the [metering report](docs/reports/production-metering-evidence.md).

## 2. File format and lexical rules

The recommended source extension is `.maac`. Files are UTF-8. A file begins with:

```maac
maac 1;
```

Whitespace is insignificant outside strings. `//` starts a line comment. `/* ... */` is a non-nesting block comment. Semicolons terminate fields; object blocks do not require a following semicolon. Strings use JSON string escapes. An identifier matches `[A-Za-z_][A-Za-z0-9_]*` and is case-sensitive. Identifier length is at most 128 ASCII bytes. Unicode may appear in string labels, not identifiers. The header keyword `maac` and a letter pitch token (§7) end only at an identifier boundary: neither may be followed directly by `[A-Za-z0-9_]`. Thus `maac1;` is not a header, and `C4x` is the identifier symbol `C4x`, not the pitch `C4` followed by `x`.

Numbers are signed integers, finite decimals, or fractions with a strictly positive integer denominator. Decimal syntax requires digits on both sides of a decimal point: use `0.8`, not `.8`. Exponent notation, NaN, infinity, and negative zero in canonical output are forbidden. A fraction such as `1/3q` means `(1/3) × one quarter-note unit`; it does not mean division by a unit-bearing value.

Object syntax is uniform:

```maac
kind identifier {
  field = value;
  child_kind child_identifier { field = value; }
}
```

Values are numbers, quantities, strings, booleans, symbols, references, ordered lists, ordered tuples, unordered records, or one of the closed set of constructors defined in section 3. General expression evaluation is not part of v1.

```maac
length = 4q;
points = [(0q, 120bpm, step), (16q, 128bpm, step)];
params = { attack = 5ms; level = 0.2; };
target = &synth:events;
```

Top-level identifiers are unique across all kinds. Child identifiers are unique within their parent. A field and child of the same name within a parent are forbidden. Declaration order does not determine meaning. Duplicate fields, duplicate IDs, unknown core fields, and unknown core kinds are errors.

### 2.1 Conventional project entrypoint

A project SHOULD use `main.maac` as its master composition source, with one
`project`, visible final routing/gain, and its full arrangement. Existing
declaration order remains unrestricted and forward references remain valid;
existing explicit source filenames need not be renamed. Imports remain
library-only and do not merge compositions.

The normative [project-entrypoint contract](docs/project-entrypoint.md) defines
`check`, `compile`, and `build` entry selection: omitted input selects
`cwd/main.maac`; directory input selects that directory's `main.maac`; explicit
file input remains compatible. It also defines caller-selected default/song
execution allowances, separate from §1.2 conformance profiles, while preserving
all other bounds and the source/plan versions. The
[entrypoint delivery report](docs/reports/project-entrypoint-delivery.md) records the
implemented contract's integrated checks and native source-free render evidence.

## 3. Values and types

### 3.1 Exact values

All source numbers are exact rationals. The canonical authored graph reduces
each rational to numerator/denominator form without changing authored field
presence or the spelling of a typed unit. A denominator of zero is a syntax or
type error. This applies to decimals too: `0.1` is exactly `1/10` before DSP
conversion.

| Type | Surface form | Semantic / execution rule |
|---|---|---|
| Dimensionless number | `0.8`, `3/2` | Reduced rational |
| Musical duration or position | `4q`, `1/3q` | Quarter-note units |
| Physical duration or position | `20ms`, `1.25s` | Seconds; `1ms = 1/1000s` |
| Sample-frame coordinate | `48000frame` | Integer frame count; asset or engine context required |
| Frequency | `440Hz`, `1.5kHz` | Hz; `1kHz = 1000Hz` |
| Tempo | `120bpm` | Quarter notes per minute |
| Pitch interval | `700ct` | Cents |
| Logarithmic amplitude | `-6dB` | Numeric dB, amplitude multiplier `10^(dB/20)` |
| Pitch | `C4`, `key(60)`, `degree(7, &tuning)`, `440Hz` | Section 7 |
| Reference | `&riff.n1`, `&synth.params.level`, `&synth:out` | Resolved typed address |

`q` never changes meaning with the meter. In 6/8, one bar is `3q`, not `6q`. The language has no context-dependent naked “beat” unit and no `bar` duration unit.

The authored graph preserves explicit unit tags such as `ms`, `s`, `q`, and
`Hz`, including when their rational values are equivalent. A normalized
execution view may convert those quantities to common units.

Clock positions and durations are distinct semantic types even where their literals look the same. Adding a position to a position is not an implicit operation. Units are not inferred from a field name. `at = 4;` is invalid where musical or physical time is required.

### 3.2 Constructors

The only core value constructors are:

- `key(k)`: integer twelve-tone key index, with key 69 at 440 Hz. Not restricted to a MIDI transport range.
- `degree(k, &tuning)`: integer index into an explicitly declared tuning.
- `ratio(r, f)`: positive dimensionless frequency ratio times a positive frequency literal.
- `bar(b, u)`: musical position from a one-based bar number and a one-based, possibly fractional, denominator-note position within that bar, using the project's meter map.
- `after(id, rest)`: the pattern-local position where note or chord `id` of the same pattern ends, after an optional nonnegative `q` rest (§9).

For `bar`, `b` is any integer, `u` is rational, and `1 <= u < numerator+1`. Bar 1 begins at `0q`; bar 0 is the preceding bar. The next bar is addressed as `bar(b+1, 1)`, not by an out-of-range beat. `bar(...)` is allowed only in global score-position fields, not pattern-local positions or durations. Semantic normalization lowers it to exact `q` in the separate execution view. Lowering it into the authored source is an explicit edit that adopts the current meter resolution; it is never silent, and a later meter edit does not re-resolve the resulting `q` address.

No other function name is executable core syntax. In particular, `random()`, `humanize()`, and `generate()` do not resolve inside a core document.

### 3.3 References

`&a.b` addresses a child of `a`; `&a.params.x` addresses a processor parameter. `&a:out` addresses a named port. References are absolute within the single file, not relative to the source line. A reference must resolve to the expected type.

Under the §1.3 library extension, `&alias.name` also addresses a top-level
export through an import declared in the reference's owning document.
Imported definitions keep that document's reference context; their references
do not resolve against caller declarations. The
[library reference rules](docs/instruments.md#reference-ownership-and-caller-context)
distinguish direct imports from transitive dependency provenance.

A processor may have a port and parameter with the same local name because the colon and `.params.` addresses disambiguate them. IDs are identities, not display names. Renaming a display label does not rename the object. An explicit ID rename must update every reference atomically.

## 4. Core object inventory

A core composition has exactly one `project`. A §1.3 library instead has one
`library` and no `project`, with the restricted declaration inventory defined
by that extension. Other top-level kinds in a core composition are:

| Kind | Function |
|---|---|
| `tempo`, `meter`, `tuning` | Musical coordinate systems |
| `groove` | Named swing map that placements reference (§9.2) |
| `vary` | Named, seeded departure of velocity and timing that placements reference (§9.4) |
| `voicing` | Named pitch list that chords play (§8.2) |
| `harmony`, `voicings` | Named timeline of chord names, and a part's voicing for each name (§8.2) |
| `vibrato` | Named periodic pitch shape that a pitch expression adds (§8.1) |
| `pattern` | Finite reusable event content |
| `track`, `place` | Event destinations and arrangement instances |
| `curve`, `automation`, `modulate` | Expression and parameter functions |
| `asset`, `audio` | Immutable external data and arranged audio transports |
| `node`, `connect` | Processors and explicitly typed routing |
| `region` | Named score interval, without playback behavior |
| `extension` | Namespaced data governed by a required external schema |

Nested pattern kinds are `note`, `chord` (§8.2), `hit`, `message`, `audio` (§9.1), `use`, and `phrase` (§9.3). A `note` may contain `expression`. A `place` may contain `override`, `insert` and `automation` (§12.1). An `insert` contains exactly one `note`, `hit`, `message`, or `audio`. These nesting locations are exclusive unless an extension schema explicitly adds another location.

All objects may carry the optional string field `label`. No other implicit fields exist. The field definitions below specify defaults. Defaults are expanded into the normalized source graph, not silently chosen by a host.

## 5. Project and global maps

```maac
project demo {
  score = [0q, 32q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  tail = 2s;
  seed = 1;
  requires = [];
}

tempo clock {
  points = [(0q, 120bpm, step)];
}

meter metre {
  points = [(0q, 4, 4)];
}
```

`score` is a required ordered pair `[start, end]` of musical positions with `start < end`. Negative start times permit pickups and explicitly represented preroll. `rate` is a required positive integer Hz value. The reference audio profile must support 48000 Hz; additional rates are implementation capabilities, never silent substitutions.

`tempo` and `meter` are required references. `output` is an audio-output-port reference, optional only for Document/Performance-only projects. `tail` is a nonnegative physical duration, default `0s`. `seed` is an unsigned 64-bit integer, default 0. `requires` is a list of exact extension identifiers, default empty.

Rendering begins from reset processor state at `score.start`. There is no inferred prehistory. New score events may begin only in `[score.start, score.end)`. Held notes are released at score end; one-shot and effect tails may continue during `tail`. Automation freezes at its score-end value during the tail; sources whose transport ends before that remain silent. No new hit, message, or note-on is issued during the tail. At tail end output stops without an implicit fade or limiter.

Source event durations may extend past score end, but effective note-offs are truncated there. An effective note-on outside the score is an error, not an automatically relocated event. A partial render is an exact crop of the full performance from its reset origin, or an equivalent verified checkpoint render. Seeking MUST NOT reset an instrument at the crop boundary and pretend the result is equivalent.

### 5.1 Tempo map

`tempo.points` is a nonempty list `(q_position, positive_bpm, shape)`, strictly increasing in score position except that two adjacent points may share a score position `q` when terminating a `linear` ramp and immediately jumping to a new tempo: `points[i].q == points[i-1].q` is permitted iff `i >= 2`, `points[i-2].q < points[i-1].q`, `points[i-2].shape == linear`, `points[i-1].shape == step`, and `points[i].bpm != points[i-1].bpm`. In that case `points[i-1]` provides the right endpoint of the incoming ramp and `points[i]` sets the instantaneous tempo and outgoing shape at `q` (right-continuous: `B(q) = points[i].bpm`). Shape is `step` or `linear`; the last shape must be `step`. Shape describes the outgoing interval. Before the first and after the last point, the nearest endpoint tempo is held.

Let `B(q)` be the resulting positive quarter-notes-per-minute function. The
absolute physical-time origin is `T(0) = 0`. Absolute physical time is:

`T(q) = integral from 0 to q of 60/B(x) dx`.

For a project, define the reset origin `O = T(score.start)` and the project
end `E = T(score.end)`. At sample rate `rate`, engine frame `n` represents the
physical instant `O + n/rate`. The map and any absolute seconds anchors use
`T(0) = 0` independently of a project's reset origin `O`.

For a step segment of length `d`, elapsed seconds are `60*d/B`. For a linear-in-score-time segment starting at `a` with tempo `Ba` and slope `k` bpm per q:

`T(q)-T(a) = 60/k * ln((Ba + k*(q-a))/Ba)` when `k != 0`.

The constant-tempo formula applies when `k = 0`. “Linear tempo” never means linear in seconds. `T` is strictly increasing and invertible. All later score/seconds conversion uses this one map.

### 5.2 Meter map

`meter.points` is a nonempty list `(q_position, numerator, denominator)`. The first point is at `0q`; subsequent points are strictly increasing and must occur on bar boundaries under the preceding meter. The numerator is a positive integer. The denominator is a positive power of two, at most 1024. Meter before zero is the first meter extended backward.

A bar occupies `numerator * 4/denominator` q. Meter is a coordinate and display structure; it does not quantize events, alter tempo, or imply accents. Independent pattern lengths provide polymetric playback even though the core has one global bar-numbering map. Track-specific printed meter is an engraving extension, not another conflicting physical clock.

## 6. Time, offsets, and scheduling

Score event intervals are half-open `[on, off)`. Positive note duration is mandatory. Simultaneous notes need not have distinct pitches. Their identities remain distinct even when they share a receiver and key.

A note has independent physical `onset_offset` and `release_offset`, both default `0s`. After all existing pattern transforms, pattern/use/placement cuts, and occurrence edits, let `q_on` and `q_off` be the final musical coordinates before project-end clamping. Inherited cuts occur before occurrence edits; an occurrence override's final duration is not recut.

`on_seconds = T(q_on) + onset_offset`

`raw_off_seconds = T(q_off) + release_offset`

`off_seconds = min(raw_off_seconds, E)`.

These effective-time checks are additional to source-coordinate and placement validation. A valid event must satisfy `O <= on_seconds < E` and `off_seconds > on_seconds` before the existing frame-ceiling and subsample validation; otherwise it is `E_INTERVAL`. Project-end truncation happens in physical time after applying `release_offset`: preserve `q_off` until this calculation, and do not first clamp it to `score.end`. To delay an entire note by 20 ms without changing its physical gate length, set both offsets to `20ms`. Changing only onset offset changes the gate length. A hit or message has only onset offset.

For example, at 120 bpm a score ending at `1q` has `E = 0.5s`. A valid event whose raw `q_off` is `2q` and whose `release_offset` is `-250ms` has `raw_off_seconds = 0.75s` and therefore `off_seconds = 0.5s`. If a pattern/use/placement cut changes `q_off` to `1q`, the cut is applied in score time before the release offset, so `off_seconds = 0.25s`.

Physical offsets are not multiplied by a pattern's musical stretch. They are not fractions of a beat. Moving a note across a tempo change recomputes `T` before offsets are applied.

### 6.1 Sample scheduling

For event physical time `t`, the engine frame relative to the reset origin is:

`frame(t) = ceil(rate * (t - O))`.

An event is never scheduled earlier than its specified physical time. The quantization error is less than one sample period. Core events are processed at the start of their scheduled frame, before that frame's output sample is calculated. A positive physical gate that collapses to zero frames is `E_SUBSAMPLE_NOTE`; a renderer must not silently lengthen it.

At one frame, order is: parameter evaluation, `message` events, note-offs, then note-ons and hits. Equal-class events sort by explicit `order`, then stable event address in unsigned UTF-8 byte order. `order` defaults to zero. Initial per-note expression is part of note-on state, not a later unaddressed controller event. This deliberately specifies what happens when distinct sub-sample times quantize to the same frame.

Frame calculation is mathematically defined, not “whatever double precision produces.” Step-tempo rational cases must use exact arithmetic. Other conversions must establish the correct ceiling, increasing precision where needed; inability to establish a boundary is `E_TIME_PRECISION`, not permission to guess. Floating-point DSP output is a separate concern.

Continuous automation is evaluated at the physical sample instant and converted back with `T^-1` when it uses a score clock. Its step transitions therefore take effect at the first sample at or after their specified time, matching the scheduling rule.

## 7. Pitch and tuning

`C4` is key 60. `A4` is key 69. The formula for an integer key `k` is:

`frequency(k) = 440 * 2^((k-69)/12) Hz`.

Letter syntax is `[A-G]`, zero to two identical `#` or `b` accidentals, and a signed octave number. Its key is `12*(octave+1) + natural_semitone + accidental_offset`. B-sharp and C-flat cross octave boundaries according to this arithmetic. Key signatures never silently alter letter pitches.

`key(k)` has the same acoustic meaning, without spelling. A positive Hz quantity or `ratio(r, f)` gives absolute frequency directly. The language does not impose the MIDI 0–127 range; a particular receiver may impose declared pitch bounds. Nonpositive frequency is invalid. The reference sine processor rejects frequencies at or above the engine Nyquist frequency.

```maac
tuning nineteen {
  period = 1200ct;
  steps = [0ct, 1200/19ct, 2400/19ct, 3600/19ct,
           4800/19ct, 6000/19ct, 7200/19ct, 8400/19ct,
           9600/19ct, 10800/19ct, 12000/19ct, 13200/19ct,
           14400/19ct, 15600/19ct, 16800/19ct, 18000/19ct,
           19200/19ct, 20400/19ct, 21600/19ct];
  reference_index = 0;
  reference_frequency = 440Hz;
}
```

All four tuning fields—`period`, `steps`, `reference_index`, and
`reference_frequency`—are required; none has a default. `reference_index` is
any dimensionless mathematical integer, including negative values and values
beyond one period; its `c(k)` value uses the same floor division as every other
degree. A host may impose a declared representational or resource limit, such
as signed 64-bit storage, but that is not a language array or MIDI range and
must be reported as `E_RESOURCE_LIMIT`. `reference_frequency` is a finite,
strictly positive frequency quantity; Hz and equivalent kHz quantities are
accepted and normalized as frequency units. Missing required fields,
nonintegral indices, and nonpositive period or frequency values are `E_RANGE`;
dimensioned indices and other wrong-unit values are `E_UNIT`; a mathematically
finite value that cannot become a finite host frequency is `E_NONFINITE`; and a
declared host representation or resource bound is `E_RESOURCE_LIMIT`. Other
invalid values use the applicable existing section 23 diagnostic with the
offending field path; this section adds no diagnostic code.

`period` is positive cents. `steps` is nonempty, strictly increasing, begins at `0ct`, and remains below period. With `N` steps, use floor division for negative indices: `k = N*m + r`, `0 <= r < N`. Define `c(k) = m*period + steps[r]`. Then `degree(k, tuning)` is `reference_frequency * 2^((c(k)-c(reference_index))/1200)`.

A transposition in cents multiplies frequency by `2^(cents/1200)`; it does not round to a tuning degree. Source spelling may be retained separately as inert notation data. Arithmetic must not assume that all music is a sequence of MIDI integers.

## 8. Notes, hits, and messages

```maac
pattern bass_riff {
  length = 4q;
  note n1 { at = 0q; dur = 1/2q; pitch = C2; velocity = 0.8; }
  note n2 { at = 3/2q; dur = 1/2q; pitch = G2; velocity = 0.7; }
  note n3 { at = 3q; dur = 1q; pitch = Bb2; velocity = 0.75; }
}
```

A `note` requires `at`, `dur`, and `pitch`. `at` is nonnegative pattern-local q; `dur` is positive q. `velocity` is dimensionless `[0,1]`, default 1. `release_velocity` is `[0,1]`, default 0.5. `onset_offset` and `release_offset` are seconds, default zero. `order` is an integer, default zero. `slur` and `slide` say how a connected note continues the note before it (§8.3). Notes are not shortened merely because another note of the same pitch starts.

A `hit` requires `at` and a string `key`, identifying a declared unpitched trigger on its destination, such as a sample-kit key or the piece key of a [kit instrument](docs/instruments.md#kits). It has `velocity`, `onset_offset`, and `order` with the same defaults. It has no gate duration or implicit note-off; the receiver's declared trigger behavior determines its tail.

A `message` requires `at`, an exact protocol identifier string, and `bytes`, a list of integers from 0 through 255. It has `onset_offset` and `order`. Messages are transport payloads, not host actions. The receiving adapter must explicitly advertise the protocol and define its effect. There is no core network or external-hardware message receiver. A closed render must reject uncaptured external-device dependencies.

Overlapping raw protocol note messages cannot automatically be reconstructed into native note identities. Importers must state that limitation rather than claiming a lossless semantic conversion.

### 8.1 Per-note expression

A note may contain:

```maac
expression bend {
  kind = pitch;
  curve = &bend_shape;
}
```

Kinds are `pitch` (cents offset, default 0ct), `gain` (nonnegative amplitude multiplier, default 1), `pressure` and `timbre` (dimensionless `[0,1]`, default 0). At most one expression of each kind exists per note. The receiver must advertise support; unsupported expression is an error in faithful render mode.

A pitch expression may also name a `vibrato`, and then needs no curve; every other expression requires `curve`, and a `vibrato` on another kind is `E_RANGE`.

```maac
vibrato guitar { rate = 11/2Hz; depth = 38ct; delay = 300ms; rise = 450ms; shape = up; }
curve square { clock = normalized; points = [(0, 0, step), (1/2, 1, step), (1, 0, step)]; }
vibrato trill { rate = 4Hz; depth = 200ct; shape = &square; }
```

A `vibrato` requires `rate`, a positive frequency, and `depth`, positive cents. `delay` and `rise` are nonnegative seconds, default 0s. `shape` is `up`, `down`, `centered` (default), or a reference to a cycle curve: a normalized curve with dimensionless values and `step` or `linear` segments whose last value equals its first. The built-in shapes are the cycles `[(0,0), (1/2,1), (1,0)]`, `[(0,0), (1/2,-1), (1,0)]` and `[(0,0), (1/4,1/2), (1/2,0), (3/4,-1/2), (1,0)]`, linear except the final step. A curve beside a vibrato must use the seconds clock (`E_UNIT`), and its last position must not exceed `delay` (`E_RANGE`).

A vibrato lowers at compile time to points of the note's seconds-clock pitch expression; it adds no plan field. Let `P = 1/rate`, let the cycle's points be `(u_i, w_i, s_i)` for `i = 0..m`, and let `c` be the curve's final value, or 0ct without a curve. For each cycle `j >= 0` and each `i < m`, a knot at `t = delay + (j + u_i)*P` has value `c + g*w_i` and shape `s_i`, where `g = depth*min(1, (t - delay)/rise)`, or `depth` when `rise` is zero. Knots follow the curve's points, replacing a curve point at `delay`, and continue through the first knot with `t` at or past the scheduled gate, `(off_frame - on_frame)/rate_hz` seconds; that knot's shape is `step`. A gate no longer than `delay` keeps the curve alone, or a single 0ct point. Knots count towards the host's published expansion limits (§23), and exceeding them is `E_RESOURCE_LIMIT`. Rate, delay and rise are physical, so tempo and `stretch` change only the gate.

The referenced curve is evaluated on the note's effective gate. A normalized clock maps 0 to actual scheduled note-on and 1 to actual scheduled note-off. A seconds clock measures physical time from scheduled onset. A score clock maps the effective gate affinely onto `[0, final_note_duration_q]`; this explicitly distributes onset/release offsets across the expression timeline rather than introducing an undeclared extra clock. A note's attached score-clock curve coordinates are multiplied by the product of its inherited musical stretch factors; normalized and seconds coordinates are not. This produces an instance-specific curve view without modifying a shared curve definition. A duration-only occurrence override changes the gate but does not additionally rescale those score-clock curve coordinates. Outside the curve's points, endpoint values hold. During release tails, expression holds its gate-end value.

### 8.2 Chords

A `chord` is a pattern leaf that denotes simultaneous notes sharing one onset
and one gate.

```maac
pattern comp {
  length = 4q;
  chord down { at = 0q; dur = 7/5q; pitches = [A3, C4, E4, G4]; velocity = [0.5, 0.45, 0.45, 0.42]; }
  chord rake { at = 2q; dur = 2q; pitches = [G3, B3, D4]; onset_offset = [0ms, 12ms, 24ms]; }
  chord up { at = 3q; dur = 1q; pitches = [G3, B3, D4]; strum = up; velocity = 0.5; tilt = -0.06; }
}
```

A chord requires `at` and `dur`, and names its pitches with at most one of
`pitches`, a nonempty list of values in any form a note's `pitch` accepts, and
`voicing`, a reference to a `voicing` object. Both is `E_RANGE`; a `voicing`
that does not reference a voicing is `E_REFERENCE`. A chord with neither plays
a voicing supplied by a `use` or `place`, as below. A `voicing` is a
top-level object with a required `pitches` list of the same form and an
optional `label`:

```maac
voicing g_open { pitches = [G2, B2, D3, G3, B3, G4]; }
pattern strum { length = 4q;
  chord d1 { at = 0q; dur = 1q; voicing = &g_open; strum = down; velocity = 0.78; tilt = -0.12; }
  chord u1 { at = 3/2q; dur = 1q; voicing = &g_open; top = 4; strum = up; velocity = 0.46; }
}
```

`top = n` keeps the last `n` of those pitches and `bottom = n` the first `n`,
where `n` is an integer from 1 through their number. `pick` keeps the pitches
at the positions it gives, counted from 1 for the first pitch: one position,
or a nonempty list of strictly increasing positions, each an integer from 1
through their number; `pick = 2` means `pick = [2]`. Any other value, or more
than one of `top`, `bottom`, and `pick`, is `E_RANGE`. The result, in list
order, is the chord's *played pitches*. `velocity`, `release_velocity`, `onset_offset`, and
`release_offset` are each either one value for every member or a list with
exactly one entry per played pitch, with the note defaults and ranges; a list
of another length is `E_RANGE`. `order` and `label` are single values. A chord
may contain `expression` children, each of which applies to every member.

Member `k`, counted from zero, is exactly a note with the chord's `at`, `dur`,
and `order`, entry `k` of the played pitches, entry `k` of each list-valued
field (or the single value), and the chord's expressions. In the example,
`u1.0` is D3. Expansion, stretch, transposition, `cut`, overrides, queries,
and receivers treat members as notes. Members may share a pitch. Editing a
voicing changes every chord that plays it. A chord is a pattern leaf only: an
`insert` still contains exactly one note, hit, message, or audio leaf.

A chord may be strummed. `strum` is `down` or `up`. `stagger` is a
nonnegative physical duration, the time from one string to the next, default
8ms. `tilt` is a dimensionless velocity change from the first string struck to
the last, default 0. `stagger` or `tilt` without `strum`, and `tilt` with a
list-valued `velocity`, are `E_RANGE`; without `strum` the chord has neither
default. A downstroke strikes the members in list order and an upstroke in
reverse, so member `k` of `n` is struck at position `i = k` (down) or
`i = n - 1 - k` (up). Its onset offset is its own `onset_offset` plus
`i * stagger`, and its velocity is `velocity + tilt * i / (n - 1)`, or
`velocity` when `n` is 1. Both are exact rationals, and a velocity outside
`[0,1]` is `E_RANGE`. The stagger is physical like `onset_offset`: stretch
does not scale it, and it applies after the groove (§9.2). In `comp` above,
`up` strikes D4 at velocity 1/2, then B3 8ms later at 47/100, then G3 at 16ms
and 11/25.

A `use` (§9) or `place` (§10) may name a voicing with `voicing = &id`. A chord
with neither `pitches` nor `voicing` plays the voicing named by its nearest
enclosing use or placement in the expansion path that names one; an inner
use's voicing replaces an outer one for the chords below it. A chord's own
`pitches` or `voicing` ignores any supplied voicing. One rhythm pattern then
serves every chord:

```maac
voicing d_four { pitches = [D3, A3, D4, F#4]; }
pattern strum_bar { length = 4q;
  chord d1 { at = 0q; dur = 1q; strum = down; velocity = 0.78; tilt = -0.12; }
  chord u1 { at = 3/2q; dur = 1q; top = 4; strum = up; velocity = 0.46; }
}
pattern verse { length = 8q;
  use b1 { pattern = &strum_bar; at = 0q; voicing = &g_open; }
  use b2 { pattern = &strum_bar; at = 4q; voicing = &d_four; }
}
```

The played pitches, the per-member lists, `top`, `bottom`, and `pick` are
then checked at each occurrence. A chord occurrence with no voicing in scope
is `E_REFERENCE`, and a `top`, `bottom`, or `pick` position beyond the
supplied voicing is `E_RANGE`; both diagnostics name the chord, and the second
names the use or placement that supplied the voicing. Transposition applies to supplied
pitches like any other. Member addresses keep their form, but one rhythm can
have a different number of members under each voicing: an override that
addresses `d1.5` where a four-pitch voicing is supplied is `E_INSTANCE_TARGET`,
as for any missing occurrence.

A use or placement may instead supply a harmony: `harmony = &h` with
`voicings = &v`, which come together and not beside `voicing` (`E_RANGE`), and
an optional `harmony_offset` in `q` units (default `0q`, rejected without
`harmony` as `E_RANGE`). A `harmony` requires a positive musical `length` and
`chords`, a nonempty list of `(position, name)` pairs: positions start at 0q,
strictly increase and stay under `length`, and names are nonempty strings. A
`voicings` requires `chords`, a nonempty list of `(name, &voicing)` pairs with
distinct names. Names are compared exactly and never parsed as chord symbols.

```maac
harmony verse_chords { length = 8q; chords = [(0q, "G"), (4q, "D")]; }
voicings guitar_voicings { chords = [("G", &g_open), ("D", &d_four)]; }
place strums { pattern = &strum_bar; track = &guitar; at = 0q; count = 4; harmony = &verse_chords; voicings = &guitar_voicings; }
```

A chord without `pitches` or `voicing` may also declare an optional
`harmony_offset` in `q` units (default `0q`; rejected beside `pitches` or
`voicing`, or when nonzero under a plain supplied `voicing`, as `E_RANGE`). A
chord whose nearest supplier names a harmony plays the voicing that `voicings`
maps to the harmony's chord at the chord's lookup position: its onset in the
supplier's pattern, counting the supplier's repetitions (repetition `i` of a
pattern of length `L` adds `i*L`), placed by nested uses as §9 says, before the
supplier's own `stretch` and before the groove, plus the supplier's
`harmony_offset` and the chord's own `harmony_offset` (scaled by any enclosing
nested uses' `stretch`). The chord at position `p` is the last entry at or
before `p mod length` (Euclidean modulo, so negative offsets wrap cleanly), so
a harmony repeats every `length`. A supplier `harmony_offset` lets a placement
or `use` enter a progression mid-cycle; a chord `harmony_offset` lets an
individual chord anticipate a coming harmony change (positive offset) or
suspend the previous harmony (negative offset) without moving its sounding
onset. The execution hash (§20.2) leaves out `harmony_offset` when it equals
`0q`, so existing documents keep their hash. Above, `strums` plays G, D, G, D.
A name that `voicings` does not map is `E_REFERENCE` at the chord occurrence,
naming the chord, the name, the harmony, the voicings and the supplier. All
other rules for supplied voicings apply to the voicing found.

Because `pick` counts positions rather than naming pitches, one pattern can
arpeggiate every chord of a harmony. Placed with `count = 4`, `harmony =
&verse_chords` and `voicings = &guitar_voicings`, this plays G2, B2, D3, B2
twice, then D3, A3, D4, A3 twice:

```maac
pattern arp { length = 2q;
  chord a1 { at = 0q; dur = 1/2q; pick = 1; }
  chord a2 { at = 1/2q; dur = 1/2q; pick = 2; }
  chord a3 { at = 1q; dur = 1/2q; pick = 3; }
  chord a4 { at = 3/2q; dur = 1/2q; pick = 2; }
}
```

A member's leaf component in the §10 event address is `chord_id.k`, for
example `comp_main/3/down.2`; identifiers cannot contain `.`. Its source
object is the chord. Changing a member's pitch keeps its identity.

### 8.3 Connected notes

```maac
note b { at = 2q; dur = 2q; pitch = A5; velocity = 0.7; slide = 120ms; }
note c { at = 4q; dur = 3/2q; pitch = Bb5; velocity = 0.68; slur = true; }
```

A receiver may play connected notes; an instrument whose voice graph holds a `synth.bow/1` section does ([bowed strings](docs/instruments.md#bowed-strings)), and so does one whose voice declares `connected = true` ([connected notes](docs/instruments.md#connected-notes)). On such a destination a note **joins** the note before it when both are on the same track, it starts on the frame where that note's gate ends, and both have the same chord member index (§8.2), where a note that is not a chord member, or a chord that plays one pitch, has index 0. Joining is one to one: when two notes end there, or two start there, with the same index on the track, none of them joins. A note that starts after the earlier one ends, even by one frame, or that overlaps it, starts its own voice as before; so a rest lifts a bow, and notes that touch are played connected.

A joined note continues the earlier note's voice instead of starting one. The earlier note receives no note-off. The voice keeps every node's state, takes the joined note's address, base pitch and expressions, which are evaluated on the joined note's own gate, and moves the velocity that scales its output, and that `synth.velocity/1` emits, linearly to the joined note's over 100 ms. Envelopes do not restart.

`slur` is a boolean, default false, and `slide` a duration from 0s to 250ms, default 0s. A slurred note is played in the same stroke as the note it joins; otherwise the receiver re-articulates it without stopping, as a bow change. `slide` moves the pitch from the earlier note over about that time instead of at once. The receiver defines both; [bowed strings](docs/instruments.md#connected-notes-on-a-bowed-string) gives `synth.bow/1`'s. On a note that joins nothing, a true `slur` or a nonzero `slide` is `E_INTERVAL`; on a destination that does not play connected notes, `E_CAPABILITY`. A chord's `slur` and `slide` apply to every member. The execution hash (§20.2) leaves out `slur` and `slide` at their defaults, so documents written before connected notes keep their hash.

A receiver that plays connected notes may read each note of a voice's line, its onset, gate, pitch, `slur` and `slide`, up to 500 ms before the note starts, so that a bow can change before the beat and a slide finish on the old bow. Its output at a frame depends on no note that starts more than 500 ms later. Offline rendering is unaffected; a live adapter for such a receiver needs that much latency.

A plan records each join on the joined note as `join`, with `from`, the address of the note it continues, and `slur` and `slide_seconds` when they are set ([performance plan](docs/performance-plan.md#events)). A render range that starts inside a connected line starts the note sounding there on its own voice, for the rest of the line.

## 9. Finite patterns and composition

A `pattern` has a required positive musical `length`. Its children are leaf events and/or `use` objects. Every child onset must satisfy `0 <= at < length`. A note may end after length; length defines the repeat interval, not an automatic note-off. Pattern definitions form a directed acyclic reference graph.

A note or chord may write its `at` as `after(id)` or `after(id, rest)`: it starts where the note or chord `id` of the same pattern ends, `id.at + id.dur`, after `rest`, a nonnegative `q` duration, default `0q`. The position is exact pattern-local q, resolved before any transformation, so lengthening a note moves the notes that follow it. Each note keeps its own identity and address.

```maac
note s1 { at = 1/2q; dur = 1/2q; pitch = D3; }
note s2 { at = after(s1); dur = 1/2q; pitch = F3; }
note s3 { at = after(s2, 1/2q); dur = 3/2q; pitch = A3; }
```

Here `s2` starts at `1q` and `s3` at `2q`. An `id` that names no note or chord of the pattern is `E_REFERENCE`, a chain that returns to itself `E_PATTERN_CYCLE`, a negative rest `E_RANGE`, and `after` on any other child, or on an inserted leaf, `E_RANGE`.

```maac
pattern eight_quarters {
  length = 8q;
  use first {
    pattern = &bass_riff;
    at = 0q;
    count = 2;
    stretch = 1;
    transpose = 0ct;
    boundary = spill;
  }
}
```

A `use` requires `pattern` and nonnegative musical `at`. `count` is a positive integer, default 1; `stretch` is positive dimensionless rational, default 1; `transpose` is cents, default 0ct; `boundary` is `spill` or `cut`, default `spill`. An optional `velocity_ramp = (from, to)` tuple of dimensionless rationals in `[0, 4]` linearly scales note and hit velocities across the occupied span `[at, at + stretch * length * count)` by `from + (to - from) * u` (where `u` is the clamped exact rational position in `[0, 1]`, with final velocity clamped to `[0, 1]`; `(1, 1)` is left out of the execution hash §20.2). An optional `articulation` non-empty string selects a named `articulation <name> { params = { ... }; }` preset declared on the target `node` or its `instrument` for that span (lowering non-reset control overrides to deterministic step parameter transitions, restoring node baseline values afterward, breaking connected-note joins across articulation boundaries, and rejecting overlapping conflicting articulations on the same node with `E_AUTOMATION_WRITER`; inner `use` articulations override outer `place`/`use` articulations on their sub-span). An optional `voicing` reference, or a `harmony` with a `voicings` reference, supplies chords without pitches below it (§8.2).

The occupied repetition span is `count * stretch * source.length`; it must fit in the parent pattern's length. For repetition `i`, a child at `a` with gate `d` maps to:

`at_parent = use.at + stretch*(i*source.length + a)`

`dur_parent = stretch*d`.

Pitch transpositions add through nesting. Physical offsets do not stretch. A `cut` boundary truncates note gate ends to that repetition's score boundary before physical offsets are applied. `spill` preserves the entire gate, even across later repetitions. Cut never retriggers a note or truncates an instrument's subsequent release envelope.

Simultaneous `use` objects implement layering. Sequentially positioned uses implement concatenation. Independent lengths and repetition counts implement finite polymeters. Silence is simply absence of events; an empty pattern with a positive length is valid.

There is no recursive pattern call, mutable counter, implicit global cycle, or infinite generator. A chord leaf (§8.2) is a finite spelling of simultaneous notes, not a generator. A host may offer a live looping mode, but that transport behavior is outside a closed document. Probability, Euclidean rhythms, reversal, and quantization may be authoring operations; their materialized events or explicit finite uses are stored. They are not hidden runtime interpretation. Swing is instead a declared, exact map of score time, the `groove` of §9.2, in the same class as `stretch`. Variation of an event's velocity and timing is likewise declared, as the `vary` of §9.4: an exact function of a seed and each event's address, which adds, removes and reorders no event.

This boundary is intentional: the core preserves compact reusable structure without requiring a language runtime to discover the resulting music. A future pure-generator profile may be added, but is not claimed by this version.

### 9.1 Audio leaves

An `audio` child of a pattern, or of a placement `insert`, is an audio leaf: a §14 transport that repeats and moves with its pattern.

```maac
pattern groove {
  length = 4q;
  audio kick { asset = &drums; at = 0q; source = [0frame, 24000frame]; mode = rate; }
  audio fill {
    asset = &drums; at = 3q; source = [24000frame, 72000frame];
    mode = warp_rate; warp = [(0q, 24000frame), (1q, 72000frame)];
  }
}
place drums_main { pattern = &groove; track = &drums; at = 0q; count = 8; }
connect drums_route { from = &drums_main:out; to = &mix:in; }
```

An audio leaf has the fields of a top-level `audio` object (§14.2, §14.3) except `track`. Its `at` is a nonnegative local q position, not seconds or `bar`, and satisfies `0 <= at < length` like every pattern child.

Expansion places each occurrence at the §9 position `at_parent`; its global transport start is that final score position. Every inherited musical stretch multiplies the local q of each warp anchor, as it multiplies score-clock expression coordinates, so a warped leaf stays aligned to its stretched pattern. Source frames are not changed. A rate-mode leaf's `speed`, `reverse`, and duration are physical and are not stretched. Transposition does not apply to audio leaves, and a `cut` boundary does not truncate them, exactly as for hits; a leaf is shortened by its source slice or warp map. Each occurrence then follows every §14 transport rule, including `O <= S < E`, continuation through the tail, gain and fades, warp endpoints, and stretch-processor refusal.

A placement that reaches at least one audio leaf, through its pattern's `use` graph or its inserts, exposes an audio output port `out`. Its signal is the sum of all the placement's occurrences. All audio leaves reached by one placement must share one channel count; otherwise it is `E_PORT_TYPE`. A placement without audio leaves has no `out` port, and a reference to one is `E_REFERENCE`. The port is connected explicitly; nothing is routed implicitly. The placement's `track` groups its occurrences. A track without an event target suffices when the placement expands no note, hit, or message; otherwise such leaves are `E_REFERENCE`.

Each occurrence has the §10 structured address. An override may delete it or `set` its `at`, `gain`, `fade_in`, `fade_out`, `fade_shape`, or `label`. Replacing any other audio field is `E_UNKNOWN_FIELD`; a different recording or transport is an explicit edit of the leaf or of a materialized copy. Audio occurrences are transports, not events: score-window queries and event dispatch do not return them. A library pattern cannot name a composition's assets, and a library declares none, so an audio leaf in a library export is `E_REFERENCE` where it is used.

### 9.2 Grooves

A `groove` is a named swing map. A placement opts in with `groove = &id`, so
every part that references one groove shares one declared feel. Authors write
straight positions.

```maac
groove lazy { grid = 1/2q; ratio = 2/3; }
place hats_main { pattern = &hats; track = &hat_notes; at = 16q; count = 22; groove = &lazy; }
```

`grid` is a required positive musical duration: `1/2q` swings eighths and
`1/4q` swings sixteenths. `ratio` is a required dimensionless rational from
1/2 through 3/4: the fraction of each pair of grid steps that the first step
takes. 1/2 is straight, 2/3 is triplet swing, and 3/4 is dotted. `delay` is
an optional duration from −50 ms to 50 ms, default `0s`, by which a part
sits behind the beat, or ahead of it when negative. Values outside these
ranges are `E_RANGE`.

Let `g = grid`, `P = 2*g`, and `r = ratio`. For a final score position `t`,
let `b` be the start of the bar containing `t` under the project meter map
and `p = t - b`. When `p = 0`, `t` does not move. Otherwise `P` must divide
that bar's length, or the placement's `groove` field is `E_RANGE`. Let
`k = floor(p/P)` and `f = p - k*P`:

```
f <= g:     f' = 2*r*f
otherwise:  f' = 2*r*g + 2*(1-r)*(f - g)
t' = b + k*P + f'
```

The map is exact in rationals, continuous, and increasing, and it fixes every
bar line and pair boundary. With `g = 1/2q` and `r = 2/3`, an eighth at
`1/2q` sounds at `2/3q` and a sixteenth at `3/4q` at `5/6q`.

The map applies to a placement's events after expansion, stretch,
transposition, and `cut`, and before its overrides and inserts. A note's onset
and gate end are mapped independently, so adjacent gates stay adjacent; hit
and message onsets are mapped. Override `set.at` values and inserts keep their
final coordinates (§11), audio leaves keep their positions, and physical
offsets apply afterwards. A groove's `delay` is then added to the
`onset_offset` of each event the map moved and the `release_offset` of each
such note (§6); an override that sets either offset replaces the sum, and
inserts keep their own. A groove changes positions and offsets only: event
identity and addresses are unchanged. `groove` is a field of `place` only.

### 9.3 Phrases

A `phrase` is a pattern child that shapes the events under it: their
velocity, and the pressure and timbre of its notes.

```maac
curve arc { clock = score; points = [(0q, 23/25, linear), (5q, 27/25, linear), (8q, 19/20, step)]; }
curve breath { clock = score; points = [(0q, 3/25, linear), (5q, 2/5, linear), (8q, 1/5, step)]; }
pattern call {
  length = 8q;
  note a { at = 0q; dur = 3/2q; pitch = D4; velocity = 0.6; }
  note b { at = 3/2q; dur = 1/2q; pitch = F4; velocity = 0.6; }
  note c { at = 2q; dur = 4q; pitch = A4; velocity = 0.7; }
  phrase whole { at = 0q; length = 8q; dynamics = &arc; pressure = &breath; }
}
```

`at` is a nonnegative pattern-local q position before the pattern's
`length`, and `length` a positive q duration. `dynamics`, `pressure` and
`timbre` each reference a curve, and at least one is present. Each curve uses
the score clock and only `step` and `linear` segments; its positions count
from the phrase's `at`. `dynamics` values are nonnegative dimensionless
numbers, and `pressure` and `timbre` values dimensionless numbers in `[0,1]`.
A different clock or a value with a unit is `E_UNIT`; another segment shape or
a value out of range is `E_RANGE`.

A phrase covers each note, chord member and hit of its pattern, and of the
patterns its uses expand, whose onset `a`, in the phrase's pattern-local q
coordinates, satisfies `at <= a < at + length`. Onsets are compared after
nested uses expand and before groove, physical offsets, overrides and
inserts; a placement's inserts are not covered.

- **Dynamics.** A covered event's velocity is multiplied by the curve's value
  at `a - at`. Under several phrases it is multiplied by each, and the
  product is clamped to 1.
- **Pressure and timbre.** A covered note that has no expression of that kind
  receives a score-clock one: the phrase's curve from `a - at` to
  `a - at + d`, where `d` is the note's final gate in the phrase's
  coordinates, moved to start at 0. The segments are cut at both ends; the
  last point is `step`. A note's own expression of the kind takes precedence.
  Among phrases, the one in the most deeply nested pattern takes precedence,
  then the one with the later `at`, then the one whose ID sorts last in
  unsigned UTF-8 byte order. A destination without that expression is
  `E_CAPABILITY`, as for a note's own.

A phrase repeats and stretches with its pattern: inherited musical stretch
multiplies its positions and its curves' positions, as it does a score-clock
expression's. The compiler lowers each covered event to its final velocity and
expression points, so a plan holds no phrase. The points count towards the
published expansion limits (§23), and so does the work of finding the covered
events.

### 9.4 Variation

A `vary` declares how far a part departs from what is written. A placement
opts in with `vary = &id`, as it names a groove.

```maac
vary loose { seed = 7; velocity = 3/50; timing = 8ms; }
place sax_head { pattern = &head; track = &sax_notes; at = 16q; count = 2; groove = &swing; vary = &loose; }
```

`seed` is a required integer from 1 to 4294967295. `velocity` is a
dimensionless amount from 0 to 1/2, and `timing` a duration from `0ms` to
`50ms`; both default to 0. Values outside these ranges are `E_RANGE`.

For an event with display address `A` (§10) and a field `f`, `velocity` or
`timing`, let `h` be the 64-bit FNV-1a hash of the UTF-8 bytes of `A/f`, from
the offset basis `0xCBF29CE484222325` XOR `seed`, with prime
`0x100000001B3`. Let `x1` and `x2` be the first two outputs of SplitMix64
from state `h`: each step adds `0x9E3779B97F4A7C15` to the state, sets
`z = (s ^ (s >> 30)) * 0xBF58476D1CE4E5B9`, then
`z = (z ^ (z >> 27)) * 0x94D049BB133111EB`, and returns `z ^ (z >> 31)`, all
modulo 2^64. With `k_i = floor(x_i / 2^11)`, the field's offset is
`amount * (k1 + k2 - 2^53) / 2^53`: exact, within ±`amount`, and most often
near 0.

Each note, chord member and hit of the placement's expansion adds its
velocity offset to its velocity, clamped to `[0,1]`, and its timing offset to
its `onset_offset`. For an event at the score's start whose pre-variation
`onset_offset` is nonnegative, a negative timing draw is clamped so the
resulting `onset_offset` does not fall below `0s`. A note's `release_offset`
gains the timing offset of the note whose onset its gate end touches, when
exactly one note of the placement with the same chord member index (§8.3)
starts there in score time, and its own offset otherwise: notes that touch
still touch, and connected notes still join. Messages and audio leaves are not
varied.

Variation applies after expansion, stretch, transposition, phrases and the
groove with its delay, and before overrides and inserts: an override's value
is final, and inserts are not varied. A draw depends only on the seed and
the address. Adding an event changes no other event's values, a changed
`count` keeps the surviving repetitions' values, each repetition of a
pattern has its own address and so its own values, and a render range sees
the values of a full render. The compiler lowers variation to final
velocities and offsets, so a plan holds no `vary`.

## 10. Tracks, placement, and event identity

A `track` has an optional event `target` port. A track used by a note/hit/message placement requires that target. Tracks may group audio objects, and placements that expand only audio leaves (§9.1), without an event target. Tracks do not create mixers, faders, pan laws, or implicit connections.

```maac
track bass { target = &bass_synth:events; }

place bass_main {
  pattern = &bass_riff;
  track = &bass;
  at = 0q;
  count = 8;
  stretch = 1;
  transpose = 0ct;
  boundary = spill;
}
```

A `place` has the same repetition, transformation, `voicing`, `harmony` and `voicings` fields as `use`, plus required `track` and optional `groove` (§9.2) and `vary` (§9.4) references. Its children are overrides and inserts (§11) and automations (§12.1). Its `at` is a global score position. Its occupied repetition span must fit within the project score. Each expanded leaf carries a structured event address:

`(placement_id, repetition_index, [use_id, repetition_index ...], leaf_id)`.

For example, `bass_main/7/n2` denotes repetition 7, zero-based, of leaf n2 in that placement. A nested event could be `bass_main/0/first/1/n2`. A chord member's final component also carries its member index (§8.2): `comp_main/0/down.2`. These are structural tuples, not parsed display names; their display form escapes nothing because IDs are restricted ASCII and do not contain `/`.

Adding an unrelated note does not renumber existing event addresses. Changing count preserves the addresses of surviving repetitions. Moving a note, changing its pitch, or changing its label does not change its identity. Moving a leaf to a different containing pattern is a structural change and must update or reject dependent instance edits.

An expansion query over global score coordinates uses a half-open window
`[start_q, end_q)` within the project score; an empty window returns no events.
A note is included when its final score gate intersects the window
(`score_on_q < end_q` and `score_off_q > start_q`). A hit or message is included
when `start_q <= score_on_q < end_q`. Final gates include inherited cuts and
occurrence overrides; deleted events are absent and placement inserts are
included at their final coordinates. Each returned event retains its structural
address, source mapping, and complete interval, even when the query intersects
only its middle. The query does not shorten a sounding note. Physical offsets,
scheduled frames, and instrument release tails do not alter score-window
membership.

## 11. Instance overrides and inserts

An `override` belongs to one `place`:

```maac
override late_note {
  event = "7/n2";
  set = { onset_offset = 20ms; release_offset = 20ms; };
}
```

`event` is a relative expanded event address within that placement; a chord member is addressed individually, as `"3/down.2"`. `set` is a record of replacements for leaf fields; `delete` is an alternative boolean field that must be `true`. Exactly one of `set` and `delete` is present. There is at most one override per addressed event. The target must exist before overrides; dangling overrides are errors.

Overrides apply **after** all pattern expansion, musical stretch, transposition, phrases, groove, and variation. `set.at`, when used, is a musical offset from the placement's global origin, not from the source pattern or the selected repetition. `set.dur` is the final musical duration. `set.pitch` replaces the final pitch without reapplying placement transposition. An override cannot change identity, event kind, destination track, or introduce another source reference.

This final-state rule makes local patches inspectable: replacing the pitch with `C3` means C3, not “C3 and then whatever upstream transposition happens to do.” Allowed replacement fields are the fields of the leaf's kind, except label and order may also be changed. An audio leaf's replacements are limited to those listed in §9.1. Expression children are not replaced through `set`; they are edited by child-addressed patch operations on a materialized instance variant (see below).

An `insert` adds one new leaf to a placement, in placement-local final q coordinates. Its child may include note expression. It is not repeated automatically. The inserted event address is `insert_id/leaf_id`, in a disjoint address form whose first component is an identifier rather than a repetition integer.

An `automation` in a placement is timed from the placement or from one of its events, and is described in §12.1.

For complex per-occurrence expression changes, `materialize-instance` creates an explicit new pattern for the selected placement, preserving a source-address mapping, then redirects that placement. This is an explicit authoring operation, never an automatic consequence of moving a note in a piano roll. Sharing is broken only by a declared edit.

## 12. Curves and parameter automation

```maac
curve opening {
  clock = score;
  points = [(0q, 500Hz, exponential), (16q, 2000Hz, step)];
}

automation filter_open {
  target = &filter.params.cutoff;
  curve = &opening;
  at = 0q;
}
```

A `curve` requires `clock` and a nonempty ordered list of `(position, value, outgoing_shape)` points. Clock is `score`, `seconds`, or `normalized`. Point positions are curve-local, using q, seconds, or dimensionless rationals respectively; the consuming feature defines their time origin. The first position must be zero, and positions strictly increase. A normalized curve's final position must be 1; values must match the target's dimension. The last point's shape must be `step`.

Shapes are `step`, `linear`, and `exponential`. At a knot the new point's value applies; the function is right-continuous. With `u = (x-x0)/(x1-x0)`:

- step: `v(x) = v0` before x1;
- linear: `v(x) = v0 + (v1-v0)*u`;
- exponential: `v(x) = v0*(v1/v0)^u`, requiring both endpoint numbers to be strictly positive and the target to permit ratio interpolation.

Interpolation takes place in the explicitly declared value unit. Linear interpolation from -12dB to 0dB is linear in decibels, not amplitude. Exponential interpolation is forbidden for logarithmic dB and cents targets and for enumerations. Enumerations, booleans, and discrete parameters permit step only. There is no inferred smoothing; a processor that smooths parameters must declare its exact smoothing behavior.

An `automation` targets a node parameter and references a score- or seconds-clock curve. Normalized curves are not global automation. `at` is required: an absolute q coordinate (`at_q`) for a score-clock curve; either an absolute q coordinate (`at_q`) or absolute physical seconds (`at_s`) under `T(0)=0` for a seconds-clock curve. Omitting required `at` is `E_RANGE`; an anchor unit incompatible with the curve clock is `E_UNIT`. For global automation, curve-local positions are relative to the physical anchor instant: `T(at_q)` for a q anchor or `at_s` for a seconds anchor. A q anchor for a seconds curve converts once through `T`, after which the curve runs in physical seconds. At physical time `t`, global automation uses `t* = min(t, E)` during the tail and computes its relative curve position as follows:

- score clock: `x = T^-1(t*) - at_q`;
- seconds clock with a q anchor: `x = t* - T(at_q)`;
- seconds clock with a seconds anchor: `x = t* - at_s`.

For `x < 0`, the node's base parameter applies. At `x = 0`, point zero applies by right continuity; after the last point, the final point value holds. The `t*` clamp is only for global automation: audio transports and seconds-clock LFOs continue on physical time and retain their existing contracts. There is no additional anchor bound; an anchor may precede the reset origin. If the physical anchor instant—`T(at_q)` for a q anchor or `at_s` for a seconds anchor—is after `E`, global automation remains at its base value throughout the tail; if that physical anchor instant equals `E`, point zero applies there by right continuity.

A parameter may have several automations, as long as they do not overlap in time. An automation spans from its physical anchor instant to the instant of its last point: from `T(at_q)` to `T(at_q + x_last)` for a score clock, and from `T(at_q)` or `at_s` to that instant plus `x_last` for a seconds clock. On one parameter, each automation starts at or after the end of the one before it, and no two start at the same instant; otherwise the later one is `E_AUTOMATION_WRITER`. Automations on different clocks are compared on this physical timeline. At time `t*`, the automation with the latest anchor instant at or before `t*` applies, with `x` computed as above; after its last point its final value holds until the next one starts, and before the first one the node's base parameter applies. The parameter thus follows the curve that joins the automations' curves in time order, each final value holding until the next point zero. Through the tail, the latest automation whose anchor instant is at or before `E` applies, or the base parameter if there is none.

No “last writer wins,” track-order priority, or overlapping-lane blend is implied. Missing endpoints and undeclared crossfades must not be invented by a host.

### 12.1 Automations in a placement

An `automation` may be a child of a `place`, so that a move on the desk is written once, with the music it moves:

```maac
curve snare_throw { clock = score; points = [(0q, 5/2, step), (1/2q, 0, step)]; }

place snare_main {
  pattern = &drop_snare;
  track = &snare_notes;
  at = 16q;
  count = 49;
  automation bar_14 { event = "9/s"; target = &snare_send.params.gain; curve = &snare_throw; }
  automation bar_18 { event = "13/s"; target = &snare_send.params.gain; curve = &snare_throw; }
}
```

It has a global automation's `target`, `curve` and `label`, an optional `event`, and an optional `at`: a q offset that defaults to `0q` and may be negative. Without `event`, its q anchor is the placement's `at` plus its own. With `event`, a relative event address in the placement, written as an override's is (§11) or as an insert's, its q anchor is that event's final score onset plus its `at`. The final onset is the one after expansion, stretch, phrases, groove and overrides; physical offsets, including a variation's timing (§9.4), do not move it, and a negative `at` opens a move before the event. An `event` that names no event of the placement, including one that an override deletes, is `E_INSTANCE_TARGET` at the automation's `event`. Otherwise the automation is a global automation with that q anchor, under every rule above, the overlap rule included.

Moving the placement, changing its groove, or overriding the event's `at` therefore moves the automation with it. An edit that renames the event's leaf rewrites the automation's `event`, as it does an override's, and `materialize-instance` (§11) carries the automation to the new pattern's address of the same event.

## 13. Modulation

```maac
node wobble {
  type = "core.lfo/1";
  config = { period = 2q; wave = sine; phase = 0; };
}

modulate vibrato {
  target = &filter.params.cutoff;
  from = &wobble:out;
  amount = 100Hz;
}
```

A `modulate` requires a continuous numeric parameter target, a dimensionless scalar control-output port, and `amount` in the parameter's native numeric unit. It contributes an additive offset, not a replacement. Let `b(t)` be the base or automated value and each control signal be `m_i(t)`:

`raw_parameter(t) = b(t) + sum(amount_i * m_i(t))`.

Contributions are summed in modulation-ID order for numerical reproducibility. Parameter range policy is part of the processor descriptor: `error` fails on an out-of-range value, and `clamp` clips to the declared range. There is no silent host-selected clipping policy. Integer or enum targets cannot receive this form of modulation.

Multiplicative behaviors can be expressed with an amplitude parameter and an appropriately constructed control signal; v1 does not provide a second implicit parameter-combination algebra. Modulation signals are scheduled as graph dependencies, so a control loop must satisfy the same causality rules as audio routing.

## 14. Assets and arranged audio

### 14.1 Immutable assets

```maac
asset take {
  kind = audio;
  path = "assets/take.f32";
  hash = "sha256:<64 lowercase hexadecimal digits>";
  format = "pcm_f32le_interleaved/1";
  rate = 48000Hz;
  channels = 1;
  frames = 192000;
}
```

The hash text above is an explanatory placeholder, not a valid literal digest. A usable asset declaration must contain the actual digest of the complete asset bytes.

An `asset` requires `kind`, `path`, and `hash`. Kind is `audio`, `blob`, `descriptor`, or `module`. Path is a package-relative retrieval hint; hash is identity. Audio also requires `format`, positive integer-Hz `rate`, positive integer `channels`, and nonnegative integer `frames`. Other kinds do not carry audio fields.

A descriptor asset may instead name a **built-in schema**: `kind = descriptor` and an exact string `builtin`, with no `path` or `hash`.

```maac
asset schema { kind = descriptor; builtin = "maac.production/1"; }
```

The `builtin` value is the namespace of an extension whose published schema the host embeds. A built-in descriptor may only be the `schema` of an extension with that same namespace. Its resolved identity is `@builtin/schema/<namespace>.json` with the SHA-256 of the embedded bytes; the reserved `@builtin/` namespace means no source or asset map can supply or replace it. A built-in schema is frozen by its namespace version. It identifies the same bytes as a copied file pinned by their hash, so both forms produce the same schema identity. Mixing `builtin` with `path` or `hash`, or using it on another kind or for another namespace, is `E_ASSET`. An unknown built-in schema is `E_REFERENCE`. This implementation embeds the schemas of `maac.production/1`, `maac.takes/1`, and `maac.takes/2`.

The core audio format is interleaved IEEE-754 binary32 samples, little-endian, with no header. File byte length must equal `frames * channels * 4`. Samples must be finite; NaN and infinity are invalid. Subnormal and signed-zero samples are valid source data. Values outside [-1,1] are not automatically clipped. The same exact bytes and metadata always describe the same source signal.

This deliberately simple normative format avoids making a codec library part of the language. WAV, AIFF, FLAC, compressed audio, and container decoding are import/extension capabilities. A faithful importer may convert them to the core format and retain the original file as a blob. A decoder extension must pin its decoder behavior in the render manifest.

Resolution is offline and package-relative by default. Absolute paths, traversal outside the package, symbolic-link escapes, and implicit network fetches are rejected. Asset replacement is an explicit edit updating both content identity and affected metadata. Missing assets never become silent empty audio in faithful render mode.

### 14.2 Audio objects

An `audio` object is both an arranged transport and an audio-output source, with a port named `out`. It may have an optional `track` reference for grouping. Its signal is connected explicitly, just like a node's output. The same transport fields also form a pattern audio leaf (§9.1).

```maac
audio vocal_clip {
  asset = &take;
  at = 8q;
  source = [0frame, 192000frame];
  mode = rate;
  speed = 1;
  reverse = false;
  gain = 1;
  fade_in = 5ms;
  fade_out = 20ms;
  fade_shape = linear;
}
```

Required fields are `asset`, `at`, `source`, and `mode`. `at` may be a global q coordinate (`at_q`) or absolute physical seconds (`at_s`) under `T(0)=0`; seconds are not render-relative. Define the transport start `S` as `T(at_q)` or `at_s`, respectively. Both forms require `O <= S < E`. At engine frame `n`, physical time is `t_n = O + n/rate` and elapsed transport time is `tau = O + n/rate - S`; use this elapsed time for transport position, including its fractional playback phase at the first scheduled frame, rather than resetting `tau` to zero. Existing tail behavior is retained. The source is a half-open pair of integer asset frames `[a,b]` with `0 <= a < b <= asset.frames`. `gain` is a nonnegative amplitude multiplier, default 1. Fades are nonnegative seconds, default 0s; `fade_shape` is `linear` or `equal_power`, default linear. The signal is zero outside the transport interval.

For example, at 120 bpm a score `[4q, 8q]` has `O = 2s` and `E = 4s`: `at = 2.5s` is valid and begins at frame `24000` at 48000 Hz, while `at = 0.5s` is invalid because it precedes `O`. With score `[-1q, 1q]`, the reset origin is `O = -0.5s`, so `at = 0s` is a valid absolute physical start.

In `rate` mode, `speed` is positive dimensionless rational, default 1, and `reverse` is boolean, default false. Let `N=b-a`. Define a sliced discrete buffer `z[j]=asset[a+j]`, or `asset[b-1-j]` for reverse, for `0 <= j < N`. Its values outside that range are zero. At elapsed physical time `tau` from the clip start, the source coordinate is `u = tau * asset.rate * speed`, and output is the linear interpolation of z at u. Duration is `N/(asset.rate*speed)` seconds. Rate changes intentionally change both duration and pitch.

Core interpolation uses `j=floor(u)`, `f=u-j`, and `(1-f)*z[j]+f*z[j+1]`. It is a fully specified reference resampler, not a claim of high-end anti-aliasing quality. A different resampler must be an explicitly identified audio-transport extension.

For elapsed clip time `tau` and duration `D`, a linear fade-in is `clamp(tau/fade_in,0,1)` and fade-out is `clamp((D-tau)/fade_out,0,1)`. A zero fade length means multiplier 1. Equal-power shapes replace each nonzero fade factor x by `sin(pi*x/2)`. The two envelopes multiply, including when their intervals overlap. They multiply `gain` and the reconstructed signal. Crossfades are expressed by overlapping clips and explicit fades; no automatic fade is added to an edit.

An audio transport may extend beyond score end. It continues through the declared tail, because it has already started, but output is always truncated at render end. A crop that would require earlier playback must extend the project's reset origin explicitly.

### 14.3 Warp modes

`warp_rate` and `warp_preserve` require musical `at` and an ordered `warp` list of `(local_q, absolute_source_frame)` pairs. The first local q is zero and the last is positive; both local times and source frames strictly increase. The first/last source frames equal the declared source interval endpoints. Fractional source frame anchors are not accepted in v1.

```maac
warp = [(0q, 0frame), (4q, 96000frame), (8q, 192000frame)];
```

The last local q determines transport duration through the project's tempo map. At each output sample, the renderer computes local score time and linearly interpolates the corresponding source coordinate between anchors.

In `warp_rate`, that source coordinate feeds the core interpolator. Pitch changes with instantaneous playback rate, including changes caused by the tempo map. `speed` and `reverse` are forbidden in warp modes.

In `warp_preserve`, an additional required `processor` field selects the stretch algorithm. It is either the string identifier of a core stretch algorithm or a reference to a module asset. A referenced module's required descriptor defines the stretch algorithm, settings, latency, initialization, and output contract. The source mapping is still explicit, but exact waveform output depends on that pinned module. The module must return the declared source channel count and the requested output transport duration. It must handle any internal lookahead without changing the declared transport start. The module form is an extension capability, not a promise that all time-stretch algorithms sound alike. An unknown identifier or an unsupported module is `E_CAPABILITY`. Unsupported preserve-pitch warping is an error, never an automatic fallback to rate warping. `speed` and `reverse` remain forbidden.

The core reference stretch is `processor = "core.stretch.ola/1"`: overlap-add of Hann-windowed grains at the source's original rate. It is fully specified here, so every conforming renderer produces the same samples up to floating-point evaluation. Like the core interpolator, it is a reference, not a claim of high-end quality. It introduces no latency and never changes the transport start, duration, or channel count. Its definition:

- Let `R` be the output sample rate, `S` and `E` the transport's first and past-last engine frames, and `u(n)` the warped source coordinate that `warp_rate` would use at frame `n`, measured from the source interval start.
- The hop is `H = max(1, floor(R/50))` frames and the step is `r = asset.rate / R` source frames per output frame.
- For `S <= n < E`, let `k = floor((n-S)/H)` and `i = n - S - k*H`. Frame `n` is covered by two grains, centred at `c1 = S + (k+1)*H` and `c0 = S + k*H`, with weights `w1 = sin^2(pi*i/(2H))` and `w0 = cos^2(pi*i/(2H))`. The weights sum to one.
- Each centre is clamped to `[S, E-1]`, giving `m`. That grain reads source coordinate `u(m) + (n-m)*r` with the core linear interpolation over the source interval. Samples outside the interval, including at negative coordinates, are zero.
- The frame's value is `w1*x1 + w0*x0`, multiplied by `gain` and the fades as in the other modes. The signal is zero outside `[S, E)`.

With a constant warp slope of `r`, both grains read `u(n)`, so the output equals `warp_rate` exactly. Otherwise each grain plays the source at its original rate, so pitch is preserved while the grain positions follow the warp map and the tempo map.

## 15. Nodes, ports, and connections

```maac
node bass_synth {
  type = "core.sine/1";
  config = { voices = 32; };
  params = { attack = 5ms; release = 80ms; level = 0.2; };
}

node master {
  type = "core.sum/1";
  config = { channels = 2; };
}

connect bass_to_pan { from = &bass_synth:out; to = &bass_pan:in; }
connect pan_to_master { from = &bass_pan:out; to = &master:in; }
```

A core `node` requires `type`, an exact versioned processor identifier string. The local sound-library extension alternatively permits an `instrument` reference and optional matching `preset`; `type` and `instrument` are mutually exclusive. `config` and `params` are records, both default empty. Config fields affect structure or initialization and cannot be automated. Parameter fields may be automated according to the descriptor. External nodes also require `implementation`, a module-asset reference, and may carry `state`, a blob-asset reference. Core nodes forbid `implementation` and `state` unless their own definition explicitly allows one; their reset state is specified below.

`connect` requires `from` and `to` port references. Source and destination port kinds, dimensions, and channel counts must match exactly. Port kinds are audio with fixed channel count, scalar dimensionless control, or events with a declared event/protocol capability set. There is no implicit MIDI-to-audio conversion, channel duplication, mono/stereo conversion, gain change, or sample-rate conversion between engine nodes. Audio assets may have their own rate because their transport explicitly resamples them.

A single-input port permits at most one incoming connection. A second
connection, an incompatible kind or channel count, or a missing required input
is `E_PORT_TYPE`. A summing input permits multiple incoming connections and
declares the addition rule. For an audio or scalar-control input, a descriptor's
`zero_default` policy is explicit: if the input has no connection and the policy
is `true`, it supplies the zero signal; if the policy is `false`, a connection is
required (at least one for a summing input, exactly one for a single input). A
zero default supplies only that processor input; it does not synthesize an edge
or imply zero output. Reset-zero histories do not make a missing connection
valid. `zero_default` applies only to audio and scalar-control input ports.
Event inputs have a separate policy: each descriptor declares whether its empty
event stream is permitted, and incoming events merge under the section 6
schedule. Track event targets act as additional event-source connections for
this purpose.

The core input contracts are:

| Processor | Input | Cardinality and missing-input policy |
|---|---|---|
| `core.sum/1` | audio `in` | Summing, `zero_default = true`; zero or more connections |
| `core.gain/1`, `core.fader/1`, `core.pan/1`, `core.matrix/1`, `core.delay/1`, `core.onepole/1` | audio `in` | Single, `zero_default = false`; exactly one connection |
| `core.sine/1`, `core.kit/1` | events | Merging event input; an empty event stream is permitted |
| `core.lfo/1`, `core.constant/1`, `core.noise/1` | none | No inputs |

An output may feed several inputs. This fan-out does not copy a node's state. Two node instances referring to the same implementation always have independent state unless that implementation explicitly declares a prohibited shared-state dependency; such a dependency prevents closed-render conformance.

Track gain, inserts, sends, sidechains, parallel compression, and buses are all ordinary processors and edges. A send is not a special undocumented path. A graph editor may display convenient mixer strips, but the stored graph states exactly where the signal is taken.

### 15.1 Latency is explicit

Every processor descriptor reports its fixed technical latency in frames. A latency change invalidates a locked manifest. MaaC/1 does not add hidden delay compensation. An authoring operation may calculate alignment delays and insert named delay nodes; those become source state. Algorithmic delays intended as sound and alignment delays both remain inspectable, even if UI labels distinguish them.

A graph validator should warn when parallel paths with different declared technical latencies recombine, but must not infer that every delay is a mistake. Exact transport alignment is a graph property, not an undocumented DAW preference.

## 16. Causality and graph execution

Each processor descriptor declares which current-sample inputs each output depends on. These feedthrough dependencies, combined with connections and parameter-modulation dependencies, form the **same-sample dependency graph**. That graph must be acyclic.

Explicit `core.delay/1` with at least one frame removes a same-sample dependence between its input and output. An opaque plug-in's positive reported latency does not automatically prove that it can break a feedback cycle. Only a processor explicitly declaring the required causal behavior may do so.

For each engine sample:

1. Read outputs of state delays from their stored history.
2. Evaluate zero-delay dependencies in a stable topological order, including required control signals, parameter values, events, and audio.
3. Commit state updates and delay-buffer writes for that sample.

Among equally available nodes, order by node ID in unsigned UTF-8 byte order. A sum with multiple inputs adds them in connection-ID order. A cyclic same-sample graph is `E_ALGEBRAIC_LOOP`.

Feedthrough declarations must account for parameter modulation as well as audio input. For example, a filter cannot modulate its own same-sample cutoff from its same-sample output without an explicit causal break. Feedback is permitted when this rule is satisfied; it is not silently stabilized, limited, or altered.

The mathematical reference semantics are sample-based. Engines may optimize in blocks only when equivalent for the claimed fidelity profile. An external processor may declare block-dependent behavior; its block size and scheduling adapter must then be locked, and its outputs cannot claim core sample-equivalent behavior without testing.

## 17. External processor descriptor contract

An external module is identified by a hashed `module` asset. Its executable format is an exact required capability identifier. A hashed JSON `descriptor` asset is named in its render-lock entry. The descriptor contains these required fields:

| Field | Contract |
|---|---|
| `id`, `version`, `abi` | Exact identity and supported host calling contract |
| `ports` | Unique names, direction, kind, channel count, cardinality, zero-default policy |
| `events` | Supported native note/expression kinds, hit keys, and message protocols |
| `config` | Field types, defaults, ranges, asset-reference types |
| `parameters` | Stable parameter IDs, source names, units, defaults, ranges, range policy |
| `parameter_rates` | Per-parameter `sample`, `event`, `block`, or `static`; interpolation support |
| `feedthrough` | Current-sample dependencies, including parameter dependencies |
| `latency_frames` | Fixed nonnegative technical latency for this configuration |
| `state` | Serialization version, reset semantics, save/restore capability |
| `determinism` | `declared_deterministic` or `nondeterministic`, plus documented dependencies |
| `permissions` | Files/assets, network, device access, process execution, shared memory |

For every external audio or scalar-control input, the `ports` descriptor
declares whether it is single or summing and whether `zero_default` applies.
Single inputs accept at most one connection; summing inputs accept multiple.
When an audio/control input has no connection, `zero_default = true` supplies
the zero signal and `false` requires a connection. This policy applies only to
audio/control input ports. Event-input descriptors separately declare whether
an empty event stream is permitted; incoming event streams otherwise merge
according to the declared event contract. Missing required connections or
incompatible connections to existing ports use `E_PORT_TYPE` with the relevant
port path; an unresolved port reference remains `E_REFERENCE`. These are
semantics of the existing descriptor contract and do not add serialization,
schema, or ABI fields.

A descriptor is not executable by itself. The ABI capability must have its own published contract. A host must not guess an ABI from a filename or start a native binary merely because a document refers to it.

On load, the host verifies hashes, instantiates the exact implementation, restores its complete state if supplied, applies source config according to the ABI initialization contract, then applies explicit source parameter values as deliberate overrides. The adapter must detect incompatible state/config combinations. A plug-in adapter cannot assume that exposed parameters reconstruct non-parameter state.

The graph stores stable parameter IDs and physical/native values. A display name such as “Cutoff” is not an identity. A normalized knob position is permitted only if the descriptor says the parameter's native unit really is normalized and pins the mapping. Automatable fields that a processor accepts only at block rate are an explicit fidelity restriction; a faithful render must use a declared sample-accurate adapter or fail rather than silently coarsen a sample-rate lane.

Unknown processor types may be preserved by a Document implementation, but must remain visibly unavailable. Substituting an oscillator for a missing synthesizer is not a conforming faithful render. A deliberate approximation mode must emit a loss report and cannot claim source-equivalent sound.

## 18. Reference processor library

The following processors belong to Core Audio. All accept finite binary64 internal values, initialize to the specified reset state, and emit finite samples or fail. They have zero reported technical latency except `core.delay/1`. Real-valued mathematical operations define their reference behavior; cross-machine byte identity additionally requires a locked numeric implementation.

All config and parameter keys not named here are invalid. All parameter defaults are explicit below. None of the processors automatically normalizes, limits, or dithers its output.

The auxiliary bounded quantitative policy
`maac.core-audio.reference-f64/1` measures these processors at the finite
pre-encoding binary64 boundary. It decodes each observation as an exact dyadic
rational and compares it with independently specified real references under
the exact interval metric and inclusive bound in
[bounded quantitative conformance](docs/quantitative-conformance.md). This
policy is evidence within Core Audio, not a fifth conformance profile, and it
does not alter any processor algorithm, source numeric rounding rule, or the
separate binary32 PCM format.

### 18.1 `core.sum/1`

Config: `channels`, required positive integer. Ports: summing audio `in`, audio `out`, both that channel count. No parameters. Output is the componentwise sum in connection-ID order. Empty input produces zero. Feedthrough: in to out.

### 18.2 `core.gain/1` and `core.fader/1`

Config: `channels`, required positive integer. Ports: single audio in/out. Gain has parameter `gain`, dimensionless nonnegative, default 1, sample-rate, range policy error. `y=gain*x`. Fader has parameter `level`, finite dB, default 0dB, sample-rate; `y=10^(level/20)*x`. Finite output is required. Neither has implicit smoothing. Feedthrough: in and parameter to out.

### 18.3 `core.pan/1`

No config. Mono single `in`, stereo `out`. Parameter `pan` accepts any finite
dimensionless raw value, defaults to 0, and is sample-rate. The raw value is
preserved in authored **A** and retained normalized execution inputs **N(A)**,
including automation endpoints. Nonfinite source or computed values are
`E_NONFINITE`. At each sample, §13 first forms the base or replacement value
plus all modulation contributions, then applies one clamp to the effective
range `[-1,1]`; no base value, automation endpoint, or individual modulation
term is clamped earlier. Set `theta=(pan+1)*pi/4` from that effective value;
`left=x*cos(theta)`, `right=x*sin(theta)`. Center is an equal-power mono-to-
stereo pan, not a stereo-balance control. Feedthrough: in and pan to out.

### 18.4 `core.matrix/1`

Config: positive integers `inputs` and `outputs`, and `coefficients`, an outputs-by-inputs rectangular matrix of finite dimensionless rational values. Ports: audio in with inputs channels, out with outputs channels. No parameters. For each output row, sum input channels multiplied by coefficients in ascending input-channel order. This is the explicit channel mapping/downmix/duplication primitive.

### 18.5 `core.delay/1`

Config: positive integers `channels` and `frames`. Single audio in/out of that channel count. No parameters. Output `y[n]=x[n-frames]`; values before reset are zero. Reported latency equals frames. No same-sample input-to-output dependency. Read history before writing the current sample.

### 18.6 `core.onepole/1`

Config: required positive integer `channels`. Single audio in/out. Parameter `cutoff`, positive Hz strictly below rate/2, default 1000Hz, sample-rate, range policy error. For each channel, `a=exp(-2*pi*cutoff/rate)` and `y[n]=(1-a)*x[n]+a*y[n-1]`. Previous y resets to zero. Feedthrough: in and cutoff to out. This identifies one particular filter algorithm, not an unspecified generic “low-pass sound.”

### 18.7 `core.sine/1`

Config: `voices`, positive integer default 64. Input `events` accepts native notes with pitch and gain expression; output `out` is mono audio. Unsupported pressure, timbre, hits, and messages are rejected. Voice overflow is an error; there is no hidden voice stealing.

Parameters: `attack` and `release`, nonnegative seconds, defaults 5ms and 80ms, event-rate; `level`, nonnegative dimensionless, default 0.2, sample-rate. All use error range policy. Attack is sampled at note-on; release at note-off. Pitch at or above rate/2, including expression, is rejected rather than aliased or folded.

A voice starts at scheduled frame N with phase zero and attack amplitude `min((n-N)/(attack*rate),1)`; attack=0 gives amplitude 1 immediately. At scheduled note-off M, release starts from the attack/sustain envelope value at M. For captured release R>0, amplitude thereafter is `A_M * max(1-(n-M)/(R*rate),0)`; R=0 ends immediately. A voice remains allocated until its envelope becomes zero after release. A note-on with velocity zero is valid but still consumes a voice under the same lifecycle.

At frame n, output is `velocity * gain_expression[n] * envelope[n] * level[n] * sin(phase[n])`. Then update phase by `2*pi*frequency[n]/rate`, modulo 2*pi. Pitch expression is a cents offset on the note's resolved base frequency. Voices sum in event-address order. Release velocity has no effect in this explicitly defined instrument. This is a device behavior, not a reinterpretation of the note data.

### 18.8 `core.kit/1`

Config: required positive integer `channels`; `voices`, positive integer default 64; and nonempty `samples`, a list of records `{ key = "name"; asset = &audio_asset; }`. Keys are unique; assets must have exactly the configured channel count. Input events accepts matching native hits only; audio out has that channel count. Parameter `level` is nonnegative dimensionless, default 1, sample-rate.

Each hit plays the entire asset once at its original physical rate, using the rate-mode core interpolator at speed 1. Voice amplitude is hit velocity times current level. No fade, choke group, looping, or tail truncation is inferred. Voices sum in event-address order and finish at source end. Voice overflow and unknown hit keys are errors. Chokes and more elaborate sample mapping require a separately specified processor, not undocumented magic keys.

### 18.9 `core.lfo/1`

Config: `period`, required positive q or seconds; `wave`, default sine, one of sine/triangle/saw/square; `phase`, default zero, dimensionless cycles. No inputs or parameters; scalar dimensionless control out.

For seconds period P, cycle coordinate is `(t-T(score.start))/P + phase`. For score period P, it is `(T^-1(t)-score.start)/P + phase`. Let f be its fractional part in [0,1). Sine is `sin(2*pi*f)`, saw `2*f-1`, square `1` for f<1/2 and `-1` otherwise, and triangle `1-4*abs(f-1/2)`. During the render tail, a seconds LFO continues and a score LFO holds at score end. This mirrors the absence of advancing musical score time during tails.

### 18.10 `core.constant/1`

No config or inputs. Parameter `value`, any finite dimensionless value, default zero, sample-rate. Scalar control out equals value. This parameter may be automated but not modulated from its own undelayed output.

### 18.11 `core.noise/1`

Config: required positive integer `channels`; optional unsigned 64-bit `seed`, default project seed. No inputs or parameters. Audio out emits independent counter-derived reference noise. For zero-based engine frame n and channel c, hash the concatenation of:

- ASCII bytes `maac-noise-1` followed by one NUL byte;
- seed as unsigned 64-bit little-endian;
- the node's full ASCII ID path followed by one NUL byte;
- n as unsigned 64-bit little-endian;
- c as unsigned 32-bit little-endian.

Take the first eight SHA-256 digest bytes as an unsigned little-endian integer, shift right by 11 to obtain r, and emit `2*(r/2^53)-1`. Adding a different track does not consume a shared random stream or change this node's noise. This expensive but simple reference primitive prioritizes specified behavior; an optimized implementation must produce equivalent values. It is not a license for a different random generator under the same type identifier.

## 19. Regions and non-rendering information

```maac
region chorus { span = [16q, 32q]; label = "Chorus"; }
```

A `region` requires a musical `[start,end]` span with start<end, within the project score. Regions may overlap or nest but do not inherit parameters, alter dynamics, or define automatic transitions. They give tools an exact answer to “which interval is the chorus?” rather than adding a subjective execution layer.

The region rules are closed:

- `span` is required and is a list of exactly two global score positions. Each position is a `q` quantity or `bar(b,u)` (§3.2). A tuple, a scalar, or another unit is a type/unit error.
- After `bar` lowering, `start < end` must hold, so an empty or reversed span is `E_INTERVAL`. The span must also satisfy `score.start <= start` and `end <= score.end`: a region may start at the score start and end at the score end. Otherwise it is `E_INTERVAL`.
- `label` is the only other field. It is an optional string with the §20.2 metadata role. Any other field is `E_UNKNOWN_FIELD`.
- A region is a top-level leaf. It has no children and may not appear inside a pattern, track, or other object.
- Several regions may have identical, overlapping, or nested spans. No ordering, containment, or priority relation is implied between them.
- A region contributes a named interval to the performance plan and nothing else. Adding, removing, relabelling, or moving regions leaves resolved events, the processor graph, automation, and rendered samples unchanged.
- Because a span is authored execution data, it enters the §20.2 execution hash in its lowered `q` form, while its `label` does not.

Display names, source comments, editor zoom, track color, and analysis annotations are not sound. UI state belongs in a sidecar such as `ui.json`, keyed by source IDs. Engraving, slurs, chord symbols, and articulation marks may be preserved as a declared notation extension; they cannot change playback without being lowered to explicit performance data or referring to a specified interpreter.

A chord in core is simultaneous notes; the `chord` leaf (§8.2) spells them compactly without changing that meaning. A rest is absent events over a duration. Sustain is represented by actual gate behavior or an explicit receiver-specific controller, not an unexplained “pedal” word. A slur in an engraving extension does not secretly shorten or lengthen notes.

## 20. Canonical data and hashes

### 20.1 Syntax interchange representation

The bundle defines a JSON schema for the **typed syntax tree**, not a full semantic validator. Its root contains `version` and an `objects` dictionary keyed by object ID. Every object has `kind`, `fields`, and `children`. Children are dictionaries keyed by local child ID. A source object's identity is its dictionary key, not its position in an array.

Values have explicit tags:

```json
{"t":"number","n":"1","d":"3"}
{"t":"quantity","n":"1","d":"3","u":"q"}
{"t":"ref","path":["bass_synth","params","level"],"port":null}
{"t":"symbol","v":"C4"}
{"t":"string","v":"Chorus"}
```

Lists and tuples remain distinct tagged values with ordered `items`. Records use an unordered `fields` dictionary. Booleans have a boolean payload. Calls have a constructor name and ordered arguments. Integer strings have no plus sign or leading zeros, and canonical fractions are reduced with positive denominator. The schema constrains their shape; arithmetic reduction and reference/type rules require semantic validation.

### 20.2 Semantic normalization

For revision and editing, the source has a canonical authored typed graph
**A**. It preserves authored object and child IDs, reference paths, labels,
field maps (including absent fields and explicitly empty maps), typed unit tags,
symbols, and constructor forms. Rational values in **A** use reduced
numerator/denominator form. Text comments, insignificant whitespace, and other
surface formatting are outside the canonical trees and excluded from canonical
bytes, but no semantic authored distinction is silently removed.

Semantic normalization computes a separate execution view **N(A)**. It must
resolve references, validate field types, expand specified defaults, and
canonicalize execution units (`ms` to s, kHz to Hz) without mutating **A** or
silently materializing those defaults or lowering constructors into **A**.
Pitch letter tokens lower to `key(k)`; `ratio` lowers to an exact Hz quantity;
`bar` lowers to q. Explicit named tuning degree references remain because their
source identity is meaningful. Comments and other surface formatting may be
retained outside the canonical trees but are excluded from the execution hash.

The source graph remains compact: uses and placements are not flattened for canonical source storage. A separate performance digest may describe an expanded performance. These are different hashes and must not be confused.

Canonical JSON for **A** uses UTF-8, no insignificant whitespace, no BOM, no
final newline, object keys sorted by Unicode code-point order, and shortest
unescaped Unicode strings except that double quote, backslash, and U+0000–U+001F
require JSON escaping. Control characters use lowercase `\u00xx` rather than
optional short escapes. Slash is not escaped. Numbers with semantic precision
are encoded in the tagged rational forms, never as JSON floating-point
numbers. The typed syntax-tree root `version` is the literal JSON integer 1.
Surrogate code points are
forbidden. The **revision hash** is SHA-256 of these canonical authored **A**
JSON bytes, including authored labels and declared external asset hashes but
excluding non-source UI sidecars and the revision hash itself. Protocol 2
describes this algorithm context as `maac.revision.authored.sha256/1`; that
identifier is metadata only. The digest has no extra prefix bytes and
incorporates no hidden schema or normalization state.

The **execution hash** is SHA-256 of canonical JSON bytes for the normalized
execution graph **N(A)** after removing the optional `label` entry in an actual
source object's `fields` map and excluding nonexecuting extension data
identified by an understood explicit schema. It also leaves out, at their
defaults, the values the language gained after this hash was defined, so
that earlier documents keep their hash: a `note`'s or `chord`'s `slur`
(false) and `slide` (0 s), the `rest` of an `after(...)` (0 q), a `groove`'s
`delay` (0 s), a `vary`'s `velocity` (0) and `timing` (0 s), a `voice`'s
`connected` (false), a `synth.noise/1` node's `config.per_note` (false), and
a `synth.adsr/1` node's `config.on_join` (`hold`), with the `config` record
that leaves empty. **N(A)** itself expands them like any other default. The hash uses the same
canonical JSON encoding defined above for **A**, with no extra prefix bytes.
While traversing source objects and their actual children, this label exclusion preserves
`label` fields nested in params, config, or other records (including
`extension.data`), object IDs named `label`, and `override.set.label`. There is
no name-based recursion through record values; any additional omission requires
an understood schema's explicit nonexecuting-data rule. Renaming an ID may
change these hashes because identity can affect randomness and deterministic
reduction order. A hash is not a claim that two different source graphs cannot
happen to sound the same.

This execution hash is the §20.2 N(A) algorithm context
maac.execution.sha256/1. An additive generic interchange envelope may carry
this hash, but does not add a second execution-hash algorithm or identity
field.

The **render key** additionally covers the execution hash, all transitive dependencies, processor/adapter versions, state hashes, sample rate, numerical mode, render window, tail policy, block schedule where applicable, and output-encoding settings. There are no self-referential project hashes embedded in the object graph.

The additive generic version-1 lock, configuration, and render-input field
contract is specified in [Generic interchange v1](docs/generic-interchange.md).
Its render key is the SHA-256 of the exact canonical render-input envelope,
which identifies pre-render inputs and conditions. Expected PCM and file
hashes are separate output evidence and do not affect that render key.

## 21. Exact editing protocol

Text is one view of the document; editing actions operate on typed object addresses. A patch transaction carries a base revision, explicit operations, and optional preconditions:

```json
{
  "version": 2,
  "base_revision": "sha256:<actual source revision>",
  "operations": [
    {
      "op": "set",
      "object": ["bass_riff", "n2"],
      "field": ["pitch"],
      "expect": "G2",
      "value": "A2"
    }
  ]
}
```

This example uses source-value strings for readability. The wire representation
of `expect` and `value` is the tagged syntax-value representation. Protocol 2
is versioned independently of the `maac 1` language and syntax-tree version 1.
A receiver that requires protocol 2 rejects a version-1 transaction with
`E_CAPABILITY` before checking its base revision or mutating the document; it
must not guess or convert a base revision computed under another revision
authority. A production transaction must
supply a real hash. The transport encoding is JSON and never executes an
`op` string as code. Expectations use semantic equality in the fixed base
context, including labels; they do not use audible equivalence. Defined
normalization compares `C4` and `key(60)` equal in a pitch context, and `20ms`
and `1/50s` equal in a duration context. Distinct pitches that happen to
produce the same frequency do not collapse.

Core operations are:

- `set`: replace an existing or optional field at an object/record path, with an optional expected old value; cannot directly rename an ID or object kind.
- `unset`: remove an optional field, restoring its specified default; removing a required field fails validation.
- `insert_object`: add a complete typed object at an explicitly named parent and unused ID.
- `delete_object`: remove a named object; dangling references fail validation unless handled elsewhere in the same transaction.
- `rename_id`: change an object's ID and rewrite all source references,
  instance override addresses, and declared structural mappings in the
  candidate. It MUST NOT rewrite any remaining operation target paths or
  payloads (`expect`, `expect_object`, `value`, or `object_value`). Changes to
  randomness/hash identity must be reported.

Ordered lists are replaced as fields in core patches. Chord members are identified by index (§8.2). An edit that changes the number of a chord's played pitches, through its `pitches`, its voicing's `pitches`, or its `top`, `bottom`, or `pick`, shifts every member after the first played pitch that changed. If an override present in **A0** addresses such a shifted member, the transaction fails with `E_INSTANCE_TARGET` rather than silently retargeting it; appending members or changing pitches in place shifts nothing. A UI may implement fine-grained breakpoint edits internally, but it must check the expected old list or revision rather than blindly rely on a stale list index. Core has no query-text execution, wildcard mutation, or implicit last-writer-wins merge.

Before operation evaluation, the supplied `base_revision` must equal
`SHA-256(canonical A0)` for the immutable original authored graph **A0**;
otherwise the receiver reports `E_CONFLICT` and does not mutate. All operations
are then processed in listed order on a private candidate derived from **A0**.
For each operation, the receiver resolves its target against the current
candidate, evaluates its preconditions against **A0** through the surviving
identity correspondence, and then applies the operation privately. A rename
therefore does not implicitly rewrite any remaining operation's target or
payload: a later operation must spell the candidate path it intends to address.
An existing object retains its base correspondence through renames and through
field or record replacement. Deleting an object breaks the base correspondence
for it and all descendants; reinserting the same ID creates a new identity. A
base precondition cannot target a newly inserted object or a descendant without
base correspondence. Candidate mutation requires every intermediate record to
exist and never synthesizes missing records. Only after every operation and
final semantic validation succeeds is the private candidate committed
atomically. Failure discards the private candidate and changes nothing. A patch
result includes the new revision, inverse patch, affected source IDs, affected
expanded event addresses or a bounded summary, render-invalidated
regions/dependencies, and diagnostics. Inverse patches include removed values
and full removed objects.

Query and transform commands such as “halve density” are tooling, not execution semantics. They must resolve to explicit targets and changes before commit. A source edit and an occurrence override are different actions. Tools must expose that choice, especially when a source note has many instances.

Optimistic concurrency uses the base revision plus optional field expectations. Conflicting concurrent edits are reported rather than musically “blended.” A tool may rebase disjoint field edits, but must recompute validation and impact. A merge that introduces a second automation writer, a dangling event override, or a graph loop fails.

### 21.1 Wire operation shapes

The transaction object has exactly `version`, `base_revision`, and
`operations`; unknown fields are rejected. Each operation object also rejects
unknown fields. Object and field paths are nonempty arrays of source identifier
strings. The empty `parent` path denotes the document root. The base revision
is a string matching `sha256:` followed by exactly 64 lowercase hexadecimal
digits. `version` is the integer 2, and `operations` is an ordered nonempty
array.

The exact operation fields are:

| Operation | Required fields besides `op` | Optional fields |
|---|---|---|
| `set` | `object`, `field`, `value` | `expect`, `expect_absent` |
| `unset` | `object`, `field` | `expect` |
| `insert_object` | `parent`, `id`, `object_value` | None |
| `delete_object` | `object` | `expect_object` |
| `rename_id` | `object`, `new_id` | None |

`value` and `expect` are tagged syntax values. `set` and `insert_object` store
the supplied authored forms in **A**, after rational scalar canonicalization;
they do not expand defaults, convert units, or lower constructors during the
write. `expect_absent`, when present,
must be true and cannot coexist with `expect`; it checks authored field
presence, so a field supplied only by a default is still absent. `object_value`
and `expect_object` have the typed object shape from section 20, excluding an
ID because the containing dictionary owns that ID. `field` descends through
named records, not through lists or child objects; child objects are addressed
in `object`. A `set` can add an optional field but must not synthesize missing
intermediate records. `unset` requires the field to exist in the authored
candidate. If a base record on an expected descendant is missing,
`expect_absent` sees that descendant as absent; a non-record intermediate is an
invalid path. Candidate mutation still requires every intermediate record. A
base `expect`, `expect_absent`, or `expect_object` on a newly inserted object,
including an object deleted and reinserted under the same ID, fails with
`E_CONFLICT`. An absent optional field with a specified base default is
compared to that default for `expect`; an absent field without a specified
default fails with `E_CONFLICT`. Effective-value comparisons use **N(A)** in
the fixed base type, meter, name, dependency, and label context, not audible
equivalence; **N(A)** retains labels and only the execution-hash projection
removes the scoped labels. A failed base or field precondition is `E_CONFLICT`;
a missing target object or missing/non-record intermediate candidate record is
`E_REFERENCE`, as is `unset` of an absent authored leaf field; a negative
`tail` remains an ordinary semantic `E_RANGE`.

A delete-object expectation compares the complete normalized object subtree. It is not an arbitrary expression or partial pattern. A rename requires an unused sibling ID. Core operations cannot directly change a processor's opaque internal state: changing `node.state` explicitly selects a different identified state asset and is validated through that processor's adapter.

For inverse generation, the transaction records the original canonical
authored tree and its identity mapping. The inverse restores that tree,
including field omissions, typed units, and constructor forms; it does not
promise to restore source comments or formatting. Its `base_revision` is the
new final revision. Optional guards in an inverse are either omitted or are
evaluated against that final base, never copied from intermediate prior
values. A transaction that renames an object and then changes its pitch must
spell the renamed candidate path in the second operation; the rename does not
rewrite that operation's target or expectation.

### 21.2 Normative examples

- `core.constant/1` defines optional `params.value` with default `0`. In a
  base with no authored `params` record, `expect_absent: true` for
  `params.value` succeeds because the descendant is absent, while `expect: 0`
  uses the specified default. A candidate `set` or `unset` cannot synthesize
  the missing `params` record and therefore fails with `E_REFERENCE`. After an
  explicit `params = {}` record is authored, a later `set` may add the absent
  `params.value` leaf, while `unset` still requires that leaf itself to be
  authored. `expect_absent: true` always checks authored presence.
- Authored `20ms` and `1/50s` are equal in **N(A)** after defined duration
  normalization while remaining distinct in **A** and therefore in the
  revision. The authored unit requested by a `set` is preserved.
- A project with omitted `tail` and an otherwise identical project with
  authored `tail = 0s` MUST have different revisions and MUST have equal
  execution hashes when all other source and dependency data are equal.
- In a 4/4 meter, an explicit edit may replace `bar(2, 1)` with `4q` in **A**.
  A later meter change does not move that explicit `4q`; an unedited `bar`
  remains meter-relative in **N(A)**.
- A transaction can rename `bass_riff` to `lead_riff` and then target
  `lead_riff` only if the second operation spells that candidate path. The
  engine does not rewrite the later path or its `expect` payload. The renamed
  existing object retains its base correspondence.
- If a patch changes an absent `tail` to authored `0s`, its inverse uses the
  resulting revision as `base_revision` and restores the absent field from the
  original canonical **A**. It does not guard on an intermediate prior value.
- Protocol 2 names the revision algorithm context
  `maac.revision.authored.sha256/1`; this descriptive identifier adds no bytes
  to the SHA-256 input. A v2-only receiver rejects a version-1 transaction with
  `E_CAPABILITY` before checking its base or mutating the document.

## 22. Dependency locks, execution, and reproducibility

A package may contain:

```text
song.maac
maac.lock.json
assets/<content-addressed files>
modules/<content-addressed permitted modules>
ui.json
renders/<artifacts and manifests>
```

For the additive generic version-1 format, the exact lock, configuration, and
render-input fields are defined in [Generic interchange v1](docs/generic-interchange.md).
Its asset entries record source identity, exact SHA-256, and verified byte
length; processor entries record node, type, implementation/descriptor and
adapter context, state, configuration digest, latency, and determinism. Engine
entries record implementation/build identity, platform and architecture,
numerical mode, sample rate, and any declared block schedule. Output records
encoding, channel order, crop, tail, and clipping/dither settings. Expected PCM
and file hashes are separate Evidence fields, not fields in Output or inputs
that affect the render key.

Three claims must be kept separate:

**Source equivalence:** same normalized document meaning and dependencies.

**Performance equivalence:** same resolved note/trigger schedules, parameter functions, and processing topology at the declared timing precision.

**Audio equivalence:** either a declared numerical error bound against reference samples, or byte-identical PCM under an identified execution environment. Container bytes may additionally differ because of headers or metadata; a PCM hash and a file hash are distinct.

For the bounded Core Audio numerical claim, the declared policy is
`maac.core-audio.reference-f64/1`: finite pre-encoding binary64 observations,
exact dyadic decoding, independently specified reduced-rational reference
intervals, and inclusive `E_upper <= 1/100000000000000`, as defined in
[bounded quantitative conformance](docs/quantitative-conformance.md). This
bound applies only to its named six-fixture suite. It does not replace the
real-valued processor semantics, imply a universal tolerance, or change the
separate L4 PCM/file evidence and render-key rules.

A seed alone does not establish audio equivalence. A native plug-in might depend on internal random state, thread scheduling, CPU math, block size, device inputs, or unavailable assets. A declared deterministic descriptor is a contract, not empirical proof; a locked render should include repeated-render tests. Bitwise claims require verified matching PCM, not just matching version strings.

When a processor cannot be reproduced, a freeze operation records its output as an immutable audio asset at an explicit graph boundary, preserves its original source graph, and marks which path is active. Freeze manifests include the exact input-event/automation/dependency hash, engine configuration, start state, time interval, latency, and tail. Editing an upstream dependency invalidates the freeze. A bounced stem is not automatically equivalent to a live node when downstream sidechains, sends, nonlinear summing, or a different render range change the context.

The core execution path performs no automatic gain staging, mastering, denoising, normalization, clipping, limiting, sample-rate substitution, or missing-device substitution. Monitoring safety attenuation may exist outside the render path and must be visibly separate from the composition.

## 23. Validation and diagnostics

Validation proceeds through lexical parsing, object/schema validation, reference resolution, dimensional typing, temporal validation, pattern-DAG validation, instance expansion or bounded analysis, destination-capability checks, automation-writer checks, graph-causality checks, dependency verification, and render-profile checks.

Errors must contain a stable code, source object path, relevant field path, source span when available, and an actionable message. A diagnostic may suggest a correction but must not silently apply it.

The source object path lists only authored object and child IDs, from the top-level object to the innermost responsible object. It never contains a field name or a derived collection such as a plan's node, connection, or event list. The field path starts at a field of that object and continues through nested record fields or list positions. For example, a duplicate record field is `["config", "channels"]`, and a bad second tempo point is `["points", "1"]`. It is empty when no single field is responsible. Some conditions are found after derivation, such as a same-sample cycle or a receiver capability checked per resolved event. Those are reported at the authored object that produced the failing item:

- a cycle names the first `connect` or `modulate` on it, in source order;
- an event failure names the note, hit, or message that produced the event;
- a recognized extension's check on the compiled graph names the extension
  field that selected the failing item, such as a delivery target's `output`.

A document-level condition, such as `E_VERSION`, has an empty object path.

Object paths, field paths, and spans are read in the source where the failure
is found. When that is not the bundle's entry source, the message begins by
naming it, as in ``source `lib.maac`: …``. A failure about a dependency, such
as a missing file or a pin that does not match its bytes, is found in the
source that declares the dependency and is reported at that declaration's
field: `hash` for a pin mismatch, `path` for a file that is missing or not a
valid reference.

| Code | Required condition |
|---|---|
| `E_SYNTAX` | Invalid grammar or token |
| `E_DUPLICATE_ID` / `E_DUPLICATE_FIELD` | Ambiguous source identity or field |
| `E_UNKNOWN_FIELD` / `E_UNKNOWN_KIND` | Unrecognized core data |
| `E_REFERENCE` | Missing or wrong-kind target |
| `E_UNIT` | Missing or incompatible unit |
| `E_RANGE` | Value outside a declared valid range |
| `E_TEMPO` | Nonpositive tempo, bad shape, unordered points |
| `E_METER_BOUNDARY` | Meter change not on an existing bar boundary |
| `E_INTERVAL` | Invalid source span, onset, or effective gate |
| `E_TIME_PRECISION` | Scheduling boundary cannot be established |
| `E_SUBSAMPLE_NOTE` | Positive gate collapses to zero engine frames |
| `E_PATTERN_CYCLE` | Recursive pattern-reference graph |
| `E_INSTANCE_TARGET` | Override or placement automation references a missing occurrence |
| `E_AUTOMATION_WRITER` | Replacement lanes on one parameter overlap or start together |
| `E_CAPABILITY` | Receiver, processor, or extension cannot execute declared semantics |
| `E_PORT_TYPE` | Incompatible port types, channels, or cardinality |
| `E_ALGEBRAIC_LOOP` | Same-sample dependency cycle |
| `E_ASSET` / `E_HASH` | Missing, invalid, or identity-mismatched dependency |
| `E_VOICE_LIMIT` | Explicit voice capacity exceeded |
| `E_RENDER_STATE` | Incompatible initialization or restored state |
| `E_NONFINITE` | Nonfinite source audio or computed DSP result |
| `E_CONFLICT` | Patch precondition or concurrency conflict |
| `E_RESOURCE_LIMIT` | Declared host limit exceeded without changing document meaning |

Warnings are appropriate for possible clipping, inaudible notes, duplicate unison voices, unequal parallel-path latency, unused objects, and unexpectedly large linked-edit impact. Those conditions are not necessarily errors or invitations for automatic correction.

Each implementation publishes hard resource limits: file bytes, object count, rational numerator/denominator bit length, expansion count, nesting depth, asset bytes, channels, voices, and processing budget. It must report `E_RESOURCE_LIMIT` rather than silently dropping notes, reducing precision, or changing the graph. A conforming finite expansion may be computed lazily; finiteness does not require loading an entire album's events into memory.

## 24. Security and execution boundaries

Parsing and inspecting a source file must not execute a module. Imports are offline content resolution, not `eval`. Modules receive only explicitly permitted asset handles and declared host services. Native execution requires host/user trust authorization independently of document validity. An AI-generated source document is untrusted input.

Core documents cannot send email, control a browser, launch commands, write outside the project, or trigger an arbitrary HTTP request. Message bytes are musical receiver data, not permission to perform external actions. Live device input and networking belong to separately permissioned host sessions; captured results become explicit immutable audio or events.

Assets, descriptors, source IDs, patch payloads, and processor metadata all require length and resource limits. Archive import must defend against traversal, symbolic-link escape, duplicate path ambiguity, decompression bombs, and mismatched hashes. Permission refusal is an execution error, not a reason to silently substitute output.

## 25. Interchange and explicit loss reporting

MIDI, notation, DAW-session formats, and audio exports are adapters, not the canonical model. An adapter returns an output artifact and a machine-readable loss report. Each loss identifies source object paths, affected property, output limitation, and chosen approximation or omission. Faithful mode refuses an export that requires an unapproved lossy decision.

A MIDI adapter must report unsupported microtonal pitch, overlapping same-key identity problems, per-note expression approximations, tempo-ramp discretization, timing-resolution loss, audio omission, and absent synthesis/routing state when relevant. It must state the target MIDI version/profile rather than saying merely “MIDI compatible.”

A notation adapter must distinguish sounding duration from spelling, ties, voices, tuplets, and engraving. Core does not reconstruct the composer's preferred notation uniquely from sound. A DAW-project adapter preserves whatever session state the target actually supports; it must not claim that a generic filter setting recreates a different DSP implementation's waveform.

Rendered audio preserves a particular result, not the editable note/graph structure that produced it. An audio import cannot invent a lossless symbolic transcription. Original recorded assets remain first-class source even when no reliable transcription exists.

## 26. Versioning and extensions

`maac 1;` selects this language's core semantics. A future change that alters the interpretation of valid source requires a new major language version or a distinct explicitly required capability. New named core processor versions never replace old processor behavior silently: `core.onepole/2` is a different type from `/1`.

The exact editing protocol is versioned independently of both `maac 1` and the
typed syntax-tree version 1. Protocol 2 uses the authored revision algorithm
context `maac.revision.authored.sha256/1`; it does not alter retained-plan
formats or current production/import identities. A receiver requiring protocol
2 rejects a version-1 transaction with `E_CAPABILITY` before checking its base
or mutating the document and must not silently reinterpret or convert its base
hash.

An `extension` requires `namespace`, an exact versioned identifier string; `schema`, a descriptor-asset reference, which may name a built-in schema (§14.1); `render_affecting`, boolean; and `data`, a record. Its namespace must appear in `project.requires`. An extension whose namespace the host does not support is reported with `E_CAPABILITY`, and an extension whose namespace `project.requires` does not list with `E_REFERENCE`, both at the extension's `namespace` field. A host that does not understand a required extension may preserve it for Document-only inspection but must not claim semantic normalization or faithful rendering of that document. In particular, it must not trust an unknown schema's assertion that arbitrary data is non-rendering merely to omit it from a hash.

Extensions may add explicitly namespaced object structures or capabilities only through their published schemas and adapters. They cannot redefine core units, mutate another object's behavior implicitly, shadow core IDs, or grant execution permission. Compatibility is demonstrated by conformance tests, not inferred from a shared filename extension.

The [production extension](docs/production.md) applies these rules to
`maac.production/1`. Its delivery data remains in the execution hash;
delivery/render identity additionally records the selected targets and the
encoding, resampler, dither, and analyzer identities defined by that contract.

---

## 27. Complete worked source

The companion `spec/example.maac` is a self-contained 8-bar, 4/4, 120 BPM Core Audio document. It uses only reference sine instruments and contains no external assets. Its main score is 32q (16 seconds), followed by a one-second tail. There are 48 note occurrences before any expansion of tooling views: 24 bass notes, 16 upper notes, and 8 pulse notes.

The source includes a shared bass riff, an occurrence-only 20ms timing edit, a two-note motif, a one-note pulse pattern, an automated one-pole cutoff, mono-to-stereo pan nodes, and explicit summing. The sound design is intentionally simple so that representation and routing can be inspected without a proprietary synthesizer.

The editing example in section 21 changes a shared source note and demonstrates a different scope from the occurrence override in the worked source. The bundle does not include an audio renderer; the worked source is a language example, not an assertion that an installed program can already play it.

## 28. Conformance vectors

The companion `spec/conformance.json` stores concrete vectors; `spec/check_spec.py` checks the grammar against the worked source and runs a selected set of exact arithmetic and scheduling assertions. It is a **syntax and selected-semantics smoke checker**, not a complete semantic validator, renderer, security sandbox, or proof of this specification's consistency.

Required cases for a full implementation include:

1. At 120 BPM, `1q` is exactly 0.5 seconds; `1/3q` is exactly 1/6 second and 8000 frames at 48000 Hz.
2. Three durations of `1/3q` add to exactly 1q, without cumulative floating-point drift.
3. `1.5kHz` normalizes to 1500Hz; `20ms` normalizes to 1/50s.
4. In 6/8, bar 2 starts at 3q and `bar(2,4)` is 9/2q.
5. At 120 BPM, a note at 4q for 1q with both offsets 20ms has on/off times 2.02s and 2.52s: frames 96960 and 120960.
6. The same note with only onset shifted has a shorter gate; no implicit duration preservation is allowed.
7. A linear 120→180 BPM ramp over 4q lasts `4*ln(3/2)` seconds, not a linear interpolation of seconds-per-beat endpoints.
8. The step map `(0q,120bpm)` then `(4q,60bpm)` places 6q at 4 seconds.
9. Two same-key notes with different IDs remain distinct; the first one's off event must not stop the second voice.
10. A source note at 3q for 2q in a 4q pattern ends at 5q under spill, but at 4q under cut.
11. For length 4q, count 2, stretch 3/2, the repetition origins are 0q and 6q.
12. A placement-local override changes one occurrence, not its source or sibling repetitions.
13. Reordering declarations does not reorder event identity or audio summation; changing explicit IDs may.
14. Exponential interpolation from 500Hz to 2000Hz has midpoint 1000Hz; linear dB interpolation from -12 to 0 has midpoint -6dB.
15. Overlapping automation writers, dangling overrides and placement automations, zero-delay graph cycles, and absent asset bytes each produce their designated errors.
16. A graph feedback loop with an explicit one-frame delay is causal; a cycle with only an opaque reported-latency plug-in is not automatically accepted.
17. A seek render with proper prehistory equals the matching full-render crop; a reset-at-crop shortcut must not pass this test.
18. A byte-identical source with an altered processor binary fails lock verification.
19. Noise samples are invariant to adding an unrelated node because random addressing is node-local.
20. A sub-sample positive gate that maps both endpoints to one frame fails rather than being arbitrarily lengthened.
21. A four-pitch upstroke with `stagger = 30ms` strikes members 3, 2, 1 and 0 with onset offsets 0, 3/100, 3/50 and 9/100 s. A downstroke with `velocity = 0.8` and `tilt = -0.12` gives members 0 to 3 velocities 4/5, 19/25, 18/25 and 17/25.

### 28.1 Auxiliary `reference-f64` suite

The bounded quantitative evidence suite uses policy identifier
`maac.core-audio.reference-f64/1`. It has six fixed 48 kHz fixtures, each
measured over reset-relative half-open frames `[0,8)`, for 64 channel samples
in total: a 6000 Hz Sine with a two-frame attack; equal-power Pan at center;
Pan at `1/2`; a 6000 Hz OnePole impulse; a one-frame Delay with half-gain
feedback across four score and four tail frames; and Noise with seed 7. The
complete metric, reference conditions, and provenance requirements are in
[bounded quantitative conformance](docs/quantitative-conformance.md).

For each finite pre-encoding binary64 observation, exact dyadic decoding gives
`actual`. Each independently derived reference is an exact real value or a
reduced rational interval `[reference_lo, reference_hi]` of width at most
`1/10^80`. The harness computes
`E_upper = max_samples(max(abs(actual - reference_lo), abs(actual - reference_hi)))`
with exact rational arithmetic and certifies the suite only when
`E_upper <= 1/100000000000000`. Shape, channel order, reset/window, event and
timing, and finite-value prerequisites are exact and are reported separately
when they fail. No alignment, rescaling, transient removal, or binary32
substitution is permitted. The bound is not a universal tolerance; it makes no
full-profile, listening, or cross-platform bit-identity claim.

## 29. Design rationale and relationship to existing work — informative

This proposal should not be read as a claim that Strudel cannot arrange a whole piece. Its official pattern constructors include concatenation, layering, arrangement, and polymeter. The distinction here is the priority given to a persistent typed project graph, stable occurrence addresses, closed execution dependencies, and transactional editing. [R1]

Tidal's rational-time representation is a useful precedent for exact musical subdivisions. MaaC adopts exact rational score time, but separates it explicitly from physical time and output frames and limits its core pattern structures to finite declared composition. [R2]

DAWproject is an important existing reference for the breadth of session information: notes, expressions, audio, automation, plug-in state, and surrounding project structure. MaaC is not claiming to invent the need for a production-state interchange model. Its proposed differences are a source-oriented language, strict execution contracts, and an editing/identity protocol. [R3]

CLAP provides relevant precedents for sample-addressed events, note expression, stable parameter identities, and distinct parameter and non-parameter state. Those precedents inform the separation between native performance events, parameter automation, processor descriptors, and opaque state. A MaaC CLAP adapter would still need a complete implementation and fidelity tests. [R4–R6]

MusicXML is a notation interchange reference. A notation representation and a fully resolved performance are related but different layers; the proposal does not assume one can be reconstructed uniquely from the other. [R7]

The central trade-off is intentional: a small closed declarative core sacrifices arbitrary in-document programming in exchange for inspectability and predictable editing. External programs can generate arbitrary finite content; a future generator profile can preserve additional algorithms, but its complexity should not leak into the meaning of a simple note or audio clip.

## 30. Reference sources — informative

All references were inspected on 7 September 2026. They describe existing systems, not endorsements of or conformance with MaaC.

- **R1.** Strudel, “Creating Patterns,” including arrange, stack, and polymeter. `https://strudel.cc/learn/factories/`
- **R2.** Tidal Cycles, “What is a pattern?”, rational time and time-to-events queries. `https://tidalcycles.org/docs/innards/what_is_a_pattern/`
- **R3.** Bitwig/PreSonus DAWproject repository and format description. `https://github.com/bitwig/dawproject`
- **R4.** CLAP event definitions. `https://github.com/free-audio/clap/blob/main/include/clap/events.h`
- **R5.** CLAP parameter extension contract. `https://raw.githubusercontent.com/free-audio/clap/main/include/clap/ext/params.h`
- **R6.** CLAP state extension contract. `https://raw.githubusercontent.com/free-audio/clap/main/include/clap/ext/state.h`
- **R7.** MusicXML 4.0 specification. `https://www.w3.org/2021/06/musicxml40/`
