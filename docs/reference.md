# MaaC CLI and library reference

This reference covers the MaaC CLI and Rust library for the MaaC source
language.

## Commands

| Invocation | Result |
| --- | --- |
| `maac check [INPUT] [--project-root ROOT] [--profile default\|song]` | Resolve and budget-check a composition, or validate every library export |
| `maac compile [INPUT] -o PLAN [--project-root ROOT] [--profile default\|song]` | Resolve a composition bundle and write an independently loadable versioned JSON plan |
| `maac render PLAN -o AUDIO [--format float32\|pcm16\|ogg] [--loop-wrap \| --start-frame N --end-frame M [--preroll-frames K]] [--profile default\|song]` | Validate an explicit plan file under the caller's profile, then render it to WAV or pure-Rust Ogg Vorbis; `--loop-wrap` folds the release/reverb tail back onto bar 1 and embeds a RIFF `smpl` loop chunk (WAV) or `LOOPSTART`/`LOOPLENGTH` Vorbis Comments (OGG); an optional frame pair exports a reset-origin half-open excerpt (`--preroll-frames` renders a fast approximate preview) |
| `maac build [INPUT] -o AUDIO [--format float32\|pcm16\|ogg] [--loop-wrap \| --window region:ID\|bars:FIRST-LAST [--preroll SECONDS]] [--project-root ROOT] [--profile default\|song]` | Resolve, compile and render a composition bundle through the same selected limits; `--loop-wrap` produces a seamless score-length loop WAV (with RIFF `smpl` chunk) or OGG (with `LOOPSTART`/`LOOPLENGTH` comments); `--window` exports an exact reset-origin section/bar excerpt (or fast `--preroll` preview) |
| `maac analyze [INPUT] [--section auto\|regions\|whole\|bars:N] [--window ... [--preroll SECONDS]] [--source PORT]... [--lead PORT]... [--images DIR] [--write-wav AUDIO [--format float32\|pcm16\|ogg] [--loop-wrap]] [--force] [--profile default\|song]` | Measure per-section and per-source loudness, peaks, spectra, stereo, dynamics, and findings in one pass; `--write-wav` writes the project output WAV or OGG (optionally `--loop-wrap`) during the same render pass |
| `maac export-sfx [INPUT] -o DIR [--format float32\|pcm16\|ogg] [--region ID]... [--variations N] [--seed-stride N] [--pitch-jitter-cents C] [--trim-silence] [--silence-threshold-db DB] [--pad-ms MS] [--manifest] [--force] [--project-root ROOT] [--profile default\|song]` | Batch-slice named `region`s (or whole score) into individual game SFX WAV/OGG files with optional zero-latency silence trimming, deterministic AST `seed` rewrites, deterministic micro-pitch jitter, and `sfx-manifest.json` |
| `maac import-soundfont FILE [--list-presets] [-o DIR] [--bank N] [--program N] [--name SLUG] [--disk-media] [--force] [--profile default\|song]` | Parse a local `.sf2` SoundFont or `.sfz` sample instrument in pure Rust and emit a validated, SHA-256 pinned MaaC library (`imported/<slug>/<slug>.maac`) using inline WAV or full-resolution uncompressed `--disk-media` PCM |
| `maac import-midi FILE -o OUTPUT [--name ID] [--subdiv N] [--no-verify] [--force] [--profile default\|song]` | Parse a Standard MIDI File (`.mid`, Format 0/1, PPQ or SMPTE) into ready-to-compile `.maac` source with exact rational timing (`1/48q` default preserving 16ths and triplets), GM -> stdlib instrument mapping, and Channel 10 drums |
| `maac init [OUTPUT] [-t/--template game-bgm\|game-stems\|sfx-pack\|hello\|christmas] [--list] [--force]` | Scaffold a runnable starter `.maac` project from built-in templates embedded in the binary (no repo clone required) |
| `maac watch [INPUT] [-o AUDIO \| --sfx-dir DIR] [--format float32\|pcm16\|ogg] [--loop-wrap] [--analyze] [--lead PORT]... [--interval-ms N] [--once] [--max-rebuilds N] [--project-root ROOT] [--profile default\|song]` | Watch a `.maac` project and its local imports, auto-rebuilding WAV/OGG audio (single-pass with `--analyze`) or batch SFX clips on every save while preserving the last valid output across syntax errors |
| `maac calibrate [INPUT] [--instrument ID]... [--target LUFS] [--pitch PITCH] [--project-root ROOT] [--profile default\|song]` | Render each custom `instrument` on a 4-bar reference phrase, measure BS.1770-5 integrated LUFS and true peak, and recommend the exact gain multiplier and `level` default |
| `maac deliver INPUT --delivery ID --output-dir DIR [--target ID] [--loop-wrap] [--profile default\|song]` | Render selected named targets from source or retained JSON, analyze final WAVs, and publish a manifest; `--loop-wrap` folds each target's tail onto bar 1 so all stems share the exact score loop length with embedded RIFF `smpl` loop chunks |
| `maac instruments [NAME]` | List the built-in catalog, or show one instrument with controls, musical guidance and runnable usage |
| `maac instruments [NAME] --library ID` | Select an exact built-in version for catalog listing or named detail |
| `maac instruments --libraries` | List embedded library identities, reserved source paths and hashes |
| `maac patch SOURCE PATCH.json -o OUTPUT [--project-root ROOT] [--force] [--check-compile [--profile default\|song]]` | Apply one Protocol 2 transaction with source-preserving projection; structured results include the new revision, inverse patch, impact, and diagnostics. With `--check-compile`, a patch that leaves a document which does not compile under the profile is refused with the compile's first error |
| `maac materialize-instance INPUT PLACEMENT --pattern NEW_ID -o OUTPUT [--project-root ROOT] [--force]` | Give one placement private pattern occurrences; return the edit, inverse, and complete original-to-new event/source mapping |
| `maac query-events INPUT --start-q Q --end-q Q [--plan] [--project-root ROOT] [--profile default\|song]` | Return complete resolved events intersecting an exact half-open score window; `--plan` treats input as retained JSON |
| `maac export-midi [INPUT] -o OUTPUT [--split-tracks] [--track ID]... [--articulation-map FILE] [--articulation TRACK=MAP[:TECHNIQUE]]... [--no-expression] [--plan] [--force] [--project-root ROOT] [--profile default\|song]` | Export a composition or retained plan to Format 1 `.mid` (with `CC1`/`CC11`/`CC74` expression, 14-bit Pitch Bend, keyswitches / UACC `CC32` when bound, and tempo ramps unless `--no-expression`); `--split-tracks` writes one numbered `.mid` per track into `OUTPUT` directory |
| `maac listen [--session-dir DIR] [--bars FIRST-LAST] [--save-baseline [NAME] \| --diff [NAME] \| --clear-baseline [NAME]]` | Read live multi-bus DAW telemetry published by `MaaC Listen` FX plugins, or pin and compare Before/After mix baseline snapshots |
| `maac hash FILE` | Print the `sha256:` pin for the file's exact bytes without writing a file |
| `maac sync-imports [INPUT]... [--check] [--project-root ROOT]` | Recompute and update SHA-256 `hash` pins for local `import` and asset declarations bottom-up across files or a directory (defaults to `.`); `--check` verifies without modifying files and exits `E_HASH` if stale |


`patch` accepts a MaaC source file and an exact Protocol 2 transaction. The transaction
base revision is checked against the authored typed graph before mutation. The command
loads the source through the same bounded `SourceBundle` resolver used by compilation;
`--project-root` selects the containment root for local imports. Every private candidate
is re-resolved, so edited import paths/hashes are checked for path containment, cycles,
resource limits, built-in identities, and exact SHA-256 pins before commit. Reusable
library sources are valid patch targets, and recognized production-extension/`fx.*`
preconditions share the production execution normalizer. The complete candidate is
semantically validated before publication. `-o` is required; an existing destination is
preserved unless `--force` is explicit. The source projector uses parser spans, so
unrelated comments and formatting are copied byte-for-byte. Unknown processor/extension
contracts still require a host-provided implementation rather than being guessed.

[`materialize-instance`](materialize-instance.md) copies all repeated and nested
occurrences of the selected placement into private source patterns, preserving
exact musical transforms and remapping its existing overrides. Inserts remain
placement-local and occur once. The operation uses the same revision, validation,
inverse, and atomic output rules as `patch`. Its structured result retains the
address correspondence; structural identity changes can affect identity-derived
render behavior, so byte-identical audio is not promised.

[`query-events`](windowed-event-query.md) selects events from a fully validated
resolved performance. Bounds are exact global quarter-note coordinates; notes
retain complete gates and source mappings, even when only their middle falls in
the requested window. The command reads source or a retained plan and writes no
output file. Use `--json` for complete event payloads.

`--json` selects structured command results and diagnostics. `--force` permits
replacing an existing output. Render/build/analyze/export-sfx accept
`--format float32` (default), `--format pcm16`, or `--format ogg` (pure-Rust
Ogg Vorbis; embeds `LOOPSTART=0` and `LOOPLENGTH=<frames>` Vorbis Comments with
`--loop-wrap`). Exit status is zero for success and nonzero for failure.
Use the executable's `--help` for argument syntax.

`render` accepts `--start-frame N` and `--end-frame M` only as a pair. They
select `[N, M)` in reset-origin engine frames, including the plan's declared
tail, with `0 <= N <= M <= plan.output.total_frames`; an empty interval is a
valid zero-frame WAV. The full plan is still validated and executed through
its complete end, so stateful effects and diagnostics retain their preceding
and trailing context. Only the selected frames are written. See the
[reset-correct range contract](render-range.md). `--preroll-frames K` (with
`--start-frame`) renders only `[N - K, M)` from reset state: a fast preview
that approximates the excerpt; see
[previews](render-range.md#previews---preroll-frames).

Optional/directory entry and execution-profile forms above implement the
[project-entrypoint extension](project-entrypoint.md); see its
[validation evidence](reports/project-entrypoint-delivery.md). For source commands, omitted `INPUT` selects
`cwd/main.maac`, and an existing directory selects `DIR/main.maac`. There is no
recursive or ancestor search. `-o` remains required where shown, and relative
outputs remain relative to the process cwd. Explicit filenames retain their
existing behavior; `render`/`hash` do not discover `main.maac`.

`--profile` is per-command on check/compile/build/render/deliver/play/record/query-events, not a language
conformance declaration. Default work remains 500,000,000; explicit `song`
permits at most 100,000,000,000 work units with every other bound unchanged.
Under the default profile, a refusal for execution work that `song` would allow
adds `hint: --profile song allows up to 100000000000 units`, and `--json` errors
carry it as `hint`.
Composition `check` includes this budget validation. Large retained plans need
explicit song selection on render or query-events; source/plan data cannot select an allowance.

`check`, `compile`, and `build` resolve hash-pinned imports and wavetable assets
before compilation. Exact `builtin` imports resolve from the executable, with
no sound-library directory or asset download. `INPUT` may be absolute or
relative to the current working directory. For explicit files, the existing
canonical-file-parent default root is preserved. Omitted/directory forms retain
the selected directory as root before resolving any `main.maac` symlink; an
outside target fails unless an explicit root admits it. Entry-symlink imports
retain their canonical-target declaring-file interpretation. Pass
`--project-root ROOT` when valid project-relative dependencies cross that
directory boundary. Resolution remains local and rejects absolute dependency
paths, root escapes, symlink escapes, missing files, cycles, and hash
mismatches. `check` accepts both compositions and libraries; `compile` and
`build` require a composition.

`deliver` requires explicit `INPUT`, a source file/project directory or retained
performance-plan JSON. It accepts `--project-root` for source resolution,
repeatable `--target ID`, `--force`, and the global `--json` result option.
Target IDs must be unique and defined; omitted selection renders every target.
Selection order does not change execution or identity. Files are written under
`--output-dir`; filenames are derived independently of the selected subset.
Every target captures its exact port from one complete graph execution; stems
are not promised to reconstruct the master.

Source IDs are case-sensitive ASCII, so the CLI uses the following filename
mapping to protect distinct IDs on case-insensitive filesystems and fit their
component-length limits:

| File | Filename rule |
| --- | --- |
| Ordinary target | `<delivery>.<target>.wav` when neither ID contains ASCII uppercase and the complete name is at most 255 bytes |
| Uppercase/mixed-case or long target name | `<delivery-prefix>.<target-prefix>.<digest>.wav`, where each prefix is at most the first 80 ASCII bytes of its full ID; at most 230 bytes total |
| Lowercase delivery manifest | `<delivery>.manifest.json`; at most 142 bytes for a valid 128-byte ID |
| Uppercase/mixed-case delivery manifest | `<delivery-prefix>.<digest>.manifest.json`, using at most the first 80 ASCII bytes; at most 159 bytes total |

Each digest is the full 64-character lowercase SHA-256 hex string, with no
`sha256:` prefix. Target names hash the byte sequence
`"maac.production.artifact-filename/1" + NUL + full_delivery_ID + NUL + full_target_ID`.
Manifest names hash
`"maac.production.manifest-filename/1" + NUL + full_delivery_ID`.
IDs use their exact original ASCII/UTF-8 spelling, including case. Thus ordinary
lowercase examples retain their readable names, while `MASTER` and `master`
remain distinct. Full IDs and actual filenames are recorded in the manifest.
Any generated filename collision after ASCII case folding fails with
`E_OUTPUT_COLLISION` before rendering, even with `--force`.

Delivery definitions select 44.1/48/96 kHz and `wav_f32le`, `wav_pcm24le`, or
`wav_pcm16le`. Dither is explicit: `none`, or seeded TPDF for integer PCM.
There is no automatic trimming, normalization, limiting, or loudness correction.
Each final encoded artifact is reopened for authoritative measurements.
Unmeasurable requested loudness fails its check. Failed limits retain completed
WAVs and the manifest, with completed artifact status, failed check status, and
nonzero command exit. A target conversion failure permits independent targets
to finish; the report distinguishes partial artifact completion from checks.
An analysis failure still retains its completed WAV.

Publication is atomic per file, with overwrite protection unless `--force` is
present; the complete manifest follows processing and analysis. Publication is
not a transaction across all files. The [resource bounds](capabilities.md#production-resource-bounds)
include separate plan and delivery work budgets. The
[metering audit](reports/production-metering-evidence.md) records applicable fixtures
for analyzer `maac.analysis.bs1770-5/2` and true-peak profile
`maac.truepeak.bs1770-5.annex2-4x/1`, plus the historical 16× comparison. These
commands do not advertise full ITU/EBU conformance.

For the repository example, use `--project-root .`: its descriptor asset path
is package-relative while the source is in `examples/`. A source whose
descriptor names the built-in schema (`builtin = "maac.production/1"`) needs
no project root for it. For example:

```sh
maac deliver examples/production.maac --project-root . --profile song --delivery release_cd --output-dir production-output
maac deliver production.json --profile song --delivery archive --target master --output-dir archive-output
```

Built-in imports use `import basic { builtin = "std/basic/1.0.0"; }`. This form
cannot include `path` or `hash`; unavailable versions fail explicitly. Discovery
uses `maac instruments --json` for `catalog`, or `maac instruments NAME --json`
for `instrument`, within the structured command result. Catalog records include
`library`, `source_path`, `source_hash` and `instruments`. Each instrument has
`name`, `family`, `description`, `channels`, `guidance`, `controls` and runnable
`usage`. Control metadata includes `unit`, `rate`, exact-string rational
`default`/`min`/`max`, and `min_open`/`max_open`.

Version-selected discovery supports `std/acoustic/1.0.0` separately from the
default `std/basic/1.0.0`; the [acoustic guide](acoustic-guitars.md) records its
current validation status. `--libraries` conflicts with both a positional name
and `--library`. Unknown versions and names produce `E_REFERENCE`, without
fallback. Explicit selection adds optional top-level JSON `library`; library
listing adds `libraries: LibraryInfo[]`, with `command: "instruments"` and
`input: "@builtin"`. Unused optional fields are omitted. Default basic JSON
results remain unchanged.

The loader pins an open project-root directory and uses contained relative
opens for each source and asset. It verifies regular-file type and reads bytes
from the same handle, preserving containment if path components change during
resolution. Contained relative and absolute symlinks remain supported.

Source, plan, and `hash` inputs use a 4 MiB per-file bound. In human mode,
`maac hash FILE` writes one copy-ready `sha256:` line. With `--json`, the same
value is the `digest` field. `maac sync-imports` updates local `import`,
`sample`, `wavetable`, and `asset` SHA-256 pins (including empty `hash = ""`
placeholders) in bottom-up topological order so transitive library chains and
shared-theme variants converge in a single pass; it edits only the quoted
`hash` string spans (preserving comments, whitespace, and line endings
byte-for-byte), validates every edited file before publishing any write
atomically, refuses import cycles and project-root escapes, and accepts
`--check` for dry-run CI verification. Failed output writes do not publish
partial destinations. Compilation validates source and schedules; rendering can
additionally fail for runtime voice capacity, nonfinite DSP results, export
overload, or I/O errors.

Float32 export rounds each binary64 sample to IEEE float32 and rejects nonfinite
conversion. PCM16 first rejects samples outside `[-1,1]`, then uses
`round(sample * 32767)` with halfway cases away from zero. Thus `-1` maps to
`-32767` and `+1` to `32767`; this symmetric convention leaves `-32768` unused.
It does not dither or change the gain of the rendered signal.

## Library boundaries

| API | Responsibility |
| --- | --- |
| `syntax::parse` / `maac::parse` | Parse a string into a source-preserving `Document` |
| `syntax::parse_file` | Bounded filesystem convenience wrapper |
| `bundle::SourceBundle` / `maac::SourceBundle` | Own project-relative MaaC source text and asset bytes for deterministic resolution |
| `bundle_fs::load_bundle` | Read a bounded local dependency graph under an explicit project root and resolve embedded built-ins |
| `stdlib::catalog` | Return `Result<Catalog, Diagnostics>` for the embedded collection, including source identity and exact control metadata |
| `stdlib::instrument` | Return `Result<InstrumentInfo, Diagnostics>` for one exact instrument name |
| `stdlib::libraries` | Return `Vec<LibraryInfo>` with exact `library`, `source_path`, and `source_hash` strings |
| `stdlib::catalog_for(library)` | Return `Result<Catalog, Diagnostics>` for one exact library identity |
| `stdlib::instrument_in(library, name)` | Return `Result<InstrumentInfo, Diagnostics>` for an exact library/name pair |
| `semantic::validate_source` | Validate source schema, units, references, and the built-in processor profile for a parsed document |
| `compiler::check` / `maac::check` | Validate one parsed document; imports are rejected because they have not been resolved |
| `compiler::compile` / `maac::compile` | Compile one parsed document; imports are rejected because they have not been resolved |
| `compiler::check_bundle` / `maac::check_bundle` | Resolve in-memory sources and validate a composition or every library export |
| `compiler::compile_bundle` / `maac::compile_bundle` | Resolve and compile a composition bundle into a self-contained version 2 plan |
| `plan::Plan::from_json` | Load and independently validate untrusted plan bytes |
| `maac::load_plan` | Root convenience wrapper for bounded plan-byte loading and validation |
| `plan::Plan::validate` | Validate an in-memory plan |
| `plan::Plan::to_json` | Validate and serialize a bounded plan artifact |
| `dsp::render` | Stream binary64 output frames to a fallible callback |
| `dsp::render_ports_with_limits` | Capture selected `PortRef`s in request order from one complete execution, with reused per-frame buffers and caller budgets |
| `plan::Plan::audio_output_channels` | Resolve a mono/stereo project-level audio output port |
| `production_delivery::deliver` | Publish a selected named delivery using `DeliveryOptions`, `DeliveryLimits`, and caller `PlanLimits` |
| `production_analysis::analyze_wav` | Analyze PCM reconstructed from an encoded artifact |
| `dsp::DspEngine` | Prepare, reset and render an immutable plan repeatedly |
| `export::write_wav` | Stream WAV samples to a caller-provided `Write + Seek` sink |
| `export::render_wav_to_path` | Render and atomically publish a WAV destination |
| `export::WavFormat` | Select `Float32` or `Pcm16` conversion |
| `export::FrameRange` | Describe a reset-origin half-open engine-frame interval |

These `Plan` APIs retain their version 1/2, step-tempo contracts. For both step
maps and [tempo ramps](tempo-ramps.md), use the additive versioned boundaries:

| API | Responsibility |
| --- | --- |
| `maac::compile_versioned` / `maac::compile_bundle_versioned` | Emit legacy plans for step-only scores or `PlanV3` for ramps |
| `maac::check_versioned` / `maac::check_bundle_versioned` | Validate ramp-capable source or bundles |
| `maac::load_plan_versioned` / `VersionedPlan::from_json` | Load and independently validate versions 1, 2 and 3 |
| `maac::render_versioned` / `DspEngine::new_versioned` | Render or prepare either representation |
| `export::write_wav_versioned` / `export::render_wav_to_path_versioned` | Export either representation with existing encoding/publication rules |
| `production_delivery::deliver_versioned` | Deliver either representation; ramp manifests use schema version 2 |

The compiler, loader, renderer and WAV functions also provide `_with_limits`
variants. Delivery already takes explicit `PlanLimits`. The CLI selects these
boundaries automatically. `VersionedPlan` contains `Legacy(Plan)` or `V3(PlanV3)`;
no existing public plan struct gains a required field.

For [native hits and sample kits](core-kit.md), [rate clips](audio-clips.md),
[warp-rate clips](warp-rate.md), and [core modulation](core-modulation.md),
use the additive artifact APIs. They also accept older plans and retain their behavior:

| API | Responsibility |
| --- | --- |
| `maac::compile_bundle_artifact` / `maac::check_bundle_artifact` | Compile or check bundles with native hits, arranged clips, embedded audio assets and core modulation |
| `PlanArtifact::from_json` / `PlanArtifact::to_json` | Independently validate and load/encode opaque standalone artifacts |
| `PlanArtifact::query_events_score_window` | Validate and return complete owned `WindowedEvent` records whose score gates or point onsets intersect a half-open score window |
| `maac::render_artifact` / `DspEngine::new_artifact` | Render or prepare versions 1–7 |
| `dsp::render_ports_artifact_with_limits` | Capture selected ports from the complete graph |
| `export::write_wav_artifact` / `export::render_wav_to_path_artifact` | Export with existing encoding and atomic publication rules |
| `export::write_wav_artifact_range` / `export::render_wav_to_path_artifact_range` | Export an explicit reset-origin frame range while retaining complete-plan execution and validation |
| `production_delivery::deliver_artifact` | Execute named deliveries; versions 4–7 use manifest version 2 |

Compiler, load/encode, renderer and WAV helpers provide `_with_limits` variants.
The artifact's representation is private; inspect `version()`, `output()`,
`event_count()`, `audio_clip_count()` or validated JSON. Public `Plan`, `PlanV3`, `VersionedPlan` and
`Processor` remain unchanged. The CLI automatically selects the artifact APIs.
For embedded CLI use, `cli::execute_artifact` returns an opaque
`ArtifactCommandResult` with `base()`, `hits()` and `audio_clips()` accessors;
`query-events` data is available through `score_window()` and
`queried_events()`. The legacy `cli::execute` returns `E_USAGE` for this
command because its `CommandResult` has no query payload.
`cli::execute` and `CommandResult` retain their existing contracts. JSON adds
`hits` and `audio_clips` only when positive, and `notes` counts actual notes.
Use `format_human_artifact` to format
the new result. Clip counts include both rate and warp-rate transports.
Control nodes and modulation edges do not add notes, hits, or clips. Control
ports cannot be captured as audio or selected as delivery outputs.

The compiler and DSP do not perform filesystem or network operations.
`stdlib::catalog()` and `stdlib::instrument(name)` derive public control
metadata from the embedded source definition. `catalog()` and `instrument(name)` retain their basic-library
defaults; selected-library APIs add discovery without changing those defaults.
The existing `stdlib::lookup(id) -> Option<BuiltinSource>` signature is unchanged.
Built-in imports still require
the bundle APIs: single parsed-document `check`/`compile` reject unresolved
imports, even when the imported source is embedded.
`bundle_fs::load_bundle` and the CLI own filesystem discovery, while the
compiler receives a complete `SourceBundle`. Bundle compilation supplies the
resolved reusable-instrument context that the public single-document
`semantic::validate_source` boundary does not have. The CLI also owns paths and
atomic destination publication; export converts streamed binary64 samples to
the selected WAV encoding.

The explicit resource extension adds `PlanLimits::song()` and consistent
`_with_limits` compiler, plan encode/decode, DSP, and WAV-export APIs. Existing
wrappers and generic Serde plan decoding keep default limits. No profile or
limits object is serialized into a plan. See the
[explicit limits contract](project-entrypoint.md#explicit-rust-limits-across-every-boundary)
for the agreed boundaries; chosen limits must propagate through all nested
validation, not be replaced by default wrappers midway through an operation.

For an explicitly authorized larger composition, the agreed API sequence is:

```rust
let limits = maac::plan::PlanLimits::song();
let plan = maac::compile_bundle_with_limits(&bundle, &limits)?;
let bytes = plan.to_json_with_limits(&limits)?;
let retained = maac::load_plan_with_limits(&bytes, &limits)?;
maac::render_with_limits(&retained, &limits, |frame| {
    assert!(frame.iter().all(|sample| sample.is_finite()));
    Ok(())
})?;
```

The selected-limit APIs passed the integrated regression suite. Existing
examples below intentionally use unchanged default wrappers.

For example, with a `source: &str` already available:

```rust
let document = maac::parse(source)?;
let plan = maac::compiler::compile(&document)?;
let bytes = plan.to_json()?;
let imported = maac::plan::Plan::from_json(&bytes)?;

let mut frames = 0_u64;
maac::dsp::render(&imported, |frame| {
    assert!(frame.iter().all(|sample| sample.is_finite()));
    frames += 1;
    Ok(())
})?;
assert_eq!(frames, imported.output.total_frames);
```

The callback receives one mono or stereo frame and can return an error to stop
rendering. It should stream to its consumer rather than accumulating a long
render in memory. Every new render starts from reset processor state.

For a composition containing only built-in imports, no dependency maps are
needed:

```rust
let bundle = maac::SourceBundle::new("song.maac", composition_source);
maac::check_bundle(&bundle)?;
let plan = maac::compile_bundle(&bundle)?;
let catalog = maac::stdlib::catalog()?;
let piano = maac::stdlib::instrument("mellow_piano")?;
```

The resolver adds the reserved identity `@builtin/std/basic/1.0.0.maac` and its
actual source hash. Embedded sources consume the existing bundle limits.
Version 2 plans contain library graphs, resolved noise seeds and provenance;
retained-plan rendering does not consult the catalog or require original
source files. Exact released built-in source bytes are frozen; updated sounds
require a new library version. See [basic instruments](basic-instruments.md).

For reusable sounds, supply the entry text, imported library text, and WAV
bytes already available to the host. Keys match the project-relative paths
declared in the sources, and their embedded pins must match the supplied bytes:

```rust
let mut bundle = maac::SourceBundle::new("reusable.maac", composition_source);
bundle.sources.insert("sounds/studio.maac".into(), library_source.into());
bundle.assets.insert("sounds/colors.wav".into(), wav_bytes);
maac::check_bundle(&bundle)?;
let plan = maac::compile_bundle(&bundle)?;
let standalone_json = plan.to_json()?;
```

`SourceBundle` also accepts a library as its entry for `check_bundle`.
`compile_bundle` requires a composition. The [starter sources](../examples/README.md)
provide a complete composition, library, and pinned wavetable asset.

The AST retains authored source, object/field/value spans, exact numeric values,
and typed value variants. It is not an editing transaction engine. The plan
retains resolved events and source mappings; it is not a substitute for the
authored source. See the [format reference](performance-plan.md) and
[diagnostics guide](diagnostics.md).

All seven plan versions retain optional `production` settings; plans without
those settings omit the field. The existing Rust fields are `Plan.production`
and `PlanV3.production`; versions 4–7 are accessed through the opaque artifact API.
Native processor tags were introduced in versions 1 and 2 and are also supported
in versions 3–7.
`PlanLimits` adds `max_production_delay_cells`; exhaustive Rust struct literals
must include it or use `..PlanLimits::default()`. Exhaustive `Plan` literals
need `production: None` when no delivery is defined. These Rust additions do
not change existing valid serialized plans. See the
[retained production contract](performance-plan.md#native-production-and-named-deliveries).

### Interactive sessions and playback

Long-lived hosts (such as a companion studio GUI linking `maac` in-process) can
keep engine checkpoints in memory across edits and stream audio into an output
callback without opening an audio device inside `maac`. All of these types live
in `maac::dsp` and are library-only (not exposed by the CLI).

| Entry point | Purpose |
| --- | --- |
| `DspEngine::render_with_checkpoints` / `DspEngine::restore_from` / `Checkpoint` | Snapshot mutable engine state at chosen frames and resume bit-identically |
| `CheckpointSet` / `Reuse` / `Resumed` | Compare an edited `PlanArtifact` against saved checkpoints (`Unchanged`, `From(frame)`, or `Full(reason)`) and resume from the latest valid checkpoint |
| `RenderSession` / `SessionPolicy` / `RenderReport` | Synchronous long-lived exact render across `update(&plan)` and `render(start, end, cb)`, with checkpoint thinning under a memory budget (`1 GiB` default, counted at `ESTIMATED_CHECKPOINT_BYTES` = 8 MiB each) |
| `BackgroundSession` / `SessionStatus` | `RenderSession` plus a background pre-render worker (`update` returns immediately; foreground `render` pauses the worker; stale checkpoints are never committed) |
| `BackgroundSession::play(start, PlaybackConfig)` / `Playback` / `PlaybackStatus` / `PlaybackSwitch` | Streaming producer thread ahead of a non-blocking, allocation-free `Playback::read(&mut [f64])` suited for an audio callback, with live edit catch-up, approximate preview/start, `seek`, and seamless looping |

Key configuration fields:

- `SessionPolicy`: `spacing_frames` (at least 32), `budget_bytes`,
  `render_threads: Option<usize>` (foreground `RenderSession::render`; `None`
  uses `MAAC_RENDER_THREADS` or `min(cores, 4)`), and
  `prerender_threads: Option<usize>` (background worker; `None` inherits
  `render_threads`). Builders: `SessionPolicy::new(spacing)`,
  `with_budget_bytes`, `with_render_threads`, `with_prerender_threads`.
- `PlaybackConfig`: `lead_frames` (default 65 536), `chunk_frames` (default
  2 048, minimum 64), `pause_prerender`, `preview_preroll_frames` (default
  24 000; 0 disables approximate preview), `approximate_start` (default true),
  `render_threads: Option<usize>` (engines owned by this playback),
  `loop_range: Option<RenderSpan>` (seamless exact loop of `[start, end)`), and
  `edit_debounce: Duration` (default `Duration::ZERO`; coalesces rapid edits
  while keeping the ring fed; `seek` bypasses debounce).
- `Playback::set_loop(Option<RenderSpan>)` turns looping on or off or updates
  the loop range while playing, trimming any over-buffered frames past the new
  boundary. Every pass of `[start, end)` is bit-identical to an exact render of
  that range, and `PlaybackStatus::position` wraps accurately across boundaries.

```rust
use std::time::Duration;
use maac::dsp::{BackgroundSession, PlaybackConfig, RenderSpan, SessionPolicy};
use maac::plan::PlanLimits;

let limits = PlanLimits::song();
let policy = SessionPolicy::new(48_000 * 4)
    .with_render_threads(4)
    .with_prerender_threads(1);
let session = BackgroundSession::new(&plan, &limits, policy)?;
let playback = session.play(
    0,
    PlaybackConfig {
        render_threads: Some(4),
        loop_range: Some(RenderSpan { start: 0, end: 48_000 * 8 }),
        edit_debounce: Duration::from_millis(80),
        ..PlaybackConfig::default()
    },
)?;

// Inside an audio callback (non-blocking, allocation-free in steady state):
let mut out = vec![0.0_f64; 512 * playback.channels()];
let _frames_read = playback.read(&mut out);
```

See the [checkpoint renderer proposal](design/checkpoint-renderer-proposal.md)
for measurements, invalidation rules, and limits.
