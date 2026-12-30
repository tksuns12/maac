# Production sampler and zero-latency convolution IR: design proposal

**Status:** Proposed design contract — locked 2026-12-30 (unimplemented).
The owner approved all recommendations on 2026-12-30 and requested locking the
detailed specification before implementation begins.

## 1. Why

MaaC already has a deterministic sample player (`synth.sample/1`), a pure-Rust
`.sf2`/`.sfz` importer (`src/sampler_import/`), an opt-in `--disk-media` path
([disk media](../disk-media.md)), and native production effects
([production](../production.md)). Together, those give MaaC a realistic path to
production-grade acoustic, band, and orchestral instruments (via open/CC0
multisamples and impulse responses) without attempting multi-decade physical
modeling in pure synthesis or violating the core crate's 10 MiB crates.io limit.

Today, however, five concrete engine ceilings cap what both built-in libraries
and imported multisample libraries can achieve:

1. **Multi-sample scaling hits OS file-descriptor and cache limits.** Both
   `MAX_LIBRARY_SAMPLE_DECLARATIONS` (`src/sample_instrument.rs`) and
   `MAX_BUNDLE_ASSETS` (`src/bundle.rs`) cap a composition at 64 samples/assets,
   and `DiskStorage` (`src/audio_buffer.rs`) holds one open temporary `File`
   handle plus a `32 × 16 KiB` (512 KiB) page cache per `AudioAsset`. Simply
   raising those counts to 1,024 would exhaust macOS's default `ulimit -n`
   (256 FDs) and allocate 512 MiB of redundant page caches. As a result,
   `src/sampler_import/emit_maac.rs` currently caps imports at 64 samples / 128
   zones and decimates inline WAVs down to 8 kHz.
2. **Sampler playback lacks production fidelity and articulation primitives.**
   `synth.sample/1` uses linear interpolation only, has no loop crossfade, no
   deterministic round-robin, no sample-start offset modulation, no
   release-trigger samples (despite `ResolvedEvent::release_velocity` already
   existing on every note), and no legato crossfade on connected notes.
3. **Release-trigger samples need explicit voice-envelope separation.** Because
   `src/voice.rs` always multiplies a voice's output by `amplitude * velocity`
   and retires the voice when `amplitude` finishes, a release-trigger contract
   must specify how `trigger = release` interacts with `amplitude = &amp`,
   `ResolvedEvent::release_velocity`, and static voice-work bounds without
   truncating key-off tails or breaking existing voice accounting.
4. **No convolution IR processor exists.** Guitar cabinets, acoustic
   soundboards/bodies, and concert-hall/plate reverbs are approximated with
   four cascaded `synth.svf/1` filters or one 8-line FDN reverb
   (`fx.reverb/1`).
5. **Naive FFT convolution breaks MaaC's latency, determinism, and checkpoint
   contracts.** Ordinary block overlap-add introduces latency (breaking
   [§15.1](../../MaaC-1-Specification.md#151-latency-is-explicit) zero-PDC
   alignment), external SIMD FFT crates risk cross-platform floating-point
   drift, and cloning a raw multi-megabyte frequency-domain delay line (FDL) on
   every `Checkpoint` (`nodes.clone()`) would bloat `RenderSession` memory by
   hundreds of megabytes.

This proposal specifies two orthogonal engine upgrades that remove those
ceilings while keeping MaaC's declarative core, finite resource bounds,
strict `binary64` determinism, Cranelift JIT parity, and byte-identical replay
of all existing V1–V7 plans and `N(A)` execution hashes intact.

## 2. Locked architectural decisions (2026-12-30)

1. **Multi-sample backing storage:** Single PCM atlas slicing via optional
   `SampleAsset.offset_frames`, private library `asset { kind = audio; ... }`,
   and `sample.slice = [start frame, end frame]` — keeping 1 FD and 1 page
   cache per bank rather than adding a multi-FD pool.
2. **Convolution scope:** Both tiers backed by one deterministic zero-latency
   `PartitionedConvolver` core:
   - `synth.convolve/1` in instrument `shared` and `effect` graphs for short
     body/cabinet IRs (up to 8,192 frames ≈ 170.7 ms at 48 kHz);
   - `fx.convolve/1` in top-level production mix graphs (`maac.production/1`)
     for long room/hall/plate IRs (up to 480,000 frames = 10 s at 48 kHz),
     supporting mono, stereo, and true-stereo (paired stereo IRs).
3. **Wire/plan compatibility:** Extend `InstrumentResources` (`synth.sample/1`
   and `synth.convolve/1`) using `late` config/param defaults and
   `skip_serializing_if` so existing V1–V7 plans and `N(A)` hashes stay
   byte-identical. Introduce `PlanV8` for top-level `fx.convolve/1` (which
   references `audio_assets`), with `PlanV8::into_v7()` cleanly lowering any
   plan without `fx.convolve/1` to V7 and below.

---

## 3. Part 1 — Single PCM atlas & library audio assets

### 3.1 Private audio assets in libraries

Today, composition documents can declare `asset <id> { kind = audio; ... }`
and bind multiple `sample` objects to it via `asset = &id`
([instruments §Samples](../instruments.md#samples)), whereas library documents
forbid `asset` and force every `sample` to repeat `path`, `hash`, `format`,
`rate`, `channels`, and `frames`, creating one `AudioAsset` per sample.

This contract permits top-level `asset` declarations inside `library` documents
under strict private-backing rules:

```maac
maac 1;
library grand_piano { version = "1.0.0"; license = "CC0-1.0"; }

asset bank {
  kind = audio;
  path = "grand-piano-bank.pcm";
  hash = "sha256:<64 lowercase hex digits>";
  format = "pcm_f32le_interleaved/1";
  rate = 48000Hz;
  channels = 2;
  frames = 14400000;
}

sample c4_mf {
  asset = &bank;
  slice = [192000frame, 384000frame];
  root = C4;
  loop = [48000frame, 144000frame];
  loop_crossfade = 512frame;
}
```

**Rules:**

- A library `asset` MUST have `kind = audio` and `format = "pcm_f32le_interleaved/1"`.
  `kind = descriptor` or any other kind in a library is `E_CAPABILITY`.
- Library `asset` declarations are **document-private**: they are never
  exported, cannot be referenced through `&alias.asset_id` by callers
  (`E_REFERENCE`), and do not count as musical exports for
  [module-artifact eligibility](../musical-module-artifact.md).
- `SourceBundle` asset discovery (`src/bundle.rs`) scans library `asset`
  declarations with the same project-relative POSIX path normalization,
  root-containment checks, and `--disk-media` snapshot flow as composition
  assets.
- During `LibrarySet::resolve`, library audio assets lower into
  `LibrarySet::sample_assets` with reserved plan IDs `__lib_asset_<index>`
  (disjoint from composition IDs and existing `__<sample_id>` IDs).
- **Deduplication:** Multiple library `asset` declarations across imported
  libraries with identical `(normalized_path, hash, format, rate_hz, channels,
  frames)` collapse to a single plan `AudioAsset`, sharing one decoded buffer /
  one disk `File` handle and page cache. Conflicting metadata for the same
  `normalized_path` fails with `E_CONFLICT` / `E_ASSET`.
- Existing direct-PCM `sample { path = ...; format = ...; }` declarations
  remain accepted and unchanged.

### 3.2 `sample` slicing and loop crossfade

Two optional fields are added to `sample` declarations:

| Field | Legal forms | Type / unit | Default | Constraint |
| --- | --- | --- | --- | --- |
| `slice` | `asset = &id` form (composition or library) | `[start frame, end frame]` | `[0frame, asset.frames]` | Integers `0 <= start < end <= asset.frames` (`E_RANGE`) |
| `loop_crossfade` | All `sample` forms | `<N>frame` | `0frame` | Integer `0 <= N <= min(loop_start, (loop_end - loop_start) / 2)`; forbidden without `loop` (`E_RANGE`) |

**Coordinate convention:**

- Let the sample's effective frame count be `F = end - start` when `slice` is
  given, else `asset.frames` (or the WAV frame count).
- `loop = [a frame, b frame]` is ALWAYS **slice-relative**:
  `0 <= a < b <= F`. Moving a sample inside a packed atlas changes only
  `slice`, never `loop` or musical playback.
- Requiring `loop_crossfade <= a` guarantees that the pre-loop lead-in window
  `[a - C, a)` exists strictly inside the slice without reading before frame 0.
- Requiring `loop_crossfade <= (b - a) / 2` guarantees the crossfade tail
  `[b - C, b)` never overlaps itself.

### 3.3 Wire format and backward compatibility

In `src/sample_instrument.rs`:

```rust
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleAsset {
    pub id: String,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub offset_frames: u64,
    pub frames: u64,
}
```

And on `InstrumentSample`:

```rust
#[serde(default, skip_serializing_if = "is_zero_u64")]
pub loop_crossfade_frames: u64,
```

- When `offset_frames == 0` and `loop_crossfade_frames == 0`, serialized wire
  bytes are **100% byte-identical** to current plans.
- Validation enforces `sample.asset.offset_frames.checked_add(sample.asset.frames) <= Some(buffer.frames())`
  and `sample.asset.frames >= 1` (`E_RANGE` / `E_ASSET`).
- Asset-backed samples continue to require plan version 4 or later (unchanged).
- `SamplePlayback::from_buffer` binds a validated `Arc<AudioBuffer>` and reads
  frame `k` of the sample at `offset_frames + k` in the shared `AudioBuffer`
  with zero extra allocation or FD usage.

### 3.4 Updated resource ceilings

| Limit | Current | Proposed | Rationale |
| --- | ---: | ---: | --- |
| `MAX_LIBRARY_SAMPLE_DECLARATIONS` | 64 | **2,048** | Fits full 88-key × 4-vel × 4-RR + release layers (~1,500 slices) in one atlas |
| `MAX_SAMPLE_ZONES` (per `synth.sample/1`) | 128 | **2,048** | Matches slice capacity per multi-sampled instrument |
| `MAX_BUNDLE_ASSETS` | 64 | 64 *(unchanged)* | Atlas packs hundreds of samples into 1 asset; FD count stays bounded |
| `MAX_EMBEDDED_SAMPLES` (inline WAV values) | 262,144 | 262,144 *(unchanged)* | Keeps standalone JSON plans compact |
| `MAX_DISK_MEDIA_FILE_BYTES` / `TOTAL_BYTES` | 1 GiB / 1 GiB | 1 GiB / 1 GiB *(unchanged)* | Fits large 48 kHz stereo multisample banks safely; revisit only if measured insufficient |

### 3.5 SF2 / SFZ importer (`src/sampler_import/emit_maac.rs`)

- `EmitMode::InlineWav` keeps its existing 262,144-value compact behavior so
  zero-flag `maac build` remains self-contained.
- `EmitMode::DiskMedia` changes from emitting up to 64 separate `.pcm` files to
  emitting **one** concatenated `<slug>-bank.pcm`, one private library
  `asset <slug>_bank`, and up to 2,048 `sample` declarations with `slice`,
  `loop`, `loop_crossfade` (when present in SFZ), and `interpolation = cubic`.
- SFZ `seq_length` / `seq_position` map directly to `rr_count` / `rr_index`
  (§4.4), and SFZ `trigger=release` regions map to a companion `synth.sample/1`
  node with `trigger = release` (§4.5).

---

## 4. Part 2 — Production sampler extensions (`synth.sample/1`)

### 4.1 Config and parameter contract

All new configuration keys and parameters on `synth.sample/1` are marked `late`
so omitting them — or writing their default value — produces the exact same
canonical `N(A)` tree, execution hash, and wire JSON as before.

#### Node `config` keys

| Key | Type | Default | Late? | Allowed / Notes |
| --- | --- | --- | :---: | --- |
| `channels` | `1 \| 2` | `1` | no | Unchanged |
| `fade_shape` | `linear \| equal_power` | `linear` | no | Unchanged |
| `zones` | list of `SampleZone` | required | no | 1..=2,048 entries |
| `interpolation` | `linear \| cubic \| sinc8` | `linear` | **yes** | Sample resampling kernel (§4.2) |
| `trigger` | `attack \| release` | `attack` | **yes** | Note-on vs note-off triggering (§4.5) |
| `on_join` | `pitch \| crossfade` | `pitch` | **yes** | Connected-note behavior (§4.6); forbidden with `trigger = release` (`E_RANGE`) |
| `join_fade` | seconds (`Rational`) | `30ms` | **yes** | `1ms..=500ms`; accepted **only** when `on_join = crossfade` (`E_UNKNOWN_FIELD` / `E_RANGE` otherwise) |

#### Node `params`

| Parameter | Unit | Rate | Default | Range | Late? | Notes |
| --- | --- | --- | --- | --- | :---: | --- |
| `ratio` | Dimensionless | Sample | `1` | `-64..=64` | no | Unchanged |
| `frequency` | Hz | Sample | `0Hz` | `-24000Hz..=24000Hz` | no | Unchanged |
| `level` | Dimensionless | Sample | `1` | `0..=16` | no | Unchanged |
| `offset` | Seconds | Note-on | `0s` | `0s..=3600s` | **yes** | Initial playback start time within each triggered sample (§4.3) |

**`Param::late` normalization rule:** `src/processor.rs` adds `late: bool`
(default `false`) to `Param`, mirroring `ConfigKey::late`. In
`src/normalization.rs`, `late` parameters holding their default value are
stripped from canonical `N(A)` just like `late` config keys (lines 273–282).
Therefore, adding `offset` to `SAMPLE.params` leaves every existing
`synth.sample/1` composition's `N(A)` hash byte-identical.

#### `SampleZone` optional fields

Existing fields (`sample`, `low`, `high`, `velocity`, `key_fade`,
`velocity_fade`) are unchanged. Three optional round-robin fields are added
(omitted from `N(A)` and wire JSON via `skip_serializing_if` when absent):

| Field | Type | Default | Constraint |
| --- | --- | --- | --- |
| `rr_group` | Nonempty ASCII identifier (`<= 64` bytes) | absent | Optional; defaults to `"__default"` when `rr_index` is given |
| `rr_index` | Integer `0..rr_count` | absent | Required if and only if `rr_count` is present (`E_RANGE`) |
| `rr_count` | Integer `2..=32` | absent | All zones sharing the same `rr_group` on one node MUST declare the same `rr_count` (`E_RANGE`) |

### 4.2 Exact interpolation kernels (binary64, deterministic)

Let `F` be the sample's slice frame count and `loop = Some([a, b))` (when
present). Define the sample-index reader `S(i)` for signed integer `i`:

- When `loop = Some([a, b))` and the playback position has entered the loop
  (`position >= a as f64`): indices wrap inside `[a, b)` as
  `idx(i) = a + (i - a).rem_euclid(b - a)`.
- Otherwise (unlooped, or pre-loop lead-in `position < a as f64`):
  `S(i) = 0.0` if `i < 0` or `i >= F`, else the decoded `f64::from(f32)` sample
  at `offset_frames + i`.

Let `n = floor(position)` and `t = position - n` in `[0, 1)`. All arithmetic is
plain non-fused `binary64` (no `mul_add` / FMA):

1. **`linear`** (default, unchanged):
   ```text
   y = (1.0 - t) * S(n) + t * S(n + 1)
   ```
2. **`cubic`** (4-point Catmull-Rom / cubic Hermite):
   Read `y_m1 = S(n - 1)`, `y_0 = S(n)`, `y_1 = S(n + 1)`, `y_2 = S(n + 2)`.
   ```text
   c0 = y_0
   c1 = 0.5 * (y_1 - y_m1)
   c2 = y_m1 - 2.5 * y_0 + 2.0 * y_1 - 0.5 * y_2
   c3 = 0.5 * (y_2 - y_m1) + 1.5 * (y_0 - y_1)
   y  = ((c3 * t + c2) * t + c1) * t + c0
   ```
   Requires at most 4 frame reads (`AudioBuffer::sample_window` fetches contiguous
   frames in a single disk-cache lock acquisition).
3. **`sinc8`** (8-tap octave-banded Hann-windowed sinc):
   Uses a fixed deterministic `OnceLock` table (`SINC8_TABLE`, matching the
   pattern of `TableBanks` in `src/synth.rs`):
   - **Cutoff bands (5 levels):** `fc_band ∈ [1.0, 0.7071067811865476, 0.5, 0.25, 0.125]`.
     Given positive playback `step = (f*ratio + freq) / root_hz * sample_rate / rate`:
     choose the highest band with `fc <= min(1.0, 0.9 / step.max(1.0))` (or
     `0.125` for extreme upward shifts `step > 7.2`).
   - **Sub-phase resolution:** `P = 256` phases (`p ∈ 0..256`, fractional phase
     `t` linearly interpolated between phase `floor(t * 256)` and next phase
     `+1`, with wrap to `t = 1.0` stored at index `256`, so `257` entries per
     band, `5 × 257 × 8 × 8 bytes = 82,240 bytes` total static RAM).
   - **Tap weights** for band `fc`, phase `phi = p / 256.0`, tap `k ∈ -3..=4`,
     `u = k as f64 - phi`:
     ```text
     w(u) = 0.5 * (1.0 + cos(PI * u / 4.0))    if |u| < 4.0 else 0.0
     s(u) = 1.0                                if u == 0.0
            else sin(PI * fc * u) / (PI * fc * u)
     raw[k] = fc * s(u) * w(u)
     h[k]   = raw[k] / sum_{j=-3..=4} raw[j]   (exact unity DC gain)
     ```
   - **Evaluation order:** sum `k = -3` through `+4` in ascending order:
     `sum += h_interp[k] * S(n + k)`.
   - Zero transcendental calls in the audio inner loop; identical bits on all
     platforms for the same `libm` table init.

### 4.3 Start offset and loop crossfade

- **Start offset (`params.offset`):** Evaluated at note-on (or join target
  activation for `on_join = crossfade`), including note-on controls and
  modulations (such as `synth.velocity/1` or `synth.random/1`). For each
  active layer, initial position is:
  ```text
  start_pos = offset_seconds * f64::from(recorded.rate_hz)
  ```
  If `start_pos >= F as f64` (past the end of an unlooped sample), the layer
  produces silence cleanly (not an error, so velocity modulation near the tail
  of a short sample never aborts a render). If the sample has `loop = [a, b)`
  and `start_pos >= b as f64`, `start_pos` wraps into `[a, b)` via
  `a + (start_pos - a) mod (b - a)`.
- **Loop crossfade (`loop_crossfade_frames = C > 0`):**
  When `loop = Some([a, b))` and `position >= (b - C) as f64` (having entered
  the loop tail `[b - C, b)`):
  ```text
  d    = position - (b - C) as f64          // in [0, C)
  u    = d / (C as f64)                     // in [0, 1)
  tail = interpolate(position)
  lead = interpolate((a - C) as f64 + d)    // pre-loop window [a - C, a)
  ```
  - If `fade_shape == Linear`: `out = (1.0 - u) * tail + u * lead`.
  - If `fade_shape == EqualPower`:
    `out = cos(FRAC_PI_2 * u) * tail + sin(FRAC_PI_2 * u) * lead`.
  - When `C == 0`, this branch is skipped completely (bit-identical to today).

### 4.4 Deterministic round-robin (RR)

- **State ownership:** `InstrumentRuntime` (`src/voice.rs`) owns
  `rr_counters: BTreeMap<(usize, String), u32>` keyed by
  `(compiled_node_index, rr_group)`, initialized empty at engine reset and
  cloned automatically inside `Checkpoint`.
- **Execution order & parallel safety:** In `DspEngine`, `note_on` events are
  always dispatched sequentially on the main thread in canonical event order
  `(frame, order, address)` *before* voice blocks are handed to worker threads.
  At `note_on` (for `trigger = attack`) or `note_off` (for `trigger = release`),
  for each `synth.sample/1` node that has RR zones:
  1. Find all RR groups that have at least one zone matching `(pitch_hz, vel)`
     with positive key×velocity gain.
  2. For each matched `rr_group` (in deterministic `BTreeSet` group-name order):
     read `slot = counter % rr_count`, record `selected_rr[rr_group] = slot` on
     the voice's `ProcessorState::Sample`, and increment `counter = counter.wrapping_add(1)`.
  3. Only zones whose `rr_index == selected_rr[rr_group]` (plus non-RR zones)
     become active `SampleLayer`s for that voice.
- **Properties:**
  - Zero consecutive repeats for any `rr_count >= 2` (eliminates machine-gun
    effect on drums, staccato strings, and repeated piano notes).
  - Strictly deterministic across thread counts (`1` vs `4` threads).
  - Compatible with `CheckpointSet`: edits at or after frame `T` cannot affect
    `rr_counters` prior to `T`, so all checkpoints `<= T` remain exact.
  - Because zone selection still fails with `E_RANGE` if no zone matches a note
    on any `rr_index` slot, plan/library validation checks that within any
    `rr_group`, every `rr_index` in `0..rr_count` is declared by at least one
    zone (`E_RANGE` if a slot is completely missing).

### 4.5 Release-trigger samples (`trigger = release`)

- **Validation:** Every zone sample referenced by a `synth.sample/1` node with
  `trigger = release` MUST have `loop_frames == None` (`E_RANGE`). Forbidding
  loops guarantees every release-trigger layer has a finite duration bounded by
  its sample length.
- **Runtime behavior:**
  - From `note_on` until `note_off`: outputs `0.0` (no active layers).
  - At `note_off` (frame `off_frame`): captures `pitch_hz` at `off_frame` and
    `event.release_velocity` (already present on `ResolvedEvent` in `[0, 1]`,
    default `0.5`), resolves matching zones + RR slot, applies `params.offset`
    captured at `note_off`, and starts those `SampleLayer`s.
  - Out-of-range pitch or `release_velocity` fails with `E_RANGE`, matching
    `trigger = attack` and MaaC's rule against silently dropping notes.
  - **Interaction with `amplitude = &amp` and voice lifetime:**
    In `src/voice.rs`, every voice's output is multiplied by
    `amplitude * voice.velocity_at(frame)`, and the voice retires when its
    designated `amplitude` ADSR finishes. Rather than adding a second voice
    retirement path or bypassing `amplitude`, `amplitude = &amp` remains the
    single canonical voice-lifetime and static-work bound:
    - Instruments with `trigger = release` size `amp.release` to cover the
      key-off tail (for example `600ms`, with a gentle curve) and give the
      attack `synth.sample/1` node its own fast damper `synth.adsr/1` (for
      example `100ms` release) modulating its `level` or a `synth.gain/1`.
    - Authors who want release-sample loudness to decay with held-note duration
      can modulate `release_sample.params.level` directly with a decay
      `synth.adsr/1` in the voice graph.
    - This preserves MaaC's voice-output multiplication contract and static
      voice-work accounting with zero special cases, while forbidding `loop` on
      `trigger = release` zones ensures release layers terminate cleanly inside
      the release tail.

### 4.6 Connected-note legato crossfade (`on_join = crossfade`)

MaaC already resolves connected notes into `NoteJoin { from, slur, slide_seconds }`
(`src/plan.rs`) and routes them into an existing `VoiceState` (`src/voice.rs`).

- **`on_join = pitch` (default):** Unchanged — keeps existing `SampleLayer`s
  and glides playback rate via `VoiceState::pitch_glide`.
- **`on_join = crossfade`:**
  - At the joined note's `on_frame`, the existing active `SampleLayer`s move
    into `fading_layers` with `fade_elapsed = 0`, `fade_total = round(join_fade * rate)`
    (clamped `>= 1`).
  - New `SampleLayer`s are resolved for the joined note's `(target_pitch_hz,
    target_velocity)` (with RR advance if applicable) starting at
    `params.offset` captured at the join frame — allowing legato notes to skip
    the initial attack transient cleanly.
  - Over `fade_total` frames, `u = fade_elapsed / fade_total`:
    - `fade_shape == Linear`: `out = (1 - u) * fading_sum + u * active_sum`.
    - `fade_shape == EqualPower`:
      `out = cos(FRAC_PI_2 * u) * fading_sum + sin(FRAC_PI_2 * u) * active_sum`.
  - Once `fade_elapsed >= fade_total`, `fading_layers` is cleared. If another
    join arrives before a previous crossfade finishes, `fading_layers` is
    replaced by the outgoing `active_layers` scaled by their instantaneous fade
    gain (bounded layer count; never grows unboundedly).
  - **Zero lookahead:** Starts at `on_frame` (no 500 ms line lookahead like
    `synth.bow/1`), so `Schedule::reads_lines` (`src/dsp/checkpoint.rs`) stays
    `false` and checkpoint reuse is completely unaffected.

### 4.7 Work and active-layer bounds

- Per-sample work of `synth.sample/1` (`src/processor.rs` / `src/graph.rs`):
  - `interpolation = linear`: **1 unit** (unchanged)
  - `interpolation = cubic`: **2 units**
  - `interpolation = sinc8`: **4 units**
- **Simultaneous layer ceiling:** A single `synth.sample/1` note may activate
  at most **16** simultaneous overlapping zones (`MAX_ACTIVE_SAMPLE_LAYERS = 16`;
  exceeding it fails at note-on with `E_RESOURCE_LIMIT`). This prevents an
  untrusted plan from overlapping 2,048 zones on one key to bypass work limits.

---

## 5. Part 3 — Zero-latency partitioned convolution IR

### 5.1 Impulse declaration (`impulse`) for libraries and compositions

Parallel to `wavetable` and `sample`, add a top-level `impulse` declaration
legal in both `library` and `composition` documents:

```maac
impulse cab_4x12 {
  path = "cab-4x12.wav";
  hash = "sha256:<64 lowercase hex digits>";
}

// Or backed by a shared PCM atlas asset:
impulse body_violin {
  asset = &ir_bank;
  slice = [0frame, 2048frame];
}
```

**Rules:**

- Accepts either a pinned mono/stereo finite WAV (8/16/24/32-bit PCM or
  float32) OR `asset = &id` (with optional `slice = [start frame, end frame]`)
  referencing a `pcm_f32le_interleaved/1` audio asset.
- **Exact rate requirement:** The recorded sample rate MUST equal `48000Hz`
  (`E_RANGE` otherwise). MaaC never silently resamples impulse responses.
- **Length requirement:** `1 <= frames <= 8_192` for `synth.convolve/1`
  (≈ 170.7 ms at 48 kHz). Embedded WAV impulses share `MAX_EMBEDDED_SAMPLES`
  (262,144 values) with wavetables and embedded WAV samples.
- At most `MAX_LIBRARY_IMPULSES = 64` per `LibrarySet`.
- Travels in `InstrumentResources` as optional `impulses: Vec<ImpulseResponse>`
  and `impulse_sources: Vec<ImpulseSource>` with
  `#[serde(default, skip_serializing_if = "Vec::is_empty")]` so existing plans
  without impulses stay byte-identical.

### 5.2 Tier 1 — `synth.convolve/1` (instrument `shared` and `effect` graphs)

```maac
instrument electric_guitar_ir {
  channels = 2;
  voice voice { ... }
  shared amp_stage {
    channels = 2;
    output = &cab:out;
    node cab {
      type = "synth.convolve/1";
      config = { channels = 2; ir = &cab_4x12; };
      params = { mix = 1; gain = 1; };
    }
    connect in_cab { from = &input:out; to = &cab:in; }
  }
}
```

| Field | Kind | Default | Allowed range / rules |
| --- | --- | --- | --- |
| `config.channels` | Immutable | required | `1` or `2` (input & output audio width) |
| `config.ir` | Immutable | required | Reference to an `impulse` export. IR channels MUST be `1` (convolves every input channel identically) or equal `config.channels` (`E_PORT_TYPE` otherwise). IR length `1..=8_192` frames (`E_RESOURCE_LIMIT`). |
| `params.mix` | Sample-rate | `1` | `0..=1` (Dimensionless: `(1 - mix) * dry + mix * wet`) |
| `params.gain` | Sample-rate | `1` | `0..=16` (Dimensionless wet gain applied before `mix`) |

- **Placement:** New `Placement::SharedOrEffect` in `src/processor.rs`.
  Forbidden inside `voice` graphs (`E_CAPABILITY`) because LTI convolution
  distributes over voice summation (`h * Σ v_i == Σ (h * v_i)`), so running it
  once in `shared` yields mathematically identical audio at `1/N` CPU and
  memory cost.
- **Latency & causality:** `0` frames technical latency; declares same-sample
  feedthrough (`Read::Now`, cannot close an algebraic loop).

### 5.3 Tier 2 — `fx.convolve/1` (top-level mix graph, `maac.production/1`)

Sits beside `fx.eq/1`, `fx.compressor/1`, `fx.reverb/1`, and `fx.limiter/1`
under `project.requires = ["maac.production/1"]`:

```maac
// Standard mono or stereo IR:
node hall {
  type = "fx.convolve/1";
  config = { channels = 2; ir = &concert_hall_ir; predelay = 18ms; };
  params = { mix = 0.28; gain = 0dB; };
}

// True-stereo (4-channel matrix LL/LR/RL/RR) via standard stereo IR pair:
node m7_hall {
  type = "fx.convolve/1";
  config = {
    channels = 2;
    ir_left = &m7_hall_l;   // 2ch: (L->L, L->R)
    ir_right = &m7_hall_r;  // 2ch: (R->L, R->R)
    predelay = 22ms;
  };
  params = { mix = 0.25; gain = 0dB; };
}
```

**Why paired `ir_left`/`ir_right` for true-stereo:** `AudioAsset` strictly
enforces `channels ∈ {1, 2}` (`src/audio_asset.rs`). Real-world true-stereo IR
collections (Bricasti M7, OpenAIR, Altiverb) ship as stereo pairs (`*_L` and
`*_R`). Pairing two 2-channel `AudioAsset`s gives full 4-path true-stereo
(`out_L = in_L*LL + in_R*RL`, `out_R = in_L*LR + in_R*RR`) without changing
`AudioAsset`'s mono/stereo invariant anywhere in the codebase.

| Field | Kind | Default | Allowed range / rules |
| --- | --- | --- | --- |
| `config.channels` | Immutable | required | `1` or `2` |
| `config.ir` | Immutable | optional | `&audio_asset` (`pcm_f32le_interleaved/1`, `48000Hz`, `1..=480_000` frames, `channels == 1` or `config.channels`). Mutually exclusive with `ir_left`/`ir_right` (`E_CONFLICT` / `E_RANGE`). |
| `config.ir_left`, `config.ir_right` | Immutable | optional | Both required together; requires `config.channels == 2`; both assets MUST be `channels == 2`, `48000Hz`, `1..=480_000` frames. |
| `config.slice` / `config.slice_left` / `config.slice_right` | Immutable | optional | `[start frame, end frame]` within the corresponding asset, up to `480_000` frames (`10 s`). |
| `config.predelay` | Immutable | `0ms` | `0ms..=250ms` (`0..=12_000` frames, exact `round(48000 * predelay)`), matching [production §5](../production.md#5-reverb--fxreverb1) so predelay is glitch-free and statically bounded. |
| `params.mix` | Sample-rate | `1` | `0..=1` (`(1 - mix) * dry + mix * wet`) |
| `params.gain` | Sample-rate | `0dB` | `-48dB..=+24dB` (`10^(gain/20)` applied to wet signal before `mix`) |

### 5.4 Zero-latency non-uniform partitioned convolution (NUPC)

Both `synth.convolve/1` and `fx.convolve/1` execute the same `PartitionedConvolver`
kernel (`src/convolve.rs`).

#### Partition schedule (aligned to `BLOCK_GRID = 128`)

Given an IR `h[0..L)` (`1 <= L <= 480_000`):

| Tier | IR frame span | Block size `B` | FFT size `2B` | Count of partitions | Computation |
| --- | --- | ---: | ---: | ---: | --- |
| **Head** | `0 .. min(L, 128)` | `1` (direct) | — | 1 | Direct time-domain FIR ring: **0 samples latency** |
| **Stage 1** | `128 .. 640` | `128` | `256` | up to 4 | Uniform FDL, runs every `128` frames |
| **Stage 2** | `640 .. 2,688` | `512` | `1,024` | up to 4 | Uniform FDL, runs every `512` frames |
| **Stage 3** | `2,688 .. 10,880` | `2,048` | `4,096` | up to 4 | Uniform FDL, runs every `2,048` frames |
| **Stage 4** | `10,880 .. 480,000` | `8,192` | `16,384` | up to 58 | Uniform FDL, runs every `8,192` frames |

- `synth.convolve/1` (max `L = 8,192`) uses only **Head + Stage 1 + Stage 2 +
  up to 3 partitions of Stage 3** (never allocates Stage 4).
- **Causality & exact 0-sample latency:**
  - Every stage with block size `B` starts at IR offset `>= B`.
  - When input block `[kB - B, kB)` finishes at frame `kB - 1`, its `2B`-point
    overlap-save FFT is computed and pushed into that stage's FDL, and the
    stage's `B`-sample contribution for future frames `[kB, (k+1)B)` is
    immediately ready via inverse FFT.
  - Because every tail stage begins at IR offset `>= B`, output at frame `n`
    depends ONLY on inputs `<= n` (head FIR covers `h[0..128]` using
    `x[n - 127 ..= n]`, tail stages cover `h[128..L)` using already-completed
    past blocks).
  - Technical latency is strictly **0 frames** (`technical_latency_frames() == 0`).
  - Mathematically equivalent to direct time-domain convolution
    `y[n] = Σ_{k=0}^{L-1} h[k] x[n - k]` up to `binary64` FFT rounding
    (acceptance bound: RMS and max absolute difference `< 1e-12` against a
    brute-force reference FIR).

#### Pure-Rust deterministic `binary64` Real-FFT

- Zero new Cargo dependencies (no `rustfft` / runtime AVX2/NEON/FMA dispatch).
- Extends the deterministic radix-2 `f64` FFT pattern in `src/wavetable.rs` to
  an explicit **radix-2/4 real-to-complex / complex-to-real `f64` FFT** with:
  - Fixed twiddle tables precomputed once per FFT size (`256, 1024, 4096, 16384`)
    in `OnceLock` (no per-frame `sin`/`cos`).
  - Strict non-fused arithmetic (`mul_add` forbidden) and fixed butterfly order.
  - Identical output on native and `wasm32` targets.
- Nonfinite validation checks input, parameters, and each committed output
  sample (`E_NONFINITE`, no silent clamping or NaN scrubbing).

### 5.5 `CompiledResources` caching & persistent (`Arc`) CoW-FDL checkpoints

To avoid the checkpoint memory explosion identified in §1:

1. **Immutable `Arc<PreparedIr>` in `CompiledResources` (`src/dsp.rs`):**
   - Pre-FFT'd IR partition spectra are keyed by `(ir_asset_hash, slice, layout)`
     inside `CompiledResources` (just like `TableBank` and `SamplePlayback`).
   - Survives score edits in `RenderSession` with zero re-FFT work and **0
     bytes cloned per `Checkpoint`**.
2. **Copy-on-Write (`Arc`) FDL slots in runtime state:**
   - Each stage's FDL stores `Vec<Arc<[Complex]>>` (one `Arc` per completed
     block spectrum of length `B + 1` complex `f64` values, since real FFT is
     conjugate-symmetric!).
   - Once a block spectrum is written to slot `s`, that `Arc<[Complex]>` is
     **never mutated in place**; when slot `s` is overwritten `P` blocks later,
     a fresh `Arc` replaces the pointer.
   - **Checkpoint cost for a 10 s true-stereo convolver:**
     - Raw FDL size if deep-copied: `~2 × 60 × 8,193 × 16 B ≈ 16 MiB` per
       checkpoint.
     - With `Arc` FDL slots: cloning a checkpoint copies `~140` `Arc` pointers
       (`~1.1 KiB`) + the small in-progress input/output staging buffers
       (`2 × 8,192 × 2 ch × 8 B ≈ 256 KiB`) — a **~60× memory reduction** with
       **O(1) instant restore** and **100% bit-identity**!
   - Update `tests/checkpoint_cost.rs` to verify real heap growth with active
     `fx.convolve/1` nodes stays well within `ESTIMATED_CHECKPOINT_BYTES`
     (`8 MiB` in `src/dsp/session.rs`).

### 5.6 Resource, memory, and work bounds

Add explicit finite bounds to `PlanLimits` (`src/plan.rs`):

| Limit | Default | Notes |
| --- | ---: | --- |
| `max_synth_convolve_frames` | `8_192` | Per `synth.convolve/1` node (~170.7 ms at 48 kHz) |
| `max_fx_convolve_frames` | `480_000` | Per `fx.convolve/1` node (10 s at 48 kHz) |
| `max_convolution_ir_cells` | `4_194_304` | Aggregate IR channel-frames across all convolver nodes (~32 MiB of `f64` time-domain equivalent; e.g., 2× 10 s true-stereo halls or 16× 5 s stereo halls) |

**Per-frame work accounting:**
Let `P_total` be the total complex-multiply-accumulate partition count weighted
by path count `M` (`1` for mono, `2` for stereo, `4` for true-stereo):
- Head FIR (`H = min(L, 128)`): `ceil(M * H / 16)` units/frame.
- Tail stages: `sum_s ceil(M * partitions_s * 2)` units/frame (amortized FFT +
  FDL MAC cost, calibrated against `synth.drive/1` during Phase 3 benchmarks so
  untrusted plans cannot DoS CPU).
- `fx.convolve/1` predelay frames count against existing
  `PlanLimits::max_production_delay_cells`.

### 5.7 Tail warning in `maac analyze`

Consistent with MaaC's deterministic duration contract, `fx.convolve/1` and
`synth.convolve/1` NEVER implicitly extend `project.tail` or `total_frames`.
Instead, `maac analyze` emits a non-fatal diagnostic finding when any
connected `fx.convolve/1` has `ir_duration + predelay > project.tail` so
authors catch clipped reverb tails immediately.

---

## 6. Wire versioning, JIT, `arch2` invariants & diagnostics

### 6.1 Plan versioning (`PlanV8`)

- **Why `PlanV8`:** Following `src/plan_v4.rs`–`src/plan_v7.rs` and
  `PlanArtifact::lowered` (`src/plan_artifact.rs`), every new top-level node
  variant that references `audio_assets` introduces a new plan version so older
  readers fail loudly (`E_VERSION`) instead of misinterpreting unknown nodes.
- `PlanV8` adds one variant to `ProcessorV8`:
  ```rust
  Convolve {
      channels: u8,
      ir: ConvolveIrRef, // Single { asset, slice } | TrueStereo { left, right, slice_left, slice_right }
      predelay_frames: u32,
  }
  ```
- `PlanV8::into_v7()` rejects plans containing `ProcessorV8::Convolve` with
  `E_VERSION` and lowers all other plans to `PlanV7` byte-identically.
- Compositions that use only `synth.sample/1` extensions and `synth.convolve/1`
  (without top-level `fx.convolve/1`) stay on their existing minimum plan
  version (V2–V7) with zero version bump required.

### 6.2 Cranelift JIT & `arch2` processor declarations

- **JIT (`src/jit.rs`):** Both `synth.sample/1` (extended) and
  `synth.convolve/1` execute via `JitNodeKind::Helper` (`extern "C"` Rust
  helpers). No Cranelift IR lowering changes are needed; differential
  JIT-vs-interpreter tests verify every `f64` output bit matches identically.
- **`arch2` single-declaration rule (`src/processor.rs`):**
  - `synth.convolve/1` is added once as a `Declaration` in `src/processor.rs`
    with `Placement::SharedOrEffect` and registered in `ALL`.
  - New `synth.sample/1` config keys and `offset` param are declared with
    `late(...)` in `src/processor.rs`.
  - `tests/fixtures/processor_facts.txt`, `tests/processor_wire.rs`,
    `docs/instruments.md`, and `docs/capabilities.md` are updated together and
    verified by the existing doc/declaration consistency tests.

### 6.3 Diagnostic codes

| Failure condition | Code |
| --- | --- |
| Library `asset` with `kind != audio` or unsupported format | `E_CAPABILITY` / `E_ASSET` |
| `synth.convolve/1` placed in a `voice` graph | `E_CAPABILITY` |
| `slice`, `loop`, `loop_crossfade`, `join_fade`, `rr_index`/`rr_count`, IR rate `!= 48000Hz` out of bounds | `E_RANGE` |
| `loop` on a `trigger = release` zone, or `join_fade` when `on_join = pitch` | `E_RANGE` |
| Missing `rr_index` slot in `0..rr_count`, or mismatched `rr_count` within `rr_group` | `E_RANGE` |
| IR / sample channel layout mismatch (`mono` vs `stereo` / `true_stereo`) | `E_PORT_TYPE` |
| Exceeding `2,048` samples/zones, `16` active layers, `8,192`/`480,000` IR frames, or `max_convolution_ir_cells` | `E_RESOURCE_LIMIT` |
| `fx.convolve/1` in a plan lowered to version `< 8` | `E_VERSION` |
| Nonfinite input, IR sample, FFT intermediate, or output | `E_NONFINITE` |

---

## 7. Phased delivery & acceptance criteria

Each phase is independently testable and shippable with zero regressions to
existing examples or lockfiles.

### Phase 1 — Atlas storage & sampler fidelity
- **Scope:** Library private `asset kind = audio` (+ deduplication),
  `sample.slice`, `sample.loop_crossfade`, `SampleAsset.offset_frames`,
  `MAX_LIBRARY_SAMPLE_DECLARATIONS` / `MAX_SAMPLE_ZONES` → `2,048`,
  `Param::late`, `synth.sample/1` `interpolation = cubic | sinc8` + `offset`,
  and `emit_maac.rs` `--disk-media` single-atlas output.
- **Acceptance evidence:**
  - All existing examples and `tests/processor_song.rs` / `tests/processor_wire.rs`
    render **bit-identically** with unchanged `N(A)` hashes.
  - A 1,024-sample stereo `--disk-media` atlas loads and renders using **1**
    backing disk `File` handle (verified under low FD limits).
  - Spectral test: pitching a 1 kHz / 4 kHz band-limited sample up +7 semitones
    measurably reduces HF droop (`cubic`) and foldover aliasing (`sinc8`) vs
    `linear`.
  - Loop-crossfade test: a discontinuous loop boundary shows zero click jump
    with `loop_crossfade > 0`.
  - Differential JIT vs interpreter `f64` bit-identity test passes for all
    three interpolation modes.

### Phase 2 — Sampler musical articulation
- **Scope:** Deterministic sequential Round-Robin (`rr_group`, `rr_index`,
  `rr_count`), `trigger = release` (consuming `release_velocity`), and
  `on_join = crossfade` (`join_fade`), plus SFZ importer wiring for
  `seq_length`/`seq_position` and `trigger=release`.
- **Acceptance evidence:**
  - Repeated identical hits cycle deterministically `0 -> 1 -> ... -> N-1 -> 0`
    identically under `1` and `4` render threads and across `Checkpoint`
    resume.
  - `trigger = release` fires at `off_frame` with `release_velocity` and plays
    cleanly within `amp.release` while an independent attack damper ADSR closes
    early without truncating the key-off sample.
  - `on_join = crossfade` transitions smoothly between zones with zero
    amplitude click and zero checkpoint lookahead penalty (`reads_lines == false`).

### Phase 3 — Zero-latency partitioned convolution IR
- **Scope:** Pure-Rust deterministic `f64` Real-FFT + NUPC `PartitionedConvolver`
  with CoW `Arc` FDL (`src/convolve.rs`), `CompiledResources` IR spectrum
  caching, `impulse` declaration, `synth.convolve/1`, `PlanV8` +
  `fx.convolve/1` (mono, stereo, true-stereo pair), and `maac analyze` tail
  warning.
- **Acceptance evidence:**
  - **Exactness:** NUPC output matches brute-force direct FIR convolution
    within `< 1e-12` max abs error across 1-sample, 128-sample, 2,048-sample,
    and 192,000-sample (4 s) mono/stereo/true-stereo IRs with 0-sample latency.
  - **Determinism & JIT:** Identical `f64` output bits across repeated runs,
    thread counts, JIT vs interpreter, and `Checkpoint` restore mid-tail.
  - **Checkpoint memory:** Cloning 20 checkpoints of a 4 s true-stereo
    `fx.convolve/1` adds `< 1 MiB` delta per checkpoint (verified in
    `tests/checkpoint_cost.rs`).
  - **Performance benchmark:** Record single-core release render speed for a
    4 s true-stereo IR at 48 kHz and calibrate `fx.convolve/1` /
    `synth.convolve/1` work units from measured ns/frame (following the
    methodology in `docs/instruments.md`).
