//! Public command-line orchestration. Filesystem reads and publication live
//! here; compiler and DSP modules receive parsed source/plans only.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

use clap::{
    error::ErrorKind, Arg, ArgAction, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
};
use serde::Serialize;

use crate::archive::ArchiveSnapshot;
use crate::archive_history::{ArchiveHistory, FreezeCheckStatus, NodeGroupReuseStatus};
use crate::bundle::sha256_digest;
use crate::bundle::SourceBundle;
use crate::bundle_fs;
use crate::compiler;
use crate::diagnostic::{Diagnostic, Diagnostics, Span};
use crate::disk_media::DiskMediaProject;
use crate::dsp::RenderError;
use crate::export::{self, ExportError, FrameRange, WavFormat, WavStats, MAX_INPUT_BYTES};
use crate::media_import::{self, ImportedWav, WavImportRange};
use crate::plan::{Plan, PlanError, PlanLimits, PortRef};
use crate::plan_v3::VersionedPlan;
use crate::syntax::{parse, Document};
use crate::{ModuleArtifact, PlanArtifact, WindowedEvent, MAX_MODULE_ARTIFACT_JSON_BYTES};

#[derive(Parser, Debug)]
#[command(
    name = "maac",
    version,
    about = "MaaC (Music as a Code) compiler and renderer"
)]
pub struct Cli {
    /// Emit one structured JSON result or error on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    /// Disable the per-node incremental stem cache for this run (also `MAAC_NO_CACHE=1`).
    #[arg(long, global = true)]
    pub no_cache: bool,
    /// Override the per-node incremental stem cache directory (also `MAAC_CACHE_DIR`).
    #[arg(long, global = true, value_name = "DIR")]
    pub cache_dir: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Resolve and validate a composition bundle or reusable library.
    Check {
        /// Source file or project directory (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Resolve a composition bundle into a standalone versioned performance plan.
    Compile {
        /// Source file or project directory (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        force: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Validate an imported performance plan and stream it to WAV or Ogg Vorbis.
    Render {
        input: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Output audio encoding (`float32`, `pcm16`, or `ogg`).
        #[arg(long, value_enum, default_value_t = FormatArg::Float32)]
        format: FormatArg,
        /// Fold the release/reverb tail back onto bar 1 for a seamless loop and
        /// embed a RIFF `smpl` loop chunk (WAV) or `LOOPSTART`/`LOOPLENGTH`
        /// Vorbis Comments (OGG).
        #[arg(long)]
        loop_wrap: bool,
        #[arg(long)]
        force: bool,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Resolve and compile a composition bundle directly to WAV or Ogg Vorbis.
    Build {
        /// Source file or project directory (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Output audio encoding (`float32`, `pcm16`, or `ogg`).
        #[arg(long, value_enum, default_value_t = FormatArg::Float32)]
        format: FormatArg,
        /// Render only a score window: `region:ID` or `bars:FIRST-LAST`.
        #[arg(long)]
        window: Option<String>,
        /// With `--window`: start rendering this many seconds before the window
        /// from reset state (faster preview, approximate effect tails).
        #[arg(long, value_name = "SECONDS", requires = "window")]
        preroll: Option<f64>,
        /// Fold the release/reverb tail back onto bar 1 for a seamless loop and
        /// embed a RIFF `smpl` loop chunk (WAV) or `LOOPSTART`/`LOOPLENGTH`
        /// Vorbis Comments (OGG).
        #[arg(long, conflicts_with = "window")]
        loop_wrap: bool,
        #[arg(long)]
        force: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Measure a composition for an AI producer: per-section and per-source
    /// loudness, peaks, octave bands and stereo, findings, and optional images.
    Analyze {
        /// Source file/project directory, or a retained performance-plan JSON file.
        input: Option<PathBuf>,
        /// Sections: auto (regions, else 4-bar blocks), regions, whole, or bars:N.
        #[arg(long, default_value = "auto")]
        section: String,
        /// Analyse only a window: region:ID or bars:FIRST-LAST. Rendering
        /// stops at the window's end, and the result is exact.
        #[arg(long)]
        window: Option<String>,
        /// With --window: start rendering this many seconds before the window,
        /// from reset state. Faster, but approximate.
        #[arg(long, value_name = "SECONDS", requires = "window")]
        preroll: Option<f64>,
        /// Analyse this `node:port` besides the project output; repeat to add
        /// more (default: every output port that reaches the project output).
        #[arg(long = "source")]
        sources: Vec<String>,
        /// Write spectrogram and piano-roll PNG files to this directory.
        #[arg(long)]
        images: Option<PathBuf>,
        /// Also write the project output WAV (or OGG with `--format ogg`)
        /// during the same single render pass.
        #[arg(long, value_name = "AUDIO")]
        write_wav: Option<PathBuf>,
        /// With --write-wav: output audio encoding (`float32`, `pcm16`, or `ogg`).
        #[arg(long, value_enum, default_value_t = FormatArg::Float32, requires = "write_wav")]
        format: FormatArg,
        /// With --write-wav: fold the release/reverb tail back onto bar 1 for a
        /// seamless loop and embed a RIFF `smpl` loop chunk (WAV) or
        /// `LOOPSTART`/`LOOPLENGTH` Vorbis Comments (OGG).
        #[arg(long, requires = "write_wav", conflicts_with = "window")]
        loop_wrap: bool,
        /// Replace existing image or `--write-wav` files.
        #[arg(long)]
        force: bool,
        /// List every measured note: its level, its share of its band, and
        /// its pitch.
        #[arg(long)]
        notes: bool,
        /// A `node:port` meant to lead, compared with the rest of its mix
        /// point in each section; repeat for more than one lead.
        #[arg(long = "lead")]
        leads: Vec<String>,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Render a named master/stem delivery, analyze final WAVs, and publish its manifest.
    Deliver {
        /// Source file/project directory, or a retained performance-plan JSON file.
        input: PathBuf,
        #[arg(long)]
        delivery: String,
        #[arg(long)]
        output_dir: PathBuf,
        /// Select a named target; repeat to select several (default: all).
        #[arg(long = "target")]
        targets: Vec<String>,
        /// Fold each target's release/reverb tail back onto bar 1 for seamless
        /// looping and embed RIFF `smpl` loop chunks.
        #[arg(long)]
        loop_wrap: bool,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        project_root: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Query complete resolved events intersecting an exact half-open score window.
    QueryEvents {
        /// Source file/project directory, or a plan JSON file when --plan is set.
        input: PathBuf,
        /// Interpret INPUT as a retained performance-plan JSON file.
        #[arg(long, conflicts_with = "project_root")]
        plan: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance for source compilation.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
        /// Inclusive exact score-window start in quarter-note units.
        #[arg(
            long = "start-q",
            value_name = "RATIONAL",
            required = true,
            allow_hyphen_values = true
        )]
        start_q: String,
        /// Exclusive exact score-window end in quarter-note units.
        #[arg(
            long = "end-q",
            value_name = "RATIONAL",
            required = true,
            allow_hyphen_values = true
        )]
        end_q: String,
    },
    /// Apply one Protocol 2 transaction to source-preserving MaaC text.
    Patch {
        input: PathBuf,
        patch: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        project_root: Option<PathBuf>,
    },
    /// Materialize one placement as independently editable local patterns.
    MaterializeInstance {
        input: PathBuf,
        placement: String,
        /// ID for the new wrapper pattern.
        #[arg(long)]
        pattern: String,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        force: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
    },
    /// Compute the canonical SHA-256 pin for a bounded local file.
    Hash { input: PathBuf },
    /// Recompute and update SHA-256 `hash` pins for local `import` and asset
    /// declarations across one or more `.maac` files or a project directory.
    SyncImports {
        /// `.maac` file(s) or project directory(ies) to sync (defaults to `.`).
        inputs: Vec<PathBuf>,
        /// Verify pins without modifying files; exit non-zero (`E_HASH`) if any pin is stale.
        #[arg(long)]
        check: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
    },
    /// List embedded instruments, or describe one export with a runnable example.
    Instruments {
        name: Option<String>,
        /// Select an exact embedded library identity.
        #[arg(long)]
        library: Option<String>,
        /// List all embedded library identities.
        #[arg(long, conflicts_with_all = ["name", "library"])]
        libraries: bool,
    },
    /// Export, validate, or unpack a reusable musical source module.
    Module {
        #[command(subcommand)]
        command: ModuleCommand,
    },
    /// Import a WAV file or a frame crop into a new editable MaaC project.
    ImportWav {
        input: PathBuf,
        /// Retain the exact snapshotted source bytes as original.wav.
        #[arg(long)]
        retain_original: bool,
        /// Inclusive source frame at which the crop begins.
        #[arg(long, requires = "end_frame")]
        start_frame: Option<u64>,
        /// Exclusive source frame at which the crop ends.
        #[arg(long, requires = "start_frame")]
        end_frame: Option<u64>,
        /// New directory to receive main.maac, media.pcm, and import.json.
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Verify a retained WAV import and compile its current project closure.
    VerifyImport { project: PathBuf },
    /// Create, verify, or unpack a native composition archive.
    Archive {
        #[command(subcommand)]
        command: ArchiveCommand,
    },
    /// Read live multi-bus DAW mixing telemetry published by `MaaC Listen` FX plugins.
    Listen {
        /// Session directory holding `mix-session.json` (defaults to `$MAAC_LISTEN_DIR` or `~/.maac/listen`).
        #[arg(long)]
        session_dir: Option<PathBuf>,
        /// Optional inclusive bar window `FIRST-LAST` (e.g. `5-12`).
        #[arg(long)]
        bars: Option<String>,
        /// Pin the current live session as a baseline snapshot (optional name; default: `baseline.json`).
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "default",
            value_name = "NAME",
            conflicts_with_all = ["diff", "clear_baseline"]
        )]
        save_baseline: Option<String>,
        /// Compare the current live session against a saved baseline snapshot (optional name; default: `baseline.json`).
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "default",
            value_name = "NAME",
            conflicts_with_all = ["save_baseline", "clear_baseline"]
        )]
        diff: Option<String>,
        /// Remove a saved baseline snapshot (optional name; default: `baseline.json`).
        #[arg(
            long,
            num_args = 0..=1,
            default_missing_value = "default",
            value_name = "NAME",
            conflicts_with_all = ["save_baseline", "diff"]
        )]
        clear_baseline: Option<String>,
    },
    /// Export a composition bundle or retained performance plan to Format 1 MIDI (`.mid`).
    ExportMidi {
        /// Source file/project directory, or a plan JSON file when `--plan` is set (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        /// Output `.mid` file path, or output directory when `--split-tracks` is set.
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Write one Format 1 `.mid` file per track into `--output` directory.
        #[arg(long)]
        split_tracks: bool,
        /// Export only the named track(s) (target node ID); repeat to select several.
        #[arg(long = "track")]
        tracks: Vec<String>,
        /// Omit MIDI expression lanes (CC1 Dynamics, CC11 Expression, CC74 Brightness, Pitch Bend).
        #[arg(long)]
        no_expression: bool,
        /// Optional `maac.articulation-map/1` JSON file with custom maps and track bindings.
        #[arg(long)]
        articulation_map: Option<PathBuf>,
        /// Bind one track to an articulation map (`TRACK=MAP[:TECHNIQUE]`, e.g. `violins=bbcso_strings` or `basses=bbcso_strings:pizzicato`); repeat for multiple tracks.
        #[arg(long = "articulation", value_name = "TRACK=MAP[:TECHNIQUE]")]
        articulations: Vec<String>,
        /// Interpret INPUT as a retained performance-plan JSON file.
        #[arg(long, conflicts_with = "project_root")]
        plan: bool,
        /// Overwrite existing output `.mid` file(s).
        #[arg(long)]
        force: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
    },
    /// Measure loudness of custom `instrument` declarations and recommend calibrated `level` values (F42).
    Calibrate {
        /// Source file or project directory (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        /// Calibrate only the named custom instrument(s); repeat to select several (default: all).
        #[arg(long = "instrument")]
        instruments: Vec<String>,
        /// Target integrated loudness in LUFS (default `-20.0`, matching `std/studio`).
        #[arg(long, default_value_t = crate::calibrate::DEFAULT_TARGET_LUFS, allow_hyphen_values = true)]
        target_lufs: f64,
        /// Note velocity in `(0, 1]` for the reference phrase (default `0.7`).
        #[arg(long, default_value_t = crate::calibrate::DEFAULT_VELOCITY)]
        velocity: f64,
        /// Root pitch for the 4-bar reference phrase (default `C4`; use e.g. `C2` for bass).
        #[arg(long, default_value = "C4")]
        pitch: String,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Song)]
        profile: ProfileArg,
    },
    /// Import a SoundFont (`.sf2`) or SFZ (`.sfz`) sample instrument into a MaaC library.
    ImportSoundfont {
        /// Path to a local `.sf2` or `.sfz` instrument file.
        input: PathBuf,
        /// List available `(bank, program, name)` presets in an `.sf2` file without writing files.
        #[arg(long)]
        list_presets: bool,
        /// Target MaaC project root where `imported/<slug>/` will be written (default: `.`).
        #[arg(short = 'o', long, default_value = ".")]
        output_dir: PathBuf,
        /// SoundFont bank number to import (`.sf2` only, default `0`).
        #[arg(long, default_value_t = 0)]
        bank: u16,
        /// SoundFont program number to import (`.sf2` only, default `0`).
        #[arg(long, default_value_t = 0)]
        program: u16,
        /// Explicit MaaC identifier for the emitted folder and instrument slug.
        #[arg(long)]
        name: Option<String>,
        /// Emit full-resolution `pcm_f32le_interleaved/1` samples without decimation
        /// (use with `maac build --disk-media`).
        #[arg(long)]
        disk_media: bool,
        /// Overwrite an existing `imported/<slug>/<slug>.maac`.
        #[arg(long)]
        force: bool,
        /// Finite execution-work allowance used to validate the emitted library.
        #[arg(long, value_enum, default_value_t = ProfileArg::Song)]
        profile: ProfileArg,
    },
    /// Batch-export named `region`s (or whole score) as game-ready SFX clips
    /// with optional silence trimming and deterministic seed/pitch variations.
    ExportSfx {
        /// Source file or project directory (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        /// Output directory for exported SFX files (created if missing).
        #[arg(short = 'o', long)]
        output_dir: PathBuf,
        /// Output audio encoding (`float32`, `pcm16`, or `ogg`).
        #[arg(long, value_enum, default_value_t = FormatArg::Float32)]
        format: FormatArg,
        /// Export only the named `region` ID(s); repeat to select several (default: all regions, or whole score).
        #[arg(long = "region")]
        regions: Vec<String>,
        /// Number of deterministic variations to generate per clip (`1..=64`).
        #[arg(long, default_value_t = 1)]
        variations: u32,
        /// Integer offset added to every `seed = N` field per variation step (default `1`).
        #[arg(long, default_value_t = 1)]
        seed_stride: u32,
        /// Deterministic micro-pitch jitter (`±cents`, `0..=200`) applied to variations `2..=N`.
        #[arg(long, default_value_t = 0.0)]
        pitch_jitter_cents: f64,
        /// Trim leading and trailing dead silence for zero-latency game playback.
        #[arg(long)]
        trim_silence: bool,
        /// Silence gate threshold in dBFS used with `--trim-silence` (default `-60.0`).
        #[arg(long, default_value_t = -60.0, allow_hyphen_values = true)]
        silence_threshold_db: f64,
        /// Trailing decay pad in milliseconds kept after trimming (default `10.0`).
        #[arg(long, default_value_t = 10.0)]
        pad_ms: f64,
        /// Also write `sfx-manifest.json` inside `--output-dir`.
        #[arg(long)]
        manifest: bool,
        /// Replace existing output files.
        #[arg(long)]
        force: bool,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Song)]
        profile: ProfileArg,
    },
    /// Import a Standard MIDI File (`.mid`) into a ready-to-compile `.maac` score.
    ImportMidi {
        /// Path to a local `.mid` or `.midi` file.
        input: PathBuf,
        /// Output `.maac` source file path.
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Explicit MaaC project identifier (defaults to input filename stem).
        #[arg(long)]
        name: Option<String>,
        /// Quantization subdivisions per quarter note (`48` = 16ths + triplets [default], `1..=192`).
        #[arg(long, default_value_t = crate::midi_import::DEFAULT_IMPORT_SUBDIV_PER_Q)]
        subdiv: u16,
        /// Skip compiling the generated `.maac` score before publishing.
        #[arg(long)]
        no_verify: bool,
        /// Replace an existing output `.maac` file.
        #[arg(long)]
        force: bool,
        /// Finite execution-work allowance used to validate the generated score.
        #[arg(long, value_enum, default_value_t = ProfileArg::Song)]
        profile: ProfileArg,
    },
    /// Scaffold a ready-to-build MaaC starter project from a built-in template.
    Init {
        /// Destination `.maac` file or project directory (writes `<DIR>/main.maac`; defaults to `main.maac`).
        output: Option<PathBuf>,
        /// Starter template (`game-bgm`, `game-stems`, `sfx-pack`, `hello`, `christmas`).
        #[arg(short = 't', long, value_enum, default_value_t = TemplateArg::GameBgm)]
        template: TemplateArg,
        /// List available built-in templates without writing files.
        #[arg(long)]
        list: bool,
        /// Replace an existing output file.
        #[arg(long)]
        force: bool,
    },
    /// Watch a `.maac` project and auto-rebuild audio / SFX clips (with optional mix analysis) on every save.
    #[command(
        group(
            clap::ArgGroup::new("watch_destination")
                .args(["output", "sfx_dir"])
                .multiple(false)
        ),
        group(
            clap::ArgGroup::new("watch_window_target")
                .args(["output", "analyze"])
                .multiple(true)
        )
    )]
    Watch {
        /// Source file or project directory (defaults to main.maac in cwd).
        input: Option<PathBuf>,
        /// Output WAV or OGG audio file to rebuild on every save (format inferred from `.ogg` if `--format` is omitted).
        #[arg(short = 'o', long, conflicts_with = "sfx_dir")]
        output: Option<PathBuf>,
        /// Output directory for continuous `export-sfx` batch slicing on every save.
        #[arg(long, conflicts_with = "output")]
        sfx_dir: Option<PathBuf>,
        /// Output encoding (`float32`, `pcm16`, or `ogg`; defaults to `ogg` for `.ogg` output paths, else `float32`).
        #[arg(long, value_enum, requires = "watch_destination")]
        format: Option<FormatArg>,
        /// With `-o`: fold release/reverb tail onto bar 1 and embed loop metadata (`smpl` or `LOOPSTART`/`LOOPLENGTH`).
        #[arg(long, requires = "output", conflicts_with_all = ["sfx_dir", "window"])]
        loop_wrap: bool,
        /// With `-o` or `--analyze`: rebuild or analyze only a score window (`region:ID` or `bars:FIRST-LAST`).
        #[arg(long, requires = "watch_window_target", conflicts_with = "sfx_dir")]
        window: Option<String>,
        /// With `--window`: approximate preroll seconds before the window.
        #[arg(long, value_name = "SECONDS", requires = "window")]
        preroll: Option<f64>,
        /// Measure and report integrated LUFS, true peak, and mix findings on each rebuild (single-pass with `-o`).
        #[arg(long, conflicts_with = "sfx_dir")]
        analyze: bool,
        /// With `--analyze`: lead `node:port` to measure against its mix point; repeat for multiple.
        #[arg(long = "lead", requires = "analyze")]
        leads: Vec<String>,
        /// With `--sfx-dir`: export only named `region` ID(s).
        #[arg(long = "region", requires = "sfx_dir")]
        regions: Vec<String>,
        /// With `--sfx-dir`: number of deterministic variations per clip (`1..=64`).
        #[arg(long, default_value_t = 1, requires = "sfx_dir")]
        variations: u32,
        /// With `--sfx-dir`: integer offset added to `seed = N` fields per variation step.
        #[arg(long, default_value_t = 1, requires = "sfx_dir")]
        seed_stride: u32,
        /// With `--sfx-dir`: deterministic micro-pitch jitter (`±cents`, `0..=200`) for variations `2..=N`.
        #[arg(long, default_value_t = 0.0, requires = "sfx_dir")]
        pitch_jitter_cents: f64,
        /// With `--sfx-dir`: trim leading and trailing dead silence.
        #[arg(long, requires = "sfx_dir")]
        trim_silence: bool,
        /// With `--sfx-dir` + `--trim-silence`: silence gate threshold in dBFS (default `-60.0`).
        #[arg(
            long,
            default_value_t = -60.0,
            allow_hyphen_values = true,
            requires_all = ["sfx_dir", "trim_silence"]
        )]
        silence_threshold_db: f64,
        /// With `--sfx-dir` + `--trim-silence`: trailing decay pad in ms (default `10.0`).
        #[arg(long, default_value_t = 10.0, requires_all = ["sfx_dir", "trim_silence"])]
        pad_ms: f64,
        /// With `--sfx-dir`: write `sfx-manifest.json` on each rebuild.
        #[arg(long, requires = "sfx_dir")]
        manifest: bool,
        /// Poll interval in milliseconds (`50..=10000`, default `300`).
        #[arg(long, default_value_t = 300)]
        interval_ms: u64,
        /// Run one check/rebuild pass and exit immediately.
        #[arg(long)]
        once: bool,
        /// Stop cleanly after this many rebuild cycles (useful for scripted workflows).
        #[arg(long)]
        max_rebuilds: Option<u64>,
        /// Root used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Finite execution-work allowance; other resource limits stay unchanged.
        #[arg(long, value_enum, default_value_t = ProfileArg::Song)]
        profile: ProfileArg,
    },
}

#[derive(Subcommand, Debug)]
pub enum ModuleCommand {
    /// Package one library and its complete pinned dependency closure.
    Export {
        library: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        project_root: Option<PathBuf>,
        #[arg(long)]
        force: bool,
    },
    /// Validate a retained musical module artifact.
    Check {
        module: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
    },
    /// Restore local sources and assets into a new directory.
    Unpack {
        module: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ArchiveCommand {
    /// Capture a verified composition closure in a new portable directory.
    Create {
        input: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        project_root: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
        /// Fully verified archive whose checkpoints become this archive's history.
        #[arg(long)]
        previous: Option<PathBuf>,
        /// Expected manifest hash of --previous.
        #[arg(long, requires = "previous")]
        expect_previous_hash: Option<String>,
        /// Retain a verified full-output float32 WAV beside this checkpoint.
        #[arg(long, conflicts_with = "freeze_node")]
        freeze_output: bool,
        /// Retain exact f64 output from one or more independent native effect nodes.
        #[arg(long)]
        freeze_node: Vec<String>,
        /// Retain an existing WAV import directory whose media.pcm is in the composition.
        #[arg(long = "retain-import")]
        retain_imports: Vec<PathBuf>,
        /// Retain verified native processor context with this checkpoint.
        #[arg(long)]
        processor_context: bool,
    },
    /// Apply one Protocol 2 transaction to the archived head and retain its inverse.
    Patch {
        archive: PathBuf,
        patch: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
    },
    /// Edit one directly imported local library and repin its entry import.
    PatchImport {
        archive: PathBuf,
        patch: PathBuf,
        #[arg(long = "import")]
        import_alias: String,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
    },
    /// Atomically edit direct imports or reachable local source paths.
    PatchGroup {
        archive: PathBuf,
        /// Repeat ALIAS=PATCH.json for each distinct direct local leaf import.
        #[arg(long = "import", conflicts_with = "sources")]
        imports: Vec<String>,
        /// Repeat SOURCE=PATCH.json for each reachable non-entry local source.
        #[arg(long = "source", conflicts_with = "imports")]
        sources: Vec<String>,
        /// Optional independent Protocol 2 edit of the entry source.
        #[arg(long)]
        entry_patch: Option<PathBuf>,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
    },
    /// Verify a captured archive and its current reopenable composition.
    Verify {
        archive: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
    },
    /// Restore verified source and dependency files into a new directory.
    Unpack {
        archive: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
        #[arg(long)]
        expect_hash: Option<String>,
        /// Select an exact historical checkpoint ID (default: head).
        #[arg(long)]
        revision: Option<String>,
    },
    /// Check whether a stored output freeze still matches a current project.
    FreezeCheck {
        archive: PathBuf,
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        project_root: Option<PathBuf>,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        expect_hash: Option<String>,
        /// Render matching inputs again and compare exact output bytes.
        #[arg(long)]
        replay: bool,
    },
    /// Copy a current verified full-output freeze to a new WAV file.
    FreezeRender {
        archive: PathBuf,
        #[arg(long)]
        source: PathBuf,
        #[arg(short = 'o', long)]
        output: PathBuf,
        #[arg(long)]
        project_root: Option<PathBuf>,
        #[arg(long)]
        revision: Option<String>,
        #[arg(long)]
        expect_hash: Option<String>,
        /// Reuse eligible members of an independent node freeze group.
        #[arg(long)]
        reuse_current_nodes: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum ProfileArg {
    Default,
    Song,
}

impl ProfileArg {
    pub(crate) fn limits(self) -> PlanLimits {
        match self {
            Self::Default => PlanLimits::default(),
            Self::Song => PlanLimits::song(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum FormatArg {
    Float32,
    Pcm16,
    Ogg,
}

impl FormatArg {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::Pcm16 => "pcm16",
            Self::Ogg => "ogg",
        }
    }

    pub const fn wav_format(self) -> Option<WavFormat> {
        match self {
            Self::Float32 => Some(WavFormat::Float32),
            Self::Pcm16 => Some(WavFormat::Pcm16),
            Self::Ogg => None,
        }
    }
}

impl From<FormatArg> for crate::sfx_export::SfxFormat {
    fn from(value: FormatArg) -> Self {
        match value {
            FormatArg::Float32 => Self::Float32,
            FormatArg::Pcm16 => Self::Pcm16,
            FormatArg::Ogg => Self::Ogg,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum TemplateArg {
    GameBgm,
    GameStems,
    SfxPack,
    Hello,
    Christmas,
}

impl From<TemplateArg> for crate::templates::TemplateKind {
    fn from(value: TemplateArg) -> Self {
        match value {
            TemplateArg::GameBgm => Self::GameBgm,
            TemplateArg::GameStems => Self::GameStems,
            TemplateArg::SfxPack => Self::SfxPack,
            TemplateArg::Hello => Self::Hello,
            TemplateArg::Christmas => Self::Christmas,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CommandResult {
    pub ok: bool,
    pub command: String,
    pub input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exports: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<crate::stdlib::Catalog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instrument: Option<crate::stdlib::InstrumentInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kit: Option<crate::stdlib::KitInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libraries: Option<Vec<crate::stdlib::LibraryInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<crate::production_delivery::DeliveryManifest>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub freeze: Option<Box<FreezeCheckReport>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FreezeCheckReport {
    pub integrity: &'static str,
    pub eligibility: &'static str,
    pub replay: &'static str,
    pub revision: String,
    pub source_digest: String,
    pub frozen_source_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boundary: Option<PortRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<FreezeNodeReport>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FreezeNodeReport {
    pub boundary: PortRef,
    pub freeze_digest: String,
    pub cache_digest: String,
    pub eligibility: &'static str,
    pub replay: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused: Option<bool>,
}

/// CLI result for artifact-aware callers. Legacy fields retain their existing wire shape.
#[derive(Clone, Debug, Serialize)]
pub struct ArtifactCommandResult {
    #[serde(flatten)]
    base: CommandResult,
    #[serde(skip_serializing_if = "is_zero")]
    hits: usize,
    #[serde(skip_serializing_if = "is_zero")]
    audio_clips: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_frame: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end_frame: Option<u64>,
    /// Set for a preview (`--preroll-frames`): the frames only approximate a
    /// full render's, and the engine began at `render_start_frame`.
    #[serde(skip_serializing_if = "Option::is_none")]
    approximate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    render_start_frame: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    edit: Option<crate::editing::AppliedTransaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    materialization: Option<MaterializationReport>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    windowed_query: Option<WindowedQueryReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis: Option<Box<crate::analyze::AnalysisReport>>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    archive_patch: Option<ArchivePatchReport>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    archive_import_patch: Option<ArchiveImportPatchReport>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    archive_group_patch: Option<ArchiveGroupPatchReport>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    archive_graph_patch: Option<ArchiveGraphPatchReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    midi_export: Option<MidiExportCliReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calibration: Option<crate::calibrate::CalibrationReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    soundfont_import: Option<SoundfontImportCliReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sfx_export: Option<crate::sfx_export::SfxExportReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    midi_import: Option<MidiImportCliReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    init: Option<InitCliReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sync_imports: Option<crate::sync_imports::SyncImportsReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stem_cache: Option<crate::stem_cache::StemCacheStats>,
}

#[derive(Clone, Debug, Serialize)]
struct MidiImportCliReport {
    track_count: usize,
    note_count: usize,
    bpm: f64,
    meter: (u32, u32),
    subdiv_per_q: u16,
    verified: bool,
    bytes: usize,
    tracks: Vec<crate::midi_import::ImportedMidiTrackSummary>,
}

#[derive(Clone, Debug, Serialize)]
struct InitCliReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    template: Option<crate::templates::TemplateInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    templates: Option<Vec<crate::templates::TemplateInfo>>,
}

#[derive(Clone, Debug, Serialize)]
struct SoundfontImportCliReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    presets: Option<Vec<crate::sampler_import::sf2::Sf2PresetInfo>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<crate::sampler_import::ImportSummary>,
}

#[derive(Clone, Debug, Serialize)]
struct MidiExportFileReport {
    path: String,
    track: crate::midi_export::MidiTrackSummary,
    bytes: usize,
    tempo_changes: usize,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Clone, Debug, Serialize)]
struct MidiExportCliReport {
    track_count: usize,
    note_count: usize,
    hit_count: usize,
    control_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    keyswitch_count: usize,
    tempo_changes: usize,
    include_expression: bool,
    split_tracks: bool,
    interchange_losses: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<usize>,
    tracks: Vec<crate::midi_export::MidiTrackSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    files: Vec<MidiExportFileReport>,
}

#[derive(Clone, Debug, Serialize)]
struct WindowedQueryReport {
    window: ScoreWindow,
    events: Vec<WindowedEvent>,
}

#[derive(Clone, Debug, Serialize)]
struct ScoreWindow {
    #[serde(with = "crate::plan::rational_serde")]
    start_q: crate::exact::Rational,
    #[serde(with = "crate::plan::rational_serde")]
    end_q: crate::exact::Rational,
}

/// Complete result-side correspondence for a materialize-instance command.
/// Callers that need to retain the mapping should retain this result.
#[derive(Clone, Debug, Serialize)]
pub struct MaterializationReport {
    pub placement: String,
    pub pattern: String,
    pub mappings: Vec<crate::editing::MaterializedEventMapping>,
    pub diagnostics: Vec<crate::editing::EditError>,
}

#[derive(Clone, Debug, Serialize)]
struct ArchivePatchReport {
    checkpoint: String,
    edit_digest: String,
}

#[derive(Clone, Debug, Serialize)]
struct ArchiveImportPatchReport {
    checkpoint: String,
    edit_digest: String,
    import_alias: String,
    import_source: String,
    before_revision: String,
    after_revision: String,
    pin: String,
    importer_before_revision: String,
    importer_after_revision: String,
}

#[derive(Clone, Debug, Serialize)]
struct ArchiveGroupPatchReport {
    checkpoint: String,
    edit_digest: String,
    imports: Vec<GroupImportPatchReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entry_edit: Option<crate::editing::AppliedTransaction>,
}

#[derive(Clone, Debug, Serialize)]
struct ArchiveGraphPatchReport {
    checkpoint: String,
    edit_digest: String,
    sources: Vec<GraphSourcePatchReport>,
    generated: Vec<GraphPinPatchReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entry_edit: Option<crate::editing::AppliedTransaction>,
}

#[derive(Clone, Debug, Serialize)]
struct GraphSourcePatchReport {
    source: String,
    before_revision: String,
    after_revision: String,
    final_revision: String,
    pin: String,
    final_pin: String,
    edit: crate::editing::AppliedTransaction,
}

#[derive(Clone, Debug, Serialize)]
struct GraphPinPatchReport {
    source: String,
    before_revision: String,
    after_revision: String,
    edges: Vec<GraphPinEdgeReport>,
}

#[derive(Clone, Debug, Serialize)]
struct GraphPinEdgeReport {
    alias: String,
    target: String,
}

#[derive(Clone, Debug, Serialize)]
struct GroupImportPatchReport {
    alias: String,
    source: String,
    before_revision: String,
    after_revision: String,
    pin: String,
    edit: crate::editing::AppliedTransaction,
}
impl ArtifactCommandResult {
    pub fn base(&self) -> &CommandResult {
        &self.base
    }
    pub fn hits(&self) -> usize {
        self.hits
    }
    pub fn audio_clips(&self) -> usize {
        self.audio_clips
    }
    pub fn start_frame(&self) -> Option<u64> {
        self.start_frame
    }
    pub fn end_frame(&self) -> Option<u64> {
        self.end_frame
    }
    pub fn edit(&self) -> Option<&crate::editing::AppliedTransaction> {
        self.edit.as_ref()
    }
    pub fn materialization(&self) -> Option<&MaterializationReport> {
        self.materialization.as_ref()
    }
    pub fn score_window(&self) -> Option<(&crate::exact::Rational, &crate::exact::Rational)> {
        self.windowed_query
            .as_ref()
            .map(|query| (&query.window.start_q, &query.window.end_q))
    }
    pub fn queried_events(&self) -> Option<&[crate::WindowedEvent]> {
        self.windowed_query
            .as_ref()
            .map(|query| query.events.as_slice())
    }
}
fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl CommandResult {
    fn check(input: &Path, notes: usize, frames: u64) -> Self {
        Self {
            ok: true,
            command: "check".into(),
            input: input.display().to_string(),
            output: None,
            format: None,
            notes: Some(notes),
            frames: Some(frames),
            digest: None,
            exports: None,
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn compile(input: &Path, output: &Path, notes: usize, frames: u64) -> Self {
        Self {
            ok: true,
            command: "compile".into(),
            input: input.display().to_string(),
            output: Some(output.display().to_string()),
            format: None,
            notes: Some(notes),
            frames: Some(frames),
            digest: None,
            exports: None,
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn render(
        command: &'static str,
        input: &Path,
        output: &Path,
        format: WavFormat,
        stats: WavStats,
    ) -> Self {
        Self {
            ok: true,
            command: command.into(),
            input: input.display().to_string(),
            output: Some(output.display().to_string()),
            format: Some(format.as_str().into()),
            notes: None,
            frames: Some(stats.frames),
            digest: None,
            exports: None,
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn render_ogg(command: &'static str, input: &Path, output: &Path, frames: u64) -> Self {
        Self {
            ok: true,
            command: command.into(),
            input: input.display().to_string(),
            output: Some(output.display().to_string()),
            format: Some("ogg".into()),
            notes: None,
            frames: Some(frames),
            digest: None,
            exports: None,
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn hash(input: &Path, digest: String) -> Self {
        Self {
            ok: true,
            command: "hash".into(),
            input: input.display().to_string(),
            output: None,
            format: None,
            notes: None,
            frames: None,
            digest: Some(digest),
            exports: None,
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn library_check(input: &Path, exports: usize) -> Self {
        Self {
            ok: true,
            command: "check".into(),
            input: input.display().to_string(),
            output: None,
            format: None,
            notes: None,
            frames: None,
            digest: None,
            exports: Some(exports),
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn module(
        command: &'static str,
        input: &Path,
        output: Option<&Path>,
        digest: String,
        exports: usize,
    ) -> Self {
        Self {
            ok: true,
            command: command.into(),
            input: input.display().to_string(),
            output: output.map(|path| path.display().to_string()),
            format: Some(crate::MODULE_ARTIFACT_FORMAT.into()),
            notes: None,
            frames: None,
            digest: Some(digest),
            exports: Some(exports),
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }

    fn archive(
        command: &'static str,
        input: &Path,
        output: Option<&Path>,
        digest: String,
        version: u32,
    ) -> Self {
        Self {
            ok: true,
            command: command.into(),
            input: input.display().to_string(),
            output: output.map(|path| path.display().to_string()),
            format: Some(format!("maac.editable-archive/{version}")),
            notes: None,
            frames: None,
            digest: Some(digest),
            exports: None,
            catalog: None,
            instrument: None,
            kit: None,
            library: None,
            libraries: None,
            delivery: None,
            freeze: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
enum CliErrorReport {
    Delivery {
        delivery: crate::production_delivery::DeliveryManifest,
    },
    Freeze(FreezeCheckReport),
    SyncImports {
        sync_imports: crate::sync_imports::SyncImportsReport,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct CliError {
    pub ok: bool,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    report: Option<Box<CliErrorReport>>,
}

impl CliError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            code: code.into(),
            message: message.into(),
            path: None,
            span: None,
            report: None,
        }
    }

    fn set_delivery(&mut self, delivery: crate::production_delivery::DeliveryManifest) {
        self.report = Some(Box::new(CliErrorReport::Delivery { delivery }));
    }

    fn set_freeze(&mut self, freeze: FreezeCheckReport) {
        self.report = Some(Box::new(CliErrorReport::Freeze(freeze)));
    }

    fn set_sync_imports(&mut self, sync_imports: crate::sync_imports::SyncImportsReport) {
        self.report = Some(Box::new(CliErrorReport::SyncImports { sync_imports }));
    }

    fn with_span(mut self, span: Option<Span>) -> Self {
        self.span = span;
        self
    }

    pub fn from_diagnostics(diagnostics: &Diagnostics) -> Self {
        diagnostics
            .first()
            .map(Self::from_diagnostic)
            .unwrap_or_else(|| Self::new("E_SYNTAX", "operation failed without a diagnostic"))
    }

    pub fn from_diagnostic(diagnostic: &Diagnostic) -> Self {
        let mut error = Self::new(diagnostic.code.as_str(), diagnostic.message.clone())
            .with_span(diagnostic.span);
        let mut path = diagnostic.object_path.join(".");
        if !diagnostic.field_path.is_empty() {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(&diagnostic.field_path.join("."));
        }
        if !path.is_empty() {
            error.path = Some(path);
        }
        error
    }

    pub fn from_plan(error: PlanError) -> Self {
        let mut result = Self::new(error.code, error.message).with_span(error.span);
        if !error.path.is_empty() {
            result.path = Some(error.path);
        }
        result
    }

    pub fn from_render(error: RenderError) -> Self {
        if let RenderError::Plan(plan_error) = &error {
            return Self::from_plan(plan_error.clone());
        }
        let code = error.code().to_owned();
        let message = without_leading_code(&code, &error.to_string());
        Self::new(code, message)
    }

    pub fn from_edit(error: crate::editing::EditError) -> Self {
        let mut result = Self::new(error.code, error.message).with_span(error.span);
        let mut path = error.object_path.join(".");
        if !error.field_path.is_empty() {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(&error.field_path.join("."));
        }
        if !path.is_empty() {
            result.path = Some(path);
        }
        result
    }

    pub fn from_export(error: ExportError) -> Self {
        if let ExportError::Render(render_error) = &error {
            return Self::from_render(render_error.clone());
        }
        let code = error.code().to_owned();
        // `CliError` prints the code and the path itself, so the message
        // carries neither: `ExportError`'s own text starts with the code and,
        // for an existing output, ends with the path.
        let (message, path) = match &error {
            ExportError::OutputExists { path } => (
                "destination already exists".to_owned(),
                Some(path.display().to_string()),
            ),
            _ => (without_leading_code(&code, &error.to_string()), None),
        };
        let mut result = Self::new(code, message);
        result.path = path;
        result
    }
}

/// `text` without the error code its own `Display` starts with, whether it
/// reads `CODE: detail` or `CODE at node: detail`. `CliError` prints the code
/// itself, so a message that kept it would show the code twice.
fn without_leading_code(code: &str, text: &str) -> String {
    text.strip_prefix(code)
        .and_then(|rest| rest.strip_prefix(": ").or_else(|| rest.strip_prefix(' ')))
        .unwrap_or(text)
        .to_owned()
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        if let Some(path) = &self.path {
            write!(f, " at {path}")?;
        }
        if let Some(span) = self.span {
            write!(f, " ({}..{})", span.start, span.end)?;
        }
        Ok(())
    }
}

impl std::error::Error for CliError {}

/// The execution profile a command selected, for the commands that take one.
fn selected_profile(command: &Command) -> Option<ProfileArg> {
    match command {
        Command::Check { profile, .. }
        | Command::Compile { profile, .. }
        | Command::Render { profile, .. }
        | Command::Build { profile, .. }
        | Command::Analyze { profile, .. }
        | Command::Deliver { profile, .. }
        | Command::QueryEvents { profile, .. }
        | Command::ExportMidi { profile, .. }
        | Command::Calibrate { profile, .. }
        | Command::ImportSoundfont { profile, .. }
        | Command::ExportSfx { profile, .. }
        | Command::ImportMidi { profile, .. }
        | Command::Watch { profile, .. }
        | Command::Archive {
            command: ArchiveCommand::Create { profile, .. },
        } => Some(*profile),
        _ => None,
    }
}

/// Under the default profile, a plan refused for its execution work or plan
/// JSON size that the `song` profile would allow gets a hint naming the option.
fn profile_hint(error: &CliError, profile: Option<ProfileArg>) -> Option<String> {
    if profile != Some(ProfileArg::Default) || error.code != "E_RESOURCE_LIMIT" {
        return None;
    }
    if let Some((_, rest)) = error.message.split_once("execution work ") {
        let (work, _) = rest.split_once(" exceeds the selected limit ")?;
        let work = work.parse::<u64>().ok()?;
        return (work <= PlanLimits::MAX_SONG_EXECUTION_WORK).then(|| {
            format!(
                "--profile song allows up to {} units",
                PlanLimits::MAX_SONG_EXECUTION_WORK
            )
        });
    }
    let default_json_err = format!("plan JSON exceeds {} bytes", PlanLimits::MAX_JSON_BYTES);
    let default_ser_err = format!(
        "serialized plan exceeds {} bytes",
        PlanLimits::MAX_JSON_BYTES
    );
    if error.message.contains("artifact JSON exceeds byte limit")
        || error.message.contains("plan JSON exceeds byte allowance")
        || error.message.contains(&default_json_err)
        || error.message.contains(&default_ser_err)
    {
        return Some(format!(
            "--profile song allows up to {} bytes of plan JSON",
            PlanLimits::MAX_SONG_JSON_BYTES
        ));
    }
    None
}

/// A refused command's JSON error, with the hint the CLI adds.
#[derive(Serialize)]
struct HintedError<'a> {
    #[serde(flatten)]
    error: &'a CliError,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

/// Execute one parsed CLI request without printing. This is convenient for
/// embedding and gives the binary a single output policy for human/JSON modes.
pub fn execute(command: &Command) -> Result<CommandResult, CliError> {
    if matches!(command, Command::QueryEvents { .. }) {
        return Err(CliError::new(
            "E_USAGE",
            "query-events requires execute_artifact to return its window and events",
        ));
    }
    execute_impl(
        command,
        PlanCapability::Legacy,
        &mut EventCounts::default(),
        None,
    )
}
/// Execute the same commands with standalone artifact support, including hits and audio clips.
pub fn execute_artifact(command: &Command) -> Result<ArtifactCommandResult, CliError> {
    execute_artifact_with_range(command, None)
}

/// Execute an artifact-aware command with an optional offline render range.
/// The range is additive to the existing command API so callers that do not
/// need excerpts retain the original `Command` and result contracts.
pub fn execute_artifact_with_range(
    command: &Command,
    range: Option<FrameRange>,
) -> Result<ArtifactCommandResult, CliError> {
    if range.is_some() && !matches!(command, Command::Render { .. }) {
        return Err(CliError::new(
            "E_USAGE",
            "a frame range is supported only by the render command",
        ));
    }
    let mut counts = EventCounts::default();
    let mut base = execute_impl(command, PlanCapability::Artifact, &mut counts, range)?;
    if counts.hits > 0 || counts.audio_clips > 0 {
        base.notes = Some(counts.notes);
    }
    let effective_range = range.or(counts.build_range);
    Ok(ArtifactCommandResult {
        base,
        hits: counts.hits,
        audio_clips: counts.audio_clips,
        start_frame: effective_range.map(|range| range.start_frame),
        end_frame: effective_range.map(|range| range.end_frame),
        approximate: effective_range
            .filter(|range| range.preroll_frames > 0)
            .map(|_| true),
        render_start_frame: effective_range
            .filter(|range| range.preroll_frames > 0)
            .map(|range| range.start_frame.saturating_sub(range.preroll_frames)),
        edit: counts.edit,
        materialization: counts.materialization,
        windowed_query: counts.windowed_query,
        analysis: counts.analysis,
        archive_patch: counts.archive_patch,
        archive_import_patch: counts.archive_import_patch,
        archive_group_patch: counts.archive_group_patch,
        archive_graph_patch: counts.archive_graph_patch,
        midi_export: counts.midi_export,
        calibration: counts.calibration,
        soundfont_import: counts.soundfont_import,
        sfx_export: counts.sfx_export,
        midi_import: counts.midi_import,
        init: counts.init,
        sync_imports: counts.sync_imports,
        stem_cache: None,
    })
}

fn execute_disk_media(
    command: &Command,
    disk_media_profile: ProfileArg,
) -> Result<ArtifactCommandResult, CliError> {
    if matches!(
        command,
        Command::ImportWav { .. } | Command::VerifyImport { .. }
    ) {
        let base = execute_disk_media_import(command, disk_media_profile)?;
        return Ok(ArtifactCommandResult {
            base,
            hits: 0,
            audio_clips: 0,
            start_frame: None,
            end_frame: None,
            approximate: None,
            render_start_frame: None,
            edit: None,
            materialization: None,
            windowed_query: None,
            analysis: None,
            archive_patch: None,
            archive_import_patch: None,
            archive_group_patch: None,
            archive_graph_patch: None,
            midi_export: None,
            calibration: None,
            soundfont_import: None,
            sfx_export: None,
            midi_import: None,
            init: None,
            sync_imports: None,
            stem_cache: None,
        });
    }
    let (input, project_root, profile) = match command {
        Command::Check {
            input,
            project_root,
            profile,
        }
        | Command::Build {
            input,
            project_root,
            profile,
            ..
        }
        | Command::Analyze {
            input,
            project_root,
            profile,
            ..
        } => (input.as_deref(), project_root.as_deref(), *profile),
        Command::Patch {
            input,
            project_root,
            ..
        } => (
            Some(input.as_path()),
            project_root.as_deref(),
            disk_media_profile,
        ),
        _ => {
            return Err(CliError::new(
                "E_USAGE",
                "--disk-media supports check, build, analyze, patch, import-wav, and verify-import only",
            ))
        }
    };
    let (entry, implicit_root) = resolve_source_input(input, project_root);
    let root = implicit_root.unwrap_or_else(|| {
        entry
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    });
    let absolute_entry = if entry.is_absolute() {
        entry.clone()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                CliError::new("E_IO", format!("cannot get working directory: {error}"))
            })?
            .join(&entry)
    };
    let project = DiskMediaProject::load(&absolute_entry, &root)
        .map_err(|error| CliError::from_diagnostics(&error))?;
    if let Command::Patch {
        input,
        patch,
        output,
        force,
        ..
    } = command
    {
        let (base, edit) = apply_disk_media_source_patch(
            input,
            patch,
            output,
            *force,
            &project,
            profile.limits(),
        )?;
        return Ok(ArtifactCommandResult {
            base,
            hits: 0,
            audio_clips: 0,
            start_frame: None,
            end_frame: None,
            approximate: None,
            render_start_frame: None,
            edit: Some(edit),
            materialization: None,
            windowed_query: None,
            analysis: None,
            archive_patch: None,
            archive_import_patch: None,
            archive_group_patch: None,
            archive_graph_patch: None,
            midi_export: None,
            calibration: None,
            soundfont_import: None,
            sfx_export: None,
            midi_import: None,
            init: None,
            sync_imports: None,
            stem_cache: None,
        });
    }
    let limits = profile.limits();
    let plan = project
        .build_with_limits(&limits)
        .map_err(|error| CliError::from_diagnostics(&error))?;
    let (notes, hits, audio_clips) = plan.stats();
    let mut analysis = None;
    let mut build_range: Option<FrameRange> = None;
    let mut base = match command {
        Command::Check { .. } => CommandResult::check(&entry, notes, plan.output().total_frames),
        Command::Build {
            output,
            format,
            window,
            preroll,
            loop_wrap,
            force,
            ..
        } => {
            let resolved_range = if let Some(window_spec) = window {
                if *loop_wrap {
                    return Err(CliError::new(
                        "E_USAGE",
                        "--loop-wrap cannot be combined with --window",
                    ));
                }
                let parsed = crate::analyze::Window::parse(window_spec).map_err(analyze_error)?;
                let meter = entry_meter(project.bundle());
                let (start_frame, end_frame) = crate::analyze::resolve_disk_media_window_frames(
                    &plan,
                    meter.as_ref(),
                    &parsed,
                    &limits,
                )
                .map_err(analyze_error)?;
                let frame_range = build_frame_range(
                    start_frame,
                    end_frame,
                    *preroll,
                    plan.output().sample_rate_hz,
                )?;
                build_range = Some(frame_range);
                Some(frame_range)
            } else {
                if preroll.is_some() {
                    return Err(CliError::new("E_USAGE", "--preroll needs --window"));
                }
                None
            };
            if let Some(wav_format) = format.wav_format() {
                let stats = if let Some(frame_range) = resolved_range {
                    export::render_wav_to_path_disk_media_range(
                        &plan,
                        output,
                        wav_format,
                        *force,
                        frame_range,
                    )
                    .map_err(CliError::from_export)?
                } else if *loop_wrap {
                    export::render_wav_to_path_disk_media_loop_wrapped(
                        &plan, output, wav_format, *force, &limits,
                    )
                    .map_err(CliError::from_export)?
                } else {
                    export::render_wav_to_path_disk_media(&plan, output, wav_format, *force)
                        .map_err(CliError::from_export)?
                };
                CommandResult::render("build", &entry, output, wav_format, stats)
            } else {
                let frames = export::render_ogg_to_path_disk_media(
                    &plan,
                    output,
                    *force,
                    *loop_wrap,
                    resolved_range,
                    &limits,
                )
                .map_err(CliError::from_export)?;
                CommandResult::render_ogg("build", &entry, output, frames)
            }
        }
        Command::Analyze {
            section,
            window,
            preroll,
            sources,
            images,
            write_wav,
            format,
            loop_wrap,
            force,
            notes: list_notes,
            leads,
            ..
        } => {
            let options = analyze_options(
                section,
                window,
                *preroll,
                sources,
                leads,
                images,
                *force,
                *list_notes,
            )?;
            let meter = entry_meter(project.bundle());
            let report = if let Some(out_path) = write_wav {
                if let Some(wav_format) = format.wav_format() {
                    let wav = crate::analyze::AnalyzeWavExport {
                        path: out_path.clone(),
                        format: wav_format,
                        force: *force,
                        loop_wrap: *loop_wrap,
                    };
                    crate::analyze::analyze_disk_media_with_wav(
                        &plan,
                        meter.as_ref(),
                        &options,
                        &wav,
                        &limits,
                    )
                    .map_err(analyze_error)?
                } else {
                    crate::analyze::analyze_disk_media_with_ogg(
                        &plan,
                        meter.as_ref(),
                        &options,
                        out_path,
                        *force,
                        *loop_wrap,
                        &limits,
                    )
                    .map_err(analyze_error)?
                }
            } else {
                if *loop_wrap {
                    return Err(CliError::new("E_USAGE", "--loop-wrap requires --write-wav"));
                }
                crate::analyze::analyze_disk_media(&plan, meter.as_ref(), &options, &limits)
                    .map_err(analyze_error)?
            };
            let mut result = CommandResult::check(&entry, notes, report.frames);
            result.command = "analyze".into();
            result.output = write_wav
                .as_ref()
                .or(images.as_ref())
                .map(|path| path.display().to_string());
            result.format = write_wav.as_ref().map(|_| format.as_str().into());
            analysis = Some(Box::new(report));
            result
        }
        _ => unreachable!("disk-media command was checked above"),
    };
    if hits > 0 || audio_clips > 0 {
        base.notes = Some(notes);
    }
    Ok(ArtifactCommandResult {
        base,
        hits,
        audio_clips,
        start_frame: build_range.map(|r| r.start_frame),
        end_frame: build_range.map(|r| r.end_frame),
        approximate: build_range.filter(|r| r.preroll_frames > 0).map(|_| true),
        render_start_frame: build_range
            .filter(|r| r.preroll_frames > 0)
            .map(|r| r.start_frame.saturating_sub(r.preroll_frames)),
        edit: None,
        materialization: None,
        windowed_query: None,
        analysis,
        archive_patch: None,
        archive_import_patch: None,
        archive_group_patch: None,
        archive_graph_patch: None,
        midi_export: None,
        calibration: None,
        soundfont_import: None,
        sfx_export: None,
        midi_import: None,
        init: None,
        sync_imports: None,
        stem_cache: None,
    })
}

fn short_pin_display(hash: &str) -> String {
    if hash.is_empty() {
        return "(empty)".to_owned();
    }
    if let Some(hex) = hash.strip_prefix("sha256:") {
        if hex.len() > 12 {
            return format!("sha256:{}...", &hex[..12]);
        }
    }
    hash.to_owned()
}

/// A short text summary: findings first, then the output per section.
fn format_analysis(input: &str, report: &crate::analyze::AnalysisReport) -> String {
    let value = |v: Option<f64>| v.map_or("-".to_owned(), |v| format!("{v}"));
    let mut text = format!(
        "analyze {input}: {}s, {} sources, {} sections, {} findings",
        report.seconds,
        report.sources.len(),
        report.sections.len(),
        report.findings.len() + report.findings_omitted
    );
    for finding in &report.findings {
        let place = match (&finding.section, finding.at.as_ref().and_then(|at| at.bar)) {
            (Some(section), Some(bar)) => format!(" [{section}, bar {bar}]"),
            (Some(section), None) => format!(" [{section}]"),
            (None, Some(bar)) => format!(" [bar {bar}]"),
            (None, None) => String::new(),
        };
        text.push_str(&format!(
            "\n  {} {} {}{}: {}",
            finding.severity, finding.kind, finding.source, place, finding.message
        ));
    }
    if let Some(output) = report.sources.first() {
        text.push_str(&format!(
            "\noutput {}: integrated {} LUFS, max short-term {} LUFS, true peak {} dBTP",
            output.port,
            value(output.whole.integrated_lufs),
            value(output.whole.max_short_term_lufs),
            value(output.whole.true_peak_dbtp)
        ));
        for section in &output.sections {
            text.push_str(&format!(
                "\n  {}: integrated {} LUFS, short-term {} LUFS, peak {} dBFS, balance {} dB, S/M {} dB, beat dip {} dB",
                section.section,
                value(section.measures.integrated_lufs),
                value(section.measures.max_short_term_lufs),
                value(section.measures.sample_peak_dbfs),
                value(section.measures.stereo.as_ref().and_then(|s| s.balance_db)),
                value(section.measures.stereo.as_ref().and_then(|s| s.side_to_mid_db)),
                value(section.measures.beat_dip_db)
            ));
        }
    }
    for lead in &report.leads {
        let Some(source) = report.sources.iter().find(|source| &source.port == lead) else {
            continue;
        };
        let Some(whole) = &source.whole.lead else {
            text.push_str(&format!("\nlead {lead}: no notes measured"));
            continue;
        };
        text.push_str(&format!(
            "\nlead {lead} against the rest of {}: median {} dB over {} notes",
            whole.mix_point,
            value(whole.median_db),
            whole.notes
        ));
        for section in &source.sections {
            if let Some(summary) = &section.measures.lead {
                text.push_str(&format!(
                    "\n  {}: median {} dB, lowest {} dB, {} of {} notes at or under the limit",
                    section.section,
                    value(summary.median_db),
                    value(summary.min_db),
                    summary.under,
                    summary.notes
                ));
            }
        }
    }
    // The master chain in signal order, then the other processors.
    let in_chain = |port: &str| {
        report
            .master_chain
            .iter()
            .position(|node| port.strip_suffix(":out") == Some(node.as_str()))
    };
    let mut processors: Vec<_> = report
        .sources
        .iter()
        .filter_map(|source| Some((source, source.whole.dynamics.as_ref()?)))
        .collect();
    processors.sort_by_key(|(source, _)| in_chain(&source.port).map_or((1, 0), |at| (0, at)));
    for (source, whole) in processors {
        text.push_str(&format!(
            "\nreduction {}{}: {} dB, max {} dB",
            source.port,
            if in_chain(&source.port).is_some() {
                " (master chain)"
            } else {
                ""
            },
            value(whole.reduction_db),
            whole.max_reduction_db
        ));
        let sections: Vec<String> = source
            .sections
            .iter()
            .filter_map(|section| {
                let dynamics = section.measures.dynamics.as_ref()?;
                Some(format!(
                    "{} {}",
                    section.section,
                    value(dynamics.reduction_db)
                ))
            })
            .collect();
        if !sections.is_empty() {
            text.push_str(&format!("; {}", sections.join(", ")));
        }
    }
    for image in &report.images {
        text.push_str(&format!(
            "\nimage {} ({}x{})",
            image.file, image.width, image.height
        ));
    }
    if let Some(wav) = &report.wav {
        let mode = if wav.loop_wrapped {
            ", loop-wrapped"
        } else {
            ""
        };
        text.push_str(&format!(
            "\nwav {} ({}, {} frames{})",
            wav.path, wav.format, wav.frames, mode
        ));
    }
    text
}

fn build_frame_range(
    start_frame: u64,
    end_frame: u64,
    preroll_seconds: Option<f64>,
    sample_rate_hz: u32,
) -> Result<FrameRange, CliError> {
    let base = FrameRange::new(start_frame, end_frame);
    match preroll_seconds {
        None => Ok(base),
        Some(seconds) if seconds.is_finite() && seconds > 0.0 => {
            let frames = ((seconds * f64::from(sample_rate_hz)).round() as u64).max(1);
            Ok(base.with_preroll(frames))
        }
        Some(0.0) => Ok(base),
        Some(_) => Err(CliError::new(
            "E_USAGE",
            "--preroll must be a nonnegative number of seconds",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn analyze_options(
    section: &str,
    window: &Option<String>,
    preroll: Option<f64>,
    sources: &[String],
    leads: &[String],
    images: &Option<PathBuf>,
    force: bool,
    notes: bool,
) -> Result<crate::analyze::AnalyzeOptions, CliError> {
    let sections = crate::analyze::SectionMode::parse(section).map_err(analyze_error)?;
    let window = window
        .as_deref()
        .map(crate::analyze::Window::parse)
        .transpose()
        .map_err(analyze_error)?;
    let ports = |flag: &str, texts: &[String]| {
        texts
            .iter()
            .map(|text| {
                let text = text.strip_prefix('&').unwrap_or(text);
                let (node, port) = text.split_once(':').ok_or_else(|| {
                    CliError::new("E_USAGE", format!("{flag} `{text}` must be node:port"))
                })?;
                PortRef::new(node, port).map_err(CliError::from_plan)
            })
            .collect::<Result<Vec<_>, _>>()
    };
    Ok(crate::analyze::AnalyzeOptions {
        sections,
        window,
        preroll_seconds: preroll,
        sources: ports("--source", sources)?,
        images: images.clone(),
        force,
        notes,
        leads: ports("--lead", leads)?,
    })
}

fn analyze_error(error: crate::analyze::AnalyzeError) -> CliError {
    CliError::new(error.code, error.message)
}

/// The entry composition's meter, for bar positions and bar sections.
fn entry_meter(bundle: &SourceBundle) -> Option<crate::music::MeterMap> {
    let source = bundle.sources.get(&bundle.entry)?;
    crate::analyze::meter_of(&crate::syntax::parse(source).ok()?)
}

pub(crate) fn execute_disk_media_import(
    command: &Command,
    profile: ProfileArg,
) -> Result<CommandResult, CliError> {
    match command {
        Command::ImportWav {
            input,
            retain_original,
            start_frame,
            end_frame,
            output_dir,
        } => {
            if export::path_exists(output_dir).map_err(CliError::from_export)? {
                return Err(CliError::from_export(ExportError::OutputExists {
                    path: output_dir.to_owned(),
                }));
            }
            let range = match (start_frame, end_frame) {
                (Some(start), Some(end)) => Some(WavImportRange::new(*start, *end)),
                (None, None) => None,
                _ => {
                    return Err(CliError::new(
                        "E_USAGE",
                        "WAV crop requires both --start-frame and --end-frame",
                    ))
                }
            };
            let imported =
                media_import::import_wav_file_disk_with_retention(input, range, *retain_original)
                    .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
            write_disk_media_import_project(&imported, output_dir, profile)?;
            Ok(CommandResult {
                ok: true,
                command: "import-wav".into(),
                input: input.display().to_string(),
                output: Some(output_dir.display().to_string()),
                format: Some(format!(
                    "{}/{}",
                    media_import::MEDIA_IMPORT_FORMAT,
                    imported.manifest_version()
                )),
                notes: None,
                frames: Some(imported.frames()),
                digest: Some(imported.source_hash().into()),
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::VerifyImport { project } => {
            verify_import_project_disk_with_hook(project, profile, || {})
        }
        _ => unreachable!("disk-media import command was checked above"),
    }
}
#[derive(Default)]
struct EventCounts {
    notes: usize,
    hits: usize,
    audio_clips: usize,
    build_range: Option<FrameRange>,
    edit: Option<crate::editing::AppliedTransaction>,
    materialization: Option<MaterializationReport>,
    windowed_query: Option<WindowedQueryReport>,
    analysis: Option<Box<crate::analyze::AnalysisReport>>,
    archive_patch: Option<ArchivePatchReport>,
    archive_import_patch: Option<ArchiveImportPatchReport>,
    archive_group_patch: Option<ArchiveGroupPatchReport>,
    archive_graph_patch: Option<ArchiveGraphPatchReport>,
    midi_export: Option<MidiExportCliReport>,
    calibration: Option<crate::calibrate::CalibrationReport>,
    soundfont_import: Option<SoundfontImportCliReport>,
    sfx_export: Option<crate::sfx_export::SfxExportReport>,
    midi_import: Option<MidiImportCliReport>,
    init: Option<InitCliReport>,
    sync_imports: Option<crate::sync_imports::SyncImportsReport>,
}
impl EventCounts {
    fn record(&mut self, plan: &PlanArtifact) {
        self.notes = 0;
        self.hits = 0;
        self.audio_clips = plan.audio_clip_count();
        for event in plan.view().events() {
            match event.kind {
                crate::plan::EventKind::Note { .. } => self.notes += 1,
                crate::plan::EventKind::Hit { .. } => self.hits += 1,
                _ => {}
            }
        }
    }
}
#[derive(Clone, Copy)]
enum PlanCapability {
    Legacy,
    Artifact,
}
impl PlanCapability {
    fn compile(self, bundle: &SourceBundle, limits: &PlanLimits) -> Result<PlanArtifact, CliError> {
        match self {
            Self::Legacy => compiler::compile_bundle_versioned_with_limits(bundle, limits)
                .map(PlanArtifact::from),
            Self::Artifact => compiler::compile_bundle_artifact_with_limits(bundle, limits),
        }
        .map_err(|error| CliError::from_diagnostics(&error))
    }
    fn decode(self, bytes: &[u8], limits: &PlanLimits) -> Result<PlanArtifact, CliError> {
        match self {
            Self::Legacy => {
                VersionedPlan::from_json_with_limits(bytes, limits).map(PlanArtifact::from)
            }
            Self::Artifact => PlanArtifact::from_json_with_limits(bytes, limits),
        }
        .map_err(CliError::from_plan)
    }
    fn check_library(self, bundle: &SourceBundle, limits: &PlanLimits) -> Result<(), CliError> {
        match self {
            Self::Legacy => compiler::check_bundle_versioned_with_limits(bundle, limits),
            Self::Artifact => compiler::check_bundle_artifact_with_limits(bundle, limits),
        }
        .map_err(|error| CliError::from_diagnostics(&error))
    }
}
fn execute_impl(
    command: &Command,
    capability: PlanCapability,
    counts: &mut EventCounts,
    range: Option<FrameRange>,
) -> Result<CommandResult, CliError> {
    match command {
        Command::Check {
            input,
            project_root,
            profile,
        } => {
            let (input, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
            let limits = profile.limits();
            let bundle = load_source_bundle(&input, root.as_deref())?;
            let document = bundle_entry_document(&bundle)?;
            if document
                .objects
                .values()
                .any(|object| object.kind == "library")
            {
                capability.check_library(&bundle, &limits)?;
                let exports = document
                    .objects
                    .values()
                    .filter(|object| {
                        matches!(
                            object.kind.as_str(),
                            "instrument"
                                | "preset"
                                | "wavetable"
                                | "sample"
                                | "impulse"
                                | "pattern"
                                | "curve"
                                | "tuning"
                        )
                    })
                    .count();
                Ok(CommandResult::library_check(&input, exports))
            } else {
                let plan = capability.compile(&bundle, &limits)?;
                counts.record(&plan);
                Ok(CommandResult::check(
                    &input,
                    artifact_plan_stats(&plan).0,
                    artifact_plan_stats(&plan).1,
                ))
            }
        }
        Command::Compile {
            input,
            output,
            force,
            project_root,
            profile,
        } => {
            let (input, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
            let limits = profile.limits();
            let bundle = load_source_bundle(&input, root.as_deref())?;
            let plan = capability.compile(&bundle, &limits)?;
            counts.record(&plan);
            let bytes = plan
                .to_json_with_limits(&limits)
                .map_err(CliError::from_plan)?;
            export::atomic_write(output, &bytes, *force).map_err(CliError::from_export)?;
            Ok(CommandResult::compile(
                &input,
                output,
                artifact_plan_stats(&plan).0,
                artifact_plan_stats(&plan).1,
            ))
        }
        Command::Render {
            input,
            output,
            format,
            loop_wrap,
            force,
            profile,
        } => {
            if *loop_wrap && range.is_some() {
                return Err(CliError::new(
                    "E_USAGE",
                    "--loop-wrap cannot be combined with --start-frame/--end-frame",
                ));
            }
            let limits = profile.limits();
            let plan = capability.decode(&read_bounded_plan(input, &limits)?, &limits)?;
            counts.record(&plan);
            if let Some(wav_format) = format.wav_format() {
                let stats = match range {
                    Some(range) => export::render_wav_to_path_artifact_range_with_limits(
                        &plan, output, wav_format, *force, range, &limits,
                    ),
                    None if *loop_wrap => {
                        export::render_wav_to_path_artifact_loop_wrapped_with_limits(
                            &plan, output, wav_format, *force, &limits,
                        )
                    }
                    None => export::render_wav_to_path_artifact_with_limits(
                        &plan, output, wav_format, *force, &limits,
                    ),
                }
                .map_err(CliError::from_export)?;
                Ok(CommandResult::render(
                    "render", input, output, wav_format, stats,
                ))
            } else {
                let frames = export::render_ogg_to_path_artifact_with_limits(
                    &plan, output, *force, *loop_wrap, range, &limits,
                )
                .map_err(CliError::from_export)?;
                Ok(CommandResult::render_ogg("render", input, output, frames))
            }
        }
        Command::Build {
            input,
            output,
            format,
            window,
            preroll,
            loop_wrap,
            force,
            project_root,
            profile,
        } => {
            let (input, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
            let limits = profile.limits();
            let bundle = load_source_bundle(&input, root.as_deref())?;
            let plan = capability.compile(&bundle, &limits)?;
            counts.record(&plan);
            let resolved_range = if let Some(window_spec) = window {
                if *loop_wrap {
                    return Err(CliError::new(
                        "E_USAGE",
                        "--loop-wrap cannot be combined with --window",
                    ));
                }
                let parsed = crate::analyze::Window::parse(window_spec).map_err(analyze_error)?;
                let meter = entry_meter(&bundle);
                let (start_frame, end_frame) =
                    crate::analyze::resolve_window_frames(&plan, meter.as_ref(), &parsed, &limits)
                        .map_err(analyze_error)?;
                let frame_range = build_frame_range(
                    start_frame,
                    end_frame,
                    *preroll,
                    plan.output().sample_rate_hz,
                )?;
                counts.build_range = Some(frame_range);
                Some(frame_range)
            } else {
                if preroll.is_some() {
                    return Err(CliError::new("E_USAGE", "--preroll needs --window"));
                }
                None
            };
            if let Some(wav_format) = format.wav_format() {
                let stats = if let Some(frame_range) = resolved_range {
                    export::render_wav_to_path_artifact_range_with_limits(
                        &plan,
                        output,
                        wav_format,
                        *force,
                        frame_range,
                        &limits,
                    )
                    .map_err(CliError::from_export)?
                } else if *loop_wrap {
                    export::render_wav_to_path_artifact_loop_wrapped_with_limits(
                        &plan, output, wav_format, *force, &limits,
                    )
                    .map_err(CliError::from_export)?
                } else {
                    export::render_wav_to_path_artifact_with_limits(
                        &plan, output, wav_format, *force, &limits,
                    )
                    .map_err(CliError::from_export)?
                };
                Ok(CommandResult::render(
                    "build", &input, output, wav_format, stats,
                ))
            } else {
                let frames = export::render_ogg_to_path_artifact_with_limits(
                    &plan,
                    output,
                    *force,
                    *loop_wrap,
                    resolved_range,
                    &limits,
                )
                .map_err(CliError::from_export)?;
                Ok(CommandResult::render_ogg("build", &input, output, frames))
            }
        }
        Command::Analyze {
            input,
            section,
            window,
            preroll,
            sources,
            images,
            write_wav,
            format,
            loop_wrap,
            force,
            notes: list_notes,
            leads,
            project_root,
            profile,
        } => {
            let limits = profile.limits();
            let options = analyze_options(
                section,
                window,
                *preroll,
                sources,
                leads,
                images,
                *force,
                *list_notes,
            )?;
            let (resolved, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
            let bytes = read_bounded(&resolved)?;
            let (plan, meter) = if bytes
                .iter()
                .copied()
                .find(|byte| !byte.is_ascii_whitespace())
                == Some(b'{')
            {
                (capability.decode(&bytes, &limits)?, None)
            } else {
                let bundle = load_source_bundle(&resolved, root.as_deref())?;
                (capability.compile(&bundle, &limits)?, entry_meter(&bundle))
            };
            counts.record(&plan);
            let report = if let Some(out_path) = write_wav {
                if let Some(wav_format) = format.wav_format() {
                    let wav = crate::analyze::AnalyzeWavExport {
                        path: out_path.clone(),
                        format: wav_format,
                        force: *force,
                        loop_wrap: *loop_wrap,
                    };
                    crate::analyze::analyze_artifact_with_wav(
                        &plan,
                        meter.as_ref(),
                        &options,
                        &wav,
                        &limits,
                    )
                    .map_err(analyze_error)?
                } else {
                    crate::analyze::analyze_artifact_with_ogg(
                        &plan,
                        meter.as_ref(),
                        &options,
                        out_path,
                        *force,
                        *loop_wrap,
                        &limits,
                    )
                    .map_err(analyze_error)?
                }
            } else {
                if *loop_wrap {
                    return Err(CliError::new("E_USAGE", "--loop-wrap requires --write-wav"));
                }
                crate::analyze::analyze_artifact(&plan, meter.as_ref(), &options, &limits)
                    .map_err(analyze_error)?
            };
            let mut result =
                CommandResult::check(&resolved, artifact_plan_stats(&plan).0, report.frames);
            result.command = "analyze".into();
            result.output = write_wav
                .as_ref()
                .or(images.as_ref())
                .map(|path| path.display().to_string());
            result.format = write_wav.as_ref().map(|_| format.as_str().into());
            counts.analysis = Some(Box::new(report));
            Ok(result)
        }
        Command::QueryEvents {
            input,
            plan,
            project_root,
            profile,
            start_q,
            end_q,
        } => {
            let start_q = parse_query_rational(start_q, "--start-q")?;
            let end_q = parse_query_rational(end_q, "--end-q")?;
            let limits = profile.limits();
            let (resolved_input, events) = if *plan {
                let artifact = PlanArtifact::from_json_with_limits(
                    &read_bounded_plan(input, &limits)?,
                    &limits,
                )
                .map_err(CliError::from_plan)?;
                let events = artifact
                    .query_events_score_window_with_limits(&start_q, &end_q, &limits)
                    .map_err(CliError::from_plan)?;
                (input.clone(), events)
            } else {
                let (resolved_input, root) =
                    resolve_source_input(Some(input), project_root.as_deref());
                let bundle = load_source_bundle(&resolved_input, root.as_deref())?;
                let artifact = compiler::compile_bundle_artifact_with_limits(&bundle, &limits)
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                let events = artifact
                    .query_events_score_window_with_limits(&start_q, &end_q, &limits)
                    .map_err(CliError::from_plan)?;
                (resolved_input, events)
            };
            counts.windowed_query = Some(WindowedQueryReport {
                window: ScoreWindow { start_q, end_q },
                events,
            });
            Ok(CommandResult {
                ok: true,
                command: "query-events".into(),
                input: resolved_input.display().to_string(),
                output: None,
                format: None,
                notes: None,
                frames: None,
                digest: None,
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::Deliver {
            input,
            delivery,
            output_dir,
            targets,
            loop_wrap,
            force,
            project_root,
            profile,
        } => {
            let limits = profile.limits();
            let (resolved, root) = resolve_source_input(Some(input), project_root.as_deref());
            let bytes = read_bounded(&resolved)?;
            let plan = if bytes
                .iter()
                .copied()
                .find(|byte| !byte.is_ascii_whitespace())
                == Some(b'{')
            {
                capability.decode(&bytes, &limits)?
            } else {
                let bundle = load_source_bundle(&resolved, root.as_deref())?;
                capability.compile(&bundle, &limits)?
            };
            counts.record(&plan);
            let options = crate::production_delivery::DeliveryOptions {
                delivery_id: delivery.clone(),
                targets: targets.clone(),
                output_dir: output_dir.clone(),
                overwrite: *force,
                limits: match profile {
                    ProfileArg::Default => crate::production_delivery::DeliveryLimits::default(),
                    ProfileArg::Song => crate::production_delivery::DeliveryLimits::song(),
                },
            };
            let report = if *loop_wrap {
                crate::production_delivery::deliver_artifact_loop_wrapped(&plan, &options, &limits)
            } else {
                crate::production_delivery::deliver_artifact(&plan, &options, &limits)
            }
            .map_err(|e| {
                let mut result = CliError::new(e.code, e.message);
                if let Some(manifest) = e.manifest {
                    result.set_delivery(*manifest);
                }
                result
            })?;
            Ok(CommandResult {
                ok: report.ok,
                command: "deliver".into(),
                input: resolved.display().to_string(),
                output: Some(output_dir.join(&report.manifest_file).display().to_string()),
                format: None,
                notes: Some(artifact_plan_stats(&plan).0),
                frames: Some(report.frames),
                digest: None,
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: Some(report),
                freeze: None,
            })
        }
        Command::Instruments {
            name,
            library,
            libraries,
        } => {
            if *libraries && (name.is_some() || library.is_some()) {
                return Err(CliError::new(
                    "E_USAGE",
                    "--libraries conflicts with a name or --library",
                ));
            }
            if *libraries {
                return Ok(CommandResult {
                    ok: true,
                    command: "instruments".into(),
                    input: "@builtin".into(),
                    output: None,
                    format: None,
                    notes: None,
                    frames: None,
                    digest: None,
                    exports: None,
                    catalog: None,
                    instrument: None,
                    kit: None,
                    library: None,
                    libraries: Some(crate::stdlib::libraries()),
                    delivery: None,
                    freeze: None,
                });
            }
            let selected = library.as_deref().unwrap_or(crate::stdlib::BASIC_ID);
            let (catalog, instrument, kit) = match name {
                Some(name) => match crate::stdlib::instrument_in(selected, name) {
                    Ok(instrument) => (None, Some(instrument), None),
                    // A kit export is described when no instrument matches.
                    Err(error) => match crate::stdlib::kit_in(selected, name) {
                        Ok(kit) => (None, None, Some(kit)),
                        Err(_) => return Err(CliError::from_diagnostics(&error)),
                    },
                },
                None => (
                    Some(
                        crate::stdlib::catalog_for(selected)
                            .map_err(|error| CliError::from_diagnostics(&error))?,
                    ),
                    None,
                    None,
                ),
            };
            Ok(CommandResult {
                ok: true,
                command: "instruments".into(),
                input: name.as_deref().unwrap_or(selected).into(),
                output: None,
                format: None,
                notes: None,
                frames: None,
                digest: None,
                exports: catalog.as_ref().map(|catalog| catalog.instruments.len()),
                catalog,
                instrument,
                kit,
                library: library.clone(),
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::Patch {
            input,
            patch,
            output,
            force,
            project_root,
        } => {
            let (result, applied) =
                apply_bundle_source_patch(input, patch, output, *force, project_root, None)?;
            counts.edit = Some(applied);
            Ok(result)
        }
        Command::MaterializeInstance {
            input,
            placement,
            pattern,
            output,
            force,
            project_root,
        } => {
            let (resolved_input, root) = resolve_source_input(Some(input), project_root.as_deref());
            let bundle = load_source_bundle(&resolved_input, root.as_deref())?;
            let context =
                crate::editing::BundleEditContext::new(&bundle).map_err(CliError::from_edit)?;
            let source = bundle.sources.get(&bundle.entry).ok_or_else(|| {
                CliError::new(
                    "E_REFERENCE",
                    "resolved materialization source is missing from bundle",
                )
            })?;
            let mut document = crate::editing::SourceDocument::parse(source.clone())
                .map_err(CliError::from_edit)?;
            let plan = context
                .prepare_materialize_instance(document.authored(), placement, pattern)
                .map_err(CliError::from_edit)?;
            let applied = document
                .apply(&plan.transaction, &context)
                .map_err(CliError::from_edit)?;
            export::atomic_write(output, document.source().as_bytes(), *force)
                .map_err(CliError::from_export)?;
            counts.edit = Some(applied.clone());
            counts.materialization = Some(MaterializationReport {
                placement: plan.placement,
                pattern: plan.pattern,
                mappings: plan.mappings,
                diagnostics: plan.diagnostics,
            });
            Ok(CommandResult {
                ok: true,
                command: "materialize-instance".into(),
                input: input.display().to_string(),
                output: Some(output.display().to_string()),
                format: Some("maac.edit/2".into()),
                notes: None,
                frames: None,
                digest: Some(applied.new_revision),
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::Hash { input } => {
            let bytes = read_bounded(input)?;
            Ok(CommandResult::hash(input, sha256_digest(&bytes)))
        }
        Command::SyncImports {
            inputs,
            check,
            project_root,
        } => {
            let report = crate::sync_imports::sync_imports(
                inputs,
                crate::sync_imports::SyncImportsOptions {
                    project_root: project_root.as_deref(),
                    check_only: *check,
                },
            )
            .map_err(|error| CliError::from_diagnostics(&error))?;
            if *check && report.pins_updated > 0 {
                let mut detail = format!(
                    "{} stale pin{} in {} file{}; run `maac sync-imports` to update:",
                    report.pins_updated,
                    if report.pins_updated == 1 { "" } else { "s" },
                    report.files_updated,
                    if report.files_updated == 1 { "" } else { "s" },
                );
                for update in &report.updates {
                    detail.push_str(&format!(
                        "\n  {}: {} `{}` ({}) expected {}, actual {}",
                        update.file,
                        update.kind,
                        update.alias,
                        update.target,
                        short_pin_display(&update.old_hash),
                        short_pin_display(&update.new_hash),
                    ));
                }
                let mut error = CliError::new("E_HASH", detail);
                error.set_sync_imports(report);
                return Err(error);
            }
            let input_label = if inputs.is_empty() {
                ".".to_owned()
            } else if inputs.len() == 1 {
                inputs[0].display().to_string()
            } else {
                inputs
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            counts.sync_imports = Some(report);
            Ok(CommandResult {
                ok: true,
                command: "sync-imports".into(),
                input: input_label,
                output: None,
                format: None,
                notes: None,
                frames: None,
                digest: None,
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::Module { command } => match command {
            ModuleCommand::Export {
                library,
                output,
                project_root,
                force,
            } => {
                let (input, root) = resolve_source_input(Some(library), project_root.as_deref());
                let bundle = load_source_bundle(&input, root.as_deref())?;
                let module = ModuleArtifact::from_source_bundle(&bundle)
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                let bytes = module
                    .to_json()
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                let digest = sha256_digest(&bytes);
                export::atomic_write(output, &bytes, *force).map_err(CliError::from_export)?;
                Ok(CommandResult::module(
                    "module export",
                    &input,
                    Some(output),
                    digest,
                    module.exports().len(),
                ))
            }
            ModuleCommand::Check {
                module,
                expect_hash,
            } => {
                let artifact = read_module_artifact(module)?;
                let digest = artifact
                    .digest()
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                verify_expected_module_hash(expect_hash.as_deref(), &digest)?;
                Ok(CommandResult::module(
                    "module check",
                    module,
                    None,
                    digest,
                    artifact.exports().len(),
                ))
            }
            ModuleCommand::Unpack {
                module,
                output_dir,
                expect_hash,
            } => {
                let artifact = read_module_artifact(module)?;
                let digest = artifact
                    .digest()
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                verify_expected_module_hash(expect_hash.as_deref(), &digest)?;
                unpack_module(&artifact, output_dir)?;
                Ok(CommandResult::module(
                    "module unpack",
                    module,
                    Some(output_dir),
                    digest,
                    artifact.exports().len(),
                ))
            }
        },
        Command::ImportWav {
            input,
            retain_original,
            start_frame,
            end_frame,
            output_dir,
        } => {
            if export::path_exists(output_dir).map_err(CliError::from_export)? {
                return Err(CliError::from_export(ExportError::OutputExists {
                    path: output_dir.to_owned(),
                }));
            }
            let range = match (start_frame, end_frame) {
                (Some(start), Some(end)) => Some(WavImportRange::new(*start, *end)),
                (None, None) => None,
                _ => {
                    return Err(CliError::new(
                        "E_USAGE",
                        "WAV crop requires both --start-frame and --end-frame",
                    ))
                }
            };
            let imported =
                media_import::import_wav_file_with_retention(input, range, *retain_original)
                    .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
            let bundle = imported.source_bundle();
            let plan = compiler::compile_bundle_artifact(&bundle)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            plan.to_json().map_err(CliError::from_plan)?;
            write_media_import_project(&imported, &bundle, output_dir)?;
            Ok(CommandResult {
                ok: true,
                command: "import-wav".into(),
                input: input.display().to_string(),
                output: Some(output_dir.display().to_string()),
                format: Some(format!(
                    "{}/{}",
                    media_import::MEDIA_IMPORT_FORMAT,
                    imported.manifest_version()
                )),
                notes: None,
                frames: Some(imported.frames()),
                digest: Some(imported.source_hash().into()),
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::VerifyImport { project } => verify_import_project_with_hook(project, || {}),
        Command::Archive { command } => execute_archive(command, counts),
        Command::Listen { session_dir, .. } => {
            let dir = resolve_listen_dir(session_dir.as_deref());
            let _ = read_listen_session_value(&dir)?;
            Ok(CommandResult {
                ok: true,
                command: "listen".into(),
                input: dir.display().to_string(),
                output: None,
                format: Some("maac.listen-session/1".into()),
                notes: None,
                frames: None,
                digest: None,
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::ExportMidi {
            input,
            output,
            split_tracks,
            tracks,
            no_expression,
            articulation_map,
            articulations,
            plan: is_plan,
            force,
            project_root,
            profile,
        } => {
            let limits = profile.limits();
            let (resolved_input, artifact, meter_num, meter_den, source_labels) = if *is_plan {
                let Some(plan_path) = input.as_deref() else {
                    return Err(CliError::new(
                        "E_USAGE",
                        "--plan requires an explicit performance-plan JSON input path",
                    ));
                };
                let artifact = PlanArtifact::from_json_with_limits(
                    &read_bounded_plan(plan_path, &limits)?,
                    &limits,
                )
                .map_err(CliError::from_plan)?;
                (
                    plan_path.to_path_buf(),
                    artifact,
                    4u32,
                    4u32,
                    crate::articulation::SourceLabelIndex::default(),
                )
            } else {
                let (resolved, root) =
                    resolve_source_input(input.as_deref(), project_root.as_deref());
                let bundle = load_source_bundle(&resolved, root.as_deref())?;
                let entry_src = bundle.sources.get(&bundle.entry);
                let (m_num, m_den) = entry_src
                    .and_then(|src| crate::midi_export::read_initial_meter_from_source(src))
                    .unwrap_or((4, 4));
                let labels = entry_src
                    .map(|src| crate::articulation::SourceLabelIndex::from_source(src))
                    .unwrap_or_default();
                let artifact = capability.compile(&bundle, &limits)?;
                (resolved, artifact, m_num, m_den, labels)
            };
            counts.record(&artifact);

            let mut custom_articulation_maps = Vec::new();
            let mut articulation_bindings = std::collections::BTreeMap::new();
            if let Some(map_path) = articulation_map.as_deref() {
                let map_file = crate::articulation::ArticulationMapFile::load_from_path(map_path)
                    .map_err(|msg| CliError::new("E_USAGE", msg))?;
                articulation_bindings.extend(map_file.track_bindings());
                custom_articulation_maps.extend(map_file.maps);
            }
            for raw_spec in articulations {
                let Some((track_name, spec)) = raw_spec.split_once('=') else {
                    return Err(CliError::new(
                        "E_USAGE",
                        format!(
                            "invalid --articulation `{raw_spec}`: expected `TRACK=MAP` or `TRACK=MAP:TECHNIQUE`"
                        ),
                    ));
                };
                let track_name = track_name.trim();
                if track_name.is_empty() {
                    return Err(CliError::new(
                        "E_USAGE",
                        format!("invalid --articulation `{raw_spec}`: missing track name"),
                    ));
                }
                let binding = crate::articulation::TrackArticulationBinding::parse_spec(spec)
                    .map_err(|msg| CliError::new("E_USAGE", msg))?;
                let Some(map) = crate::articulation::find_articulation_map(
                    &binding.map_id,
                    &custom_articulation_maps,
                ) else {
                    let known: Vec<String> =
                        crate::articulation::all_articulation_maps(&custom_articulation_maps)
                            .into_iter()
                            .map(|m| m.id)
                            .collect();
                    return Err(CliError::new(
                        "E_USAGE",
                        format!(
                            "unknown articulation map `{}` (available: {})",
                            binding.map_id,
                            known.join(", ")
                        ),
                    ));
                };
                if let Some(fixed) = &binding.fixed_articulation {
                    if map.find_entry(fixed).is_none() {
                        let techs: Vec<&str> =
                            map.articulations.iter().map(|a| a.name.as_str()).collect();
                        return Err(CliError::new(
                            "E_USAGE",
                            format!(
                                "unknown articulation `{fixed}` in map `{}` (available: {})",
                                map.id,
                                techs.join(", ")
                            ),
                        ));
                    }
                }
                articulation_bindings.insert(track_name.to_owned(), binding);
            }

            let title = resolved_input
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "untitled".into());
            let opts = crate::midi_export::MidiExportOptions {
                title,
                meter_num,
                meter_den,
                include_expression: !*no_expression,
                tracks: if tracks.is_empty() {
                    None
                } else {
                    Some(tracks.clone())
                },
                channel_overrides: std::collections::BTreeMap::new(),
                articulation_bindings,
                custom_articulation_maps,
                source_labels,
            };

            if *split_tracks {
                let split_results =
                    crate::midi_export::export_plan_to_split_midi(&artifact, &limits, &opts)
                        .map_err(|msg| CliError::new("E_MIDI_EXPORT", msg))?;
                if !*force {
                    for item in &split_results {
                        let dest = output.join(&item.filename);
                        if export::path_exists(&dest).map_err(CliError::from_export)? {
                            return Err(CliError::from_export(ExportError::OutputExists {
                                path: dest,
                            }));
                        }
                    }
                }
                fs::create_dir_all(output).map_err(|e| {
                    CliError::new(
                        "E_IO",
                        format!("failed to create directory {}: {e}", output.display()),
                    )
                })?;

                let mut files = Vec::with_capacity(split_results.len());
                let mut track_summaries = Vec::with_capacity(split_results.len());
                let mut total_notes = 0usize;
                let mut total_hits = 0usize;
                let mut total_controls = 0usize;
                let mut total_keyswitches = 0usize;
                let mut tempo_changes = 0usize;
                for item in split_results {
                    let dest = output.join(&item.filename);
                    export::atomic_write(&dest, &item.bytes, *force)
                        .map_err(CliError::from_export)?;
                    total_notes += item.track.note_count;
                    total_hits += item.track.hit_count;
                    total_controls += item.track.control_count;
                    total_keyswitches += item.track.keyswitch_count;
                    tempo_changes = tempo_changes.max(item.tempo_changes);
                    track_summaries.push(item.track.clone());
                    files.push(MidiExportFileReport {
                        path: dest.display().to_string(),
                        track: item.track,
                        bytes: item.bytes.len(),
                        tempo_changes: item.tempo_changes,
                    });
                }

                counts.midi_export = Some(MidiExportCliReport {
                    track_count: files.len(),
                    note_count: total_notes,
                    hit_count: total_hits,
                    control_count: total_controls,
                    keyswitch_count: total_keyswitches,
                    tempo_changes,
                    include_expression: !*no_expression,
                    split_tracks: true,
                    interchange_losses: 0,
                    bytes: None,
                    tracks: track_summaries,
                    files,
                });
                Ok(CommandResult {
                    ok: true,
                    command: "export-midi".into(),
                    input: resolved_input.display().to_string(),
                    output: Some(output.display().to_string()),
                    format: Some("smf1/split".into()),
                    notes: Some(total_notes),
                    frames: None,
                    digest: None,
                    exports: None,
                    catalog: None,
                    instrument: None,
                    kit: None,
                    library: None,
                    libraries: None,
                    delivery: None,
                    freeze: None,
                })
            } else {
                let res = crate::midi_export::export_plan_to_midi(&artifact, &limits, &opts)
                    .map_err(|msg| CliError::new("E_MIDI_EXPORT", msg))?;
                export::atomic_write(output, &res.bytes, *force).map_err(CliError::from_export)?;
                let digest = sha256_digest(&res.bytes);
                let byte_len = res.bytes.len();
                let total_notes = res.note_count;
                counts.midi_export = Some(MidiExportCliReport {
                    track_count: res.track_count,
                    note_count: res.note_count,
                    hit_count: res.hit_count,
                    control_count: res.control_count,
                    keyswitch_count: res.keyswitch_count,
                    tempo_changes: res.tempo_changes,
                    include_expression: res.include_expression,
                    split_tracks: false,
                    interchange_losses: res.interchange_losses,
                    bytes: Some(byte_len),
                    tracks: res.tracks,
                    files: Vec::new(),
                });
                Ok(CommandResult {
                    ok: true,
                    command: "export-midi".into(),
                    input: resolved_input.display().to_string(),
                    output: Some(output.display().to_string()),
                    format: Some("smf1".into()),
                    notes: Some(total_notes),
                    frames: None,
                    digest: Some(digest),
                    exports: None,
                    catalog: None,
                    instrument: None,
                    kit: None,
                    library: None,
                    libraries: None,
                    delivery: None,
                    freeze: None,
                })
            }
        }
        Command::Calibrate {
            input,
            instruments,
            target_lufs,
            velocity,
            pitch,
            project_root,
            profile,
        } => {
            let root_midi = crate::calibrate::parse_pitch_name(pitch)
                .map_err(|e| CliError::new(e.code, e.message))?;
            let (resolved, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
            let bundle = load_source_bundle(&resolved, root.as_deref())?;
            let opts = crate::calibrate::CalibrateOptions {
                target_lufs: *target_lufs,
                velocity: *velocity,
                root_midi,
                instruments: instruments.clone(),
            };
            let report = crate::calibrate::calibrate_bundle(&bundle, &opts, &profile.limits())
                .map_err(|e| CliError::new(e.code, e.message))?;
            counts.calibration = Some(report);
            Ok(CommandResult {
                ok: true,
                command: "calibrate".into(),
                input: resolved.display().to_string(),
                output: None,
                format: None,
                notes: None,
                frames: None,
                digest: None,
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::ImportSoundfont {
            input,
            list_presets,
            output_dir,
            bank,
            program,
            name,
            disk_media,
            force,
            profile,
        } => {
            let ext = input
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if *list_presets {
                if ext != "sf2" {
                    return Err(CliError::new(
                        "E_USAGE",
                        "--list-presets is supported only for .sf2 SoundFont files",
                    ));
                }
                let presets = crate::sampler_import::sf2::list_sf2_presets(input)
                    .map_err(|msg| CliError::new("E_IMPORT", msg))?;
                counts.soundfont_import = Some(SoundfontImportCliReport {
                    presets: Some(presets),
                    summary: None,
                });
                return Ok(CommandResult {
                    ok: true,
                    command: "import-soundfont".into(),
                    input: input.display().to_string(),
                    output: None,
                    format: Some("sf2".into()),
                    notes: None,
                    frames: None,
                    digest: None,
                    exports: None,
                    catalog: None,
                    instrument: None,
                    kit: None,
                    library: None,
                    libraries: None,
                    delivery: None,
                    freeze: None,
                });
            }
            let imported = match ext.as_str() {
                "sf2" => crate::sampler_import::sf2::parse_sf2_preset(input, *bank, *program)
                    .map_err(|msg| CliError::new("E_IMPORT", msg))?,
                "sfz" => crate::sampler_import::sfz::parse_sfz(input)
                    .map_err(|msg| CliError::new("E_IMPORT", msg))?,
                _ => {
                    return Err(CliError::new(
                        "E_USAGE",
                        format!(
                            "unsupported soundfont extension for {} (expected .sf2 or .sfz)",
                            input.display()
                        ),
                    ))
                }
            };
            let emit_opts = crate::sampler_import::emit_maac::EmitOptions {
                mode: if *disk_media {
                    crate::sampler_import::emit_maac::EmitMode::DiskMedia
                } else {
                    crate::sampler_import::emit_maac::EmitMode::InlineWav
                },
                force: *force,
                slug_override: name.clone(),
            };
            let (summary, _source, _assets) =
                crate::sampler_import::emit_maac::emit_maac_library_with_options(
                    imported,
                    output_dir,
                    &profile.limits(),
                    &emit_opts,
                )
                .map_err(|msg| {
                    if let Some(rest) = msg.strip_prefix("E_OUTPUT_EXISTS: ") {
                        CliError::new("E_OUTPUT_EXISTS", rest)
                    } else {
                        CliError::new("E_IMPORT", msg)
                    }
                })?;
            let out_lib = output_dir.join(&summary.library_rel_path);
            let digest = summary.library_hash.clone();
            let fmt = if summary.disk_media {
                "pcm_f32le_interleaved/1"
            } else {
                "wav/float32"
            };
            counts.soundfont_import = Some(SoundfontImportCliReport {
                presets: None,
                summary: Some(summary),
            });
            Ok(CommandResult {
                ok: true,
                command: "import-soundfont".into(),
                input: input.display().to_string(),
                output: Some(out_lib.display().to_string()),
                format: Some(fmt.into()),
                notes: None,
                frames: None,
                digest: Some(digest),
                exports: Some(1),
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::ExportSfx {
            input,
            output_dir,
            format,
            regions,
            variations,
            seed_stride,
            pitch_jitter_cents,
            trim_silence,
            silence_threshold_db,
            pad_ms,
            manifest,
            force,
            project_root,
            profile,
        } => {
            let (resolved, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
            let bundle = load_source_bundle(&resolved, root.as_deref())?;
            let fallback_stem = resolved
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("sfx")
                .to_owned();
            let opts = crate::sfx_export::SfxExportOptions {
                output_dir: output_dir.clone(),
                format: (*format).into(),
                regions: regions.clone(),
                variations: *variations,
                seed_stride: *seed_stride,
                pitch_jitter_cents: *pitch_jitter_cents,
                trim_silence: *trim_silence,
                silence_threshold_db: *silence_threshold_db,
                pad_ms: *pad_ms,
                manifest: *manifest,
                force: *force,
                fallback_stem,
            };
            let report = crate::sfx_export::export_sfx_bundle(&bundle, &opts, &profile.limits())
                .map_err(|e| CliError::new(e.code, e.message))?;
            let total_frames: u64 = report.clips.iter().map(|c| c.frames).sum();
            let clip_count = report.clips.len();
            counts.sfx_export = Some(report);
            Ok(CommandResult {
                ok: true,
                command: "export-sfx".into(),
                input: resolved.display().to_string(),
                output: Some(output_dir.display().to_string()),
                format: Some(format.as_str().into()),
                notes: None,
                frames: Some(total_frames),
                digest: None,
                exports: Some(clip_count),
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::ImportMidi {
            input,
            output,
            name,
            subdiv,
            no_verify,
            force,
            profile,
        } => {
            if !*force && export::path_exists(output).map_err(CliError::from_export)? {
                return Err(CliError::from_export(ExportError::OutputExists {
                    path: output.clone(),
                }));
            }
            let bytes = read_bounded(input)?;
            let proj_name = name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    input
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("midi_song")
                        .to_owned()
                });
            let opts = crate::midi_import::MidiImportOptions {
                subdiv_per_q: *subdiv,
            };
            let imported = crate::midi_import::midi_bytes_to_maac_source_with_options(
                &bytes, &proj_name, &opts,
            )
            .map_err(|msg| CliError::new("E_IMPORT", msg))?;
            if !*no_verify {
                let mut sources = std::collections::BTreeMap::new();
                sources.insert("main.maac".into(), imported.source.clone());
                let bundle = SourceBundle {
                    entry: "main.maac".into(),
                    sources,
                    assets: std::collections::BTreeMap::new(),
                };
                capability.compile(&bundle, &profile.limits())?;
            }
            if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(|err| {
                    CliError::new("E_IO", format!("cannot create {}: {err}", parent.display()))
                })?;
            }
            let byte_len = imported.source.len();
            let digest = sha256_digest(imported.source.as_bytes());
            export::atomic_write(output, imported.source.as_bytes(), *force)
                .map_err(CliError::from_export)?;
            let note_count = imported.note_count;
            counts.midi_import = Some(MidiImportCliReport {
                track_count: imported.track_count,
                note_count,
                bpm: (imported.bpm * 100.0).round() / 100.0,
                meter: imported.meter,
                subdiv_per_q: imported.subdiv_per_q,
                verified: !*no_verify,
                bytes: byte_len,
                tracks: imported.tracks,
            });
            Ok(CommandResult {
                ok: true,
                command: "import-midi".into(),
                input: input.display().to_string(),
                output: Some(output.display().to_string()),
                format: Some("maac/1".into()),
                notes: Some(note_count),
                frames: None,
                digest: Some(digest),
                exports: None,
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::Init {
            output,
            template,
            list,
            force,
        } => {
            if *list {
                counts.init = Some(InitCliReport {
                    template: None,
                    bytes: None,
                    templates: Some(crate::templates::all_templates()),
                });
                return Ok(CommandResult {
                    ok: true,
                    command: "init".into(),
                    input: "@templates".into(),
                    output: None,
                    format: Some("maac/1".into()),
                    notes: None,
                    frames: None,
                    digest: None,
                    exports: Some(crate::templates::ALL_TEMPLATE_KINDS.len()),
                    catalog: None,
                    instrument: None,
                    kit: None,
                    library: None,
                    libraries: None,
                    delivery: None,
                    freeze: None,
                });
            }
            let kind: crate::templates::TemplateKind = (*template).into();
            let (dest, info, bytes) =
                crate::templates::scaffold_template(kind, output.as_deref(), *force)
                    .map_err(CliError::from_export)?;
            let digest = sha256_digest(kind.source().as_bytes());
            counts.init = Some(InitCliReport {
                template: Some(info),
                bytes: Some(bytes),
                templates: None,
            });
            Ok(CommandResult {
                ok: true,
                command: "init".into(),
                input: kind.id().into(),
                output: Some(dest.display().to_string()),
                format: Some("maac/1".into()),
                notes: None,
                frames: None,
                digest: Some(digest),
                exports: Some(1),
                catalog: None,
                instrument: None,
                kit: None,
                library: None,
                libraries: None,
                delivery: None,
                freeze: None,
            })
        }
        Command::Watch { .. } => Err(CliError::new(
            "E_USAGE",
            "watch runs interactively via the maac CLI binary",
        )),
    }
}

fn execute_archive(
    command: &ArchiveCommand,
    counts: &mut EventCounts,
) -> Result<CommandResult, CliError> {
    match command {
        ArchiveCommand::Create {
            input,
            output_dir,
            project_root,
            profile,
            previous,
            expect_previous_hash,
            freeze_output,
            freeze_node,
            retain_imports,
            processor_context,
        } => {
            let (entry, root, absolute_entry) =
                resolve_archive_source(input, project_root.as_deref())?;
            let profile = match profile {
                ProfileArg::Default => "default",
                ProfileArg::Song => "song",
            };
            let node_boundaries: Vec<PortRef> = freeze_node
                .iter()
                .map(|node| PortRef {
                    node: node.clone(),
                    port: "out".into(),
                })
                .collect();
            let node_boundary = node_boundaries.first();
            let capture_snapshot = |include_context| {
                ArchiveSnapshot::capture_with_options(
                    &absolute_entry,
                    &root,
                    profile,
                    retain_imports,
                    include_context,
                )
                .map_err(|error| CliError::from_diagnostics(&error))
            };
            let mut history = if let Some(previous) = previous {
                ensure_output_outside_archive(output_dir, previous)?;
                let prior = ArchiveHistory::verify(previous)
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                verify_expected_archive_hash(expect_previous_hash.as_deref(), &prior.digest())?;
                prior
            } else {
                let snapshot = capture_snapshot(*processor_context)?;
                if node_boundaries.len() > 1 {
                    ArchiveHistory::from_snapshot_node_group(snapshot, &node_boundaries)
                } else if let Some(boundary) = node_boundary {
                    ArchiveHistory::from_snapshot_node_frozen(snapshot, boundary)
                } else {
                    ArchiveHistory::from_snapshot(snapshot, *freeze_output)
                }
                .map_err(|error| CliError::from_diagnostics(&error))?
            };
            if previous.is_some() {
                let snapshot = capture_snapshot(*processor_context || history.version() == 12)?;
                if node_boundaries.len() > 1 {
                    history.append_node_group(snapshot, &node_boundaries)
                } else if let Some(boundary) = node_boundary {
                    history.append_node_frozen(snapshot, boundary)
                } else if *freeze_output {
                    history.append_frozen(snapshot)
                } else {
                    history.append(snapshot)
                }
                .map_err(|error| CliError::from_diagnostics(&error))?;
            }
            stage_archive_directory(output_dir, |staging| history.stage(staging))?;
            Ok(CommandResult::archive(
                "archive create",
                &entry,
                Some(output_dir),
                history.digest(),
                history.version(),
            ))
        }
        ArchiveCommand::Patch {
            archive,
            patch,
            output_dir,
            expect_hash,
        } => {
            ensure_output_outside_archive(output_dir, archive)?;
            let mut history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            let applied = history
                .patch_head(&read_bounded(patch)?)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            stage_archive_directory(output_dir, |staging| history.stage(staging))?;
            counts.archive_patch = Some(ArchivePatchReport {
                checkpoint: applied.checkpoint,
                edit_digest: applied.edit_digest,
            });
            counts.edit = Some(applied.applied);
            Ok(CommandResult::archive(
                "archive patch",
                archive,
                Some(output_dir),
                history.digest(),
                history.version(),
            ))
        }
        ArchiveCommand::PatchImport {
            archive,
            patch,
            import_alias,
            output_dir,
            expect_hash,
        } => {
            ensure_output_outside_archive(output_dir, archive)?;
            let mut history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            let applied = history
                .patch_import_head(import_alias, &read_bounded(patch)?)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            stage_archive_directory(output_dir, |staging| history.stage(staging))?;
            let changed_source = applied.before_revision != applied.after_revision
                || applied.importer_before_revision != applied.importer_after_revision;
            let mut edit = applied.applied;
            if changed_source {
                edit.impact.render_invalidation_scope =
                    crate::editing::RenderInvalidationScope::Full;
                edit.impact.full_render_invalidated = true;
                edit.impact.all_expanded_events_may_be_affected = true;
            }
            counts.archive_import_patch = Some(ArchiveImportPatchReport {
                checkpoint: applied.checkpoint,
                edit_digest: applied.edit_digest,
                import_alias: import_alias.clone(),
                import_source: applied.import_source,
                before_revision: applied.before_revision,
                after_revision: applied.after_revision,
                pin: applied.pin,
                importer_before_revision: applied.importer_before_revision,
                importer_after_revision: applied.importer_after_revision,
            });
            counts.edit = Some(edit);
            Ok(CommandResult::archive(
                "archive patch-import",
                archive,
                Some(output_dir),
                history.digest(),
                history.version(),
            ))
        }
        ArchiveCommand::PatchGroup {
            archive,
            imports,
            sources,
            entry_patch,
            output_dir,
            expect_hash,
        } => {
            ensure_output_outside_archive(output_dir, archive)?;
            if imports.is_empty() == sources.is_empty() {
                return Err(CliError::new(
                    "E_USAGE",
                    "select either --import or --source at least once",
                ));
            }
            let graph_mode = !sources.is_empty();
            let selectors = if graph_mode { sources } else { imports };
            let flag = if graph_mode { "--source" } else { "--import" };
            let kind = if graph_mode { "SOURCE" } else { "ALIAS" };
            if selectors.len() > 16 {
                return Err(CliError::new(
                    "E_RESOURCE_LIMIT",
                    "group edit exceeds 16 selected sources",
                ));
            }
            let mut specs = Vec::with_capacity(selectors.len());
            for selector in selectors {
                let (name, path) = selector.split_once('=').ok_or_else(|| {
                    CliError::new("E_USAGE", format!("{flag} requires {kind}=PATCH.json"))
                })?;
                if name.is_empty() || path.is_empty() {
                    return Err(CliError::new(
                        "E_USAGE",
                        format!("{flag} requires nonempty {kind} and PATCH.json"),
                    ));
                }
                specs.push((name.to_owned(), PathBuf::from(path)));
            }
            specs.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
            if specs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                return Err(CliError::new(
                    "E_USAGE",
                    format!("duplicate {kind} selection"),
                ));
            }
            let mut patch_bytes = 0usize;
            let mut patches = Vec::with_capacity(specs.len());
            for (name, path) in specs {
                let bytes = read_bounded(&path)?;
                patch_bytes = patch_bytes.checked_add(bytes.len()).ok_or_else(|| {
                    CliError::new("E_RESOURCE_LIMIT", "group patch size overflow")
                })?;
                if patch_bytes > MAX_INPUT_BYTES {
                    return Err(CliError::new(
                        "E_RESOURCE_LIMIT",
                        "group patch input exceeds 4 MiB",
                    ));
                }
                patches.push((name, bytes));
            }
            let entry_bytes = entry_patch
                .as_ref()
                .map(|path| read_bounded(path))
                .transpose()?;
            if patch_bytes + entry_bytes.as_ref().map_or(0, Vec::len) > MAX_INPUT_BYTES {
                return Err(CliError::new(
                    "E_RESOURCE_LIMIT",
                    "group patch input exceeds 4 MiB",
                ));
            }
            let mut history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            if graph_mode {
                let result = history
                    .patch_graph_head(&patches, entry_bytes.as_deref())
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                counts.archive_graph_patch = Some(ArchiveGraphPatchReport {
                    checkpoint: result.checkpoint,
                    edit_digest: result.edit_digest,
                    sources: result
                        .sources
                        .into_iter()
                        .map(|source| {
                            let changed_source = source.before_revision != source.final_revision;
                            let mut edit = source.applied;
                            if changed_source {
                                edit.impact.render_invalidation_scope =
                                    crate::editing::RenderInvalidationScope::Full;
                                edit.impact.full_render_invalidated = true;
                                edit.impact.all_expanded_events_may_be_affected = true;
                            }
                            GraphSourcePatchReport {
                                source: source.source,
                                before_revision: source.before_revision,
                                after_revision: source.after_revision,
                                final_revision: source.final_revision,
                                pin: source.pin,
                                final_pin: source.final_pin,
                                edit,
                            }
                        })
                        .collect(),
                    generated: result
                        .generated
                        .into_iter()
                        .map(|pin| GraphPinPatchReport {
                            source: pin.source,
                            before_revision: pin.before_revision,
                            after_revision: pin.after_revision,
                            edges: pin
                                .edges
                                .into_iter()
                                .map(|(alias, target)| GraphPinEdgeReport { alias, target })
                                .collect(),
                        })
                        .collect(),
                    entry_edit: result.entry_applied,
                });
            } else {
                let result = history
                    .patch_group_head(&patches, entry_bytes.as_deref())
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                counts.archive_group_patch = Some(ArchiveGroupPatchReport {
                    checkpoint: result.checkpoint,
                    edit_digest: result.edit_digest,
                    imports: result
                        .leaves
                        .into_iter()
                        .map(|leaf| GroupImportPatchReport {
                            alias: leaf.alias,
                            source: leaf.source,
                            before_revision: leaf.before_revision,
                            after_revision: leaf.after_revision,
                            pin: leaf.pin,
                            edit: leaf.applied,
                        })
                        .collect(),
                    entry_edit: result.entry_applied,
                });
            }
            stage_archive_directory(output_dir, |staging| history.stage(staging))?;
            Ok(CommandResult::archive(
                "archive patch-group",
                archive,
                Some(output_dir),
                history.digest(),
                history.version(),
            ))
        }
        ArchiveCommand::Verify {
            archive,
            expect_hash,
        } => {
            let history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            Ok(CommandResult::archive(
                "archive verify",
                archive,
                None,
                history.digest(),
                history.version(),
            ))
        }
        ArchiveCommand::Unpack {
            archive,
            output_dir,
            expect_hash,
            revision,
        } => {
            ensure_output_outside_archive(output_dir, archive)?;
            let history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            let snapshot = history
                .select(revision.as_deref())
                .map_err(|error| CliError::from_diagnostics(&error))?;
            stage_archive_directory(output_dir, |staging| snapshot.stage_members(staging))?;
            Ok(CommandResult::archive(
                "archive unpack",
                archive,
                Some(output_dir),
                history.digest(),
                history.version(),
            ))
        }
        ArchiveCommand::FreezeCheck {
            archive,
            source,
            project_root,
            revision,
            expect_hash,
            replay,
        } => {
            let history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            let (_, root, absolute_entry) =
                resolve_archive_source(source, project_root.as_deref())?;
            if history.node_group_info(revision.as_deref()).is_ok() {
                let check = history
                    .node_group_check(&absolute_entry, &root, revision.as_deref(), *replay)
                    .map_err(|error| CliError::from_diagnostics(&error))?;
                let eligibility = match check.status {
                    FreezeCheckStatus::Current => "current",
                    FreezeCheckStatus::Stale => "stale",
                };
                let replay = if check
                    .leaves
                    .iter()
                    .all(|leaf| leaf.replay_matches == Some(true))
                {
                    "matched"
                } else if check
                    .leaves
                    .iter()
                    .any(|leaf| leaf.replay_matches == Some(false))
                {
                    "mismatch"
                } else {
                    "not_requested"
                };
                let report = FreezeCheckReport {
                    integrity: "verified",
                    eligibility,
                    replay,
                    revision: check.revision,
                    source_digest: check.source_digest,
                    frozen_source_digest: check.frozen_source_digest,
                    output_digest: None,
                    reused: None,
                    boundary: None,
                    cache_digest: None,
                    nodes: Some(
                        check
                            .leaves
                            .into_iter()
                            .map(|leaf| FreezeNodeReport {
                                boundary: leaf.boundary,
                                freeze_digest: leaf.freeze_digest,
                                cache_digest: leaf.output_digest,
                                eligibility: if leaf.eligible { "current" } else { "stale" },
                                replay: match leaf.replay_matches {
                                    None => "not_requested",
                                    Some(true) => "matched",
                                    Some(false) => "mismatch",
                                },
                                reused: None,
                            })
                            .collect(),
                    ),
                };
                if eligibility == "stale" || replay == "mismatch" {
                    let mut error = if eligibility == "stale" {
                        CliError::new(
                            "E_FREEZE_STALE",
                            "stored freeze group is stale for this source",
                        )
                    } else {
                        CliError::new(
                            "E_FREEZE_REPLAY",
                            "replayed output differs from a stored node freeze",
                        )
                    };
                    error.set_freeze(report);
                    return Err(error);
                }
                let mut result = CommandResult::archive(
                    "archive freeze-check",
                    archive,
                    None,
                    history.digest(),
                    history.version(),
                );
                result.freeze = Some(Box::new(report));
                return Ok(result);
            }
            let node_freeze = history.node_freeze_info(revision.as_deref()).ok();
            let check = if node_freeze.is_some() {
                history.node_freeze_check(&absolute_entry, &root, revision.as_deref(), *replay)
            } else {
                history.freeze_check(&absolute_entry, &root, revision.as_deref(), *replay)
            }
            .map_err(|error| CliError::from_diagnostics(&error))?;
            let eligibility = match check.status {
                FreezeCheckStatus::Current => "current",
                FreezeCheckStatus::Stale => "stale",
            };
            let replay = match check.replay_matches {
                None => "not_requested",
                Some(true) => "matched",
                Some(false) => "mismatch",
            };
            let cache_digest = node_freeze.as_ref().map(|_| check.output_digest.clone());
            let report = FreezeCheckReport {
                integrity: "verified",
                eligibility,
                replay,
                revision: check.revision,
                source_digest: check.source_digest,
                frozen_source_digest: check.frozen_source_digest,
                output_digest: Some(check.output_digest),
                reused: None,
                boundary: node_freeze.map(|info| info.boundary),
                cache_digest,
                nodes: None,
            };
            if eligibility == "stale" {
                let mut error =
                    CliError::new("E_FREEZE_STALE", "stored freeze is stale for this source");
                error.set_freeze(report);
                return Err(error);
            }
            if replay == "mismatch" {
                let mut error = CliError::new(
                    "E_FREEZE_REPLAY",
                    "replayed output differs from the stored freeze",
                );
                error.set_freeze(report);
                return Err(error);
            }
            let mut result = CommandResult::archive(
                "archive freeze-check",
                archive,
                None,
                history.digest(),
                history.version(),
            );
            result.freeze = Some(Box::new(report));
            Ok(result)
        }
        ArchiveCommand::FreezeRender {
            archive,
            source,
            output,
            project_root,
            revision,
            expect_hash,
            reuse_current_nodes,
        } => {
            ensure_output_outside_archive(output, archive)?;
            if export::path_exists(output).map_err(CliError::from_export)? {
                return Err(CliError::from_export(ExportError::OutputExists {
                    path: output.clone(),
                }));
            }
            let history = ArchiveHistory::verify(archive)
                .map_err(|error| CliError::from_diagnostics(&error))?;
            verify_expected_archive_hash(expect_hash.as_deref(), &history.digest())?;
            let (_, root, absolute_entry) =
                resolve_archive_source(source, project_root.as_deref())?;
            if *reuse_current_nodes {
                history
                    .select(revision.as_deref())
                    .map_err(|error| CliError::from_diagnostics(&error))?;
            }
            if let Ok(info) = history.node_group_info(revision.as_deref()) {
                let mut activation_error = None;
                let mut activation_result = None;
                let (stats, final_digest) = export::render_wav_callback_to_path(
                    info.sample_rate_hz,
                    info.channels,
                    info.frames,
                    output,
                    |callback| match if *reuse_current_nodes {
                        history.render_from_node_group_partial(
                            &absolute_entry,
                            &root,
                            revision.as_deref(),
                            callback,
                        )
                    } else {
                        history.render_from_node_group(
                            &absolute_entry,
                            &root,
                            revision.as_deref(),
                            callback,
                        )
                    } {
                        Ok(result) => {
                            activation_result = Some(result);
                            Ok(())
                        }
                        Err(error) => {
                            activation_error = Some(error);
                            Err(RenderError::Callback(
                                "node freeze group activation failed".into(),
                            ))
                        }
                    },
                )
                .map_err(|error| {
                    let core_failure = matches!(
                        &error,
                        ExportError::Render(RenderError::Callback(message))
                            if message == "node freeze group activation failed"
                    );
                    if core_failure {
                        let diagnostics = activation_error
                            .take()
                            .expect("node freeze group failure retains diagnostics");
                        let mut error = CliError::from_diagnostics(&diagnostics);
                        if error.code == "E_RENDER_STATE"
                            && error.message.starts_with("stored node freeze group")
                        {
                            error.code = "E_FREEZE_STALE".into();
                        }
                        error
                    } else {
                        CliError::from_export(error)
                    }
                })?;
                let rendered =
                    activation_result.expect("successful node group render returns metadata");
                debug_assert_eq!(stats.frames, rendered.frames);
                debug_assert_eq!(info.leaves.len(), rendered.leaves.len());
                let mut result = CommandResult::archive(
                    "archive freeze-render",
                    archive,
                    Some(output),
                    history.digest(),
                    history.version(),
                );
                result.frames = Some(rendered.frames);
                result.freeze = Some(Box::new(FreezeCheckReport {
                    integrity: "verified",
                    eligibility: match rendered.reuse_status {
                        NodeGroupReuseStatus::Current => "current",
                        NodeGroupReuseStatus::Partial => "partial",
                    },
                    replay: "not_requested",
                    revision: rendered.revision,
                    source_digest: rendered.source_digest,
                    frozen_source_digest: rendered.frozen_source_digest,
                    output_digest: Some(final_digest),
                    reused: Some(rendered.reused.iter().any(|reused| *reused)),
                    boundary: None,
                    cache_digest: None,
                    nodes: Some(
                        rendered
                            .leaves
                            .into_iter()
                            .zip(rendered.reused)
                            .map(|(leaf, reused)| FreezeNodeReport {
                                boundary: leaf.boundary,
                                freeze_digest: leaf.freeze_digest,
                                cache_digest: leaf.output_digest,
                                eligibility: if leaf.eligible { "current" } else { "stale" },
                                replay: "not_requested",
                                reused: (*reuse_current_nodes).then_some(reused),
                            })
                            .collect(),
                    ),
                }));
                return Ok(result);
            }
            if *reuse_current_nodes {
                return Err(CliError::new(
                    "E_CAPABILITY",
                    "--reuse-current-nodes requires an independent node freeze group",
                ));
            }
            let node_freeze = history.node_freeze_info(revision.as_deref()).ok();
            let (rendered, output_digest, cache_digest, boundary) = if let Some(info) = node_freeze
            {
                let mut activation_error = None;
                let mut activation_result = None;
                let (stats, final_digest) = export::render_wav_callback_to_path(
                    info.sample_rate_hz,
                    info.channels,
                    info.frames,
                    output,
                    |callback| match history.render_from_node_freeze(
                        &absolute_entry,
                        &root,
                        revision.as_deref(),
                        callback,
                    ) {
                        Ok(result) => {
                            activation_result = Some(result);
                            Ok(())
                        }
                        Err(error) => {
                            activation_error = Some(error);
                            Err(RenderError::Callback(
                                "node freeze activation failed".into(),
                            ))
                        }
                    },
                )
                .map_err(|error| {
                    let core_failure = matches!(
                        &error,
                        ExportError::Render(RenderError::Callback(message))
                            if message == "node freeze activation failed"
                    );
                    if core_failure {
                        let diagnostics = activation_error
                            .take()
                            .expect("node freeze failure retains diagnostics");
                        let mut error = CliError::from_diagnostics(&diagnostics);
                        if error.code == "E_RENDER_STATE"
                            && error.message == "stored node freeze is stale for this source"
                        {
                            error.code = "E_FREEZE_STALE".into();
                        }
                        error
                    } else {
                        CliError::from_export(error)
                    }
                })?;
                let rendered = activation_result.expect("successful node render returns metadata");
                debug_assert_eq!(stats.frames, rendered.frames);
                let cache_digest = rendered.output_digest.clone();
                (
                    rendered,
                    final_digest,
                    Some(cache_digest),
                    Some(info.boundary),
                )
            } else {
                let rendered = history
                    .render_from_freeze(&absolute_entry, &root, revision.as_deref(), output)
                    .map_err(|error| {
                        let mut error = CliError::from_diagnostics(&error);
                        if error.code == "E_RENDER_STATE"
                            && error.message == "stored freeze is stale for this source"
                        {
                            error.code = "E_FREEZE_STALE".into();
                        } else if error.code == "E_CONFLICT" {
                            error.code = "E_OUTPUT_EXISTS".into();
                        }
                        error
                    })?;
                let digest = rendered.output_digest.clone();
                (rendered, digest, None, None)
            };
            let mut result = CommandResult::archive(
                "archive freeze-render",
                archive,
                Some(output),
                history.digest(),
                history.version(),
            );
            result.frames = Some(rendered.frames);
            result.freeze = Some(Box::new(FreezeCheckReport {
                integrity: "verified",
                eligibility: "current",
                replay: "not_requested",
                revision: rendered.revision,
                frozen_source_digest: rendered.frozen_source_digest,
                source_digest: rendered.source_digest,
                output_digest: Some(output_digest),
                reused: Some(true),
                boundary,
                cache_digest,
                nodes: None,
            }));
            Ok(result)
        }
    }
}

fn resolve_archive_source(
    input: &Path,
    project_root: Option<&Path>,
) -> Result<(PathBuf, PathBuf, PathBuf), CliError> {
    let (entry, implicit_root) = resolve_source_input(Some(input), project_root);
    let root = implicit_root.unwrap_or_else(|| {
        entry
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    });
    let absolute_entry = if entry.is_absolute() {
        entry.clone()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                CliError::new("E_IO", format!("cannot get working directory: {error}"))
            })?
            .join(&entry)
    };
    Ok((entry, root, absolute_entry))
}

fn ensure_output_outside_archive(output: &Path, archive: &Path) -> Result<(), CliError> {
    let archive = fs::canonicalize(archive).map_err(|error| {
        CliError::new(
            "E_REFERENCE",
            format!("cannot resolve archive {}: {error}", archive.display()),
        )
    })?;
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = fs::canonicalize(parent).map_err(|error| {
        CliError::new(
            "E_REFERENCE",
            format!("cannot resolve output parent {}: {error}", parent.display()),
        )
    })?;
    if parent.starts_with(&archive) {
        return Err(CliError::new(
            "E_REFERENCE",
            format!(
                "output {} is inside input archive {}",
                output.display(),
                archive.display()
            ),
        ));
    }
    Ok(())
}

fn stage_archive_directory(
    output_dir: &Path,
    stage: impl FnOnce(&Path) -> Result<(), Diagnostics>,
) -> Result<(), CliError> {
    if export::path_exists(output_dir).map_err(CliError::from_export)? {
        return Err(CliError::from_export(ExportError::OutputExists {
            path: output_dir.to_owned(),
        }));
    }
    let parent = output_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::tempdir_in(parent).map_err(|error| {
        CliError::new(
            "E_IO",
            format!("cannot stage archive in {}: {error}", parent.display()),
        )
    })?;
    stage(staging.path()).map_err(|error| CliError::from_diagnostics(&error))?;
    publish_staged_directory_noclobber(staging.path(), output_dir, "archive")
}

fn verify_expected_archive_hash(expected: Option<&str>, actual: &str) -> Result<(), CliError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    crate::bundle::validate_hash_pin(expected, "expected archive hash")
        .map_err(|error| CliError::from_diagnostics(&error))?;
    if expected != actual {
        return Err(CliError::new(
            "E_HASH",
            format!("expected archive hash `{expected}`, but archive has `{actual}`"),
        ));
    }
    Ok(())
}

fn verify_import_project_with_hook(
    project: &Path,
    after_media: impl FnOnce(),
) -> Result<CommandResult, CliError> {
    let root = bundle_fs::ProjectRoot::open_pinned(project, cap_std::ambient_authority())
        .map_err(|error| CliError::from_diagnostics(&error))?;
    let imported = media_import::verify_retained_import_in_root(&root)
        .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    after_media();
    let bundle = bundle_fs::load_bundle_from_resolved_entry(Path::new("main.maac"), &root)
        .map_err(|error| CliError::from_diagnostics(&error))?;
    if bundle.assets.get("media.pcm").map(Vec::as_slice) != Some(imported.pcm_bytes()) {
        return Err(CliError::new(
            "E_IMPORT_MISMATCH",
            "current MaaC project does not depend on the verified media.pcm asset",
        ));
    }
    let plan = compiler::compile_bundle_artifact(&bundle)
        .map_err(|error| CliError::from_diagnostics(&error))?;
    plan.to_json().map_err(CliError::from_plan)?;
    Ok(CommandResult {
        ok: true,
        command: "verify-import".into(),
        input: project.display().to_string(),
        output: None,
        format: Some(format!(
            "{}/{}",
            media_import::MEDIA_IMPORT_FORMAT,
            media_import::MEDIA_IMPORT_RETAINED_VERSION
        )),
        notes: None,
        frames: Some(imported.frames()),
        digest: Some(imported.source_hash().into()),
        exports: None,
        catalog: None,
        instrument: None,
        kit: None,
        library: None,
        libraries: None,
        delivery: None,
        freeze: None,
    })
}

fn verify_import_project_disk_with_hook(
    project: &Path,
    profile: ProfileArg,
    after_media: impl FnOnce(),
) -> Result<CommandResult, CliError> {
    let root = bundle_fs::ProjectRoot::open_pinned(project, cap_std::ambient_authority())
        .map_err(|error| CliError::from_diagnostics(&error))?;
    let imported = media_import::verify_retained_import_disk_in_root(&root)
        .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    after_media();
    let current = DiskMediaProject::load_in_root(Path::new("main.maac"), &root)
        .map_err(|error| CliError::from_diagnostics(&error))?;
    let asset = current.disk_assets().get("media.pcm").ok_or_else(|| {
        CliError::new(
            "E_IMPORT_MISMATCH",
            "current MaaC project does not depend on the verified media.pcm asset",
        )
    })?;
    if asset.bytes != imported.pcm_bytes_len() || asset.hash != imported.pcm_hash() {
        return Err(CliError::new(
            "E_IMPORT_MISMATCH",
            "current MaaC project does not depend on the verified media.pcm asset",
        ));
    }
    current
        .build_with_limits(&profile.limits())
        .map_err(|error| CliError::from_diagnostics(&error))?;
    Ok(CommandResult {
        ok: true,
        command: "verify-import".into(),
        input: project.display().to_string(),
        output: None,
        format: Some(format!(
            "{}/{}",
            media_import::MEDIA_IMPORT_FORMAT,
            media_import::MEDIA_IMPORT_RETAINED_VERSION
        )),
        notes: None,
        frames: Some(imported.frames()),
        digest: Some(imported.source_hash().into()),
        exports: None,
        catalog: None,
        instrument: None,
        kit: None,
        library: None,
        libraries: None,
        delivery: None,
        freeze: None,
    })
}

/// Select the entry spelling and containment root without following a main
/// file symlink to choose its root. Explicit files retain their previous root
/// inference in load_source_bundle; explicit project roots always override.
fn resolve_source_input(
    input: Option<&Path>,
    project_root: Option<&Path>,
) -> (PathBuf, Option<PathBuf>) {
    let (entry, implicit_root) = match input {
        None => (PathBuf::from("main.maac"), Some(PathBuf::from("."))),
        Some(directory) if directory.is_dir() => {
            (directory.join("main.maac"), Some(directory.to_owned()))
        }
        Some(file) => (file.to_owned(), None),
    };
    (entry, project_root.map(Path::to_path_buf).or(implicit_root))
}

fn parse_query_rational(value: &str, option: &str) -> Result<crate::exact::Rational, CliError> {
    crate::parse_rational(value).map_err(|error| {
        let code = match &error {
            crate::exact::RationalError::InvalidSyntax => "E_SYNTAX",
            crate::exact::RationalError::ZeroDenominator => "E_RANGE",
            crate::exact::RationalError::ResourceLimit => "E_RESOURCE_LIMIT",
        };
        CliError::new(code, format!("invalid {option}: {error}"))
    })
}

fn load_source_bundle(input: &Path, project_root: Option<&Path>) -> Result<SourceBundle, CliError> {
    let entry = fs::canonicalize(input).map_err(|error| {
        CliError::new(
            "E_IO",
            format!("cannot resolve {}: {error}", input.display()),
        )
    })?;
    let root = project_root
        .map(Path::to_path_buf)
        .or_else(|| entry.parent().map(Path::to_path_buf))
        .ok_or_else(|| CliError::new("E_REFERENCE", "entry source has no parent directory"))?;
    bundle_fs::load_bundle(&entry, &root).map_err(|error| CliError::from_diagnostics(&error))
}

fn apply_source_patch(
    input: &Path,
    patch: &Path,
    output: &Path,
    force: bool,
    bundle: &SourceBundle,
    context: &impl crate::editing::EditContext,
) -> Result<(CommandResult, crate::editing::AppliedTransaction), CliError> {
    let source = bundle.sources.get(&bundle.entry).ok_or_else(|| {
        CliError::new(
            "E_REFERENCE",
            "resolved patch source is missing from bundle",
        )
    })?;
    let mut document =
        crate::editing::SourceDocument::parse(source.clone()).map_err(CliError::from_edit)?;
    let transaction = crate::editing::Transaction::from_json(&read_bounded(patch)?)
        .map_err(CliError::from_edit)?;
    let applied = document
        .apply(&transaction, context)
        .map_err(CliError::from_edit)?;
    export::atomic_write(output, document.source().as_bytes(), force)
        .map_err(CliError::from_export)?;
    let result = CommandResult {
        ok: true,
        command: "patch".into(),
        input: input.display().to_string(),
        output: Some(output.display().to_string()),
        format: Some("maac.edit/2".into()),
        notes: None,
        frames: None,
        digest: Some(applied.new_revision.clone()),
        exports: None,
        catalog: None,
        instrument: None,
        kit: None,
        library: None,
        libraries: None,
        delivery: None,
        freeze: None,
    };
    Ok((result, applied))
}

/// Apply a patch to the entry source of the bundle at `input`. With
/// `compiles`, the edit must also leave a document that compiles under those
/// limits.
fn apply_bundle_source_patch(
    input: &Path,
    patch: &Path,
    output: &Path,
    force: bool,
    project_root: &Option<PathBuf>,
    compiles: Option<PlanLimits>,
) -> Result<(CommandResult, crate::editing::AppliedTransaction), CliError> {
    let (resolved_input, root) = resolve_source_input(Some(input), project_root.as_deref());
    let bundle = load_source_bundle(&resolved_input, root.as_deref())?;
    let context = crate::editing::BundleEditContext::new(&bundle).map_err(CliError::from_edit)?;
    let context = match compiles {
        Some(limits) => context.checking_compile(limits),
        None => context,
    };
    apply_source_patch(input, patch, output, force, &bundle, &context)
}

/// `maac patch --check-compile`: the patch applies only if it leaves a
/// document that compiles under `profile`.
fn execute_checked_patch(
    command: &Command,
    profile: ProfileArg,
) -> Result<ArtifactCommandResult, CliError> {
    let Command::Patch {
        input,
        patch,
        output,
        force,
        project_root,
    } = command
    else {
        return Err(CliError::new(
            "E_USAGE",
            "--check-compile is supported only by the patch command",
        ));
    };
    let (base, edit) = apply_bundle_source_patch(
        input,
        patch,
        output,
        *force,
        project_root,
        Some(profile.limits()),
    )?;
    Ok(ArtifactCommandResult {
        base,
        hits: 0,
        audio_clips: 0,
        start_frame: None,
        end_frame: None,
        approximate: None,
        render_start_frame: None,
        edit: Some(edit),
        materialization: None,
        windowed_query: None,
        analysis: None,
        archive_patch: None,
        archive_import_patch: None,
        archive_group_patch: None,
        archive_graph_patch: None,
        midi_export: None,
        calibration: None,
        soundfont_import: None,
        sfx_export: None,
        midi_import: None,
        init: None,
        sync_imports: None,
        stem_cache: None,
    })
}

fn apply_disk_media_source_patch(
    input: &Path,
    patch: &Path,
    output: &Path,
    force: bool,
    project: &DiskMediaProject,
    limits: PlanLimits,
) -> Result<(CommandResult, crate::editing::AppliedTransaction), CliError> {
    let context = crate::editing::BundleEditContext::new_disk_media(
        project.bundle(),
        project.disk_assets(),
        limits,
    )
    .map_err(CliError::from_edit)?;
    apply_source_patch(input, patch, output, force, project.bundle(), &context)
}

fn bundle_entry_document(bundle: &SourceBundle) -> Result<Document, CliError> {
    let source = bundle.sources.get(&bundle.entry).ok_or_else(|| {
        CliError::new(
            "E_REFERENCE",
            format!("entry source `{}` is missing from the bundle", bundle.entry),
        )
    })?;
    parse(source).map_err(|error| CliError::from_diagnostics(&error))
}

pub fn read_source(path: &Path) -> Result<Document, CliError> {
    let bytes = read_bounded(path)?;
    let source = String::from_utf8(bytes).map_err(|error| {
        CliError::new("E_SYNTAX", format!("source is not UTF-8: {error}")).with_span(Some(
            Span::new(
                error.utf8_error().valid_up_to(),
                error.utf8_error().valid_up_to() + 1,
            ),
        ))
    })?;
    parse(&source).map_err(|error| CliError::from_diagnostics(&error))
}

pub fn read_plan(path: &Path) -> Result<Plan, CliError> {
    read_plan_with_limits(path, &PlanLimits::default())
}

/// Read the same bounded strict plan wire under a caller-selected allowance.
pub fn read_plan_with_limits(path: &Path, limits: &PlanLimits) -> Result<Plan, CliError> {
    let bytes = read_bounded_plan(path, limits)?;
    Plan::from_json_with_limits(&bytes, limits).map_err(CliError::from_plan)
}

/// Read and independently validate a legacy or version 3 plan artifact.
pub fn read_plan_versioned(path: &Path) -> Result<VersionedPlan, CliError> {
    read_plan_versioned_with_limits(path, &PlanLimits::default())
}

/// Read either supported plan version under an explicit caller allowance.
pub fn read_plan_versioned_with_limits(
    path: &Path,
    limits: &PlanLimits,
) -> Result<VersionedPlan, CliError> {
    VersionedPlan::from_json_with_limits(&read_bounded_plan(path, limits)?, limits)
        .map_err(CliError::from_plan)
}

/// Read and independently validate a standalone artifact, including native kits.
pub fn read_plan_artifact(path: &Path) -> Result<PlanArtifact, CliError> {
    read_plan_artifact_with_limits(path, &PlanLimits::default())
}
/// Read a bounded artifact under explicit caller limits.
pub fn read_plan_artifact_with_limits(
    path: &Path,
    limits: &PlanLimits,
) -> Result<PlanArtifact, CliError> {
    PlanArtifact::from_json_with_limits(&read_bounded_plan(path, limits)?, limits)
        .map_err(CliError::from_plan)
}
fn artifact_plan_stats(plan: &PlanArtifact) -> (usize, u64) {
    (
        plan.view()
            .events()
            .filter(|event| matches!(event.kind, crate::plan::EventKind::Note { .. }))
            .count(),
        plan.output().total_frames,
    )
}

fn read_bounded_plan(path: &Path, limits: &PlanLimits) -> Result<Vec<u8>, CliError> {
    let max_bytes = limits.bounded().max_json_bytes;
    read_bounded_with_limit(path, max_bytes, "plan JSON")
}

fn read_bounded_with_limit(
    path: &Path,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, CliError> {
    let mut file = File::open(path).map_err(|error| {
        CliError::new("E_IO", format!("cannot read {}: {error}", path.display()))
    })?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            CliError::new("E_IO", format!("cannot read {}: {error}", path.display()))
        })?;
    if bytes.len() > max_bytes {
        return Err(CliError::new(
            "E_RESOURCE_LIMIT",
            format!("{label} exceeds {max_bytes} bytes: {}", path.display()),
        ));
    }
    Ok(bytes)
}

pub fn read_bounded(path: &Path) -> Result<Vec<u8>, CliError> {
    read_bounded_with_limit(path, MAX_INPUT_BYTES, "input")
}

fn read_module_artifact(path: &Path) -> Result<ModuleArtifact, CliError> {
    let mut file = File::open(path).map_err(|error| {
        CliError::new("E_IO", format!("cannot read {}: {error}", path.display()))
    })?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_MODULE_ARTIFACT_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            CliError::new("E_IO", format!("cannot read {}: {error}", path.display()))
        })?;
    if bytes.len() > MAX_MODULE_ARTIFACT_JSON_BYTES {
        return Err(CliError::new(
            "E_RESOURCE_LIMIT",
            format!(
                "module input exceeds {MAX_MODULE_ARTIFACT_JSON_BYTES} bytes: {}",
                path.display()
            ),
        ));
    }
    ModuleArtifact::from_json(&bytes).map_err(|error| CliError::from_diagnostics(&error))
}

fn verify_expected_module_hash(expected: Option<&str>, actual: &str) -> Result<(), CliError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    crate::bundle::validate_hash_pin(expected, "expected module hash")
        .map_err(|error| CliError::from_diagnostics(&error))?;
    if expected != actual {
        return Err(CliError::new(
            "E_HASH",
            format!("expected module hash `{expected}`, but artifact has `{actual}`"),
        ));
    }
    Ok(())
}

fn unpack_module(artifact: &ModuleArtifact, output_dir: &Path) -> Result<(), CliError> {
    if export::path_exists(output_dir).map_err(CliError::from_export)? {
        return Err(CliError::from_export(ExportError::OutputExists {
            path: output_dir.to_owned(),
        }));
    }
    let bundle = artifact
        .to_source_bundle()
        .map_err(|error| CliError::from_diagnostics(&error))?;
    let parent = output_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::tempdir_in(parent).map_err(|error| {
        CliError::new(
            "E_IO",
            format!(
                "cannot stage module unpack in {}: {error}",
                parent.display()
            ),
        )
    })?;
    stage_module_members(staging.path(), &bundle)?;
    publish_staged_module_noclobber(staging.path(), output_dir)?;
    Ok(())
}

fn write_media_import_project(
    imported: &ImportedWav,
    bundle: &SourceBundle,
    output_dir: &Path,
) -> Result<(), CliError> {
    if export::path_exists(output_dir).map_err(CliError::from_export)? {
        return Err(CliError::from_export(ExportError::OutputExists {
            path: output_dir.to_owned(),
        }));
    }
    let source = bundle
        .sources
        .get("main.maac")
        .ok_or_else(|| CliError::new("E_INTERNAL", "generated media project has no main.maac"))?;
    let manifest = imported
        .manifest_json()
        .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    let parent = output_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::tempdir_in(parent).map_err(|error| {
        CliError::new(
            "E_IO",
            format!(
                "cannot stage media project in {}: {error}",
                parent.display()
            ),
        )
    })?;
    fs::write(staging.path().join("main.maac"), source.as_bytes())
        .map_err(|error| CliError::new("E_IO", format!("cannot stage main.maac: {error}")))?;
    fs::write(staging.path().join("media.pcm"), imported.pcm_bytes())
        .map_err(|error| CliError::new("E_IO", format!("cannot stage media.pcm: {error}")))?;
    fs::write(staging.path().join("import.json"), manifest)
        .map_err(|error| CliError::new("E_IO", format!("cannot stage import.json: {error}")))?;
    if imported.manifest_version() == media_import::MEDIA_IMPORT_RETAINED_VERSION {
        imported
            .copy_original_to(&staging.path().join("original.wav"))
            .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    }
    publish_staged_directory_noclobber(staging.path(), output_dir, "media project")
}

fn write_disk_media_import_project(
    imported: &media_import::DiskImportedWav,
    output_dir: &Path,
    profile: ProfileArg,
) -> Result<(), CliError> {
    if export::path_exists(output_dir).map_err(CliError::from_export)? {
        return Err(CliError::from_export(ExportError::OutputExists {
            path: output_dir.to_owned(),
        }));
    }
    let manifest = imported
        .manifest_json()
        .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    let parent = output_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let staging = tempfile::tempdir_in(parent).map_err(|error| {
        CliError::new(
            "E_IO",
            format!(
                "cannot stage media project in {}: {error}",
                parent.display()
            ),
        )
    })?;
    fs::write(staging.path().join("main.maac"), imported.source_text())
        .map_err(|error| CliError::new("E_IO", format!("cannot stage main.maac: {error}")))?;
    imported
        .stage_pcm_to(&staging.path().join("media.pcm"))
        .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    fs::write(staging.path().join("import.json"), manifest)
        .map_err(|error| CliError::new("E_IO", format!("cannot stage import.json: {error}")))?;
    if imported.manifest_version() == media_import::MEDIA_IMPORT_RETAINED_VERSION {
        imported
            .stage_retained_original_to(&staging.path().join("original.wav"))
            .map_err(|error| CliError::new(error.code(), error.message().to_owned()))?;
    }
    let project = DiskMediaProject::load(&staging.path().join("main.maac"), staging.path())
        .map_err(|error| CliError::from_diagnostics(&error))?;
    project
        .build_with_limits(&profile.limits())
        .map_err(|error| CliError::from_diagnostics(&error))?;
    publish_staged_directory_noclobber(staging.path(), output_dir, "media project")
}

fn stage_module_members(root: &Path, bundle: &SourceBundle) -> Result<(), CliError> {
    // Probe the real destination filesystem semantics in the staging directory
    // before copying content. This catches case-folding, Unicode-normalization,
    // and file/directory aliases that are distinct logical bundle paths.
    let mut directories = BTreeSet::new();
    for logical_path in bundle.sources.keys().chain(bundle.assets.keys()) {
        preflight_module_member(root, logical_path, &mut directories)?;
    }
    for (path, source) in &bundle.sources {
        write_staged_module_member(root, path, source.as_bytes())?;
    }
    for (path, bytes) in &bundle.assets {
        write_staged_module_member(root, path, bytes)?;
    }
    Ok(())
}

fn preflight_module_member(
    root: &Path,
    logical_path: &str,
    directories: &mut BTreeSet<String>,
) -> Result<(), CliError> {
    let components = logical_path.split('/').collect::<Vec<_>>();
    let mut physical = root.to_owned();
    let mut logical_directory = String::new();
    for component in &components[..components.len() - 1] {
        physical.push(component);
        if !logical_directory.is_empty() {
            logical_directory.push('/');
        }
        logical_directory.push_str(component);
        if directories.insert(logical_directory.clone()) {
            match fs::create_dir(&physical) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(module_path_collision(logical_path, &physical));
                }
                Err(error) => {
                    return Err(CliError::new(
                        "E_IO",
                        format!("cannot create {}: {error}", physical.display()),
                    ));
                }
            }
        }
    }

    let path = root.join(logical_path);
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(module_path_collision(logical_path, &path))
        }
        Err(error) => Err(CliError::new(
            "E_IO",
            format!("cannot stage {}: {error}", path.display()),
        )),
    }
}

fn module_path_collision(logical_path: &str, physical_path: &Path) -> CliError {
    CliError::new(
        "E_CONFLICT",
        format!(
            "module member `{logical_path}` collides on the destination filesystem at {}",
            physical_path.display()
        ),
    )
}

fn write_staged_module_member(
    root: &Path,
    logical_path: &str,
    bytes: &[u8],
) -> Result<(), CliError> {
    let path = root.join(logical_path);
    fs::write(&path, bytes)
        .map_err(|error| CliError::new("E_IO", format!("cannot write {}: {error}", path.display())))
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn native_path(path: &Path) -> Result<std::ffi::CString, CliError> {
    use std::os::unix::ffi::OsStrExt;

    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        CliError::new(
            "E_REFERENCE",
            format!("path contains a null byte: {}", path.display()),
        )
    })
}

fn publish_staged_module_noclobber(staging: &Path, destination: &Path) -> Result<(), CliError> {
    publish_staged_directory_noclobber(staging, destination, "module")
}

#[cfg(target_vendor = "apple")]
pub(crate) fn publish_staged_directory_noclobber(
    staging: &Path,
    destination: &Path,
    artifact: &str,
) -> Result<(), CliError> {
    let staging_native = native_path(staging)?;
    let destination_native = native_path(destination)?;
    // SAFETY: both arguments are owned, NUL-terminated C strings that remain
    // alive for the call. RENAME_EXCL makes publication atomically no-replace.
    let result = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            staging_native.as_ptr(),
            libc::AT_FDCWD,
            destination_native.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    finish_staged_directory_publish(result, destination, artifact)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn publish_staged_directory_noclobber(
    staging: &Path,
    destination: &Path,
    artifact: &str,
) -> Result<(), CliError> {
    let staging_native = native_path(staging)?;
    let destination_native = native_path(destination)?;
    // SAFETY: both arguments are owned, NUL-terminated C strings that remain
    // alive for the call. RENAME_NOREPLACE makes publication atomically no-replace.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            staging_native.as_ptr(),
            libc::AT_FDCWD,
            destination_native.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    finish_staged_directory_publish(result, destination, artifact)
}

#[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
fn finish_staged_directory_publish(
    result: libc::c_int,
    destination: &Path,
    artifact: &str,
) -> Result<(), CliError> {
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::EEXIST | libc::ENOTEMPTY)) {
        return Err(CliError::from_export(ExportError::OutputExists {
            path: destination.to_owned(),
        }));
    }
    Err(CliError::new(
        "E_IO",
        format!(
            "cannot publish {artifact} directory {}: {error}",
            destination.display()
        ),
    ))
}

#[cfg(target_os = "windows")]
pub(crate) fn publish_staged_directory_noclobber(
    staging: &Path,
    destination: &Path,
    artifact: &str,
) -> Result<(), CliError> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    let staging_native = staging
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination_native = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    // SAFETY: both pointers reference NUL-terminated buffers alive for the
    // call. Flags zero deliberately omits MOVEFILE_REPLACE_EXISTING.
    let result = unsafe { MoveFileExW(staging_native.as_ptr(), destination_native.as_ptr(), 0) };
    if result != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(80 | 183)) {
        return Err(CliError::from_export(ExportError::OutputExists {
            path: destination.to_owned(),
        }));
    }
    Err(CliError::new(
        "E_IO",
        format!(
            "cannot publish {artifact} directory {}: {error}",
            destination.display()
        ),
    ))
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    target_os = "windows"
)))]
pub(crate) fn publish_staged_directory_noclobber(
    _staging: &Path,
    destination: &Path,
    _artifact: &str,
) -> Result<(), CliError> {
    Err(CliError::new(
        "E_CAPABILITY",
        format!(
            "atomic no-replace directory publication is unavailable for {}",
            destination.display()
        ),
    ))
}

pub fn format_human(result: &CommandResult) -> String {
    format_human_with_counts(result, 0, 0)
}
/// Format an artifact-aware result with actual note, hit, and audio clip counts.
pub fn format_human_artifact(result: &ArtifactCommandResult) -> String {
    if let Some(report) = &result.analysis {
        let mut out = format_analysis(&result.base().input, report);
        if let Some(stats) = result.stem_cache.filter(|s| s.hits > 0) {
            out.push_str(&format!(
                "\ncache: {}/{} instrument stems reused",
                stats.hits,
                stats.total()
            ));
        }
        return out;
    }
    if let Some(mi) = &result.midi_import {
        let dest = result.base().output.as_deref().unwrap_or("-");
        let mut out = format!(
            "import-midi {} -> {} ({} track{}, {} notes/hits, {:.0} bpm, {}/{}, 1/{}q grid, {} bytes)",
            result.base().input,
            dest,
            mi.track_count,
            if mi.track_count == 1 { "" } else { "s" },
            mi.note_count,
            mi.bpm,
            mi.meter.0,
            mi.meter.1,
            mi.subdiv_per_q,
            mi.bytes
        );
        for t in &mi.tracks {
            let prog = t.gm_program.map(|p| format!("GM {p}")).unwrap_or_else(|| {
                if t.is_drums {
                    "Ch 10 Drums".into()
                } else {
                    "default".into()
                }
            });
            out.push_str(&format!(
                "\n  {} | ch {} ({}) -> {}:{} | {} events",
                t.node_id, t.channel, prog, t.library, t.instrument, t.events
            ));
        }
        out.push_str(&format!(
            "\n\nNext:\n  maac build {dest} --profile song -o out.wav"
        ));
        return out;
    }
    if let Some(sync) = &result.sync_imports {
        if sync.pins_updated == 0 {
            return format!(
                "sync-imports: all {} pin{} across {} file{} are up to date",
                sync.pins_checked,
                if sync.pins_checked == 1 { "" } else { "s" },
                sync.files_scanned,
                if sync.files_scanned == 1 { "" } else { "s" },
            );
        }
        let mut out = format!(
            "sync-imports: updated {} pin{} across {} file{} (checked {} file{}, {} pin{} total)",
            sync.pins_updated,
            if sync.pins_updated == 1 { "" } else { "s" },
            sync.files_updated,
            if sync.files_updated == 1 { "" } else { "s" },
            sync.files_scanned,
            if sync.files_scanned == 1 { "" } else { "s" },
            sync.pins_checked,
            if sync.pins_checked == 1 { "" } else { "s" },
        );
        let mut current_file: Option<&str> = None;
        for update in &sync.updates {
            if current_file != Some(update.file.as_str()) {
                out.push_str(&format!("\n  {}", update.file));
                current_file = Some(update.file.as_str());
            }
            out.push_str(&format!(
                "\n    {} {} -> {} ({} -> {})",
                update.kind,
                update.alias,
                update.target,
                short_pin_display(&update.old_hash),
                short_pin_display(&update.new_hash),
            ));
        }
        return out;
    }
    if let Some(init) = &result.init {
        if let Some(templates) = &init.templates {
            let mut out = format!("Built-in MaaC templates ({}):", templates.len());
            for t in templates {
                out.push_str(&format!("\n  {:12}  {} — {}", t.id, t.title, t.description));
            }
            out.push_str("\n\nUsage:\n  maac init my-project --template game-bgm");
            return out;
        }
        if let Some(t) = &init.template {
            let dest = result.base().output.as_deref().unwrap_or("main.maac");
            let next = t.next_command_hint.replace("<FILE>", dest);
            return format!(
                "init {} ({}) -> {} ({} bytes)\n\nNext:\n  {next}",
                t.id,
                t.title,
                dest,
                init.bytes.unwrap_or(0)
            );
        }
    }
    if let Some(sf) = &result.soundfont_import {
        if let Some(presets) = &sf.presets {
            let mut out = format!(
                "import-soundfont {} ({} preset{})",
                result.base().input,
                presets.len(),
                if presets.len() == 1 { "" } else { "s" }
            );
            for p in presets {
                out.push_str(&format!(
                    "\n  bank {:>3}  program {:>3}  {}",
                    p.bank, p.program, p.name
                ));
            }
            return out;
        }
        if let Some(s) = &sf.summary {
            let mode = if s.disk_media {
                "disk-media (build with --disk-media)"
            } else {
                "inline WAV"
            };
            let mut out = format!(
                "import-soundfont {} -> {} ({} samples, {} zones, {}, {})\n\nUse in your .maac score:\n  import {}_lib {{ path = \"{}\"; hash = \"{}\"; }}\n  node {} {{ instrument = &{}_lib.{}; }}",
                result.base().input,
                s.library_rel_path,
                s.emitted_samples,
                s.emitted_zones,
                s.total_values,
                mode,
                s.alias,
                s.library_rel_path,
                s.library_hash,
                s.alias,
                s.alias,
                s.instrument_name
            );
            for w in &s.warnings {
                out.push_str(&format!("\nwarning: {w}"));
            }
            return out;
        }
    }
    if let Some(sfx) = &result.sfx_export {
        let mut out = format!(
            "export-sfx {} -> {}/ ({} clip{}, format {}, {} region{}, {} variation{})",
            result.base().input,
            sfx.output_dir.trim_end_matches('/'),
            sfx.clips.len(),
            if sfx.clips.len() == 1 { "" } else { "s" },
            sfx.format,
            sfx.regions,
            if sfx.regions == 1 { "" } else { "s" },
            sfx.variations,
            if sfx.variations == 1 { "" } else { "s" }
        );
        for c in &sfx.clips {
            let peak = c
                .peak_dbfs
                .map(|db| format!("{db:.1} dBFS"))
                .unwrap_or_else(|| "silent".into());
            let mut extras = Vec::new();
            if c.trimmed_leading_frames > 0 || c.trimmed_trailing_frames > 0 {
                extras.push(format!(
                    "trimmed -{}/-{}f",
                    c.trimmed_leading_frames, c.trimmed_trailing_frames
                ));
            }
            if c.pitch_shift_cents.abs() > 0.001 {
                extras.push(format!("{:+.1} cents", c.pitch_shift_cents));
            }
            let extra_str = if extras.is_empty() {
                String::new()
            } else {
                format!(" | {}", extras.join(", "))
            };
            out.push_str(&format!(
                "\n  {} | {:.3}s ({}f) | {}{}",
                c.file, c.seconds, c.frames, peak, extra_str
            ));
        }
        if let Some(manifest) = &sfx.manifest_file {
            out.push_str(&format!("\n  manifest: {manifest}"));
        }
        return out;
    }
    if let Some(cal) = &result.calibration {
        let mut out = format!(
            "calibrate {} (target {:.1} LUFS, vel {:.2}, root {}, {})\n",
            result.base().input,
            cal.target_lufs,
            cal.velocity,
            cal.root_pitch,
            cal.analyzer
        );
        for inst in &cal.instruments {
            let meas = inst
                .measured_lufs
                .map(|v| format!("{v:.2} LUFS"))
                .unwrap_or_else(|| "silent".into());
            let delta = inst
                .delta_db
                .map(|v| format!("{v:+.2} dB"))
                .unwrap_or_else(|| "-".into());
            let mult = inst
                .gain_multiplier
                .map(|v| format!("x{v:.4}"))
                .unwrap_or_else(|| "-".into());
            let level_hint = match (inst.current_level, inst.recommended_level) {
                (Some(cur), Some(rec)) => format!(" | level {cur} -> {rec}"),
                _ => String::new(),
            };
            out.push_str(&format!(
                "  {}: {} ({}, {}{}){}\n",
                inst.instrument,
                meas,
                delta,
                mult,
                level_hint,
                if inst.within_1lu { " [OK]" } else { "" }
            ));
        }
        return out.trim_end().to_owned();
    }
    if let Some(midi) = &result.midi_export {
        let dest = result.base().output.as_deref().unwrap_or("-");
        let expr_label = if midi.include_expression {
            format!("{} expr", midi.control_count)
        } else {
            "expr off".into()
        };
        let mut msg = if midi.split_tracks {
            format!(
                "export-midi {} -> {}/ ({} track files, {} notes, {} hits, {}, {} tempo pts)",
                result.base().input,
                dest.trim_end_matches('/'),
                midi.files.len(),
                midi.note_count,
                midi.hit_count,
                expr_label,
                midi.tempo_changes
            )
        } else {
            format!(
                "export-midi {} -> {} ({} tracks, {} notes, {} hits, {}, {} tempo pts, {} bytes)",
                result.base().input,
                dest,
                midi.track_count,
                midi.note_count,
                midi.hit_count,
                expr_label,
                midi.tempo_changes,
                midi.bytes.unwrap_or(0)
            )
        };
        if midi.split_tracks {
            for f in &midi.files {
                msg.push_str(&format!(
                    "\n  {} | ch {} | {} notes | {} hits | {} expr | {} bytes",
                    f.path,
                    f.track.channel,
                    f.track.note_count,
                    f.track.hit_count,
                    f.track.control_count,
                    f.bytes
                ));
            }
        } else {
            for tr in &midi.tracks {
                msg.push_str(&format!(
                    "\n  {} | ch {} | {} notes | {} hits | {} expr",
                    tr.name, tr.channel, tr.note_count, tr.hit_count, tr.control_count
                ));
            }
        }
        return msg;
    }
    if let Some(query) = &result.windowed_query {
        let mut message = format!(
            "query-events {} [{}q, {}q) ({} events)",
            result.base().input,
            query.window.start_q,
            query.window.end_q,
            query.events.len()
        );
        for event in &query.events {
            let source_path = if event.source.path.is_empty() {
                event.source.object.clone()
            } else {
                event.source.path.join("/")
            };
            let score = match &event.score_off_q {
                Some(off) => format!("{}..{}", event.score_on_q, off),
                None => event.score_on_q.to_string(),
            };
            let frames = match event.off_frame {
                Some(off) => format!("{}..{}", event.on_frame, off),
                None => event.on_frame.to_string(),
            };
            message.push_str(&format!(
                "\n  {} | {} | score={}q | frames={}",
                event.address, source_path, score, frames
            ));
        }
        return message;
    }
    let mut message = format_human_with_counts(result.base(), result.hits(), result.audio_clips());
    if let Some(stats) = result.stem_cache.filter(|s| s.hits > 0) {
        message.push_str(&format!(" [cache: {}/{} stems]", stats.hits, stats.total()));
    }
    if let Some(materialization) = result.materialization() {
        for diagnostic in &materialization.diagnostics {
            if diagnostic.code.starts_with('W') {
                message.push_str(&format!(
                    "\nwarning {}: {}",
                    diagnostic.code, diagnostic.message
                ));
            }
        }
    }
    message
}
fn format_human_with_counts(result: &CommandResult, hits: usize, audio_clips: usize) -> String {
    if let Some(delivery) = &result.delivery {
        let mut message = format!(
            "deliver {} -> {} (artifacts: {}, checks: {})",
            result.input,
            result.output.as_deref().unwrap_or(&delivery.manifest_file),
            delivery.artifact_status,
            delivery.check_status
        );
        if audio_clips > 0 {
            message.push_str(&format!(" ({audio_clips} audio clips)"));
        }
        return message;
    }
    if let Some(libraries) = &result.libraries {
        return libraries
            .iter()
            .map(|library| format!("{}  {}", library.library, library.source_hash))
            .collect::<Vec<_>>()
            .join("\n");
    }
    if let Some(kit) = &result.kit {
        let detail = format_kit(kit);
        return match &result.library {
            Some(library) => format!("{library}\n{detail}"),
            None => detail,
        };
    }
    if let Some(instrument) = &result.instrument {
        let detail = format_instrument(instrument);
        return match &result.library {
            Some(library) => format!("{library}\n{detail}"),
            None => detail,
        };
    }
    if let Some(catalog) = &result.catalog {
        let mut groups =
            std::collections::BTreeMap::<&str, Vec<&crate::stdlib::InstrumentInfo>>::new();
        for instrument in &catalog.instruments {
            groups
                .entry(&instrument.family)
                .or_default()
                .push(instrument);
        }
        let mut message = format!(
            "{} ({} instruments)",
            catalog.library,
            catalog.instruments.len()
        );
        for (family, instruments) in groups {
            message.push_str(&format!("\n\n{family}:"));
            for instrument in instruments {
                message.push_str(&format!(
                    "\n  {} — {}",
                    instrument.name, instrument.description
                ));
            }
        }
        if !catalog.kits.is_empty() {
            message.push_str("\n\nkits (played with hits):");
            for kit in &catalog.kits {
                message.push_str(&format!("\n  {} — {}", kit.name, kit.description));
            }
        }
        match &result.library {
            Some(library) => message.push_str(&format!("\n\nUse maac instruments --library {library} NAME for controls and a runnable composition.")),
            None => message.push_str("\n\nUse maac instruments NAME for controls and a runnable composition."),
        }
        return message;
    }
    if let Some(digest) = &result.digest {
        return digest.clone();
    }
    let mut message = format!("{} {}", result.command, result.input);
    if let Some(output) = &result.output {
        message.push_str(&format!(" -> {output}"));
    }
    if let Some(notes) = result.notes {
        if audio_clips > 0 && hits > 0 {
            message.push_str(&format!(
                " ({notes} notes, {hits} hits, {audio_clips} audio clips)"
            ));
        } else if audio_clips > 0 {
            message.push_str(&format!(" ({notes} notes, {audio_clips} audio clips)"));
        } else if hits > 0 {
            message.push_str(&format!(" ({notes} notes, {hits} hits)"));
        } else {
            message.push_str(&format!(" ({notes} notes)"));
        }
    }
    if let Some(frames) = result.frames {
        message.push_str(&format!(" ({frames} frames)"));
    }
    message
}

fn format_kit(kit: &crate::stdlib::KitInfo) -> String {
    let mut message = format!(
        "{} ({}, {} channels)\n{}\n\n{}\n\nKeys:",
        kit.name, kit.family, kit.channels, kit.description, kit.notes
    );
    for piece in &kit.pieces {
        message.push_str(&format!(
            "\n  \"{}\": {}, port :{}, gate {} s{}",
            piece.key,
            piece.instrument,
            piece.port,
            piece.gate_seconds,
            piece
                .choke
                .as_ref()
                .map(|group| format!(", choke group {group}"))
                .unwrap_or_default()
        ));
    }
    message.push_str("\n\nControls:");
    for (name, control) in &kit.controls {
        message.push_str(&format_control_line(name, control));
    }
    message.push_str(
        "\n\nSave the following as demo.maac, then run maac build demo.maac -o demo.wav:\n\n",
    );
    message.push_str(&kit.usage);
    message
}

fn format_control_line(name: &str, control: &crate::stdlib::ControlInfo) -> String {
    let unit = match control.unit {
        crate::graph::GraphUnit::Dimensionless => "dimensionless",
        crate::graph::GraphUnit::Seconds => "seconds",
        crate::graph::GraphUnit::Hertz => "hertz",
        crate::graph::GraphUnit::Quarter => "quarter notes",
    };
    let rate = match control.rate {
        crate::graph::ParameterRate::Sample => "sample",
        crate::graph::ParameterRate::NoteOn => "note_on",
        crate::graph::ParameterRate::NoteOff => "note_off",
        crate::graph::ParameterRate::Reset => "reset",
    };
    format!(
        "\n  {name}: default {} {unit}; range {}{}, {}{}; rate {rate}",
        control.default,
        if control.min_open { "(" } else { "[" },
        control.min,
        control.max,
        if control.max_open { ")" } else { "]" },
    )
}

fn format_instrument(instrument: &crate::stdlib::InstrumentInfo) -> String {
    let guidance = &instrument.guidance;
    let mut message = format!(
        "{} ({}, {} channels)\n{}\n\nPitch: {}–{} (MIDI {}–{}). {}\nNote duration: {}–{} seconds. {}",
        instrument.name, instrument.family, instrument.channels, instrument.description,
        guidance.pitch_low, guidance.pitch_high, guidance.midi_min, guidance.midi_max,
        guidance.pitch_behavior, guidance.duration_min_seconds, guidance.duration_max_seconds,
        guidance.notes,
    );
    message.push_str(&format!(
        "\nTested pitches: {}\n\nControls:",
        guidance.tested_pitches.join(", ")
    ));
    for (name, control) in &instrument.controls {
        message.push_str(&format_control_line(name, control));
    }
    message.push_str(
        "\n\nSave the following as demo.maac, then run maac build demo.maac -o demo.wav:\n\n",
    );
    message.push_str(&instrument.usage);
    message
}

enum ParsedArgsError {
    Clap(clap::Error),
    Usage(CliError),
}

#[derive(Default)]
struct ProcessOptions {
    range: Option<FrameRange>,
    disk_media: bool,
    disk_media_profile: Option<ProfileArg>,
    check_compile: bool,
}

/// Add process-only flags without changing the public Command enum used by
/// library callers.
fn parse_cli_with_process_options(
    args: Vec<std::ffi::OsString>,
) -> Result<(Cli, ProcessOptions), ParsedArgsError> {
    let mut command = Cli::command();
    let render = command
        .find_subcommand_mut("render")
        .expect("render command is declared");
    *render = render
        .clone()
        .arg(
            Arg::new("start-frame")
                .long("start-frame")
                .value_name("N")
                .value_parser(clap::value_parser!(u64))
                .help("reset-origin engine frame at which an excerpt starts"),
        )
        .arg(
            Arg::new("end-frame")
                .long("end-frame")
                .value_name("M")
                .value_parser(clap::value_parser!(u64))
                .help("exclusive reset-origin engine frame at which an excerpt ends"),
        )
        .arg(
            Arg::new("preroll-frames")
                .long("preroll-frames")
                .value_name("K")
                .value_parser(clap::value_parser!(u64))
                .requires("start-frame")
                .help(
                    "preview an excerpt: start rendering K frames before --start-frame \
                     from reset state; fast but only approximates the full render",
                ),
        );
    for name in [
        "check",
        "build",
        "analyze",
        "patch",
        "import-wav",
        "verify-import",
    ] {
        let subcommand = command
            .find_subcommand_mut(name)
            .expect("disk-media command is declared");
        *subcommand = subcommand.clone().arg(
            Arg::new("disk-media")
                .long("disk-media")
                .action(ArgAction::SetTrue)
                .help("use bounded private disk snapshots for native PCM"),
        );
    }
    for name in ["patch", "import-wav", "verify-import"] {
        let subcommand = command
            .find_subcommand_mut(name)
            .expect("disk-media profile command is declared");
        *subcommand = subcommand.clone().arg(
            Arg::new("disk-media-profile")
                .long("profile")
                .value_name("PROFILE")
                .value_parser(clap::value_parser!(ProfileArg))
                .help("execution-work profile for disk-media processing or --check-compile"),
        );
    }
    let patch = command
        .find_subcommand_mut("patch")
        .expect("patch command is declared");
    *patch = patch.clone().arg(
        Arg::new("check-compile")
            .long("check-compile")
            .action(ArgAction::SetTrue)
            .help("refuse a patch that leaves a document which does not compile"),
    );
    let matches = command
        .try_get_matches_from(args)
        .map_err(ParsedArgsError::Clap)?;
    let range = match matches.subcommand_matches("render") {
        Some(render) => match (
            render.get_one::<u64>("start-frame"),
            render.get_one::<u64>("end-frame"),
        ) {
            (None, None) => None,
            (Some(start), Some(end)) => Some(
                FrameRange::new(*start, *end).with_preroll(
                    render
                        .get_one::<u64>("preroll-frames")
                        .copied()
                        .unwrap_or(0),
                ),
            ),
            _ => {
                return Err(ParsedArgsError::Usage(CliError::new(
                    "E_USAGE",
                    "--start-frame and --end-frame must be provided together",
                )))
            }
        },
        None => None,
    };
    let disk_media = [
        "check",
        "build",
        "analyze",
        "patch",
        "import-wav",
        "verify-import",
    ]
    .iter()
    .any(|name| {
        matches
            .subcommand_matches(name)
            .is_some_and(|subcommand| subcommand.get_flag("disk-media"))
    });
    let disk_media_profile = ["patch", "import-wav", "verify-import"]
        .iter()
        .find_map(|name| {
            matches
                .subcommand_matches(name)
                .and_then(|subcommand| subcommand.get_one::<ProfileArg>("disk-media-profile"))
                .copied()
        });
    let check_compile = matches
        .subcommand_matches("patch")
        .is_some_and(|patch| patch.get_flag("check-compile"));
    let cli = Cli::from_arg_matches(&matches).map_err(ParsedArgsError::Clap)?;
    Ok((
        cli,
        ProcessOptions {
            range,
            disk_media,
            disk_media_profile,
            check_compile,
        },
    ))
}

pub fn run_from_args<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    let args: Vec<std::ffi::OsString> = args.into_iter().map(Into::into).collect();
    let json_requested = args.iter().any(|arg| arg == "--json");
    let (cli, options) = match parse_cli_with_process_options(args) {
        Ok(parsed) => parsed,
        Err(ParsedArgsError::Clap(error)) => {
            let result = CliError::new("E_USAGE", error.to_string());
            let informational = matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            );
            if informational {
                print!("{error}");
            } else if json_requested {
                println!(
                    "{}",
                    serde_json::to_string(&result).expect("CLI error is serializable")
                );
            } else {
                eprint!("{error}");
            }
            return error.exit_code();
        }
        Err(ParsedArgsError::Usage(error)) => {
            if json_requested {
                println!(
                    "{}",
                    serde_json::to_string(&error).expect("CLI error is serializable")
                );
            } else {
                eprintln!("{error}");
            }
            return 1;
        }
    };
    let json = cli.json;
    let cache_cfg =
        crate::stem_cache::resolve_cli_cache_config(cli.no_cache, cli.cache_dir.as_deref());
    if let Command::Watch {
        input,
        output,
        sfx_dir,
        format,
        loop_wrap,
        window,
        preroll,
        analyze,
        leads,
        regions,
        variations,
        seed_stride,
        pitch_jitter_cents,
        trim_silence,
        silence_threshold_db,
        pad_ms,
        manifest,
        interval_ms,
        once,
        max_rebuilds,
        project_root,
        profile,
    } = &cli.command
    {
        let (entry, root) = resolve_source_input(input.as_deref(), project_root.as_deref());
        let parsed_leads: Result<Vec<PortRef>, CliError> = leads
            .iter()
            .map(|text| {
                let text = text.strip_prefix('&').unwrap_or(text);
                let (node, port) = text.split_once(':').ok_or_else(|| {
                    CliError::new("E_USAGE", format!("--lead `{text}` must be node:port"))
                })?;
                PortRef::new(node, port).map_err(CliError::from_plan)
            })
            .collect();
        let parsed_leads = match parsed_leads {
            Ok(v) => v,
            Err(err) => {
                if json {
                    println!(
                        "{}",
                        serde_json::to_string(&err).expect("CLI error is serializable")
                    );
                } else {
                    eprintln!("{err}");
                }
                return 1;
            }
        };
        let target = if let Some(dir) = sfx_dir {
            let sfx_fmt: crate::sfx_export::SfxFormat = format.unwrap_or(FormatArg::Float32).into();
            crate::watch::WatchTarget::Sfx {
                output_dir: dir.clone(),
                format: sfx_fmt,
                regions: regions.clone(),
                variations: *variations,
                seed_stride: *seed_stride,
                pitch_jitter_cents: *pitch_jitter_cents,
                trim_silence: *trim_silence,
                silence_threshold_db: *silence_threshold_db,
                pad_ms: *pad_ms,
                manifest: *manifest,
            }
        } else if let Some(out) = output {
            let inferred = format.unwrap_or_else(|| {
                if out
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("ogg"))
                {
                    FormatArg::Ogg
                } else {
                    FormatArg::Float32
                }
            });
            crate::watch::WatchTarget::Audio {
                output: out.clone(),
                format: inferred.into(),
                loop_wrap: *loop_wrap,
                window: window.clone(),
                preroll: *preroll,
            }
        } else {
            crate::watch::WatchTarget::CheckOnly {
                window: window.clone(),
                preroll: *preroll,
            }
        };
        let watch_opts = crate::watch::WatchOptions {
            entry,
            project_root: root,
            target,
            analyze: *analyze,
            leads: parsed_leads,
            interval_ms: *interval_ms,
            once: *once,
            max_rebuilds: *max_rebuilds,
            json,
        };
        return crate::stem_cache::with_active_cache(cache_cfg, || {
            crate::watch::run_watch_loop(&watch_opts, &profile.limits())
        })
        .0;
    }
    if let Command::Listen {
        session_dir,
        bars,
        save_baseline,
        diff,
        clear_baseline,
    } = &cli.command
    {
        return run_listen_cli(
            session_dir.as_deref(),
            bars.as_deref(),
            save_baseline.as_deref(),
            diff.as_deref(),
            clear_baseline.as_deref(),
            json,
        );
    }
    // The profile a patch compiles its candidate under: a disk-media patch
    // always compiles it, any other only with --check-compile.
    let patch_profile = options.disk_media_profile.unwrap_or(ProfileArg::Default);
    let (result, cache_stats) = crate::stem_cache::with_active_cache(cache_cfg, || {
        if options.disk_media_profile.is_some() && !options.disk_media && !options.check_compile {
            Err(CliError::new(
                "E_USAGE",
                "--profile on patch requires --disk-media or --check-compile; on import-wav or verify-import it requires --disk-media",
            ))
        } else if options.disk_media {
            execute_disk_media(&cli.command, patch_profile)
        } else if options.check_compile {
            execute_checked_patch(&cli.command, patch_profile)
        } else {
            execute_artifact_with_range(&cli.command, options.range)
        }
    });
    let result = result.map(|mut r| {
        if !cache_stats.is_empty() {
            r.stem_cache = Some(cache_stats);
        }
        r
    });
    match result {
        Ok(result) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&result).expect("CLI result is serializable")
                );
            } else {
                println!("{}", format_human_artifact(&result));
            }
            if result.base().ok {
                0
            } else {
                1
            }
        }
        Err(error) => {
            let profile = selected_profile(&cli.command)
                .or_else(|| options.check_compile.then_some(patch_profile));
            let hint = profile_hint(&error, profile);
            if json {
                let error = HintedError {
                    error: &error,
                    hint,
                };
                println!(
                    "{}",
                    serde_json::to_string(&error).expect("CLI error is serializable")
                );
            } else {
                eprintln!("{error}");
                if let Some(hint) = hint {
                    eprintln!("hint: {hint}");
                }
            }
            1
        }
    }
}

#[cfg(test)]
mod module_unpack_tests {
    use super::*;

    #[test]
    fn staged_directory_publication_never_replaces_a_concurrent_destination() {
        let root = tempfile::tempdir().unwrap();
        let staging = tempfile::tempdir_in(root.path()).unwrap();
        fs::write(staging.path().join("module.maac"), b"module").unwrap();
        let destination = root.path().join("destination");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("owner"), b"concurrent").unwrap();

        let error = publish_staged_module_noclobber(staging.path(), &destination).unwrap_err();
        assert_eq!(error.code, "E_OUTPUT_EXISTS");
        assert_eq!(fs::read(destination.join("owner")).unwrap(), b"concurrent");
        assert!(!destination.join("module.maac").exists());
    }
}

#[cfg(test)]
mod import_verification_tests {
    use super::*;
    use hound::{SampleFormat, WavSpec, WavWriter};

    #[test]
    fn root_replacement_cannot_combine_media_and_source_from_different_directories() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("input.wav");
        let mut writer = WavWriter::create(
            &input,
            WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write_sample(100i16).unwrap();
        writer.finalize().unwrap();
        let project = directory.path().join("project");
        execute(&Command::ImportWav {
            input,
            retain_original: true,
            start_frame: None,
            end_frame: None,
            output_dir: project.clone(),
        })
        .unwrap();

        let replacement = directory.path().join("replacement");
        let archived = directory.path().join("archived");
        fs::create_dir(&replacement).unwrap();
        let failure = verify_import_project_with_hook(&project, || {
            fs::rename(project.join("main.maac"), replacement.join("main.maac")).unwrap();
            fs::rename(project.join("media.pcm"), replacement.join("media.pcm")).unwrap();
            fs::rename(&project, &archived).unwrap();
            fs::rename(&replacement, &project).unwrap();
        })
        .unwrap_err();
        assert_eq!(failure.code, "E_REFERENCE");
        assert!(!archived.join("main.maac").exists());
        assert!(!project.join("import.json").exists());
    }

    #[test]
    fn disk_import_verifier_keeps_project_root_pinned_across_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let input = directory.path().join("input.wav");
        let mut writer = WavWriter::create(
            &input,
            WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            },
        )
        .unwrap();
        writer.write_sample(100i16).unwrap();
        writer.finalize().unwrap();
        let project = directory.path().join("project");
        execute(&Command::ImportWav {
            input,
            retain_original: true,
            start_frame: None,
            end_frame: None,
            output_dir: project.clone(),
        })
        .unwrap();

        let replacement = directory.path().join("replacement");
        let archived = directory.path().join("archived");
        fs::create_dir(&replacement).unwrap();
        let failure = verify_import_project_disk_with_hook(&project, ProfileArg::Default, || {
            fs::rename(project.join("main.maac"), replacement.join("main.maac")).unwrap();
            fs::rename(project.join("media.pcm"), replacement.join("media.pcm")).unwrap();
            fs::rename(&project, &archived).unwrap();
            fs::rename(&replacement, &project).unwrap();
        })
        .unwrap_err();
        assert_eq!(failure.code, "E_REFERENCE");
        assert!(!archived.join("main.maac").exists());
        assert!(!project.join("import.json").exists());
    }
}

#[cfg(test)]
mod disk_media_patch_snapshot_tests {
    use super::*;

    #[test]
    fn patch_uses_the_captured_source_and_media_after_project_root_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let project_dir = directory.path().join("project");
        fs::create_dir(&project_dir).unwrap();
        let pcm = [0.25f32, -0.25]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        fs::write(project_dir.join("sample.pcm"), &pcm).unwrap();
        let source = format!(
            "maac 1;\nproject p {{ score=[0q,1/4q]; tail=0s; rate=48000Hz; tempo=&clock; meter=&metre; output=&clip:out; }}\ntempo clock {{ points=[(0q,120bpm,step)]; }}\nmeter metre {{ points=[(0q,4,4)]; }}\nasset sample {{ kind=audio; path=\"sample.pcm\"; hash=\"{}\"; format=\"pcm_f32le_interleaved/1\"; rate=48000Hz; channels=1; frames=2; }}\naudio clip {{ asset=&sample; at=0q; source=[0frame,2frame]; mode=rate; }}\n",
            sha256_digest(&pcm),
        );
        let input = project_dir.join("main.maac");
        fs::write(&input, &source).unwrap();
        let project = DiskMediaProject::load(&input, &project_dir).unwrap();

        let document = crate::editing::SourceDocument::parse(source).unwrap();
        let transaction = crate::editing::Transaction::new(
            document.revision().to_owned(),
            vec![crate::editing::Operation::Set {
                object: vec!["p".into()],
                field: vec!["tail".into()],
                value: serde_json::json!({"t":"quantity","n":"1","d":"1","u":"s"}),
                expect: Some(serde_json::json!({"t":"quantity","n":"0","d":"1","u":"s"})),
                expect_absent: false,
            }],
        )
        .unwrap();
        let patch = directory.path().join("patch.json");
        fs::write(&patch, transaction.to_json().unwrap()).unwrap();

        let archived = directory.path().join("archived-project");
        fs::rename(&project_dir, &archived).unwrap();
        fs::create_dir(&project_dir).unwrap();
        fs::write(project_dir.join("main.maac"), b"replacement project").unwrap();
        fs::write(project_dir.join("sample.pcm"), [0u8; 8]).unwrap();

        let output = directory.path().join("edited.maac");
        let (result, _) = apply_disk_media_source_patch(
            &input,
            &patch,
            &output,
            false,
            &project,
            PlanLimits::default(),
        )
        .unwrap();
        let edited = fs::read_to_string(output).unwrap();
        let edited_document = crate::editing::SourceDocument::parse(edited).unwrap();
        assert_eq!(
            edited_document.authored().tree()["objects"]["p"]["fields"]["tail"],
            serde_json::json!({"t":"quantity","n":"1","d":"1","u":"s"})
        );
        let edited_revision = edited_document.revision().to_owned();
        assert_eq!(result.digest.as_deref(), Some(edited_revision.as_str()));
    }
}

fn resolve_listen_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Ok(env_dir) = std::env::var("MAAC_LISTEN_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        return PathBuf::from(home).join(".maac").join("listen");
    }
    std::env::temp_dir().join("maac-listen")
}

fn parse_bar_window(spec: Option<&str>) -> Result<Option<(u32, u32)>, CliError> {
    let Some(raw) = spec else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if let Some((a, b)) = trimmed.split_once('-') {
        let lo = a
            .trim()
            .parse::<u32>()
            .map_err(|_| CliError::new("E_USAGE", "--bars must be FIRST-LAST or BAR"))?;
        let hi = b
            .trim()
            .parse::<u32>()
            .map_err(|_| CliError::new("E_USAGE", "--bars must be FIRST-LAST or BAR"))?;
        if lo == 0 || hi < lo {
            return Err(CliError::new(
                "E_USAGE",
                "--bars must use 1-based bars with FIRST <= LAST",
            ));
        }
        Ok(Some((lo, hi)))
    } else {
        let bar = trimmed
            .parse::<u32>()
            .map_err(|_| CliError::new("E_USAGE", "--bars must be FIRST-LAST or BAR"))?;
        if bar == 0 {
            return Err(CliError::new("E_USAGE", "--bars must be >= 1"));
        }
        Ok(Some((bar, bar)))
    }
}

fn read_listen_session_value(dir: &Path) -> Result<serde_json::Value, CliError> {
    let merged = dir.join("mix-session.json");
    if !merged.is_file() {
        return Err(CliError::new(
            "E_LISTEN_NO_SESSION",
            format!(
                "no live MaaC Listen session at {} (insert `MaaC Listen` FX in your DAW and press Play)",
                merged.display()
            ),
        ));
    }
    let raw = fs::read_to_string(&merged)
        .map_err(|e| CliError::new("E_IO", format!("failed to read {}: {e}", merged.display())))?;
    serde_json::from_str(&raw).map_err(|e| {
        CliError::new(
            "E_LISTEN_INVALID",
            format!("invalid JSON in {}: {e}", merged.display()),
        )
    })
}

fn format_listen_human(session: &serde_json::Value, bar_window: Option<(u32, u32)>) -> String {
    let mut out = String::new();
    out.push_str("# MaaC Listen — Live DAW Mix Telemetry\n\n");
    let buses = session
        .get("buses")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if buses.is_empty() {
        out.push_str("No active `MaaC Listen` instances found in session.\n");
        return out;
    }

    out.push_str("## Active Buses\n");
    out.push_str("| Bus | Role | Int LUFS | Short LUFS | True Peak | Crest | Corr | Mono Loss |\n");
    out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for b in &buses {
        let name = b.get("bus_name").and_then(|v| v.as_str()).unwrap_or("Bus");
        let role = b
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("bus")
            .to_uppercase();
        let ilufs = b
            .get("integrated_lufs")
            .and_then(|v| v.as_f64())
            .unwrap_or(-120.0);
        let slufs = b
            .get("short_term_lufs")
            .and_then(|v| v.as_f64())
            .unwrap_or(-120.0);
        let tp = b
            .get("true_peak_db")
            .and_then(|v| v.as_f64())
            .unwrap_or(-120.0);
        let crest = b.get("crest_db").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let corr = b.get("correlation").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let mono = b
            .get("mono_loss_db")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        out.push_str(&format!(
            "| {name} | {role} | {ilufs:.1} | {slufs:.1} | {tp:.2} dBTP | {crest:.1} dB | {corr:+.2} | {mono:.1} dB |\n"
        ));
    }

    if let Some(master) = buses
        .iter()
        .find(|b| b.get("role").and_then(|v| v.as_str()) == Some("master"))
        .or_else(|| buses.first())
    {
        let mname = master
            .get("bus_name")
            .and_then(|v| v.as_str())
            .unwrap_or("Master");
        let bpm = master
            .get("host_bpm")
            .and_then(|v| v.as_f64())
            .unwrap_or(120.0);
        let sr = master
            .get("sample_rate")
            .and_then(|v| v.as_u64())
            .unwrap_or(48_000);
        let secs = master
            .get("seconds_measured")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let labels = [
            "31.5", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
        ];
        out.push_str(&format!(
            "\n## 10-Octave Spectrum ({mname}, {bpm:.1} BPM, {sr} Hz, {secs:.1}s)\n"
        ));
        out.push_str("| Band (Hz) | ");
        for l in labels {
            out.push_str(&format!("{l} | "));
        }
        out.push_str("\n| --- | ");
        for _ in labels {
            out.push_str("---: | ");
        }
        if let Some(bands) = master.get("avg_bands_db").and_then(|v| v.as_array()) {
            out.push_str("\n| Avg dBFS | ");
            for b in bands.iter().take(10) {
                let v = b.as_f64().unwrap_or(-120.0);
                if v > -119.0 {
                    out.push_str(&format!("{v:.1} | "));
                } else {
                    out.push_str("- | ");
                }
            }
        }
        if let Some(rd) = session.get("reference_delta").filter(|v| v.is_object()) {
            let rname = rd
                .get("reference_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Ref");
            if let Some(deltas) = rd.get("band_deltas_db").and_then(|v| v.as_array()) {
                out.push_str(&format!("\n| vs {rname} | "));
                for d in deltas.iter().take(10) {
                    let v = d.as_f64().unwrap_or(0.0);
                    out.push_str(&format!("{v:+.1} | "));
                }
            }
            let ld = rd.get("lufs_delta").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let cd = rd
                .get("crest_delta_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            out.push_str(&format!(
                "\n\n**Reference `{rname}`:** Loudness `{ld:+.1} LU`, Crest `{cd:+.1} dB`\n"
            ));
        } else {
            out.push('\n');
        }

        if let Some(bars) = master.get("bars").and_then(|v| v.as_array()) {
            let filtered: Vec<&serde_json::Value> = bars
                .iter()
                .filter(|br| {
                    let bn = br.get("bar").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    bar_window
                        .map(|(lo, hi)| bn >= lo && bn <= hi)
                        .unwrap_or(true)
                })
                .collect();
            if !filtered.is_empty() {
                out.push_str("\n## Bar-by-Bar Master Summary\n");
                out.push_str(
                    "| Bar | LUFS | True Peak | Corr | Mono Loss | 63Hz | 250Hz | 1kHz | 4kHz |\n",
                );
                out.push_str("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
                for br in filtered.iter().take(48) {
                    let bn = br.get("bar").and_then(|v| v.as_u64()).unwrap_or(0);
                    let lufs = br.get("lufs").and_then(|v| v.as_f64()).unwrap_or(-120.0);
                    let tp = br
                        .get("true_peak_db")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(-120.0);
                    let corr = br
                        .get("correlation")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1.0);
                    let mono = br
                        .get("mono_loss_db")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(0.0);
                    let bands = br.get("bands_db").and_then(|v| v.as_array());
                    let band_at = |i: usize| -> f64 {
                        bands
                            .and_then(|a| a.get(i))
                            .and_then(|v| v.as_f64())
                            .unwrap_or(-120.0)
                    };
                    out.push_str(&format!(
                        "| {bn} | {lufs:.1} | {tp:.2} | {corr:+.2} | {mono:.1} | {:.1} | {:.1} | {:.1} | {:.1} |\n",
                        band_at(1),
                        band_at(3),
                        band_at(5),
                        band_at(7)
                    ));
                }
            }
        }
    }

    out.push_str("\n## Automated Findings\n");
    let findings = session
        .get("findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if findings.is_empty() {
        out.push_str("- No technical mixing issues detected.\n");
    } else {
        for f in &findings {
            let sev = f
                .get("severity")
                .and_then(|v| v.as_str())
                .unwrap_or("info")
                .to_uppercase();
            let cat = f
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("mix")
                .to_uppercase();
            let sum = f.get("summary").and_then(|v| v.as_str()).unwrap_or("");
            let sug = f.get("suggestion").and_then(|v| v.as_str()).unwrap_or("");
            out.push_str(&format!("- **[{sev} · {cat}]** {sum} — *{sug}*\n"));
        }
    }
    out
}

fn listen_baseline_path(dir: &Path, name: &str) -> Result<(String, PathBuf), CliError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return Ok(("default".into(), dir.join("baseline.json")));
    }
    if trimmed.len() > 48
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CliError::new(
            "E_USAGE",
            format!(
                "invalid baseline name `{trimmed}` (use 1-48 ASCII letters, digits, `-`, or `_`)"
            ),
        ));
    }
    Ok((
        trimmed.to_owned(),
        dir.join("snapshots").join(format!("{trimmed}.json")),
    ))
}

fn now_epoch_ms_cli() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn round2_cli(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3_cli(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn safe_db_delta_cli(after: f64, before: f64) -> f64 {
    if after <= -119.0 || before <= -119.0 {
        0.0
    } else {
        round2_cli(after - before)
    }
}

fn json_finding_matches(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    let cat_a = a.get("category").and_then(|v| v.as_str()).unwrap_or("");
    let cat_b = b.get("category").and_then(|v| v.as_str()).unwrap_or("");
    if cat_a != cat_b {
        return false;
    }
    let band_a = a.get("band_index").and_then(|v| v.as_u64());
    let band_b = b.get("band_index").and_then(|v| v.as_u64());
    if band_a != band_b {
        return false;
    }
    let norm_buses = |v: &serde_json::Value| -> Vec<String> {
        let mut names: Vec<String> = v
            .get("bus_names")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.as_str().map(|t| t.to_ascii_lowercase()))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    };
    if norm_buses(a) != norm_buses(b) {
        return false;
    }
    let bar_range = |v: &serde_json::Value| -> Option<(u64, u64)> {
        Some((
            v.get("bar_start").and_then(|x| x.as_u64())?,
            v.get("bar_end").and_then(|x| x.as_u64())?,
        ))
    };
    match (bar_range(a), bar_range(b)) {
        (Some((a0, a1)), Some((b0, b1))) => {
            b0 <= a1.saturating_add(2) && b1 >= a0.saturating_sub(2)
        }
        _ => true,
    }
}

fn compute_listen_diff_value(
    baseline: &serde_json::Value,
    current: &serde_json::Value,
    bar_window: Option<(u32, u32)>,
) -> serde_json::Value {
    let base_label = baseline
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("default");
    let base_epoch = baseline
        .get("saved_epoch_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cur_epoch = current
        .get("updated_epoch_ms")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let base_session = baseline.get("session").unwrap_or(baseline);

    let prev_buses = base_session
        .get("buses")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let cur_buses = current
        .get("buses")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut used_prev = vec![false; prev_buses.len()];
    let mut bus_diffs = Vec::new();
    let mut added_buses = Vec::new();

    for cur in &cur_buses {
        let cur_id = cur.get("bus_id").and_then(|v| v.as_str()).unwrap_or("");
        let cur_name = cur
            .get("bus_name")
            .and_then(|v| v.as_str())
            .unwrap_or("Bus");
        let cur_role = cur.get("role").and_then(|v| v.as_str()).unwrap_or("bus");

        let matched_idx = prev_buses
            .iter()
            .enumerate()
            .find(|(idx, prev)| {
                !used_prev[*idx] && prev.get("bus_id").and_then(|v| v.as_str()) == Some(cur_id)
            })
            .or_else(|| {
                prev_buses.iter().enumerate().find(|(idx, prev)| {
                    !used_prev[*idx]
                        && prev.get("role").and_then(|v| v.as_str()) == Some(cur_role)
                        && prev
                            .get("bus_name")
                            .and_then(|v| v.as_str())
                            .is_some_and(|n| n.eq_ignore_ascii_case(cur_name))
                })
            })
            .map(|(idx, _)| idx);

        let Some(prev_idx) = matched_idx else {
            added_buses.push(cur_name.to_owned());
            continue;
        };
        used_prev[prev_idx] = true;
        let prev = &prev_buses[prev_idx];

        let num = |v: &serde_json::Value, key: &str, default: f64| -> f64 {
            v.get(key).and_then(|x| x.as_f64()).unwrap_or(default)
        };
        let bands = |v: &serde_json::Value, key: &str| -> [f64; 10] {
            let mut arr = [-120.0; 10];
            if let Some(xs) = v.get(key).and_then(|x| x.as_array()) {
                for (i, item) in xs.iter().take(10).enumerate() {
                    arr[i] = item.as_f64().unwrap_or(-120.0);
                }
            }
            arr
        };
        let avail = |v: &serde_json::Value| -> [bool; 10] {
            let mut arr = [true; 10];
            if let Some(xs) = v.get("available_bands").and_then(|x| x.as_array()) {
                for (i, item) in xs.iter().take(10).enumerate() {
                    arr[i] = item.as_bool().unwrap_or(true);
                }
            }
            arr
        };

        let before_lufs = num(prev, "integrated_lufs", -120.0);
        let after_lufs = num(cur, "integrated_lufs", -120.0);
        let before_tp = num(prev, "true_peak_db", -120.0);
        let after_tp = num(cur, "true_peak_db", -120.0);
        let before_crest = num(prev, "crest_db", 0.0);
        let after_crest = num(cur, "crest_db", 0.0);
        let before_corr = num(prev, "correlation", 1.0);
        let after_corr = num(cur, "correlation", 1.0);
        let before_mono = num(prev, "mono_loss_db", 0.0);
        let after_mono = num(cur, "mono_loss_db", 0.0);
        let before_bands = bands(prev, "avg_bands_db");
        let after_bands = bands(cur, "avg_bands_db");
        let prev_avail = avail(prev);
        let cur_avail = avail(cur);
        let mut avail_both = [false; 10];
        let mut delta_bands = [0.0; 10];
        for i in 0..10 {
            avail_both[i] = prev_avail[i] && cur_avail[i];
            if avail_both[i] {
                delta_bands[i] = safe_db_delta_cli(after_bands[i], before_bands[i]);
            }
        }

        let mut prev_bars = std::collections::BTreeMap::new();
        if let Some(arr) = prev.get("bars").and_then(|v| v.as_array()) {
            for br in arr {
                if let Some(bn) = br.get("bar").and_then(|v| v.as_u64()) {
                    prev_bars.insert(bn as u32, br);
                }
            }
        }
        let mut bar_diffs = Vec::new();
        if let Some(arr) = cur.get("bars").and_then(|v| v.as_array()) {
            for cur_br in arr {
                let bn = cur_br.get("bar").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                if let Some((lo, hi)) = bar_window {
                    if bn < lo || bn > hi {
                        continue;
                    }
                }
                if let Some(&prev_br) = prev_bars.get(&bn) {
                    let b_lufs = num(prev_br, "lufs", -120.0);
                    let a_lufs = num(cur_br, "lufs", -120.0);
                    let b_tp = num(prev_br, "true_peak_db", -120.0);
                    let a_tp = num(cur_br, "true_peak_db", -120.0);
                    let b_corr = num(prev_br, "correlation", 1.0);
                    let a_corr = num(cur_br, "correlation", 1.0);
                    let b_mono = num(prev_br, "mono_loss_db", 0.0);
                    let a_mono = num(cur_br, "mono_loss_db", 0.0);
                    let b_bands = bands(prev_br, "bands_db");
                    let a_bands = bands(cur_br, "bands_db");
                    let mut d_bands = [0.0; 10];
                    for i in 0..10 {
                        d_bands[i] = safe_db_delta_cli(a_bands[i], b_bands[i]);
                    }
                    bar_diffs.push(serde_json::json!({
                        "bar": bn,
                        "before_lufs": b_lufs,
                        "after_lufs": a_lufs,
                        "delta_lufs": safe_db_delta_cli(a_lufs, b_lufs),
                        "before_true_peak_db": b_tp,
                        "after_true_peak_db": a_tp,
                        "delta_true_peak_db": safe_db_delta_cli(a_tp, b_tp),
                        "before_correlation": b_corr,
                        "after_correlation": a_corr,
                        "delta_correlation": round3_cli(a_corr - b_corr),
                        "before_mono_loss_db": b_mono,
                        "after_mono_loss_db": a_mono,
                        "delta_mono_loss_db": round2_cli(a_mono - b_mono),
                        "delta_bands_db": d_bands,
                    }));
                }
            }
        }

        bus_diffs.push(serde_json::json!({
            "bus_id": cur_id,
            "bus_name": cur_name,
            "role": cur_role,
            "before_lufs": before_lufs,
            "after_lufs": after_lufs,
            "delta_lufs": safe_db_delta_cli(after_lufs, before_lufs),
            "before_true_peak_db": before_tp,
            "after_true_peak_db": after_tp,
            "delta_true_peak_db": safe_db_delta_cli(after_tp, before_tp),
            "before_crest_db": before_crest,
            "after_crest_db": after_crest,
            "delta_crest_db": round2_cli(after_crest - before_crest),
            "before_correlation": before_corr,
            "after_correlation": after_corr,
            "delta_correlation": round3_cli(after_corr - before_corr),
            "before_mono_loss_db": before_mono,
            "after_mono_loss_db": after_mono,
            "delta_mono_loss_db": round2_cli(after_mono - before_mono),
            "before_bands_db": before_bands,
            "after_bands_db": after_bands,
            "delta_bands_db": delta_bands,
            "available_bands": avail_both,
            "bars": bar_diffs,
        }));
    }

    let mut removed_buses = Vec::new();
    for (idx, prev) in prev_buses.iter().enumerate() {
        if !used_prev[idx] {
            removed_buses.push(
                prev.get("bus_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Bus")
                    .to_owned(),
            );
        }
    }

    let prev_findings = base_session
        .get("findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let cur_findings = current
        .get("findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut matched_prev = vec![false; prev_findings.len()];
    let mut persistent_findings = Vec::new();
    let mut new_findings = Vec::new();
    for cur_f in &cur_findings {
        if let Some((idx, _)) = prev_findings
            .iter()
            .enumerate()
            .find(|(idx, prev_f)| !matched_prev[*idx] && json_finding_matches(prev_f, cur_f))
        {
            matched_prev[idx] = true;
            persistent_findings.push(cur_f.clone());
        } else {
            new_findings.push(cur_f.clone());
        }
    }
    let mut resolved_findings = Vec::new();
    for (idx, prev_f) in prev_findings.iter().enumerate() {
        if !matched_prev[idx] {
            resolved_findings.push(prev_f.clone());
        }
    }

    serde_json::json!({
        "schema": "maac.listen-diff/1",
        "baseline_label": base_label,
        "baseline_epoch_ms": base_epoch,
        "current_epoch_ms": cur_epoch,
        "buses": bus_diffs,
        "added_buses": added_buses,
        "removed_buses": removed_buses,
        "resolved_findings": resolved_findings,
        "persistent_findings": persistent_findings,
        "new_findings": new_findings,
    })
}

fn format_listen_diff_human(diff: &serde_json::Value) -> String {
    let label = diff
        .get("baseline_label")
        .and_then(|v| v.as_str())
        .unwrap_or("default");
    let mut out = format!("# MaaC Listen — Mix Diff (Baseline: `{label}`)\n\n");

    let buses = diff
        .get("buses")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if buses.is_empty() {
        out.push_str("No overlapping buses found between baseline and current session.\n");
    } else {
        out.push_str("## Bus Deltas (Before -> After)\n");
        out.push_str("| Bus | Role | Int LUFS (Δ) | True Peak (Δ) | Crest (Δ) | Corr (Δ) | Mono Loss (Δ) |\n");
        out.push_str("| --- | --- | ---: | ---: | ---: | ---: | ---: |\n");
        for b in &buses {
            let name = b.get("bus_name").and_then(|v| v.as_str()).unwrap_or("Bus");
            let role = b
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("bus")
                .to_uppercase();
            let a_lufs = b
                .get("after_lufs")
                .and_then(|v| v.as_f64())
                .unwrap_or(-120.0);
            let d_lufs = b.get("delta_lufs").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let a_tp = b
                .get("after_true_peak_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(-120.0);
            let d_tp = b
                .get("delta_true_peak_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let a_crest = b
                .get("after_crest_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let d_crest = b
                .get("delta_crest_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let a_corr = b
                .get("after_correlation")
                .and_then(|v| v.as_f64())
                .unwrap_or(1.0);
            let d_corr = b
                .get("delta_correlation")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let a_mono = b
                .get("after_mono_loss_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let d_mono = b
                .get("delta_mono_loss_db")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            out.push_str(&format!(
                "| {name} | {role} | {a_lufs:.1} ({d_lufs:+.1} LU) | {a_tp:.2} ({d_tp:+.2} dB) | {a_crest:.1} ({d_crest:+.1} dB) | {a_corr:+.2} ({d_corr:+.2}) | {a_mono:.1} ({d_mono:+.1} dB) |\n"
            ));
        }

        if let Some(master) = buses
            .iter()
            .find(|b| b.get("role").and_then(|v| v.as_str()) == Some("master"))
            .or_else(|| buses.first())
        {
            let mname = master
                .get("bus_name")
                .and_then(|v| v.as_str())
                .unwrap_or("Master");
            let labels = [
                "31.5", "63", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
            ];
            out.push_str(&format!("\n## 10-Octave Spectrum Delta ({mname})\n"));
            out.push_str("| Band (Hz) | ");
            for l in labels {
                out.push_str(&format!("{l} | "));
            }
            out.push_str("\n| --- | ");
            for _ in labels {
                out.push_str("---: | ");
            }
            if let (Some(before), Some(after), Some(delta)) = (
                master.get("before_bands_db").and_then(|v| v.as_array()),
                master.get("after_bands_db").and_then(|v| v.as_array()),
                master.get("delta_bands_db").and_then(|v| v.as_array()),
            ) {
                out.push_str("\n| Before dBFS | ");
                for v in before.iter().take(10) {
                    let x = v.as_f64().unwrap_or(-120.0);
                    if x > -119.0 {
                        out.push_str(&format!("{x:.1} | "));
                    } else {
                        out.push_str("- | ");
                    }
                }
                out.push_str("\n| After dBFS | ");
                for v in after.iter().take(10) {
                    let x = v.as_f64().unwrap_or(-120.0);
                    if x > -119.0 {
                        out.push_str(&format!("{x:.1} | "));
                    } else {
                        out.push_str("- | ");
                    }
                }
                out.push_str("\n| Delta dB | ");
                for i in 0..10 {
                    let b = before.get(i).and_then(|v| v.as_f64()).unwrap_or(-120.0);
                    let a = after.get(i).and_then(|v| v.as_f64()).unwrap_or(-120.0);
                    let d = delta.get(i).and_then(|v| v.as_f64()).unwrap_or(0.0);
                    if b > -119.0 && a > -119.0 {
                        out.push_str(&format!("{d:+.1} | "));
                    } else {
                        out.push_str("- | ");
                    }
                }
            }
            out.push('\n');

            if let Some(bars) = master.get("bars").and_then(|v| v.as_array()) {
                if !bars.is_empty() {
                    out.push_str("\n## Bar-by-Bar Delta\n");
                    out.push_str(
                        "| Bar | Δ LUFS | Δ True Peak | Δ Corr | Δ Mono | Δ 63Hz | Δ 250Hz | Δ 1kHz | Δ 4kHz |\n",
                    );
                    out.push_str(
                        "| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
                    );
                    for br in bars.iter().take(48) {
                        let bn = br.get("bar").and_then(|v| v.as_u64()).unwrap_or(0);
                        let dl = br.get("delta_lufs").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let dtp = br
                            .get("delta_true_peak_db")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        let dc = br
                            .get("delta_correlation")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        let dm = br
                            .get("delta_mono_loss_db")
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        let dbands = br.get("delta_bands_db").and_then(|v| v.as_array());
                        let at = |i: usize| -> f64 {
                            dbands
                                .and_then(|a| a.get(i))
                                .and_then(|v| v.as_f64())
                                .unwrap_or(0.0)
                        };
                        out.push_str(&format!(
                            "| {bn} | {dl:+.1} | {dtp:+.2} | {dc:+.2} | {dm:+.1} | {:+.1} | {:+.1} | {:+.1} | {:+.1} |\n",
                            at(1),
                            at(3),
                            at(5),
                            at(7)
                        ));
                    }
                }
            }
        }
    }

    let resolved = diff
        .get("resolved_findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let new_f = diff
        .get("new_findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let persist = diff
        .get("persistent_findings")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    out.push_str(&format!(
        "\n## Findings Diff (Resolved: {}, New: {}, Persistent: {})\n",
        resolved.len(),
        new_f.len(),
        persist.len()
    ));
    if !resolved.is_empty() {
        out.push_str("### Resolved\n");
        for f in &resolved {
            let cat = f
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("mix")
                .to_uppercase();
            let sum = f.get("summary").and_then(|v| v.as_str()).unwrap_or("");
            out.push_str(&format!("- **[RESOLVED · {cat}]** {sum}\n"));
        }
    }
    if !new_f.is_empty() {
        out.push_str("### New\n");
        for f in &new_f {
            let sev = f
                .get("severity")
                .and_then(|v| v.as_str())
                .unwrap_or("info")
                .to_uppercase();
            let cat = f
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("mix")
                .to_uppercase();
            let sum = f.get("summary").and_then(|v| v.as_str()).unwrap_or("");
            let sug = f.get("suggestion").and_then(|v| v.as_str()).unwrap_or("");
            out.push_str(&format!("- **[NEW · {sev} · {cat}]** {sum} — *{sug}*\n"));
        }
    }
    if !persist.is_empty() {
        out.push_str("### Persistent\n");
        for f in &persist {
            let sev = f
                .get("severity")
                .and_then(|v| v.as_str())
                .unwrap_or("info")
                .to_uppercase();
            let cat = f
                .get("category")
                .and_then(|v| v.as_str())
                .unwrap_or("mix")
                .to_uppercase();
            let sum = f.get("summary").and_then(|v| v.as_str()).unwrap_or("");
            let sug = f.get("suggestion").and_then(|v| v.as_str()).unwrap_or("");
            out.push_str(&format!("- **[{sev} · {cat}]** {sum} — *{sug}*\n"));
        }
    }
    if resolved.is_empty() && new_f.is_empty() && persist.is_empty() {
        out.push_str("- No technical mixing issues in either baseline or current mix.\n");
    }
    out
}

fn emit_listen_error(err: &CliError, json: bool) -> i32 {
    if json {
        println!(
            "{}",
            serde_json::to_string(err).expect("CLI error is serializable")
        );
    } else {
        eprintln!("{err}");
    }
    1
}

fn run_listen_cli(
    session_dir: Option<&Path>,
    bars: Option<&str>,
    save_baseline: Option<&str>,
    diff_baseline: Option<&str>,
    clear_baseline: Option<&str>,
    json: bool,
) -> i32 {
    let dir = resolve_listen_dir(session_dir);
    let bar_window = match parse_bar_window(bars) {
        Ok(w) => w,
        Err(err) => return emit_listen_error(&err, json),
    };

    if let Some(name) = clear_baseline {
        let (label, path) = match listen_baseline_path(&dir, name) {
            Ok(v) => v,
            Err(err) => return emit_listen_error(&err, json),
        };
        let existed = path.is_file();
        if existed {
            if let Err(e) = fs::remove_file(&path) {
                return emit_listen_error(
                    &CliError::new("E_IO", format!("failed to remove {}: {e}", path.display())),
                    json,
                );
            }
        }
        if json {
            let payload = serde_json::json!({
                "ok": true,
                "command": "listen",
                "action": "clear_baseline",
                "baseline_label": label,
                "path": path.display().to_string(),
                "removed": existed,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("listen JSON is serializable")
            );
        } else if existed {
            println!(
                "Cleared MaaC Listen baseline `{label}` ({}).",
                path.display()
            );
        } else {
            println!(
                "No MaaC Listen baseline `{label}` found at {}.",
                path.display()
            );
        }
        return 0;
    }

    let session = match read_listen_session_value(&dir) {
        Ok(s) => s,
        Err(err) => return emit_listen_error(&err, json),
    };

    if let Some(name) = save_baseline {
        let (label, path) = match listen_baseline_path(&dir, name) {
            Ok(v) => v,
            Err(err) => return emit_listen_error(&err, json),
        };
        if let Some(parent) = path.parent() {
            if let Err(e) = fs::create_dir_all(parent) {
                return emit_listen_error(
                    &CliError::new(
                        "E_IO",
                        format!("failed to create {}: {e}", parent.display()),
                    ),
                    json,
                );
            }
        }
        let saved_epoch_ms = now_epoch_ms_cli();
        let baseline = serde_json::json!({
            "schema": "maac.listen-baseline/1",
            "label": label,
            "saved_epoch_ms": saved_epoch_ms,
            "session": session,
        });
        let bytes = serde_json::to_vec_pretty(&baseline).expect("baseline JSON is serializable");
        if let Err(err) = export::atomic_write(&path, &bytes, true).map_err(CliError::from_export) {
            return emit_listen_error(&err, json);
        }
        let bus_count = baseline
            .pointer("/session/buses")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let finding_count = baseline
            .pointer("/session/findings")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if json {
            let payload = serde_json::json!({
                "ok": true,
                "command": "listen",
                "action": "save_baseline",
                "session_dir": dir.display().to_string(),
                "baseline_label": label,
                "path": path.display().to_string(),
                "saved_epoch_ms": saved_epoch_ms,
                "bus_count": bus_count,
                "finding_count": finding_count,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("listen JSON is serializable")
            );
        } else {
            println!(
                "Saved MaaC Listen baseline `{label}` ({bus_count} bus(es), {finding_count} finding(s)) -> {}",
                path.display()
            );
        }
        return 0;
    }

    if let Some(name) = diff_baseline {
        let (label, path) = match listen_baseline_path(&dir, name) {
            Ok(v) => v,
            Err(err) => return emit_listen_error(&err, json),
        };
        if !path.is_file() {
            return emit_listen_error(
                &CliError::new(
                    "E_LISTEN_NO_BASELINE",
                    format!(
                        "no saved baseline `{label}` at {} (run `maac listen --save-baseline` or click SNAP A in `MaaC Listen` first)",
                        path.display()
                    ),
                ),
                json,
            );
        }
        let raw = match fs::read_to_string(&path) {
            Ok(r) => r,
            Err(e) => {
                return emit_listen_error(
                    &CliError::new("E_IO", format!("failed to read {}: {e}", path.display())),
                    json,
                );
            }
        };
        let baseline: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                return emit_listen_error(
                    &CliError::new(
                        "E_LISTEN_INVALID",
                        format!("invalid baseline JSON in {}: {e}", path.display()),
                    ),
                    json,
                );
            }
        };
        let diff = compute_listen_diff_value(&baseline, &session, bar_window);
        if json {
            let payload = serde_json::json!({
                "ok": true,
                "command": "listen",
                "action": "diff",
                "session_dir": dir.display().to_string(),
                "baseline_label": label,
                "diff": diff,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).expect("listen diff JSON is serializable")
            );
        } else {
            print!("{}", format_listen_diff_human(&diff));
        }
        return 0;
    }

    if json {
        let payload = serde_json::json!({
            "ok": true,
            "command": "listen",
            "session_dir": dir.display().to_string(),
            "session": session,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).expect("listen JSON is serializable")
        );
    } else {
        print!("{}", format_listen_human(&session, bar_window));
    }
    0
}

#[cfg(test)]
mod export_error_display_tests {
    use super::*;

    #[test]
    fn an_existing_output_names_the_code_and_the_path_once() {
        let error = CliError::from_export(ExportError::OutputExists {
            path: "hello.wav".into(),
        });
        assert_eq!(
            error.to_string(),
            "E_OUTPUT_EXISTS: destination already exists at hello.wav"
        );
    }

    #[test]
    fn other_export_errors_name_the_code_once() {
        let error = CliError::from_export(ExportError::InvalidFormat("bad".into()));
        assert_eq!(error.to_string(), "E_FORMAT: bad");
        let error = CliError::from_export(ExportError::Io {
            message: "disk full".into(),
        });
        assert_eq!(error.to_string(), "E_IO: disk full");
    }

    #[test]
    fn render_errors_name_the_code_once() {
        let render = |error| CliError::from_export(ExportError::Render(error)).to_string();
        assert_eq!(
            render(RenderError::Nonfinite(
                "matrix produced a nonfinite product".into()
            )),
            "E_NONFINITE: matrix produced a nonfinite product"
        );
        assert_eq!(
            render(RenderError::RenderState("bad state".into())),
            "E_RENDER_STATE: bad state"
        );
        assert_eq!(
            render(RenderError::Callback("stopped".into())),
            "E_RENDER_CALLBACK: stopped"
        );
        assert_eq!(
            render(RenderError::VoiceLimit {
                node: "piano".into(),
                address: "n1".into(),
            }),
            "E_VOICE_LIMIT: at piano: voice capacity exceeded for n1"
        );
    }

    #[test]
    fn listen_cli_parses_bars_and_formats_session_report() {
        assert_eq!(parse_bar_window(Some("5-12")).unwrap(), Some((5, 12)));
        assert_eq!(parse_bar_window(Some("8")).unwrap(), Some((8, 8)));
        assert!(parse_bar_window(Some("12-5")).is_err());

        let dir = std::env::temp_dir().join("maac_cli_listen_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sample = serde_json::json!({
            "schema": "maac.listen-session/1",
            "updated_epoch_ms": 1733600000000u64,
            "buses": [{
                "bus_id": "master",
                "bus_name": "Master",
                "role": "master",
                "host_bpm": 124.0,
                "sample_rate": 48000,
                "seconds_measured": 8.0,
                "integrated_lufs": -13.4,
                "short_term_lufs": -12.8,
                "true_peak_db": -1.2,
                "crest_db": 9.5,
                "correlation": 0.85,
                "mono_loss_db": -0.4,
                "avg_bands_db": [-32.0, -21.0, -18.0, -17.5, -19.0, -20.0, -21.5, -23.0, -26.0, -34.0],
                "bars": [{
                    "bar": 5,
                    "lufs": -12.9,
                    "true_peak_db": -1.2,
                    "correlation": 0.86,
                    "mono_loss_db": -0.3,
                    "bands_db": [-32.0, -20.0, -18.0, -17.0, -19.0, -20.0, -21.0, -22.5, -26.0, -34.0]
                }]
            }],
            "findings": [{
                "severity": "warning",
                "category": "masking",
                "summary": "Kick & Bass clash at 63 Hz",
                "suggestion": "Carve 3 dB at 63 Hz"
            }]
        });
        fs::write(
            dir.join("mix-session.json"),
            serde_json::to_string(&sample).unwrap(),
        )
        .unwrap();

        let val = read_listen_session_value(&dir).unwrap();
        let md = format_listen_human(&val, Some((5, 8)));
        assert!(md.contains("Master"));
        assert!(md.contains("Kick & Bass clash at 63 Hz"));
        assert!(md.contains("| 5 | -12.9 |"));
        assert_eq!(
            run_from_args([
                "maac",
                "--json",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--bars",
                "5-8",
            ]),
            0
        );

        // Save default and named baseline snapshots.
        assert_eq!(
            run_from_args([
                "maac",
                "--json",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--save-baseline",
            ]),
            0
        );
        assert!(dir.join("baseline.json").is_file());
        assert_eq!(
            run_from_args([
                "maac",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--save-baseline",
                "pre-eq",
            ]),
            0
        );
        assert!(dir.join("snapshots/pre-eq.json").is_file());

        // Reject traversal baseline names cleanly.
        assert_eq!(
            run_from_args([
                "maac",
                "--json",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--save-baseline",
                "../escape",
            ]),
            1
        );

        // Mutate live mix session: Kick & Bass clash resolved, loudness lowered by 1.5 LU, new mono finding.
        let updated = serde_json::json!({
            "schema": "maac.listen-session/1",
            "updated_epoch_ms": 1733600050000u64,
            "buses": [{
                "bus_id": "master",
                "bus_name": "Master",
                "role": "master",
                "host_bpm": 124.0,
                "sample_rate": 48000,
                "seconds_measured": 8.0,
                "integrated_lufs": -14.9,
                "short_term_lufs": -14.2,
                "true_peak_db": -2.0,
                "crest_db": 10.7,
                "correlation": 0.90,
                "mono_loss_db": -0.2,
                "avg_bands_db": [-33.0, -24.0, -18.5, -17.5, -19.0, -20.0, -21.5, -23.0, -26.0, -34.0],
                "bars": [{
                    "bar": 5,
                    "lufs": -14.4,
                    "true_peak_db": -2.0,
                    "correlation": 0.90,
                    "mono_loss_db": -0.2,
                    "bands_db": [-33.0, -23.5, -18.5, -17.0, -19.0, -20.0, -21.0, -22.5, -26.0, -34.0]
                }]
            }],
            "findings": [{
                "severity": "warning",
                "category": "mono",
                "bus_names": ["Pad"],
                "summary": "Pad mono cancellation",
                "suggestion": "Narrow stereo width on Pad"
            }]
        });
        fs::write(
            dir.join("mix-session.json"),
            serde_json::to_string(&updated).unwrap(),
        )
        .unwrap();

        let base_val: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("baseline.json")).unwrap()).unwrap();
        let diff_val = compute_listen_diff_value(&base_val, &updated, Some((5, 8)));
        assert_eq!(
            diff_val
                .get("resolved_findings")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1)
        );
        assert_eq!(
            diff_val
                .get("new_findings")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(1)
        );
        let diff_md = format_listen_diff_human(&diff_val);
        assert!(diff_md.contains("Mix Diff (Baseline: `default`)"));
        assert!(diff_md.contains("RESOLVED · MASKING"));
        assert!(diff_md.contains("NEW · WARNING · MONO"));
        assert!(diff_md.contains("| 5 | -1.5 |"));

        assert_eq!(
            run_from_args([
                "maac",
                "--json",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--diff",
                "pre-eq",
                "--bars",
                "5-8",
            ]),
            0
        );
        assert_eq!(
            run_from_args([
                "maac",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--clear-baseline",
            ]),
            0
        );
        assert!(!dir.join("baseline.json").is_file());
        // Diffing against a cleared baseline fails cleanly with non-zero status.
        assert_eq!(
            run_from_args([
                "maac",
                "--json",
                "listen",
                "--session-dir",
                dir.to_str().unwrap(),
                "--diff",
            ]),
            1
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_midi_cli_supports_source_plan_filter_split_and_force_guards() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let hello = root.join("examples/hello.maac");
        let tmp = tempfile::tempdir().expect("tempdir");

        let single_out = tmp.path().join("hello.mid");
        let cmd = Command::ExportMidi {
            input: Some(hello.clone()),
            output: single_out.clone(),
            split_tracks: false,
            tracks: Vec::new(),
            no_expression: false,
            articulation_map: None,
            articulations: Vec::new(),
            plan: false,
            force: false,
            project_root: None,
            profile: ProfileArg::Default,
        };
        let res = execute_artifact(&cmd).expect("export hello.mid");
        assert!(res.base().ok);
        assert_eq!(res.base().command, "export-midi");
        assert_eq!(res.base().format.as_deref(), Some("smf1"));
        assert!(single_out.is_file());
        let bytes = fs::read(&single_out).unwrap();
        assert!(bytes.starts_with(b"MThd"));
        let human = format_human_artifact(&res);
        assert!(human.contains("export-midi"));
        assert!(human.contains("piano"));
        assert!(human.contains("drums"));

        // Overwriting without --force must fail with E_OUTPUT_EXISTS.
        let dup_err = execute_artifact(&cmd).unwrap_err();
        assert_eq!(dup_err.code, "E_OUTPUT_EXISTS");

        // Compile to plan JSON, then export via `--plan --track piano --no-expression --force`.
        let plan_path = tmp.path().join("hello.plan.json");
        let compile_cmd = Command::Compile {
            input: Some(hello.clone()),
            output: plan_path.clone(),
            force: true,
            project_root: None,
            profile: ProfileArg::Default,
        };
        execute_artifact(&compile_cmd).expect("compile hello plan");
        let plan_export = Command::ExportMidi {
            input: Some(plan_path),
            output: single_out.clone(),
            split_tracks: false,
            tracks: vec!["piano".into()],
            no_expression: true,
            articulation_map: None,
            articulations: Vec::new(),
            plan: true,
            force: true,
            project_root: None,
            profile: ProfileArg::Default,
        };
        let plan_res = execute_artifact(&plan_export).expect("export from plan");
        let midi_meta = plan_res.midi_export.as_ref().unwrap();
        assert_eq!(midi_meta.track_count, 1);
        assert_eq!(midi_meta.control_count, 0);
        assert!(!midi_meta.include_expression);

        // Split tracks into output directory.
        let split_dir = tmp.path().join("stems");
        let split_cmd = Command::ExportMidi {
            input: Some(hello),
            output: split_dir.clone(),
            split_tracks: true,
            tracks: Vec::new(),
            no_expression: false,
            articulation_map: None,
            articulations: Vec::new(),
            plan: false,
            force: false,
            project_root: None,
            profile: ProfileArg::Default,
        };
        let split_res = execute_artifact(&split_cmd).expect("split export");
        let split_meta = split_res.midi_export.as_ref().unwrap();
        assert_eq!(split_meta.files.len(), 2);
        for f in &split_meta.files {
            assert!(Path::new(&f.path).is_file());
        }
        // Re-running split without --force refuses cleanly.
        assert_eq!(
            execute_artifact(&split_cmd).unwrap_err().code,
            "E_OUTPUT_EXISTS"
        );

        // End-to-end CLI entrypoint with --json flag and --articulation preset.
        let json_out = tmp.path().join("hello_cli.mid");
        assert_eq!(
            run_from_args([
                "maac",
                "--json",
                "export-midi",
                root.join("examples/hello.maac").to_str().unwrap(),
                "-o",
                json_out.to_str().unwrap(),
                "--articulation",
                "piano=bbcso_strings:pizzicato",
                "--force",
            ]),
            0
        );
        assert!(json_out.is_file());
        let ks_bytes = fs::read(&json_out).unwrap();
        assert!(
            ks_bytes.windows(3).any(|w| w == [0x90, 2, 64]),
            "expected BBCSO pizzicato keyswitch (MIDI 2) in exported SMF"
        );

        // Unknown articulation map fails cleanly with E_USAGE.
        let bad_cmd = Command::ExportMidi {
            input: Some(root.join("examples/hello.maac")),
            output: json_out,
            split_tracks: false,
            tracks: Vec::new(),
            no_expression: false,
            articulation_map: None,
            articulations: vec!["piano=no_such_map".into()],
            plan: false,
            force: true,
            project_root: None,
            profile: ProfileArg::Default,
        };
        let bad_err = execute_artifact(&bad_cmd).unwrap_err();
        assert_eq!(bad_err.code, "E_USAGE");
        assert!(bad_err.message.contains("bbcso_strings"));
    }

    #[test]
    fn format_kit_includes_control_units_and_rates() {
        let catalog = crate::stdlib::catalog_for("std/studio/1.2.0").expect("studio 1.2.0");
        let drums = catalog
            .kits
            .iter()
            .find(|k| k.name == "drums")
            .expect("drums kit");
        let text = format_kit(drums);
        assert!(
            text.contains("\"snare\": snare, port :snare, gate 1/10 s"),
            "unexpected kit piece line:\n{text}"
        );
        assert!(
            text.contains("hat_brightness: default 14000 hertz; range (0, 24000); rate sample"),
            "unexpected kit text:\n{text}"
        );
    }

    #[test]
    fn calibrate_cli_measures_custom_instruments() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let lantern = root.join("examples/lantern/lantern.maac");
        let cmd = Command::Calibrate {
            input: Some(lantern),
            instruments: Vec::new(),
            target_lufs: -20.0,
            velocity: 0.7,
            pitch: "C4".into(),
            project_root: None,
            profile: ProfileArg::Song,
        };
        let res = execute_artifact(&cmd).expect("calibrate lantern custom guitar");
        let cal = res.calibration.as_ref().expect("calibration report");
        assert!(!cal.instruments.is_empty());
        assert!(cal.instruments[0].measured_lufs.is_some());
        let human = format_human_artifact(&res);
        assert!(human.contains("calibrate"));
        assert!(human.contains("LUFS"));
    }
}
