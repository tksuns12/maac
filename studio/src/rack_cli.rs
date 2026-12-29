//! Headless CLI (`maac-rack`) for scanning, inspecting, probing, and offline
//! hybrid-rendering AUv2 / CLAP / VST3 plugins alongside MaaC scores.
//!
//! Shares `studio/src/plugins/` and `<song>.maac-rack.json` with MaaC Studio GUI
//! while keeping core `maac` pure Rust and zero-GUI.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Condvar, Mutex};
use std::time::{Instant, SystemTime};

use clap::{Parser, Subcommand, ValueEnum};
use hound::{SampleFormat, WavSpec, WavWriter};
use maac::analyze::{
    analyze_artifact_with_node_replacements, analyze_artifact_with_pcm_and_node_replacements,
    infer_lead_ports, meter_of, resolve_lead_stem_port, resolve_window_frames, AnalysisReport,
    AnalyzeOptions, SectionMode, Window,
};
use maac::articulation::{
    find_articulation_map, resolve_articulation_switches, sidecar_articulation_path,
    ArticulationMap, ArticulationMapFile, ArticulationNoteInput, ArticulationTrigger,
    SourceLabelIndex, TrackArticulationBinding,
};
use maac::bundle_fs::load_bundle;
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::dsp::{DspEngine, HostBlockContext, HostNoteEvent, RenderSpan};
use maac::music::{TempoPoint as ExactTempoPoint, TempoShape};
use maac::plan::{
    EventKind, ExpressionClock, GainExpression, Interpolation, NoteJoin, PitchExpression,
    PlanLimits, PortRef, PressureExpression, TimbreExpression,
};
use maac::production_analysis::Analyzer;
use maac::stem_cache::{
    default_cache_dir, resolve_cli_cache_config, with_active_cache, StemCacheStats,
    DEFAULT_MAX_CACHE_BYTES,
};
use maac::tempo::RampTempoMap;
use maac::{PlanArtifact, Rational, WindowedEvent};
use num_traits::{ToPrimitive, Zero};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::plugins::rack_file::{
    extract_vst3_component_state, load_rack_file, load_rack_file_from_path, RackFile,
    RackParamAutomation, RackParamShape, RackSlotRecord,
};
use crate::plugins::{
    apply_named_params, instantiate_plugin, resolve_slot_state_bytes, scan_installed_plugins_for,
    warmup_plugin, HostMidiCc, HostMidiPitchBend, HostRack, PluginDescriptor, PluginFormat,
    PluginInstance, PluginKind, SlotTarget,
};

const BLOCK_FRAMES: usize = 512;
const DEFAULT_PITCH_BEND_RANGE_SEMITONES: f64 = 2.0;
const PITCH_BEND_STEP_SECONDS: f64 = 0.004;
const CC_EXPR_STEP_SECONDS: f64 = 0.010;
const RACK_STEM_MAGIC: &[u8; 8] = b"RACKSTM1";
const RACK_STEM_TRAILER: &[u8; 8] = b"RACKEND1";
const RACK_STEM_BLOCK_FRAMES: usize = 4096;
const RACK_STEM_EXT: &str = "rack-stem";
const DEFAULT_WARMUP_MS: u64 = 1500;

/// Serializes external plugin instantiation & state loading across worker threads
/// so AUv2/VST3/CLAP bundles never race on ObjC/Cocoa/JUCE static initialization,
/// while heavy offline DSP rendering executes lock-free in parallel across distinct
/// `plugin_id` groups.
static PLUGIN_INIT_LOCK: Mutex<()> = Mutex::new(());
static RACK_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn resolve_worker_jobs(requested: usize) -> usize {
    if requested > 0 {
        return requested;
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 4)
}

/// Counting semaphore bounding the number of external plugins actively rendering
/// concurrently across worker threads.
struct RenderSemaphore {
    available: Mutex<usize>,
    cvar: Condvar,
}

struct RenderPermit<'a>(&'a RenderSemaphore);

impl RenderSemaphore {
    fn new(limit: usize) -> Self {
        Self {
            available: Mutex::new(limit.max(1)),
            cvar: Condvar::new(),
        }
    }

    fn acquire(&self) -> RenderPermit<'_> {
        let mut avail = self.available.lock().unwrap_or_else(|e| e.into_inner());
        while *avail == 0 {
            avail = self.cvar.wait(avail).unwrap_or_else(|e| e.into_inner());
        }
        *avail -= 1;
        RenderPermit(self)
    }
}

impl Drop for RenderPermit<'_> {
    fn drop(&mut self) {
        let mut avail = self.0.available.lock().unwrap_or_else(|e| e.into_inner());
        *avail += 1;
        self.0.cvar.notify_one();
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "maac-rack",
    version,
    about = "Headless AUv2 / CLAP / VST3 plugin rack CLI for MaaC scores"
)]
pub struct RackCli {
    /// Emit structured JSON on stdout.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: RackCommand,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum FormatFilter {
    Au,
    Clap,
    Vst3,
}

impl From<FormatFilter> for PluginFormat {
    fn from(value: FormatFilter) -> Self {
        match value {
            FormatFilter::Au => Self::Au,
            FormatFilter::Clap => Self::Clap,
            FormatFilter::Vst3 => Self::Vst3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum KindFilter {
    Inst,
    Fx,
}

impl From<KindFilter> for PluginKind {
    fn from(value: KindFilter) -> Self {
        match value {
            KindFilter::Inst => Self::Instrument,
            KindFilter::Fx => Self::Effect,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum ProfileArg {
    Default,
    Song,
}

impl ProfileArg {
    fn limits(self) -> PlanLimits {
        match self {
            Self::Default => PlanLimits::default(),
            Self::Song => PlanLimits::song(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum OutFormatArg {
    Float32,
    Pcm16,
    Pcm24,
    Ogg,
}

#[derive(Subcommand, Debug)]
pub enum RackCommand {
    /// Scan installed AUv2, CLAP, and VST3 plugins on this machine.
    Scan {
        /// Filter by plugin kind (`inst` or `fx`).
        #[arg(long, value_enum)]
        kind: Option<KindFilter>,
        /// Filter by plugin format (`au`, `clap`, or `vst3`).
        #[arg(long, value_enum)]
        format: Option<FormatFilter>,
        /// Case-insensitive substring filter on plugin name, vendor, or ID.
        #[arg(long)]
        filter: Option<String>,
    },
    /// Inspect all exposed parameters of an installed plugin.
    Params {
        /// Plugin ID (e.g. `au:...`, `clap:...`, `vst3:...`) or unique name substring.
        plugin: String,
        /// Optional format disambiguator (`au`, `clap`, `vst3`).
        #[arg(long, value_enum)]
        format: Option<FormatFilter>,
        /// Optional `.aupreset`, `.vstpreset`, or raw state file to load before reading values.
        #[arg(long)]
        state_file: Option<PathBuf>,
        /// Case-insensitive substring filter on parameter name.
        #[arg(long)]
        filter: Option<String>,
    },
    /// Render one test note through a plugin and verify audible output / peak dBFS.
    Probe {
        /// Plugin ID or unique name substring.
        plugin: String,
        /// Optional format disambiguator (`au`, `clap`, `vst3`).
        #[arg(long, value_enum)]
        format: Option<FormatFilter>,
        /// Optional `.aupreset`, `.vstpreset`, or raw state file.
        #[arg(long)]
        state_file: Option<PathBuf>,
        /// Named parameter override (`Name=Value`), repeatable.
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Pitch name (`C4`, `A3`) or MIDI note number (`0..=127`).
        #[arg(long, default_value = "C4")]
        note: String,
        /// Normalized velocity (`0.0..=1.0`).
        #[arg(long, default_value_t = 0.85)]
        velocity: f32,
        /// Note hold duration in seconds.
        #[arg(long, default_value_t = 1.5)]
        dur: f64,
        /// Release tail duration in seconds.
        #[arg(long, default_value_t = 1.0)]
        tail: f64,
        /// MIDI CC1 (Modulation / Dynamics, `0..=127`) sent before note-on.
        #[arg(long)]
        cc1: Option<u8>,
        /// MIDI CC11 (Expression, `0..=127`) sent before note-on.
        #[arg(long)]
        cc11: Option<u8>,
        /// Optional momentary keyswitch note (`C-1`, `0..=127`) sent before the test note.
        #[arg(long)]
        keyswitch: Option<String>,
        /// Async sample preload warmup duration in milliseconds.
        #[arg(long, default_value_t = DEFAULT_WARMUP_MS)]
        warmup_ms: u64,
        /// Sample rate in Hz.
        #[arg(long, default_value_t = 48_000)]
        rate: u32,
        /// Optional output WAV file path.
        #[arg(short = 'o', long)]
        output: Option<PathBuf>,
        /// Overwrite existing output file.
        #[arg(long)]
        force: bool,
    },
    /// Instantiate a plugin, apply state/params, and dump its raw state to a file.
    SaveState {
        /// Plugin ID or unique name substring.
        plugin: String,
        /// Optional format disambiguator (`au`, `clap`, `vst3`).
        #[arg(long, value_enum)]
        format: Option<FormatFilter>,
        /// Optional base state file to load before applying `--param` overrides.
        #[arg(long)]
        state_file: Option<PathBuf>,
        /// Named parameter override (`Name=Value`), repeatable.
        #[arg(long = "param", value_name = "NAME=VALUE")]
        params: Vec<String>,
        /// Warmup duration in milliseconds before saving state.
        #[arg(long, default_value_t = 500)]
        warmup_ms: u64,
        /// Output state file path.
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Overwrite existing output file.
        #[arg(long)]
        force: bool,
    },
    /// Offline hybrid render of a `.maac` score with external AU/CLAP/VST3 plugins.
    Render {
        /// Source `.maac` file (defaults to `main.maac` in cwd).
        input: Option<PathBuf>,
        /// Explicit rack JSON path (defaults to `<input>.maac-rack.json`).
        #[arg(long)]
        rack: Option<PathBuf>,
        /// Root directory used to resolve project-relative imports and assets.
        #[arg(long)]
        project_root: Option<PathBuf>,
        /// Output audio path (`.wav` or `.ogg`).
        #[arg(short = 'o', long)]
        output: PathBuf,
        /// Output encoding (`float32`, `pcm16`, `pcm24`, or `ogg`; inferred from extension if omitted).
        #[arg(long, value_enum)]
        format: Option<OutFormatArg>,
        /// Master output to a target integrated loudness in LUFS (e.g. `-14.0` or `-18.0`); applies lossless linear gain when peaks stay within `--ceiling-dbtp`, or 4x true-peak lookahead limiting otherwise.
        #[arg(long, value_name = "LUFS", allow_hyphen_values = true)]
        target_lufs: Option<f64>,
        /// True-peak ceiling in dBTP (`-24.0..=0.0`, defaults to `-1.0` when `--target-lufs` is set).
        #[arg(long, value_name = "DBTP", allow_hyphen_values = true)]
        ceiling_dbtp: Option<f64>,
        /// Render only a score window: `region:ID` or `bars:FIRST-LAST`.
        #[arg(long)]
        window: Option<String>,
        /// With `--window`: preroll seconds before window start (faster preview).
        #[arg(long, value_name = "SECONDS", requires = "window")]
        preroll: Option<f64>,
        /// Default async sample warmup duration in milliseconds for external plugins.
        #[arg(long, default_value_t = DEFAULT_WARMUP_MS)]
        warmup_ms: u64,
        /// Execution-work allowance profile (`default` or `song`).
        #[arg(long, value_enum, default_value_t = ProfileArg::Default)]
        profile: ProfileArg,
        /// Optional articulation map JSON (defaults to `<input>.maac-artic.json` if present).
        #[arg(long)]
        artic_map: Option<PathBuf>,
        /// Run full `maac::analyze` mix, section, source, and lead-balance diagnostics on the rendered output.
        #[arg(long)]
        analyze: bool,
        /// Lead node ID (`melody_lead`) or exact port (`mel_pres:out`) to check for `lead_under` during `--analyze` (repeatable).
        #[arg(long = "lead", value_name = "NODE_OR_PORT")]
        lead: Vec<String>,
        /// Disable automatic lead candidate inference when `--analyze` runs without `--lead` or rack `"role": "lead"`.
        #[arg(long)]
        no_auto_lead: bool,
        /// Section grouping for `--analyze` (`auto`, `regions`, `whole`, or `bars:N`).
        #[arg(long, default_value = "auto", value_name = "MODE")]
        section: String,
        /// Disable both MaaC built-in stem cache and external plugin stem cache.
        #[arg(long)]
        no_cache: bool,
        /// Disable external plugin stem caching (forces fresh plugin renders while keeping MaaC stem cache).
        #[arg(long)]
        no_plugin_cache: bool,
        /// Override cache root directory (also `MAAC_CACHE_DIR`).
        #[arg(long, value_name = "DIR")]
        cache_dir: Option<PathBuf>,
        /// Parallel worker count across distinct external plugin IDs (`0` = auto `min(cores, 4)`, `1` = sequential).
        #[arg(short = 'j', long, default_value_t = 0)]
        jobs: usize,
        /// Overwrite existing output file.
        #[arg(long)]
        force: bool,
    },
}

// ---- Structured CLI outputs ------------------------------------------------

#[derive(Serialize)]
struct CliErrorOutput {
    ok: bool,
    error: String,
}

#[derive(Serialize)]
struct ScanOutput {
    ok: bool,
    count: usize,
    plugins: Vec<PluginDescriptor>,
}

#[derive(Serialize)]
struct ParamRow {
    id: u32,
    name: String,
    value: f32,
    default: f32,
    min: f32,
    max: f32,
    unit: String,
}

#[derive(Serialize)]
struct ParamsOutput {
    ok: bool,
    plugin: PluginDescriptor,
    count: usize,
    params: Vec<ParamRow>,
}

#[derive(Serialize)]
struct ProbeOutput {
    ok: bool,
    plugin: PluginDescriptor,
    note: u8,
    frames: usize,
    sample_rate_hz: u32,
    peak_dbfs: Option<f64>,
    rms_dbfs: Option<f64>,
    silent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct SaveStateOutput {
    ok: bool,
    plugin: PluginDescriptor,
    bytes: usize,
    output: String,
    warnings: Vec<String>,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

#[derive(Clone, Debug, Serialize)]
pub struct SlotRenderSummary {
    pub target: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub format: PluginFormat,
    pub cached: bool,
    pub notes: usize,
    pub keyswitches: usize,
    pub cc_events: usize,
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub pitch_bends: usize,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub silent: bool,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct MixAnalysisSummary {
    pub integrated_lufs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub sample_peak_dbfs: Option<f64>,
    pub clipped_samples: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct MasteringSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_lufs: Option<f64>,
    pub ceiling_dbtp: f64,
    pub applied_gain_db: f64,
    pub max_gain_reduction_db: f64,
    pub limited: bool,
    pub pre_lufs: Option<f64>,
    pub pre_true_peak_dbtp: Option<f64>,
    pub post_lufs: Option<f64>,
    pub post_true_peak_dbtp: Option<f64>,
    pub post_sample_peak_dbfs: Option<f64>,
    pub post_clipped_samples: usize,
}

#[derive(Serialize)]
struct RenderOutput {
    ok: bool,
    input: String,
    output: String,
    format: String,
    sample_rate_hz: u32,
    channels: usize,
    frames: u64,
    seconds: f64,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    rack_file: Option<String>,
    external_slots: Vec<SlotRenderSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maac_stem_cache: Option<StemCacheStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mastering: Option<MasteringSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis: Option<MixAnalysisSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    leads_inferred: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    full_analysis: Option<AnalysisReport>,
    warnings: Vec<String>,
}

// ---- Entrypoint ------------------------------------------------------------

pub fn run_from_args<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let json_requested = args.iter().any(|a| a == "--json");
    let cli = match RackCli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(err) => {
            let info = matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            );
            if info {
                print!("{err}");
                return 0;
            }
            if json_requested {
                println!(
                    "{}",
                    serde_json::to_string(&CliErrorOutput {
                        ok: false,
                        error: err.to_string(),
                    })
                    .unwrap_or_default()
                );
            } else {
                eprint!("{err}");
            }
            return err.exit_code();
        }
    };

    match dispatch(cli) {
        Ok(()) => 0,
        Err(msg) => {
            if json_requested {
                println!(
                    "{}",
                    serde_json::to_string(&CliErrorOutput {
                        ok: false,
                        error: msg,
                    })
                    .unwrap_or_default()
                );
            } else {
                eprintln!("error: {msg}");
            }
            1
        }
    }
}

fn dispatch(cli: RackCli) -> Result<(), String> {
    let json = cli.json;
    match cli.command {
        RackCommand::Scan {
            kind,
            format,
            filter,
        } => cmd_scan(kind, format, filter.as_deref(), json),
        RackCommand::Params {
            plugin,
            format,
            state_file,
            filter,
        } => cmd_params(
            &plugin,
            format.map(Into::into),
            state_file.as_deref(),
            filter.as_deref(),
            json,
        ),
        RackCommand::Probe {
            plugin,
            format,
            state_file,
            params,
            note,
            velocity,
            dur,
            tail,
            cc1,
            cc11,
            keyswitch,
            warmup_ms,
            rate,
            output,
            force,
        } => cmd_probe(ProbeArgs {
            plugin: &plugin,
            format: format.map(Into::into),
            state_file: state_file.as_deref(),
            params: &params,
            note: &note,
            velocity,
            dur,
            tail,
            cc1,
            cc11,
            keyswitch: keyswitch.as_deref(),
            warmup_ms,
            rate,
            output: output.as_deref(),
            force,
            json,
        }),
        RackCommand::SaveState {
            plugin,
            format,
            state_file,
            params,
            warmup_ms,
            output,
            force,
        } => cmd_save_state(
            &plugin,
            format.map(Into::into),
            state_file.as_deref(),
            &params,
            warmup_ms,
            &output,
            force,
            json,
        ),
        RackCommand::Render {
            input,
            rack,
            project_root,
            output,
            format,
            target_lufs,
            ceiling_dbtp,
            window,
            preroll,
            warmup_ms,
            profile,
            artic_map,
            analyze,
            lead,
            no_auto_lead,
            section,
            no_cache,
            no_plugin_cache,
            cache_dir,
            jobs,
            force,
        } => cmd_render(RenderArgs {
            input: input.as_deref(),
            rack: rack.as_deref(),
            project_root: project_root.as_deref(),
            output: &output,
            format,
            target_lufs,
            ceiling_dbtp,
            window: window.as_deref(),
            preroll,
            warmup_ms,
            profile,
            artic_map: artic_map.as_deref(),
            analyze,
            leads: &lead,
            no_auto_lead,
            section: &section,
            no_cache,
            no_plugin_cache,
            cache_dir: cache_dir.as_deref(),
            jobs,
            force,
            json,
        }),
    }
}

// ---- Plugin resolution & pitch / param parsing -----------------------------

pub fn resolve_plugin_descriptor<'a>(
    query: &str,
    format: Option<PluginFormat>,
    catalog: &'a [PluginDescriptor],
) -> Result<&'a PluginDescriptor, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("plugin query must not be empty".into());
    }
    let filtered: Vec<&PluginDescriptor> = catalog
        .iter()
        .filter(|d| format.is_none_or(|f| d.format == f))
        .collect();

    if let Some(&exact_id) = filtered.iter().find(|d| d.id == q) {
        return Ok(exact_id);
    }

    let lower = q.to_ascii_lowercase();
    let mut matches: Vec<&PluginDescriptor> = filtered
        .iter()
        .copied()
        .filter(|d| d.name.trim().eq_ignore_ascii_case(&lower))
        .collect();
    if matches.is_empty() {
        matches = filtered
            .iter()
            .copied()
            .filter(|d| {
                d.name.to_ascii_lowercase().contains(&lower)
                    || d.id.to_ascii_lowercase().contains(&lower)
            })
            .collect();
    }
    if matches.is_empty() {
        return Err(format!(
            "no installed plugin matched `{q}` (run `maac-rack scan` to list installed plugins)"
        ));
    }

    // If all matches share the same plugin name across multiple formats (e.g. AU + VST3 + CLAP),
    // pick deterministically by format priority: CLAP > AU > VST3.
    let distinct_names: BTreeSet<String> = matches
        .iter()
        .map(|d| d.name.trim().to_ascii_lowercase())
        .collect();
    if distinct_names.len() == 1 {
        let format_rank = |f: PluginFormat| match f {
            PluginFormat::Clap => 0u8,
            PluginFormat::Au => 1u8,
            PluginFormat::Vst3 => 2u8,
        };
        matches.sort_by_key(|d| format_rank(d.format));
        return Ok(matches[0]);
    }

    let list: Vec<String> = matches
        .iter()
        .take(10)
        .map(|d| format!("  [{}] {} ({})", d.format.label(), d.name, d.id))
        .collect();
    Err(format!(
        "plugin query `{q}` matched multiple plugins; pass an exact ID or `--format`:\n{}",
        list.join("\n")
    ))
}

pub fn parse_midi_note(text: &str) -> Result<u8, String> {
    let trimmed = text.trim();
    if let Ok(num) = trimmed.parse::<u8>() {
        if num <= 127 {
            return Ok(num);
        }
        return Err(format!("MIDI note `{trimmed}` exceeds 127"));
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 {
        return Err(format!(
            "invalid note `{trimmed}` (expected e.g. C4, F#3, Bb2, C-1, or 60)"
        ));
    }
    let base: i32 = match bytes[0].to_ascii_uppercase() {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => return Err(format!("invalid pitch letter in `{trimmed}`")),
    };
    let mut idx = 1usize;
    let mut accidental: i32 = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'#' => {
                accidental += 1;
                idx += 1;
            }
            b'b' => {
                accidental -= 1;
                idx += 1;
            }
            _ => break,
        }
    }
    let octave: i32 = trimmed[idx..]
        .parse()
        .map_err(|_| format!("invalid octave in `{trimmed}`"))?;
    let midi = (octave + 1) * 12 + base + accidental;
    if !(0..=127).contains(&midi) {
        return Err(format!("note `{trimmed}` (MIDI {midi}) is outside 0..=127"));
    }
    Ok(midi as u8)
}

fn parse_named_param_args(args: &[String]) -> Result<BTreeMap<String, f32>, String> {
    let mut map = BTreeMap::new();
    for raw in args {
        let Some((name, val_str)) = raw.split_once('=') else {
            return Err(format!(
                "invalid --param `{raw}` (expected `Name=Value`, e.g. `Reverb=0.2`)"
            ));
        };
        let val: f32 = val_str
            .trim()
            .parse()
            .map_err(|_| format!("invalid float value in --param `{raw}`"))?;
        if !val.is_finite() {
            return Err(format!("nonfinite value in --param `{raw}`"));
        }
        map.insert(name.trim().to_owned(), val);
    }
    Ok(map)
}

fn load_raw_state_file(path: &Path, format: PluginFormat) -> Result<Vec<u8>, String> {
    let bytes =
        fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    if format == PluginFormat::Vst3 {
        Ok(extract_vst3_component_state(&bytes).unwrap_or(bytes))
    } else {
        Ok(bytes)
    }
}

fn is_orchestral_cc1_plugin(plugin_name: &str) -> bool {
    let lower = plugin_name.to_ascii_lowercase();
    lower.contains("bbc symphony")
        || lower.contains("spitfire")
        || lower.contains("orchestra")
        || lower.contains("sine player")
}

// ---- Subcommands: scan / params / probe / save-state -----------------------

fn scan_for_query(query: &str, format: Option<PluginFormat>) -> Vec<PluginDescriptor> {
    if let Some(f) = format {
        return scan_installed_plugins_for(&[f]);
    }
    if query.starts_with("au:") {
        return scan_installed_plugins_for(&[PluginFormat::Au]);
    }
    if query.starts_with("clap:") {
        return scan_installed_plugins_for(&[PluginFormat::Clap]);
    }
    if query.starts_with("vst3:") {
        return scan_installed_plugins_for(&[PluginFormat::Vst3]);
    }
    scan_installed_plugins_for(&[PluginFormat::Au, PluginFormat::Clap, PluginFormat::Vst3])
}

fn cmd_scan(
    kind: Option<KindFilter>,
    format: Option<FormatFilter>,
    filter: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let kind_f: Option<PluginKind> = kind.map(Into::into);
    let fmt_f: Option<PluginFormat> = format.map(Into::into);
    let needle = filter.map(|s| s.trim().to_ascii_lowercase());
    let formats = match fmt_f {
        Some(f) => vec![f],
        None => vec![PluginFormat::Au, PluginFormat::Clap, PluginFormat::Vst3],
    };
    let plugins: Vec<PluginDescriptor> = scan_installed_plugins_for(&formats)
        .into_iter()
        .filter(|d| kind_f.is_none_or(|k| d.kind == k))
        .filter(|d| fmt_f.is_none_or(|f| d.format == f))
        .filter(|d| {
            needle.as_ref().is_none_or(|n| {
                d.name.to_ascii_lowercase().contains(n)
                    || d.vendor.to_ascii_lowercase().contains(n)
                    || d.id.to_ascii_lowercase().contains(n)
            })
        })
        .collect();
    if json {
        let out = ScanOutput {
            ok: true,
            count: plugins.len(),
            plugins,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!("Installed plugins ({}):", plugins.len());
        for p in &plugins {
            println!(
                "  [{:<4}] [{:<4}] {:<30} {:<18} {}",
                p.format.label(),
                p.kind.label(),
                p.name,
                p.vendor,
                p.id
            );
        }
    }
    Ok(())
}

fn cmd_params(
    plugin_query: &str,
    format: Option<PluginFormat>,
    state_file: Option<&Path>,
    filter: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let catalog = scan_for_query(plugin_query, format);
    let desc = resolve_plugin_descriptor(plugin_query, format, &catalog)?.clone();
    let mut inst = instantiate_plugin(&desc, 48_000.0, BLOCK_FRAMES)?;
    if let Some(sf) = state_file {
        let bytes = load_raw_state_file(sf, desc.format)?;
        inst.load_state(&bytes)?;
    }
    let needle = filter.map(|s| s.trim().to_ascii_lowercase());
    let rows: Vec<ParamRow> = inst
        .params()
        .iter()
        .filter(|p| {
            needle
                .as_ref()
                .is_none_or(|n| p.name.to_ascii_lowercase().contains(n))
        })
        .map(|p| ParamRow {
            id: p.id,
            name: p.name.clone(),
            value: inst.get_param(p.id).unwrap_or(p.default),
            default: p.default,
            min: p.min,
            max: p.max,
            unit: p.unit_label.clone(),
        })
        .collect();
    if json {
        let out = ParamsOutput {
            ok: true,
            plugin: desc,
            count: rows.len(),
            params: rows,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "[{}] {} ({}) — {} params:",
            desc.format.label(),
            desc.name,
            desc.id,
            rows.len()
        );
        for r in &rows {
            let unit = if r.unit.is_empty() {
                String::new()
            } else {
                format!(" {}", r.unit)
            };
            println!(
                "  {:>10}  {:<32}  val={:.3}{}  (def={:.3}, range={}..={})",
                r.id, r.name, r.value, unit, r.default, r.min, r.max
            );
        }
    }
    Ok(())
}

struct ProbeArgs<'a> {
    plugin: &'a str,
    format: Option<PluginFormat>,
    state_file: Option<&'a Path>,
    params: &'a [String],
    note: &'a str,
    velocity: f32,
    dur: f64,
    tail: f64,
    cc1: Option<u8>,
    cc11: Option<u8>,
    keyswitch: Option<&'a str>,
    warmup_ms: u64,
    rate: u32,
    output: Option<&'a Path>,
    force: bool,
    json: bool,
}

fn cmd_probe(args: ProbeArgs<'_>) -> Result<(), String> {
    if let Some(out_path) = args.output {
        check_output_guard(out_path, args.force)?;
    }
    let midi_note = parse_midi_note(args.note)?;
    let ks_note = args.keyswitch.map(parse_midi_note).transpose()?;
    let named_params = parse_named_param_args(args.params)?;
    let sr = f64::from(args.rate.max(8_000));
    let catalog = scan_for_query(args.plugin, args.format);
    let desc = resolve_plugin_descriptor(args.plugin, args.format, &catalog)?.clone();
    let mut inst = instantiate_plugin(&desc, sr, BLOCK_FRAMES)?;
    inst.set_offline_render(true);
    let mut warnings = Vec::new();
    if let Some(sf) = args.state_file {
        let bytes = load_raw_state_file(sf, desc.format)?;
        inst.load_state(&bytes)?;
    }
    warnings.extend(apply_named_params(&mut *inst, &named_params));
    warmup_plugin(&mut *inst, args.warmup_ms, sr);

    let pre_frames = if ks_note.is_some() {
        (sr * 0.04).round() as usize
    } else {
        0
    };
    let hold_frames = (args.dur.max(0.05) * sr).round() as usize;
    let tail_frames = (args.tail.max(0.05) * sr).round() as usize;
    let total_frames = pre_frames + hold_frames + tail_frames;
    let pitch_hz = 440.0 * 2.0_f64.powf((f64::from(midi_note) - 69.0) / 12.0);
    let vel = args.velocity.clamp(0.05, 1.0);

    let mut note_timeline: Vec<(u64, HostNoteEvent)> = Vec::new();
    let mut cc_timeline: Vec<(u64, HostMidiCc)> = Vec::new();
    let default_cc1 = args
        .cc1
        .or_else(|| is_orchestral_cc1_plugin(&desc.name).then_some(100));
    if let Some(v) = default_cc1 {
        cc_timeline.push((
            0,
            HostMidiCc {
                frame_offset: 0,
                cc: 1,
                value: v.min(127),
            },
        ));
    }
    if let Some(v) = args.cc11 {
        cc_timeline.push((
            0,
            HostMidiCc {
                frame_offset: 0,
                cc: 11,
                value: v.min(127),
            },
        ));
    }
    if let Some(ks) = ks_note {
        let ks_hz = 440.0 * 2.0_f64.powf((f64::from(ks) - 69.0) / 12.0);
        note_timeline.push((
            0,
            HostNoteEvent {
                frame_offset: 0,
                is_note_on: true,
                midi_note: ks,
                velocity: 0.5,
                pitch_hz: ks_hz,
            },
        ));
        note_timeline.push((
            (pre_frames / 2).max(1) as u64,
            HostNoteEvent {
                frame_offset: 0,
                is_note_on: false,
                midi_note: ks,
                velocity: 0.0,
                pitch_hz: ks_hz,
            },
        ));
    }
    note_timeline.push((
        pre_frames as u64,
        HostNoteEvent {
            frame_offset: 0,
            is_note_on: true,
            midi_note,
            velocity: vel,
            pitch_hz,
        },
    ));
    note_timeline.push((
        (pre_frames + hold_frames) as u64,
        HostNoteEvent {
            frame_offset: 0,
            is_note_on: false,
            midi_note,
            velocity: 0.0,
            pitch_hz,
        },
    ));

    let mut out = vec![0.0_f64; total_frames * 2];
    let mut cursor = 0usize;
    let mut block_notes = Vec::new();
    let mut block_ccs = Vec::new();
    while cursor < total_frames {
        let n = BLOCK_FRAMES.min(total_frames - cursor);
        let start_u64 = cursor as u64;
        let end_u64 = (cursor + n) as u64;
        block_notes.clear();
        for &(f, mut ev) in &note_timeline {
            if f >= start_u64 && f < end_u64 {
                ev.frame_offset = (f - start_u64) as usize;
                block_notes.push(ev);
            }
        }
        block_ccs.clear();
        for &(f, mut cc) in &cc_timeline {
            if f >= start_u64 && f < end_u64 {
                cc.frame_offset = (f - start_u64) as usize;
                block_ccs.push(cc);
            }
        }
        let ctx = HostBlockContext {
            start_frame: start_u64,
            frames: n,
            sample_rate_hz: sr,
            tempo_bpm: 120.0,
        };
        let slice = &mut out[cursor * 2..(cursor + n) * 2];
        inst.process_instrument_with_cc(ctx, &block_notes, &block_ccs, 2, slice);
        cursor += n;
    }

    let (peak_dbfs, rms_dbfs) = measure_peak_rms(&out);
    let silent = peak_dbfs.is_none();
    if silent {
        warnings.push(format!(
            "plugin `{}` rendered complete silence (try increasing --warmup-ms or checking --state-file / --cc1)",
            desc.name
        ));
    }
    if let Some(out_path) = args.output {
        write_audio_output(out_path, OutFormatArg::Float32, args.rate, 2, &out)?;
    }

    if args.json {
        let report = ProbeOutput {
            ok: true,
            plugin: desc,
            note: midi_note,
            frames: total_frames,
            sample_rate_hz: args.rate,
            peak_dbfs,
            rms_dbfs,
            silent,
            output: args.output.map(|p| p.display().to_string()),
            warnings,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        let peak_str = peak_dbfs
            .map(|db| format!("{db:.2} dBFS"))
            .unwrap_or_else(|| "-inf (SILENT)".into());
        let rms_str = rms_dbfs
            .map(|db| format!("{db:.2} dBFS"))
            .unwrap_or_else(|| "-inf".into());
        println!(
            "probe [{}] {} ({}) note={} frames={} peak={} rms={}",
            desc.format.label(),
            desc.name,
            desc.id,
            midi_note,
            total_frames,
            peak_str,
            rms_str
        );
        if let Some(p) = args.output {
            println!("  wav: {}", p.display());
        }
        for w in &warnings {
            println!("  warning: {w}");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_save_state(
    plugin_query: &str,
    format: Option<PluginFormat>,
    state_file: Option<&Path>,
    params: &[String],
    warmup_ms: u64,
    output: &Path,
    force: bool,
    json: bool,
) -> Result<(), String> {
    check_output_guard(output, force)?;
    let named_params = parse_named_param_args(params)?;
    let catalog = scan_for_query(plugin_query, format);
    let desc = resolve_plugin_descriptor(plugin_query, format, &catalog)?.clone();
    let mut inst = instantiate_plugin(&desc, 48_000.0, BLOCK_FRAMES)?;
    let mut warnings = Vec::new();
    if let Some(sf) = state_file {
        let bytes = load_raw_state_file(sf, desc.format)?;
        inst.load_state(&bytes)?;
    }
    warnings.extend(apply_named_params(&mut *inst, &named_params));
    warmup_plugin(&mut *inst, warmup_ms, 48_000.0);
    let bytes = inst.save_state()?;
    write_bytes_atomic(output, &bytes)?;

    if json {
        let out = SaveStateOutput {
            ok: true,
            plugin: desc,
            bytes: bytes.len(),
            output: output.display().to_string(),
            warnings,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "save-state [{}] {} -> {} ({} bytes)",
            desc.format.label(),
            desc.name,
            output.display(),
            bytes.len()
        );
        for w in &warnings {
            println!("  warning: {w}");
        }
    }
    Ok(())
}

// ---- Tempo & score-q -> frame timeline -------------------------------------

#[derive(Clone, Debug)]
struct ScoreTimeline {
    sample_rate_hz: u32,
    score_start_q: Rational,
    fallback_bpm: f64,
    ramp_map: Option<RampTempoMap>,
    segments: Vec<(u64, f64, f64, f64, Option<f64>)>,
}

impl ScoreTimeline {
    fn from_plan(plan: &PlanArtifact) -> Self {
        let output = plan.output();
        let rate = output.sample_rate_hz.max(1);
        let tempo = plan.tempo();
        let fallback_bpm = tempo
            .points
            .first()
            .and_then(|p| p.bpm.to_f64())
            .filter(|b| b.is_finite() && *b > 0.0)
            .unwrap_or(120.0);
        let exact_points: Vec<ExactTempoPoint> = tempo
            .points
            .iter()
            .map(|p| {
                let shape = match p.shape {
                    Interpolation::Linear => TempoShape::Linear,
                    Interpolation::Step | Interpolation::Exponential => TempoShape::Step,
                };
                ExactTempoPoint::new(p.q.clone(), p.bpm.clone(), shape)
            })
            .collect();
        let ramp_map = RampTempoMap::new(exact_points).ok();

        let origin = &output.score_start_q;
        let end = &output.score_end_q;
        let mut knots: Vec<&Rational> = Vec::with_capacity(tempo.points.len() + 1);
        knots.push(origin);
        for p in &tempo.points {
            if &p.q > origin && &p.q < end && knots.last() != Some(&&p.q) {
                knots.push(&p.q);
            }
        }
        let mut segments = Vec::with_capacity(knots.len());
        if let Some(rm) = &ramp_map {
            for q in knots {
                let idx = tempo
                    .points
                    .partition_point(|p| &p.q <= q)
                    .saturating_sub(1);
                let point = &tempo.points[idx];
                let (slope_r, next_bpm) = if q >= &point.q
                    && point.shape == Interpolation::Linear
                    && idx + 1 < tempo.points.len()
                {
                    let next = &tempo.points[idx + 1];
                    let dq = &next.q - &point.q;
                    if dq.is_zero() {
                        (Rational::zero(), None)
                    } else {
                        (
                            (&next.bpm - &point.bpm) / dq,
                            next.bpm.to_f64().filter(|b| b.is_finite() && *b > 0.0),
                        )
                    }
                } else {
                    (Rational::zero(), None)
                };
                let bpm = (&point.bpm + &slope_r * (q - &point.q))
                    .to_f64()
                    .filter(|b| b.is_finite() && *b > 0.0)
                    .unwrap_or(fallback_bpm);
                let slope = slope_r.to_f64().filter(|s| s.is_finite()).unwrap_or(0.0);
                let (secs, frame) = if q == origin {
                    (0.0, 0u64)
                } else if let Ok(tv) = rm.seconds_between(origin, q) {
                    let s = tv.approximate_seconds().unwrap_or(0.0).max(0.0);
                    let f = tv
                        .ceil_frames(u64::from(rate))
                        .ok()
                        .and_then(|v| v.to_u64())
                        .unwrap_or_else(|| (s * f64::from(rate)).ceil() as u64);
                    (s, f)
                } else {
                    continue;
                };
                segments.push((frame, secs, bpm, slope, next_bpm));
            }
        }
        if segments.is_empty() {
            segments.push((0, 0.0, fallback_bpm, 0.0, None));
        }
        Self {
            sample_rate_hz: rate,
            score_start_q: origin.clone(),
            fallback_bpm,
            ramp_map,
            segments,
        }
    }

    fn bpm_at_frame(&self, frame: u64) -> f64 {
        let Some(&(seg_frame, seg_sec, bpm, slope, next_bpm)) = self
            .segments
            .iter()
            .rev()
            .find(|s| s.0 <= frame)
            .or_else(|| self.segments.first())
        else {
            return self.fallback_bpm;
        };
        let _ = seg_frame;
        if slope == 0.0 {
            return bpm;
        }
        let dt = (frame as f64 / f64::from(self.sample_rate_hz) - seg_sec).max(0.0);
        let raw = bpm * ((slope / 60.0) * dt).exp();
        if !raw.is_finite() || raw <= 0.0 {
            return bpm;
        }
        if let Some(nb) = next_bpm {
            raw.clamp(bpm.min(nb), bpm.max(nb))
        } else {
            raw
        }
    }

    fn q_to_frame(&self, q_f64: f64) -> u64 {
        let q_clamped = q_f64.max(0.0);
        // Convert f64 quarter-note timestamp to exact rational at 1/1920q precision.
        let num = (q_clamped * 1920.0).round() as i64;
        let q_rat = Rational::new(num.into(), 1920.into());
        if q_rat <= self.score_start_q {
            return 0;
        }
        if let Some(rm) = &self.ramp_map {
            if let Ok(tv) = rm.seconds_between(&self.score_start_q, &q_rat) {
                if let Ok(f) = tv.ceil_frames(u64::from(self.sample_rate_hz)) {
                    if let Some(u) = f.to_u64() {
                        return u;
                    }
                }
            }
        }
        let start_f64 = self.score_start_q.to_f64().unwrap_or(0.0);
        let secs = (q_clamped - start_f64).max(0.0) * (60.0 / self.fallback_bpm);
        (secs * f64::from(self.sample_rate_hz)).round() as u64
    }
}

// ---- Track event + articulation + CC1 timeline builder ---------------------

#[derive(Clone, Debug)]
struct TrackEventTimeline {
    notes: Vec<(u64, HostNoteEvent)>,
    ccs: Vec<(u64, HostMidiCc)>,
    pitch_bends: Vec<(u64, HostMidiPitchBend)>,
    musical_note_count: usize,
    keyswitch_count: usize,
    cc_count: usize,
    pitch_bend_count: usize,
}

fn eval_pitch_expression_cents(pe: &PitchExpression, coord: f64) -> f64 {
    if pe.points.is_empty() {
        return 0.0;
    }
    let mut right = pe.points.len();
    for (idx, pt) in pe.points.iter().enumerate() {
        let pos = pt.position.to_f64().unwrap_or(0.0);
        if pos > coord {
            right = idx;
            break;
        }
    }
    let left = &pe.points[right.saturating_sub(1)];
    let left_cents = left.cents.to_f64().unwrap_or(0.0);
    if right == 0 || right == pe.points.len() || left.shape == Interpolation::Step {
        return left_cents;
    }
    let next = &pe.points[right];
    let left_pos = left.position.to_f64().unwrap_or(0.0);
    let next_pos = next.position.to_f64().unwrap_or(left_pos);
    let next_cents = next.cents.to_f64().unwrap_or(left_cents);
    let denom = next_pos - left_pos;
    if denom.abs() <= f64::EPSILON {
        return left_cents;
    }
    let frac = ((coord - left_pos) / denom).clamp(0.0, 1.0);
    left_cents + (next_cents - left_cents) * frac
}

fn pitch_expr_coord_at(
    clock: ExpressionClock,
    elapsed_frames: u64,
    gate_frames: u64,
    sample_rate_hz: f64,
    score_dur_q: f64,
) -> f64 {
    let clamped = elapsed_frames.min(gate_frames);
    let gate = gate_frames.max(1) as f64;
    match clock {
        ExpressionClock::Seconds => clamped as f64 / sample_rate_hz.max(1.0),
        ExpressionClock::Normalized => clamped as f64 / gate,
        ExpressionClock::Score => (clamped as f64 / gate) * score_dur_q,
    }
}

fn pitch_expr_knot_frame(
    clock: ExpressionClock,
    pos: f64,
    on_frame: u64,
    gate_frames: u64,
    sample_rate_hz: f64,
    score_dur_q: f64,
) -> u64 {
    let rel = match clock {
        ExpressionClock::Seconds => pos * sample_rate_hz.max(1.0),
        ExpressionClock::Normalized => pos * gate_frames as f64,
        ExpressionClock::Score => {
            if score_dur_q > 0.0 {
                (pos / score_dur_q) * gate_frames as f64
            } else {
                0.0
            }
        }
    };
    let clamped = if rel.is_finite() {
        rel.round().clamp(0.0, gate_frames as f64) as u64
    } else {
        0
    };
    on_frame.saturating_add(clamped)
}

struct PitchBendNoteMeta<'a> {
    on_frame: u64,
    off_frame: u64,
    order: i32,
    score_dur_q: f64,
    pitch_expression: Option<&'a PitchExpression>,
    slide_start_cents: Option<f64>,
    slide_frames: u64,
}

impl PitchBendNoteMeta<'_> {
    fn cents_at(&self, frame: u64, sample_rate_hz: f64) -> f64 {
        let gate = self.off_frame.saturating_sub(self.on_frame).max(1);
        let elapsed = frame.saturating_sub(self.on_frame).min(gate);
        let mut cents = 0.0;
        if let (Some(start_c), sf) = (self.slide_start_cents, self.slide_frames) {
            if sf > 0 && elapsed < sf {
                cents += start_c * (1.0 - elapsed as f64 / sf as f64);
            }
        }
        if let Some(pe) = self.pitch_expression {
            let coord =
                pitch_expr_coord_at(pe.clock, elapsed, gate, sample_rate_hz, self.score_dur_q);
            cents += eval_pitch_expression_cents(pe, coord);
        }
        cents
    }
}

fn eval_scalar_expr_points<T>(
    points: &[T],
    coord: f64,
    fields: impl Fn(&T) -> (&Rational, &Rational, Interpolation),
) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    let mut right = points.len();
    for (idx, pt) in points.iter().enumerate() {
        let pos = fields(pt).0.to_f64().unwrap_or(0.0);
        if pos > coord {
            right = idx;
            break;
        }
    }
    let (left_pos_r, left_val_r, left_shape) = fields(&points[right.saturating_sub(1)]);
    let left_val = left_val_r.to_f64().unwrap_or(0.0);
    if right == 0 || right == points.len() || left_shape == Interpolation::Step {
        return left_val;
    }
    let (next_pos_r, next_val_r, _) = fields(&points[right]);
    let left_pos = left_pos_r.to_f64().unwrap_or(0.0);
    let next_pos = next_pos_r.to_f64().unwrap_or(left_pos);
    let next_val = next_val_r.to_f64().unwrap_or(left_val);
    let denom = next_pos - left_pos;
    if denom.abs() <= f64::EPSILON {
        return left_val;
    }
    let frac = ((coord - left_pos) / denom).clamp(0.0, 1.0);
    match left_shape {
        Interpolation::Step => left_val,
        Interpolation::Linear => left_val + (next_val - left_val) * frac,
        Interpolation::Exponential => {
            if left_val > 0.0 && next_val > 0.0 {
                ((1.0 - frac) * left_val.ln() + frac * next_val.ln())
                    .exp()
                    .clamp(left_val.min(next_val), left_val.max(next_val))
            } else {
                left_val + (next_val - left_val) * frac
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_expr_sample_frames<T>(
    clock: ExpressionClock,
    points: &[T],
    fields: impl Fn(&T) -> (&Rational, Interpolation),
    on_frame: u64,
    gate_frames: u64,
    active_start: u64,
    active_end_incl: u64,
    step_frames: u64,
    sample_rate_hz: f64,
    score_dur_q: f64,
    out: &mut Vec<u64>,
) {
    out.push(active_start);
    for (k, pt) in points.iter().enumerate() {
        let (pos_r, shape) = fields(pt);
        let pos = pos_r.to_f64().unwrap_or(0.0);
        let f_k = pitch_expr_knot_frame(
            clock,
            pos,
            on_frame,
            gate_frames,
            sample_rate_hz,
            score_dur_q,
        );
        if f_k >= active_start && f_k <= active_end_incl {
            out.push(f_k);
        }
        if shape != Interpolation::Step {
            if let Some(next_pt) = points.get(k + 1) {
                let next_pos = fields(next_pt).0.to_f64().unwrap_or(pos);
                let f_next = pitch_expr_knot_frame(
                    clock,
                    next_pos,
                    on_frame,
                    gate_frames,
                    sample_rate_hz,
                    score_dur_q,
                );
                let seg_start = f_k.max(active_start);
                let seg_end = f_next.min(active_end_incl);
                let mut f = seg_start.saturating_add(step_frames);
                while f < seg_end {
                    out.push(f);
                    f = f.saturating_add(step_frames);
                }
            }
        }
    }
    if active_end_incl >= active_start {
        out.push(active_end_incl);
    }
}

struct ExprCcNoteMeta<'a> {
    on_frame: u64,
    off_frame: u64,
    score_dur_q: f64,
    velocity: f32,
    pressure_expression: Option<&'a PressureExpression>,
    gain_expression: Option<&'a GainExpression>,
    timbre_expression: Option<&'a TimbreExpression>,
}

fn emit_cc_grid(cc_num: u8, grid: &BTreeMap<u64, f32>, out: &mut Vec<(u64, HostMidiCc)>) {
    let mut last_val: Option<u8> = None;
    for (&frame, &val_f) in grid {
        let midi_val = (val_f.clamp(0.0, 1.0) * 127.0).round().clamp(0.0, 127.0) as u8;
        if last_val != Some(midi_val) {
            out.push((
                frame,
                HostMidiCc {
                    frame_offset: 0,
                    cc: cc_num,
                    value: midi_val,
                },
            ));
            last_val = Some(midi_val);
        }
    }
}

fn hit_key_to_midi(key: &str) -> u8 {
    let lower = key.to_ascii_lowercase();
    if lower.contains("kick") || lower == "bd" {
        36
    } else if lower.contains("rim") || lower.contains("sidestick") {
        37
    } else if lower.contains("clap") {
        39
    } else if lower.contains("snare") || lower == "sd" {
        38
    } else if lower.contains("open") && (lower.contains("hat") || lower.contains("hh")) {
        46
    } else if lower.contains("pedal") && (lower.contains("hat") || lower.contains("hh")) {
        44
    } else if lower.contains("hat") || lower.contains("hh") {
        42
    } else if lower.contains("crash") {
        49
    } else if lower.contains("ride") {
        51
    } else if lower.contains("low") && lower.contains("tom") {
        45
    } else if lower.contains("high") && lower.contains("tom") {
        50
    } else if lower.contains("tom") {
        47
    } else if lower.contains("cowbell") {
        56
    } else if lower.contains("tamb") {
        54
    } else if lower.contains("shaker") {
        70
    } else {
        36
    }
}

#[allow(clippy::too_many_arguments)]
fn build_track_timeline(
    all_events: &[WindowedEvent],
    node_id: &str,
    span: RenderSpan,
    timeline: &ScoreTimeline,
    artic_binding: Option<&TrackArticulationBinding>,
    custom_maps: &[ArticulationMap],
    labels: &SourceLabelIndex,
    cc1_from_velocity: bool,
    note_joins: &BTreeMap<String, NoteJoin>,
    sample_rate_hz: f64,
    pitch_bend_range_semitones: f64,
) -> TrackEventTimeline {
    let mut notes: Vec<(u64, HostNoteEvent)> = Vec::new();
    let mut ccs: Vec<(u64, HostMidiCc)> = Vec::new();
    let mut artic_inputs: Vec<ArticulationNoteInput<'_>> = Vec::new();
    let mut note_pitch_by_addr: BTreeMap<&str, f64> = BTreeMap::new();
    let mut pb_notes: Vec<PitchBendNoteMeta<'_>> = Vec::new();
    let mut expr_cc_notes: Vec<ExprCcNoteMeta<'_>> = Vec::new();
    let mut has_any_pitch_bend = false;
    let mut has_any_pressure = false;
    let mut has_any_gain = false;
    let mut has_any_timbre = false;
    let mut musical_note_count = 0usize;

    for ev in all_events {
        if ev.target.node == node_id {
            if let EventKind::Note { pitch_hz, .. } = &ev.kind {
                if *pitch_hz > 0.0 {
                    note_pitch_by_addr.insert(ev.address.as_str(), *pitch_hz);
                }
            }
        }
    }

    for ev in all_events {
        if ev.target.node != node_id {
            continue;
        }
        match &ev.kind {
            EventKind::Note {
                pitch_hz,
                pitch_expression,
                gain_expression,
                timbre_expression,
                pressure_expression,
                velocity,
            } => {
                let on = ev.on_frame;
                let off = ev.off_frame.unwrap_or(span.end);
                if off <= span.start || on >= span.end {
                    continue;
                }
                let start = on.max(span.start);
                let end = off.min(span.end).max(start.saturating_add(1));
                let midi = if *pitch_hz > 0.0 {
                    (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                        .round()
                        .clamp(0.0, 127.0) as u8
                } else {
                    60
                };
                let vel = velocity
                    .to_f64()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.8)
                    .clamp(0.0, 1.0) as f32;
                let join = note_joins.get(&ev.address);
                let is_slurred = join.is_some_and(|j| j.slur);
                let slide_s = join
                    .and_then(|j| j.slide_seconds.as_ref())
                    .and_then(ToPrimitive::to_f64)
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.0);
                let slide_start_cents = if slide_s > 0.0 {
                    join.and_then(|j| note_pitch_by_addr.get(j.from.as_str()))
                        .and_then(|&prev_hz| {
                            (prev_hz > 0.0 && *pitch_hz > 0.0)
                                .then(|| 1200.0 * (prev_hz / *pitch_hz).log2())
                        })
                        .filter(|c| c.is_finite() && c.abs() > 0.5)
                } else {
                    None
                };
                let slide_frames = if slide_start_cents.is_some() {
                    (slide_s * sample_rate_hz.max(1.0)).round().max(1.0) as u64
                } else {
                    0
                };
                if pitch_expression.is_some() || slide_start_cents.is_some() {
                    has_any_pitch_bend = true;
                }
                if pressure_expression.is_some() {
                    has_any_pressure = true;
                }
                if gain_expression.is_some() {
                    has_any_gain = true;
                }
                if timbre_expression.is_some() {
                    has_any_timbre = true;
                }
                let start_q = ev.score_on_q.to_f64().unwrap_or(0.0);
                let end_q = ev
                    .score_off_q
                    .as_ref()
                    .and_then(ToPrimitive::to_f64)
                    .unwrap_or(start_q + 0.25);
                let score_dur_q = (end_q - start_q).max(0.0);
                pb_notes.push(PitchBendNoteMeta {
                    on_frame: on,
                    off_frame: off,
                    order: ev.order,
                    score_dur_q,
                    pitch_expression: pitch_expression.as_ref(),
                    slide_start_cents,
                    slide_frames,
                });
                expr_cc_notes.push(ExprCcNoteMeta {
                    on_frame: on,
                    off_frame: off,
                    score_dur_q,
                    velocity: vel,
                    pressure_expression: pressure_expression.as_ref(),
                    gain_expression: gain_expression.as_ref(),
                    timbre_expression: timbre_expression.as_ref(),
                });
                musical_note_count += 1;
                notes.push((
                    start,
                    HostNoteEvent {
                        frame_offset: 0,
                        is_note_on: true,
                        midi_note: midi,
                        velocity: vel,
                        pitch_hz: *pitch_hz,
                    },
                ));
                if end < span.end {
                    notes.push((
                        end,
                        HostNoteEvent {
                            frame_offset: 0,
                            is_note_on: false,
                            midi_note: midi,
                            velocity: 0.0,
                            pitch_hz: *pitch_hz,
                        },
                    ));
                }
                if artic_binding.is_some() {
                    artic_inputs.push(ArticulationNoteInput {
                        track_idx: 0,
                        track_name: node_id,
                        channel: 0,
                        start_q,
                        end_q,
                        address: &ev.address,
                        source_object: &ev.source.object,
                        source_path: &ev.source.path,
                        is_slurred,
                    });
                }
            }
            EventKind::Hit { key, velocity } => {
                if ev.on_frame < span.start || ev.on_frame >= span.end {
                    continue;
                }
                let midi = hit_key_to_midi(key);
                let pitch_hz = 440.0 * 2.0_f64.powf((f64::from(midi) - 69.0) / 12.0);
                let vel = velocity
                    .to_f64()
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.8)
                    .clamp(0.0, 1.0) as f32;
                musical_note_count += 1;
                notes.push((
                    ev.on_frame,
                    HostNoteEvent {
                        frame_offset: 0,
                        is_note_on: true,
                        midi_note: midi,
                        velocity: vel,
                        pitch_hz,
                    },
                ));
                let off_f = ev.on_frame.saturating_add(1);
                if off_f < span.end {
                    notes.push((
                        off_f,
                        HostNoteEvent {
                            frame_offset: 0,
                            is_note_on: false,
                            midi_note: midi,
                            velocity: 0.0,
                            pitch_hz,
                        },
                    ));
                }
            }
            EventKind::Message { .. } => {}
        }
    }

    let mut keyswitch_count = 0usize;
    if let Some(binding) = artic_binding {
        let mut bindings = BTreeMap::new();
        bindings.insert(node_id.to_owned(), binding.clone());
        let switches = resolve_articulation_switches(&artic_inputs, &bindings, custom_maps, labels);
        for sw in switches {
            let start_f = timeline.q_to_frame(sw.at_q).max(span.start);
            if start_f >= span.end {
                continue;
            }
            match sw.trigger {
                ArticulationTrigger::Keyswitch { note, velocity } => {
                    let end_f = timeline
                        .q_to_frame(sw.end_q)
                        .max(start_f.saturating_add(64))
                        .min(span.end);
                    let ks_hz = 440.0 * 2.0_f64.powf((f64::from(note) - 69.0) / 12.0);
                    let ks_vel = (f32::from(velocity) / 127.0).clamp(0.01, 1.0);
                    notes.push((
                        start_f,
                        HostNoteEvent {
                            frame_offset: 0,
                            is_note_on: true,
                            midi_note: note,
                            velocity: ks_vel,
                            pitch_hz: ks_hz,
                        },
                    ));
                    if end_f < span.end {
                        notes.push((
                            end_f,
                            HostNoteEvent {
                                frame_offset: 0,
                                is_note_on: false,
                                midi_note: note,
                                velocity: 0.0,
                                pitch_hz: ks_hz,
                            },
                        ));
                    }
                    keyswitch_count += 1;
                }
                ArticulationTrigger::Cc { cc, value } => {
                    ccs.push((
                        start_f,
                        HostMidiCc {
                            frame_offset: 0,
                            cc,
                            value,
                        },
                    ));
                }
            }
        }
    }

    // Continuous MIDI CC1 (Dynamics), CC11 (Expression), and CC74 (Timbre) from
    // MaaC per-note / phrase expressions (matching `maac::midi_export`), with
    // exact legacy `cc1_from_velocity` preservation when no expressions exist.
    let has_any_expr_cc = has_any_pressure || has_any_gain || has_any_timbre;
    if !has_any_expr_cc {
        if cc1_from_velocity {
            ccs.push((
                span.start,
                HostMidiCc {
                    frame_offset: 0,
                    cc: 11,
                    value: 115,
                },
            ));
            let mut last_cc1: Option<u8> = None;
            for m in &expr_cc_notes {
                let start = m.on_frame.max(span.start);
                let cc1_val = ((m.velocity * 127.0).round() as u8).clamp(16, 127);
                if last_cc1 != Some(cc1_val) {
                    ccs.push((
                        start,
                        HostMidiCc {
                            frame_offset: 0,
                            cc: 1,
                            value: cc1_val,
                        },
                    ));
                    last_cc1 = Some(cc1_val);
                }
            }
        }
    } else {
        let cc_step_frames = (sample_rate_hz.max(1.0) * CC_EXPR_STEP_SECONDS)
            .round()
            .max(64.0) as u64;
        let mut cc1_grid: BTreeMap<u64, f32> = BTreeMap::new();
        let mut cc11_grid: BTreeMap<u64, f32> = BTreeMap::new();
        let mut cc74_grid: BTreeMap<u64, f32> = BTreeMap::new();
        let mut sample_frames: Vec<u64> = Vec::new();

        if !has_any_pressure && cc1_from_velocity {
            if !has_any_gain {
                ccs.push((
                    span.start,
                    HostMidiCc {
                        frame_offset: 0,
                        cc: 11,
                        value: 115,
                    },
                ));
            }
            for m in &expr_cc_notes {
                let start = m.on_frame.max(span.start);
                let cc1_norm = ((m.velocity * 127.0).round().clamp(16.0, 127.0)) / 127.0;
                cc1_grid
                    .entry(start)
                    .and_modify(|v| *v = v.max(cc1_norm))
                    .or_insert(cc1_norm);
            }
        }

        for m in &expr_cc_notes {
            let active_start = m.on_frame.max(span.start);
            let gate = m.off_frame.saturating_sub(m.on_frame).max(1);
            // Keep per-note expression samples strictly before `off_frame` so a
            // back-to-back touching note's attack CC is never clobbered by the
            // previous note's tail value.
            let active_end_incl = m
                .off_frame
                .saturating_sub(1)
                .max(m.on_frame)
                .min(span.end.saturating_sub(1));
            if active_start > active_end_incl {
                continue;
            }

            if m.pressure_expression.is_some() || m.gain_expression.is_some() {
                sample_frames.clear();
                if let Some(pe) = m.pressure_expression {
                    collect_expr_sample_frames(
                        pe.clock,
                        &pe.points,
                        |pt| (&pt.position, pt.shape),
                        m.on_frame,
                        gate,
                        active_start,
                        active_end_incl,
                        cc_step_frames,
                        sample_rate_hz,
                        m.score_dur_q,
                        &mut sample_frames,
                    );
                }
                if let Some(ge) = m.gain_expression {
                    collect_expr_sample_frames(
                        ge.clock,
                        &ge.points,
                        |pt| (&pt.position, pt.shape),
                        m.on_frame,
                        gate,
                        active_start,
                        active_end_incl,
                        cc_step_frames,
                        sample_rate_hz,
                        m.score_dur_q,
                        &mut sample_frames,
                    );
                }
                sample_frames.sort_unstable();
                sample_frames.dedup();
                for &f in &sample_frames {
                    let elapsed = f.saturating_sub(m.on_frame).min(gate);
                    let mut cc11_val: Option<f32> = None;
                    if let Some(pe) = m.pressure_expression {
                        let coord = pitch_expr_coord_at(
                            pe.clock,
                            elapsed,
                            gate,
                            sample_rate_hz,
                            m.score_dur_q,
                        );
                        let p_val = eval_scalar_expr_points(&pe.points, coord, |pt| {
                            (&pt.position, &pt.value, pt.shape)
                        })
                        .clamp(0.0, 1.0) as f32;
                        let cc1 =
                            (0.14 + 0.86 * (0.25 * m.velocity + 0.75 * p_val)).clamp(0.10, 1.0);
                        let cc11 =
                            (0.38 + 0.62 * (0.35 * m.velocity + 0.65 * p_val)).clamp(0.25, 1.0);
                        cc1_grid
                            .entry(f)
                            .and_modify(|v| *v = v.max(cc1))
                            .or_insert(cc1);
                        cc11_val = Some(cc11);
                    } else if has_any_pressure && f == active_start {
                        let cc1 = (0.15 + 0.85 * m.velocity).clamp(0.15, 1.0);
                        let cc11 = (0.35 + 0.65 * m.velocity).clamp(0.35, 1.0);
                        cc1_grid
                            .entry(f)
                            .and_modify(|v| *v = v.max(cc1))
                            .or_insert(cc1);
                        cc11_val = Some(cc11);
                    }
                    if let Some(ge) = m.gain_expression {
                        let coord = pitch_expr_coord_at(
                            ge.clock,
                            elapsed,
                            gate,
                            sample_rate_hz,
                            m.score_dur_q,
                        );
                        let g_val = eval_scalar_expr_points(&ge.points, coord, |pt| {
                            (&pt.position, &pt.gain, pt.shape)
                        })
                        .clamp(0.0, 1.0) as f32;
                        cc11_val = Some(match cc11_val {
                            Some(base) => (base * g_val).clamp(0.0, 1.0),
                            None => g_val,
                        });
                    }
                    if let Some(v11) = cc11_val {
                        cc11_grid
                            .entry(f)
                            .and_modify(|v| *v = v.max(v11))
                            .or_insert(v11);
                    }
                }
            } else if has_any_pressure {
                let cc1 = (0.15 + 0.85 * m.velocity).clamp(0.15, 1.0);
                let cc11 = (0.35 + 0.65 * m.velocity).clamp(0.35, 1.0);
                cc1_grid
                    .entry(active_start)
                    .and_modify(|v| *v = v.max(cc1))
                    .or_insert(cc1);
                cc11_grid
                    .entry(active_start)
                    .and_modify(|v| *v = v.max(cc11))
                    .or_insert(cc11);
            }

            if let Some(te) = m.timbre_expression {
                sample_frames.clear();
                collect_expr_sample_frames(
                    te.clock,
                    &te.points,
                    |pt| (&pt.position, pt.shape),
                    m.on_frame,
                    gate,
                    active_start,
                    active_end_incl,
                    cc_step_frames,
                    sample_rate_hz,
                    m.score_dur_q,
                    &mut sample_frames,
                );
                sample_frames.sort_unstable();
                sample_frames.dedup();
                for &f in &sample_frames {
                    let elapsed = f.saturating_sub(m.on_frame).min(gate);
                    let coord =
                        pitch_expr_coord_at(te.clock, elapsed, gate, sample_rate_hz, m.score_dur_q);
                    let t_val = eval_scalar_expr_points(&te.points, coord, |pt| {
                        (&pt.position, &pt.value, pt.shape)
                    })
                    .clamp(0.0, 1.0) as f32;
                    cc74_grid
                        .entry(f)
                        .and_modify(|v| *v = v.max(t_val))
                        .or_insert(t_val);
                }
            }
        }

        emit_cc_grid(1, &cc1_grid, &mut ccs);
        emit_cc_grid(11, &cc11_grid, &mut ccs);
        emit_cc_grid(74, &cc74_grid, &mut ccs);
    }

    let mut pitch_bends: Vec<(u64, HostMidiPitchBend)> = Vec::new();
    if has_any_pitch_bend && !pb_notes.is_empty() {
        pb_notes.sort_by_key(|m| (m.on_frame, m.order));
        let step_frames = (sample_rate_hz.max(1.0) * PITCH_BEND_STEP_SECONDS)
            .round()
            .max(32.0) as u64;
        let pb_range = if pitch_bend_range_semitones.is_finite() && pitch_bend_range_semitones > 0.0
        {
            pitch_bend_range_semitones
        } else {
            DEFAULT_PITCH_BEND_RANGE_SEMITONES
        };
        let mut by_frame: BTreeMap<u64, u16> = BTreeMap::new();
        let mut sample_frames: Vec<u64> = Vec::new();
        for i in 0..pb_notes.len() {
            let cur = &pb_notes[i];
            let next_on = pb_notes.get(i + 1).map(|m| m.on_frame).unwrap_or(span.end);
            let active_start = cur.on_frame.max(span.start);
            let active_end = cur.off_frame.min(span.end);
            if active_start >= active_end {
                continue;
            }
            // Limit ongoing bends strictly before the next note's onset (unless simultaneous chord).
            let bend_limit = if next_on > cur.on_frame {
                active_end.min(next_on.saturating_sub(1))
            } else {
                active_start
            };
            sample_frames.clear();
            sample_frames.push(active_start);
            if cur.slide_start_cents.is_some() && cur.slide_frames > 0 && bend_limit > active_start
            {
                let slide_end = cur
                    .on_frame
                    .saturating_add(cur.slide_frames)
                    .min(bend_limit);
                let mut f = active_start.saturating_add(step_frames);
                while f < slide_end {
                    sample_frames.push(f);
                    f = f.saturating_add(step_frames);
                }
                if slide_end >= active_start && slide_end <= bend_limit {
                    sample_frames.push(slide_end);
                }
            }
            if let Some(pe) = cur.pitch_expression {
                let gate = cur.off_frame.saturating_sub(cur.on_frame).max(1);
                for (k, pt) in pe.points.iter().enumerate() {
                    let pos = pt.position.to_f64().unwrap_or(0.0);
                    let f_k = pitch_expr_knot_frame(
                        pe.clock,
                        pos,
                        cur.on_frame,
                        gate,
                        sample_rate_hz,
                        cur.score_dur_q,
                    );
                    if f_k >= active_start && f_k <= bend_limit {
                        sample_frames.push(f_k);
                    }
                    if pt.shape == Interpolation::Linear {
                        if let Some(next_pt) = pe.points.get(k + 1) {
                            let next_pos = next_pt.position.to_f64().unwrap_or(pos);
                            let f_next = pitch_expr_knot_frame(
                                pe.clock,
                                next_pos,
                                cur.on_frame,
                                gate,
                                sample_rate_hz,
                                cur.score_dur_q,
                            );
                            let seg_start = f_k.max(active_start);
                            let seg_end = f_next.min(bend_limit);
                            let mut f = seg_start.saturating_add(step_frames);
                            while f < seg_end {
                                sample_frames.push(f);
                                f = f.saturating_add(step_frames);
                            }
                        }
                    }
                }
                let gate_end = cur.off_frame.min(bend_limit);
                if gate_end >= active_start && gate_end <= bend_limit {
                    sample_frames.push(gate_end);
                }
            }
            sample_frames.sort_unstable();
            sample_frames.dedup();
            for &f in &sample_frames {
                if f >= span.start && f < span.end {
                    let cents = cur.cents_at(f, sample_rate_hz);
                    let pb = HostMidiPitchBend::from_cents(0, cents, pb_range);
                    by_frame.insert(f, pb.value);
                }
            }
        }
        let mut last_val: u16 = HostMidiPitchBend::CENTER;
        for (f, val) in by_frame {
            if val != last_val {
                pitch_bends.push((
                    f,
                    HostMidiPitchBend {
                        frame_offset: 0,
                        value: val,
                    },
                ));
                last_val = val;
            }
        }
    }

    notes.sort_by_key(|&(f, ev)| (f, ev.is_note_on, ev.midi_note));
    ccs.sort_by_key(|&(f, cc)| (f, cc.cc));
    let cc_count = ccs.len();
    let pitch_bend_count = pitch_bends.len();

    TrackEventTimeline {
        notes,
        ccs,
        pitch_bends,
        musical_note_count,
        keyswitch_count,
        cc_count,
        pitch_bend_count,
    }
}

// ---- External plugin stem cache (compact block-sparse f32le) ---------------

fn resolve_rack_cache_dir(
    no_cache: bool,
    no_plugin_cache: bool,
    cache_dir_override: Option<&Path>,
) -> Option<PathBuf> {
    if no_cache || no_plugin_cache || env_flag_enabled("MAAC_NO_CACHE") {
        return None;
    }
    if let Some(dir) = cache_dir_override {
        return Some(dir.join("rack-stems"));
    }
    if let Some(env_dir) = std::env::var_os("MAAC_CACHE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(env_dir).join("rack-stems"));
    }
    default_cache_dir().and_then(|stems_dir| stems_dir.parent().map(|p| p.join("rack-stems")))
}

fn env_flag_enabled(key: &str) -> bool {
    std::env::var(key).ok().is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn compute_rack_stem_key(
    plugin_id: &str,
    format: PluginFormat,
    rec: &RackSlotRecord,
    state_bytes: Option<&[u8]>,
    sample_rate_hz: u32,
    channels: usize,
    render_span: RenderSpan,
    plan: &PlanArtifact,
    ev_timeline: &TrackEventTimeline,
) -> String {
    let mut h = Sha256::new();
    let tag = |hasher: &mut Sha256, k: &str, v: &[u8]| {
        hasher.update((k.len() as u64).to_le_bytes());
        hasher.update(k.as_bytes());
        hasher.update((v.len() as u64).to_le_bytes());
        hasher.update(v);
    };
    tag(&mut h, "fmt", b"maac.rack-stem/3");
    tag(&mut h, "plugin_id", plugin_id.as_bytes());
    tag(&mut h, "format", format.label().as_bytes());
    tag(&mut h, "rate", &sample_rate_hz.to_le_bytes());
    tag(&mut h, "ch", &[channels as u8]);
    tag(&mut h, "span_start", &render_span.start.to_le_bytes());
    tag(&mut h, "span_end", &render_span.end.to_le_bytes());
    if let Ok(tempo_json) = serde_json::to_vec(plan.tempo()) {
        tag(&mut h, "tempo", &tempo_json);
    }
    if let Some(sb) = state_bytes {
        tag(&mut h, "state", sb);
    }
    for (&pid, &val) in &rec.params {
        tag(&mut h, "p_id", &pid.to_le_bytes());
        tag(&mut h, "p_val", &val.to_bits().to_le_bytes());
    }
    for (name, &val) in &rec.named_params {
        tag(&mut h, "np_k", name.as_bytes());
        tag(&mut h, "np_v", &val.to_bits().to_le_bytes());
    }
    if let Some(db) = rec.gain_db {
        tag(&mut h, "gain_db", &db.to_bits().to_le_bytes());
    }
    hash_param_automations(&mut h, &rec.param_automations);
    tag(
        &mut h,
        "n_cnt",
        &(ev_timeline.notes.len() as u64).to_le_bytes(),
    );
    for &(f, ev) in &ev_timeline.notes {
        let mut buf = [0u8; 14];
        buf[0..8].copy_from_slice(&f.to_le_bytes());
        buf[8] = u8::from(ev.is_note_on);
        buf[9] = ev.midi_note;
        buf[10..14].copy_from_slice(&ev.velocity.to_bits().to_le_bytes());
        h.update(buf);
    }
    tag(
        &mut h,
        "c_cnt",
        &(ev_timeline.ccs.len() as u64).to_le_bytes(),
    );
    for &(f, cc) in &ev_timeline.ccs {
        let mut buf = [0u8; 10];
        buf[0..8].copy_from_slice(&f.to_le_bytes());
        buf[8] = cc.cc;
        buf[9] = cc.value;
        h.update(buf);
    }
    if let Some(pbr) = rec.pitch_bend_range {
        tag(&mut h, "pb_range", &pbr.to_bits().to_le_bytes());
    }
    if !ev_timeline.pitch_bends.is_empty() {
        tag(
            &mut h,
            "pb_cnt",
            &(ev_timeline.pitch_bends.len() as u64).to_le_bytes(),
        );
        for &(f, pb) in &ev_timeline.pitch_bends {
            let mut buf = [0u8; 10];
            buf[0..8].copy_from_slice(&f.to_le_bytes());
            buf[8..10].copy_from_slice(&pb.value.to_le_bytes());
            h.update(buf);
        }
    }
    let digest = h.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn hash_f64_buffer_hex(samples: &[f64]) -> String {
    let mut h = Sha256::new();
    h.update((samples.len() as u64).to_le_bytes());
    let mut raw = Vec::with_capacity(8192 * 8);
    for chunk in samples.chunks(8192) {
        raw.clear();
        for &s in chunk {
            raw.extend_from_slice(&s.to_bits().to_le_bytes());
        }
        h.update(&raw);
    }
    let digest = h.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[allow(clippy::too_many_arguments)]
fn compute_rack_insert_key(
    upstream_key: &str,
    plugin_id: &str,
    format: PluginFormat,
    rec: &RackSlotRecord,
    state_bytes: Option<&[u8]>,
    sample_rate_hz: u32,
    channels: usize,
    render_span: RenderSpan,
    plan: &PlanArtifact,
) -> String {
    let mut h = Sha256::new();
    let tag = |hasher: &mut Sha256, k: &str, v: &[u8]| {
        hasher.update((k.len() as u64).to_le_bytes());
        hasher.update(k.as_bytes());
        hasher.update((v.len() as u64).to_le_bytes());
        hasher.update(v);
    };
    tag(&mut h, "fmt", b"maac.rack-insert/1");
    tag(&mut h, "upstream", upstream_key.as_bytes());
    tag(&mut h, "plugin_id", plugin_id.as_bytes());
    tag(&mut h, "format", format.label().as_bytes());
    tag(&mut h, "rate", &sample_rate_hz.to_le_bytes());
    tag(&mut h, "ch", &[channels as u8]);
    tag(&mut h, "span_start", &render_span.start.to_le_bytes());
    tag(&mut h, "span_end", &render_span.end.to_le_bytes());
    if let Ok(tempo_json) = serde_json::to_vec(plan.tempo()) {
        tag(&mut h, "tempo", &tempo_json);
    }
    if let Some(sb) = state_bytes {
        tag(&mut h, "state", sb);
    }
    for (&pid, &val) in &rec.params {
        tag(&mut h, "p_id", &pid.to_le_bytes());
        tag(&mut h, "p_val", &val.to_bits().to_le_bytes());
    }
    for (name, &val) in &rec.named_params {
        tag(&mut h, "np_k", name.as_bytes());
        tag(&mut h, "np_v", &val.to_bits().to_le_bytes());
    }
    if let Some(db) = rec.gain_db {
        tag(&mut h, "gain_db", &db.to_bits().to_le_bytes());
    }
    hash_param_automations(&mut h, &rec.param_automations);
    let digest = h.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn hash_param_automations(h: &mut Sha256, automations: &[RackParamAutomation]) {
    if automations.is_empty() {
        return;
    }
    let tag = |hasher: &mut Sha256, k: &str, v: &[u8]| {
        hasher.update((k.len() as u64).to_le_bytes());
        hasher.update(k.as_bytes());
        hasher.update((v.len() as u64).to_le_bytes());
        hasher.update(v);
    };
    tag(h, "pa_cnt", &(automations.len() as u64).to_le_bytes());
    for lane in automations {
        if let Some(id) = lane.param_id {
            tag(h, "pa_id", &id.to_le_bytes());
        } else {
            tag(h, "pa_id", &[]);
        }
        if let Some(name) = &lane.param {
            tag(h, "pa_nm", name.as_bytes());
        } else {
            tag(h, "pa_nm", &[]);
        }
        tag(h, "pa_pts", &(lane.points.len() as u64).to_le_bytes());
        for pt in &lane.points {
            let mut buf = [0u8; 13];
            buf[0..8].copy_from_slice(&pt.q.to_bits().to_le_bytes());
            buf[8..12].copy_from_slice(&pt.value.to_bits().to_le_bytes());
            buf[12] = match pt.shape {
                RackParamShape::Step => 0,
                RackParamShape::Linear => 1,
            };
            h.update(buf);
        }
    }
}

#[derive(Clone, Debug)]
struct ResolvedParamKnot {
    frame: u64,
    value: f32,
    shape: RackParamShape,
}

#[derive(Clone, Debug)]
struct ResolvedParamLane {
    param_id: u32,
    min: f32,
    max: f32,
    knots: Vec<ResolvedParamKnot>,
    last_sent: Option<f32>,
}

impl ResolvedParamLane {
    fn eval_at_frame(&self, frame: u64) -> Option<f32> {
        let first = self.knots.first()?;
        let idx = self.knots.partition_point(|k| k.frame <= frame);
        let raw = if idx == 0 {
            first.value
        } else {
            let left = &self.knots[idx - 1];
            match self.knots.get(idx) {
                None => left.value,
                Some(right) if right.frame <= left.frame => right.value,
                Some(right) => match left.shape {
                    RackParamShape::Step => left.value,
                    RackParamShape::Linear => {
                        let u = ((frame - left.frame) as f64 / (right.frame - left.frame) as f64)
                            .clamp(0.0, 1.0) as f32;
                        left.value + (right.value - left.value) * u
                    }
                },
            }
        };
        if raw.is_finite() {
            Some(raw.clamp(self.min, self.max))
        } else {
            None
        }
    }
}

fn resolve_param_automations(
    inst: &dyn PluginInstance,
    automations: &[RackParamAutomation],
    timeline: &ScoreTimeline,
    warnings: &mut Vec<String>,
) -> Vec<ResolvedParamLane> {
    let params = inst.params();
    let mut lanes = Vec::new();
    for auto in automations {
        if auto.points.is_empty() {
            continue;
        }
        let resolved_desc = if let Some(pid) = auto.param_id {
            params.iter().find(|p| p.id == pid)
        } else if let Some(name) = auto.param.as_deref() {
            let target = name.trim().to_ascii_lowercase();
            params
                .iter()
                .find(|p| p.name.trim().to_ascii_lowercase() == target)
                .or_else(|| {
                    params
                        .iter()
                        .find(|p| p.name.trim().to_ascii_lowercase().contains(&target))
                })
        } else {
            None
        };
        let (param_id, min, max) = match (auto.param_id, resolved_desc) {
            (_, Some(desc)) => (desc.id, desc.min, desc.max),
            (Some(pid), None) => (pid, f32::NEG_INFINITY, f32::INFINITY),
            (None, None) => {
                let label = auto.param.as_deref().unwrap_or("<unnamed>");
                warnings.push(format!(
                    "param_automation target `{label}` not found on `{}`",
                    inst.descriptor().name
                ));
                continue;
            }
        };
        let mut knots: Vec<ResolvedParamKnot> = auto
            .points
            .iter()
            .filter(|pt| pt.q.is_finite() && pt.value.is_finite())
            .map(|pt| ResolvedParamKnot {
                frame: timeline.q_to_frame(pt.q),
                value: pt.value,
                shape: pt.shape,
            })
            .collect();
        if knots.is_empty() {
            continue;
        }
        knots.sort_by_key(|k| k.frame);
        lanes.push(ResolvedParamLane {
            param_id,
            min,
            max,
            knots,
            last_sent: None,
        });
    }
    lanes
}

fn apply_param_automations_at_frame(
    inst: &mut dyn PluginInstance,
    lanes: &mut [ResolvedParamLane],
    frame: u64,
) {
    for lane in lanes {
        let Some(val) = lane.eval_at_frame(frame) else {
            continue;
        };
        if lane.last_sent.is_none_or(|prev| (val - prev).abs() > 1e-6) {
            inst.set_param(lane.param_id, val);
            lane.last_sent = Some(val);
        }
    }
}

fn fast_hash_f32_bytes(state: &mut u64, bytes: &[u8]) {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        *state = state
            .wrapping_add(w.wrapping_mul(K))
            .rotate_left(27)
            .wrapping_mul(K);
    }
    if !rem.is_empty() {
        let mut pad = [0u8; 8];
        pad[..rem.len()].copy_from_slice(rem);
        let w = u64::from_le_bytes(pad);
        *state = state
            .wrapping_add(w.wrapping_mul(K))
            .rotate_left(27)
            .wrapping_mul(K);
    }
}

fn read_rack_stem_cache(
    dir: &Path,
    key: &str,
    expected_channels: usize,
    expected_total_frames: u64,
    read_frames: usize,
) -> Option<Vec<f64>> {
    let path = dir.join(format!("{key}.{RACK_STEM_EXT}"));
    let file = File::open(&path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 25 + 16 {
        let _ = fs::remove_file(&path);
        return None;
    }
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut header = [0u8; 25];
    if reader.read_exact(&mut header).is_err()
        || &header[0..8] != RACK_STEM_MAGIC
        || u32::from_le_bytes(header[8..12].try_into().ok()?) != 1
        || usize::from(header[12]) != expected_channels
        || u64::from_le_bytes(header[13..21].try_into().ok()?) != expected_total_frames
    {
        let _ = fs::remove_file(&path);
        return None;
    }
    let block_frames = u32::from_le_bytes(header[21..25].try_into().ok()?) as usize;
    if block_frames == 0 || block_frames > 65_536 {
        let _ = fs::remove_file(&path);
        return None;
    }
    let mut hash_state = 0xBF58_476D_1CE4_E5B9_u64;
    fast_hash_f32_bytes(&mut hash_state, &header);

    let mut out = vec![0.0_f64; read_frames * expected_channels];
    let mut raw_buf = vec![0u8; block_frames * expected_channels * 4];
    let mut done_frames = 0u64;
    let mut payload_bytes = 0u64;

    while done_frames < expected_total_frames {
        let n = (block_frames as u64).min(expected_total_frames - done_frames) as usize;
        let mut tag = [0u8; 1];
        if reader.read_exact(&mut tag).is_err() {
            let _ = fs::remove_file(&path);
            return None;
        }
        fast_hash_f32_bytes(&mut hash_state, &tag);
        payload_bytes += 1;
        match tag[0] {
            0 => {}
            1 => {
                let byte_len = n * expected_channels * 4;
                let slice = &mut raw_buf[..byte_len];
                if reader.read_exact(slice).is_err() {
                    let _ = fs::remove_file(&path);
                    return None;
                }
                fast_hash_f32_bytes(&mut hash_state, slice);
                payload_bytes += byte_len as u64;
                if (done_frames as usize) < read_frames {
                    let copy_frames = n.min(read_frames - done_frames as usize);
                    let dst_base = done_frames as usize * expected_channels;
                    for (idx, &bytes4) in slice[..copy_frames * expected_channels * 4]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .enumerate()
                    {
                        let v = f32::from_le_bytes(bytes4);
                        if !v.is_finite() {
                            let _ = fs::remove_file(&path);
                            return None;
                        }
                        out[dst_base + idx] = f64::from(v);
                    }
                }
            }
            _ => {
                let _ = fs::remove_file(&path);
                return None;
            }
        }
        done_frames += n as u64;
    }

    if 25 + payload_bytes + 16 != file_len {
        let _ = fs::remove_file(&path);
        return None;
    }
    let mut trailer = [0u8; 16];
    if reader.read_exact(&mut trailer).is_err()
        || &trailer[0..8] != RACK_STEM_TRAILER
        || u64::from_le_bytes(trailer[8..16].try_into().ok()?) != hash_state
    {
        let _ = fs::remove_file(&path);
        return None;
    }
    // Touch mtime best-effort for LRU.
    if let Ok(f) = fs::OpenOptions::new().write(true).open(&path) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some(out)
}

fn write_rack_stem_file(
    dir: &Path,
    key: &str,
    channels: usize,
    total_frames: u64,
    samples: &[f64],
) -> Option<PathBuf> {
    if samples.len() != total_frames as usize * channels {
        return None;
    }
    if fs::create_dir_all(dir).is_err() {
        return None;
    }
    let final_path = dir.join(format!("{key}.{RACK_STEM_EXT}"));
    let seq = RACK_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dir.join(format!(".tmp-{key}-{}-{seq}.part", std::process::id()));
    let file = File::create(&tmp_path).ok()?;
    let mut writer = BufWriter::with_capacity(64 * 1024, file);
    let mut header = [0u8; 25];
    header[0..8].copy_from_slice(RACK_STEM_MAGIC);
    header[8..12].copy_from_slice(&1u32.to_le_bytes());
    header[12] = channels as u8;
    header[13..21].copy_from_slice(&total_frames.to_le_bytes());
    header[21..25].copy_from_slice(&(RACK_STEM_BLOCK_FRAMES as u32).to_le_bytes());
    if writer.write_all(&header).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return None;
    }
    let mut hash_state = 0xBF58_476D_1CE4_E5B9_u64;
    fast_hash_f32_bytes(&mut hash_state, &header);

    let mut raw_buf = Vec::with_capacity(RACK_STEM_BLOCK_FRAMES * channels * 4);
    let mut done = 0usize;
    let total = total_frames as usize;
    while done < total {
        let n = RACK_STEM_BLOCK_FRAMES.min(total - done);
        let block = &samples[done * channels..(done + n) * channels];
        let all_zero = block.iter().all(|&s| (s as f32).to_bits() == 0);
        if all_zero {
            let tag = [0u8; 1];
            if writer.write_all(&tag).is_err() {
                let _ = fs::remove_file(&tmp_path);
                return None;
            }
            fast_hash_f32_bytes(&mut hash_state, &tag);
        } else {
            let tag = [1u8; 1];
            if writer.write_all(&tag).is_err() {
                let _ = fs::remove_file(&tmp_path);
                return None;
            }
            fast_hash_f32_bytes(&mut hash_state, &tag);
            raw_buf.clear();
            for &s in block {
                let f = if s.is_finite() { s as f32 } else { 0.0 };
                raw_buf.extend_from_slice(&f.to_le_bytes());
            }
            if writer.write_all(&raw_buf).is_err() {
                let _ = fs::remove_file(&tmp_path);
                return None;
            }
            fast_hash_f32_bytes(&mut hash_state, &raw_buf);
        }
        done += n;
    }
    let mut trailer = [0u8; 16];
    trailer[0..8].copy_from_slice(RACK_STEM_TRAILER);
    trailer[8..16].copy_from_slice(&hash_state.to_le_bytes());
    if writer.write_all(&trailer).is_err() || writer.flush().is_err() {
        let _ = fs::remove_file(&tmp_path);
        return None;
    }
    drop(writer);
    if fs::rename(&tmp_path, &final_path).is_ok() {
        Some(final_path)
    } else {
        let _ = fs::remove_file(&tmp_path);
        None
    }
}

#[cfg(test)]
fn write_rack_stem_cache(
    dir: &Path,
    key: &str,
    channels: usize,
    total_frames: u64,
    samples: &[f64],
    protect: &mut BTreeSet<PathBuf>,
) {
    if let Some(final_path) = write_rack_stem_file(dir, key, channels, total_frames, samples) {
        protect.insert(final_path);
        evict_rack_cache_lru(dir, DEFAULT_MAX_CACHE_BYTES, protect);
    }
}

fn write_rack_stem_cache_sync(
    dir: &Path,
    key: &str,
    channels: usize,
    total_frames: u64,
    samples: &[f64],
    protect: &Mutex<BTreeSet<PathBuf>>,
) {
    if let Some(final_path) = write_rack_stem_file(dir, key, channels, total_frames, samples) {
        let mut guard = protect.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(final_path);
        evict_rack_cache_lru(dir, DEFAULT_MAX_CACHE_BYTES, &guard);
    }
}

fn evict_rack_cache_lru(dir: &Path, max_bytes: u64, protect: &BTreeSet<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some(RACK_STEM_EXT) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        files.push((mtime, len, p));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(mtime, _, _)| *mtime);
    for (_, len, p) in files {
        if total <= max_bytes {
            break;
        }
        if protect.contains(&p) {
            continue;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

// ---- Render command --------------------------------------------------------

struct RenderArgs<'a> {
    input: Option<&'a Path>,
    rack: Option<&'a Path>,
    project_root: Option<&'a Path>,
    output: &'a Path,
    format: Option<OutFormatArg>,
    target_lufs: Option<f64>,
    ceiling_dbtp: Option<f64>,
    window: Option<&'a str>,
    preroll: Option<f64>,
    warmup_ms: u64,
    profile: ProfileArg,
    artic_map: Option<&'a Path>,
    analyze: bool,
    leads: &'a [String],
    no_auto_lead: bool,
    section: &'a str,
    no_cache: bool,
    no_plugin_cache: bool,
    cache_dir: Option<&'a Path>,
    jobs: usize,
    force: bool,
    json: bool,
}

fn collect_dropped_automation_warnings(
    plan: &PlanArtifact,
    active_slots: &[&RackSlotRecord],
    sidecar_bindings: &BTreeMap<String, TrackArticulationBinding>,
) -> Vec<String> {
    let automations = plan.automation_targets();
    if automations.is_empty() {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    for rec in active_slots {
        let SlotTarget::TrackInstrument(node_id) = &rec.target else {
            continue;
        };
        let has_artic_map =
            rec.articulation_map.is_some() || sidecar_bindings.contains_key(node_id);
        for (lane_id, target) in &automations {
            if target.node != *node_id {
                continue;
            }
            // Compiler-synthesized articulation lanes (`__artic_*`) only drive
            // built-in stdlib synth patches; when an external articulation map
            // is bound, those articulations are already translated to MIDI
            // keyswitches/CCs.
            if has_artic_map && lane_id.starts_with("__artic_") {
                continue;
            }
            warnings.push(format!(
                "slot `{node_id}` ({}) ignores score automation `{lane_id}` targeting `{}:{}` — move volume/tone automation to a downstream MaaC node (e.g. core.gain/fx.eq) or MIDI CC",
                rec.plugin_name, target.node, target.port
            ));
        }
    }
    warnings
}

fn collect_partial_lead_burial_warnings(report: &AnalysisReport) -> Vec<String> {
    let mut warnings = Vec::new();
    for source in &report.sources {
        for sec in &source.sections {
            let Some(lead) = &sec.measures.lead else {
                continue;
            };
            // Core `maac::analyze` emits `lead_under` when the section median
            // sits <= -8.5 dB (50%+ buried). Also surface a warning when a
            // substantial share (>= 25% and >= 4 notes) sits under -8.5 dB
            // (for example, when a louder overlapping voice lifts the median
            // while the main melody phrase is still buried).
            if lead.under < 4 || lead.under.saturating_mul(4) < lead.notes {
                continue;
            }
            let already_reported = report.findings.iter().any(|f| {
                f.kind == "lead_under"
                    && f.source == source.port
                    && f.section.as_deref() == Some(sec.section.as_str())
            });
            if already_reported {
                continue;
            }
            let med = lead
                .median_db
                .map(|v| format!("{v:.2} dB"))
                .unwrap_or_else(|| "clear".into());
            let min = lead
                .min_db
                .map(|v| format!("{v:.2} dB"))
                .unwrap_or_else(|| "n/a".into());
            warnings.push(format!(
                "lead `{}` in section `{}` has {}/{} notes under -8.5 dB vs `{}` (median {}, quietest {})",
                source.port, sec.section, lead.under, lead.notes, lead.mix_point, med, min
            ));
        }
    }
    warnings
}

fn resolve_analyze_leads(
    plan: &PlanArtifact,
    cli_leads: &[String],
    active_slots: &[&RackSlotRecord],
    no_auto_lead: bool,
    warnings: &mut Vec<String>,
) -> Result<(Vec<PortRef>, bool), String> {
    let mut explicit_node_ids: Vec<String> = Vec::new();
    for spec in cli_leads {
        if !spec.contains(':') {
            explicit_node_ids.push(spec.clone());
        }
    }
    for rec in active_slots {
        if rec
            .role
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("lead"))
        {
            match &rec.target {
                SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) => {
                    if !explicit_node_ids.contains(node_id) {
                        explicit_node_ids.push(node_id.clone());
                    }
                }
                SlotTarget::MasterInsert => {}
            }
        }
    }

    let mut ports: Vec<PortRef> = Vec::new();
    let mut push_unique = |port: PortRef| {
        if !ports.contains(&port) {
            ports.push(port);
        }
    };

    for spec in cli_leads {
        if let Some((node, port)) = spec.split_once(':') {
            let pr = PortRef::new(node, port)
                .map_err(|e| format!("invalid --lead `{spec}`: {}", e.message))?;
            push_unique(pr);
        } else if let Some(resolved) = resolve_lead_stem_port(plan, spec, &explicit_node_ids) {
            push_unique(resolved);
        } else {
            return Err(format!(
                "--lead `{spec}` did not resolve to a note-playing stem reaching the project output"
            ));
        }
    }

    for rec in active_slots {
        if !rec
            .role
            .as_deref()
            .is_some_and(|r| r.eq_ignore_ascii_case("lead"))
        {
            continue;
        }
        match &rec.target {
            SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) => {
                if let Some(resolved) = resolve_lead_stem_port(plan, node_id, &explicit_node_ids) {
                    push_unique(resolved);
                } else {
                    warnings.push(format!(
                        "rack slot `{node_id}` has role=\"lead\" but does not resolve to a note-playing lead stem"
                    ));
                }
            }
            SlotTarget::MasterInsert => {}
        }
    }

    if !ports.is_empty() {
        return Ok((ports, false));
    }
    if no_auto_lead {
        return Ok((Vec::new(), false));
    }
    let inferred = infer_lead_ports(plan);
    let was_inferred = !inferred.is_empty();
    Ok((inferred, was_inferred))
}

fn cmd_render(args: RenderArgs<'_>) -> Result<(), String> {
    let started = Instant::now();
    check_output_guard(args.output, args.force)?;
    validate_mastering_args(args.target_lufs, args.ceiling_dbtp)?;
    let section_mode =
        SectionMode::parse(args.section).map_err(|e| format!("invalid --section: {e}"))?;

    let entry = args
        .input
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("main.maac"));
    let root = args.project_root.map(Path::to_path_buf).unwrap_or_else(|| {
        entry
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    });
    let bundle = load_bundle(&entry, &root).map_err(|e| format!("failed to load bundle: {e}"))?;
    let limits = args.profile.limits();
    let plan = compile_bundle_artifact_with_limits(&bundle, &limits)
        .map_err(|e| format!("failed to compile {}: {e}", entry.display()))?;
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .map(String::as_str)
        .unwrap_or("");
    let meter = maac::parse(entry_src).ok().and_then(|doc| meter_of(&doc));
    let output_cfg = plan.output();
    let rate = output_cfg.sample_rate_hz;
    let master_channels = usize::from(output_cfg.channels);
    let total_frames = output_cfg.total_frames;

    // Resolve output window & preroll span.
    let parsed_window = args
        .window
        .map(Window::parse)
        .transpose()
        .map_err(|e| format!("invalid --window: {e}"))?;
    let (win_start, win_end) = if let Some(win) = &parsed_window {
        resolve_window_frames(&plan, meter.as_ref(), win, &limits)
            .map_err(|e| format!("failed to resolve --window: {e}"))?
    } else {
        (0, total_frames)
    };
    let preroll_frames = args
        .preroll
        .map(|s| (s.max(0.0) * f64::from(rate)).round() as u64)
        .unwrap_or(0);
    let render_start = if parsed_window.is_some() && args.preroll.is_some() {
        win_start.saturating_sub(preroll_frames)
    } else {
        0
    };
    let render_end = if parsed_window.is_some() {
        win_end
    } else {
        total_frames
    };
    let render_span = RenderSpan {
        start: render_start,
        end: render_end,
    };

    // Load rack file (explicit --rack or auto-discovered <entry>.maac-rack.json).
    let (rack_file_path, rack_file) = if let Some(explicit) = args.rack {
        (
            Some(explicit.to_path_buf()),
            load_rack_file_from_path(explicit)?,
        )
    } else if let Some(found) = load_rack_file(&entry)? {
        (
            Some(crate::plugins::rack_file::rack_path_for(&entry)),
            found,
        )
    } else {
        (None, RackFile::default())
    };
    let rack_base_dir = rack_file_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| entry.parent().filter(|p| !p.as_os_str().is_empty()));

    // Load articulation maps (explicit --artic-map or sidecar <entry>.maac-artic.json).
    let artic_file = if let Some(ap) = args.artic_map {
        Some(ArticulationMapFile::load_from_path(ap)?)
    } else if let Some(sidecar) = sidecar_articulation_path(&entry).filter(|p| p.exists()) {
        Some(ArticulationMapFile::load_from_path(&sidecar)?)
    } else {
        None
    };
    let sidecar_bindings = artic_file
        .as_ref()
        .map(ArticulationMapFile::track_bindings)
        .unwrap_or_default();
    let custom_maps: Vec<ArticulationMap> = artic_file
        .as_ref()
        .map(|f| f.maps.clone())
        .unwrap_or_default();
    let labels = SourceLabelIndex::from_source(entry_src);

    let active_slots: Vec<&RackSlotRecord> =
        rack_file.slots.iter().filter(|s| !s.bypassed).collect();
    let has_master_inserts = active_slots
        .iter()
        .any(|s| s.target == SlotTarget::MasterInsert);

    let mut probe_engine = DspEngine::new_artifact_with_limits(&plan, &limits)
        .map_err(|e| format!("DSP engine init failed: {e}"))?;

    let mut node_inserts_by_target: BTreeMap<String, Vec<&RackSlotRecord>> = BTreeMap::new();
    for rec in &active_slots {
        if let SlotTarget::NodeInsert(node_id) = &rec.target {
            node_inserts_by_target
                .entry(node_id.clone())
                .or_default()
                .push(*rec);
        }
    }
    let mut has_cyclic_node_insert = false;
    for node_id in node_inserts_by_target.keys() {
        if probe_engine.node_channels(node_id).is_none() {
            return Err(format!(
                "rack NodeInsert target node `{node_id}` does not exist in score"
            ));
        }
        if probe_engine.node_topo_position(node_id).is_none() || probe_engine.node_in_cycle(node_id)
        {
            has_cyclic_node_insert = true;
        }
    }
    let use_fast_hybrid = !has_cyclic_node_insert;

    let mut scanned_formats: Vec<PluginFormat> = Vec::new();
    let mut catalog: Vec<PluginDescriptor> = Vec::new();
    let mut resolve_slot_desc = |rec: &RackSlotRecord| -> Result<PluginDescriptor, String> {
        if !scanned_formats.contains(&rec.format) {
            scanned_formats.push(rec.format);
            catalog.extend(scan_installed_plugins_for(&[rec.format]));
        }
        resolve_plugin_descriptor(&rec.plugin_id, Some(rec.format), &catalog)
            .or_else(|_| resolve_plugin_descriptor(&rec.plugin_name, Some(rec.format), &catalog))
            .cloned()
    };

    let maac_cache_cfg = resolve_cli_cache_config(args.no_cache, args.cache_dir);
    let rack_cache_dir =
        resolve_rack_cache_dir(args.no_cache, args.no_plugin_cache, args.cache_dir);

    let mut warnings = collect_dropped_automation_warnings(&plan, &active_slots, &sidecar_bindings);
    let mut slot_summaries = Vec::new();
    let mut maac_cache_stats = StemCacheStats::default();
    let mut full_analysis: Option<AnalysisReport> = None;
    let mut leads_inferred: Option<bool> = None;

    let (resolved_leads, was_inferred) = if args.analyze {
        resolve_analyze_leads(
            &plan,
            args.leads,
            &active_slots,
            args.no_auto_lead,
            &mut warnings,
        )?
    } else {
        (Vec::new(), false)
    };

    let final_samples_vec: Vec<f64> = if use_fast_hybrid {
        // Fast hybrid path (supports TrackInstrument, acyclic NodeInsert chains,
        // per-stage rack-stems cache, Axis 1 MaaC stem cache, and full single-pass
        // `maac::analyze`!):
        // 1) Pre-render (or cache-hit) each external TrackInstrument slot + any
        //    NodeInsert slots chained directly onto that same node.
        // 2) In topological order, capture and process any standalone NodeInsert
        //    chains targeting built-in instruments or mix buses.
        // 3) Inject all replaced stems into DspEngine / `maac::analyze` while
        //    non-replaced built-in instruments & kits still hit Axis 1 stem_cache!
        // 4) Run any external MasterInsert slots in 512-frame chunks.
        let timeline = ScoreTimeline::from_plan(&plan);
        let all_events = if active_slots
            .iter()
            .any(|s| matches!(s.target, SlotTarget::TrackInstrument(_)))
        {
            plan.query_events_score_window_with_limits(
                &output_cfg.score_start_q,
                &output_cfg.score_end_q,
                &limits,
            )
            .map_err(|e| format!("failed to query score events: {}", e.message))?
        } else {
            Vec::new()
        };
        let note_joins = if all_events.is_empty() {
            BTreeMap::new()
        } else {
            plan.note_joins()
        };

        let worker_jobs = resolve_worker_jobs(args.jobs);
        let mut replaced_ids: Vec<String> = Vec::new();
        let mut replaced_bufs: Vec<Vec<f64>> = Vec::new();
        let mut handled_insert_nodes: BTreeSet<String> = BTreeSet::new();
        let rack_protected: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
        // Pool/retain external plugin instances across slots so plugins with
        // shared global worker pools (e.g. Spitfire BBCSO Discover) never cycle
        // global shutdown/re-init (1->0->1) mid-render.
        let mut plugin_pool: BTreeMap<String, Box<dyn PluginInstance>> = BTreeMap::new();
        let mut retained_instances: Vec<Box<dyn PluginInstance>> = Vec::new();
        let span_frames = (render_span.end - render_span.start) as usize;

        // Phase 1A: Prepare all TrackInstrument slots + chained NodeInserts on the
        // main thread (resolve cache hits without plugin scanning, and resolve
        // PluginDescriptors once on the main thread for any cache misses).
        let mut prepared_tracks: Vec<PreparedTrackItem<'_>> = Vec::new();
        for rec in &active_slots {
            let SlotTarget::TrackInstrument(node_id) = &rec.target else {
                continue;
            };
            let ch = probe_engine.node_channels(node_id).ok_or_else(|| {
                format!("rack TrackInstrument target node `{node_id}` does not exist in score")
            })?;
            let state_bytes = resolve_slot_state_bytes(rec, rack_base_dir)?;

            // Resolve articulation binding for this track (slot override > sidecar file).
            let mut slot_custom_maps = custom_maps.clone();
            let slot_binding = if let Some(spec) = &rec.articulation_map {
                let candidate = rack_base_dir
                    .map(|d| d.join(spec))
                    .unwrap_or_else(|| PathBuf::from(spec));
                if candidate.is_file() {
                    let loaded = ArticulationMapFile::load_from_path(&candidate)?;
                    slot_custom_maps.extend(loaded.maps.clone());
                    loaded.track_bindings().get(node_id).cloned()
                } else {
                    let parsed = TrackArticulationBinding::parse_spec(spec)?;
                    if find_articulation_map(&parsed.map_id, &slot_custom_maps).is_none() {
                        return Err(format!(
                            "unknown articulation map `{}` for node `{node_id}` (built-in maps: bbcso_strings, bbcso_winds, uacc_strings, uacc_winds, general_strings)",
                            parsed.map_id
                        ));
                    }
                    Some(parsed)
                }
            } else {
                sidecar_bindings.get(node_id).cloned()
            };

            let cc1_on = rec
                .cc1_from_velocity
                .unwrap_or_else(|| is_orchestral_cc1_plugin(&rec.plugin_name));
            let pb_range = rec
                .pitch_bend_range
                .map(f64::from)
                .unwrap_or(DEFAULT_PITCH_BEND_RANGE_SEMITONES);

            let ev_timeline = build_track_timeline(
                &all_events,
                node_id,
                render_span,
                &timeline,
                slot_binding.as_ref(),
                &slot_custom_maps,
                &labels,
                cc1_on,
                &note_joins,
                f64::from(rate),
                pb_range,
            );

            let slot_t0 = Instant::now();
            let direct_id = (!rec.plugin_id.trim().is_empty()).then_some(rec.plugin_id.as_str());
            let mut resolved_desc: Option<PluginDescriptor> = None;
            let cache_plugin_id = if let Some(id) = direct_id {
                id.to_owned()
            } else {
                let desc = resolve_slot_desc(rec)?;
                let id = desc.id.clone();
                resolved_desc = Some(desc);
                id
            };
            let cache_key = compute_rack_stem_key(
                &cache_plugin_id,
                rec.format,
                rec,
                state_bytes.as_deref(),
                rate,
                ch,
                render_span,
                &plan,
                &ev_timeline,
            );

            let cached_hit_buf = rack_cache_dir.as_deref().and_then(|dir| {
                let hit =
                    read_rack_stem_cache(dir, &cache_key, ch, span_frames as u64, span_frames)?;
                rack_protected
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(dir.join(format!("{cache_key}.{RACK_STEM_EXT}")));
                Some(hit)
            });

            let mut stage = if let Some(hit_buf) = cached_hit_buf {
                let (slot_plugin_id, slot_plugin_name, slot_format) = match resolved_desc {
                    Some(d) => (d.id, d.name, d.format),
                    None => (cache_plugin_id, rec.plugin_name.clone(), rec.format),
                };
                let (peak_dbfs, rms_dbfs) = measure_peak_rms(&hit_buf);
                let silent = peak_dbfs.is_none();
                let mut item_warnings = Vec::new();
                if silent && ev_timeline.musical_note_count > 0 {
                    item_warnings.push(format!(
                        "slot `{node_id}` ({slot_plugin_name}) rendered complete silence despite {} notes — try increasing --warmup-ms or checking preset/CC1",
                        ev_timeline.musical_note_count
                    ));
                }
                let summary = SlotRenderSummary {
                    target: format!("track:{node_id}"),
                    plugin_id: slot_plugin_id,
                    plugin_name: slot_plugin_name,
                    format: slot_format,
                    cached: true,
                    notes: ev_timeline.musical_note_count,
                    keyswitches: ev_timeline.keyswitch_count,
                    cc_events: ev_timeline.cc_count,
                    pitch_bends: ev_timeline.pitch_bend_count,
                    peak_dbfs,
                    rms_dbfs,
                    silent,
                    elapsed_ms: slot_t0.elapsed().as_millis() as u64,
                };
                PreparedTrackStage::Cached {
                    buf: hit_buf,
                    stage_key: cache_key,
                    summary,
                    warnings: item_warnings,
                }
            } else {
                let desc = match resolved_desc.take() {
                    Some(d) => d,
                    None => resolve_slot_desc(rec)?,
                };
                let final_key = if desc.id == cache_plugin_id {
                    cache_key
                } else {
                    compute_rack_stem_key(
                        &desc.id,
                        desc.format,
                        rec,
                        state_bytes.as_deref(),
                        rate,
                        ch,
                        render_span,
                        &plan,
                        &ev_timeline,
                    )
                };
                PreparedTrackStage::Pending {
                    rec,
                    desc,
                    state_bytes,
                    ev_timeline,
                    final_key,
                    precreated: None,
                }
            };

            let (hit_insert_summaries, pending_inserts) =
                if let Some(inserts) = node_inserts_by_target.get(node_id) {
                    handled_insert_nodes.insert(node_id.clone());
                    let current_buf = match &mut stage {
                        PreparedTrackStage::Cached { buf, stage_key, .. } => {
                            Some((std::mem::take(buf), std::mem::take(stage_key)))
                        }
                        PreparedTrackStage::Pending { .. } => None,
                    };
                    let (after_buf, hit_sums, pending) = prepare_node_insert_chain(
                        node_id,
                        inserts,
                        current_buf,
                        ch,
                        span_frames,
                        rate,
                        render_span,
                        rack_base_dir,
                        rack_cache_dir.as_deref(),
                        &plan,
                        &mut resolve_slot_desc,
                        &rack_protected,
                    )?;
                    if let (
                        PreparedTrackStage::Cached { buf, stage_key, .. },
                        Some((new_buf, new_key)),
                    ) = (&mut stage, after_buf)
                    {
                        *buf = new_buf;
                        *stage_key = new_key;
                    }
                    (hit_sums, pending)
                } else {
                    (Vec::new(), Vec::new())
                };

            prepared_tracks.push(PreparedTrackItem {
                node_id: node_id.clone(),
                channels: ch,
                stage,
                hit_insert_summaries,
                pending_inserts,
            });
        }

        // Phase 1B: Execute pending TrackInstruments and chained NodeInserts.
        // Distinct `plugin_id` groups run in parallel up to `worker_jobs`, with
        // disjoint chained-insert plugins (e.g. sfizz -> NeuralAmpModeler)
        // pipelined via channels while same-`plugin_id` slots stay strictly
        // serialized on one thread reusing their pooled instance.
        let mut phase1_results: Vec<Option<CompletedNodeItem>> =
            (0..prepared_tracks.len()).map(|_| None).collect();

        let mut track_groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        let mut insert_item_indices: Vec<usize> = Vec::new();
        let mut insert_item_pids: Vec<BTreeSet<String>> = Vec::new();
        for (idx, item) in prepared_tracks.iter().enumerate() {
            if let PreparedTrackStage::Pending { desc, .. } = &item.stage {
                track_groups.entry(desc.id.clone()).or_default().push(idx);
            }
            if !item.pending_inserts.is_empty() {
                let pids: BTreeSet<String> = item
                    .pending_inserts
                    .iter()
                    .map(|s| s.desc.id.clone())
                    .collect();
                insert_item_indices.push(idx);
                insert_item_pids.push(pids);
            }
        }

        let insert_components: Vec<Vec<usize>> =
            group_disjoint_plugin_components(&insert_item_pids)
                .into_iter()
                .map(|comp| {
                    comp.into_iter()
                        .map(|pos| insert_item_indices[pos])
                        .collect()
                })
                .collect();
        let mut pipelined_components: Vec<Vec<usize>> = Vec::new();
        let mut deferred_components: Vec<Vec<usize>> = Vec::new();
        for comp in insert_components {
            let overlaps_track = comp.iter().any(|&item_idx| {
                prepared_tracks[item_idx]
                    .pending_inserts
                    .iter()
                    .any(|s| track_groups.contains_key(&s.desc.id))
            });
            if overlaps_track {
                deferred_components.push(comp);
            } else {
                pipelined_components.push(comp);
            }
        }

        let parallel_units = track_groups.len() + pipelined_components.len();
        let run_phase1_parallel =
            worker_jobs > 1 && (parallel_units > 1 || deferred_components.len() > 1);

        if !run_phase1_parallel {
            for (idx, item) in prepared_tracks.into_iter().enumerate() {
                let (mut buf, stage_key, mut summaries, mut item_warnings) = match item.stage {
                    PreparedTrackStage::Cached {
                        buf,
                        stage_key,
                        summary,
                        warnings: w,
                    } => {
                        let mut sums = Vec::with_capacity(1 + item.hit_insert_summaries.len());
                        sums.push(summary);
                        sums.extend(item.hit_insert_summaries);
                        (buf, stage_key, sums, w)
                    }
                    PreparedTrackStage::Pending {
                        rec,
                        desc,
                        state_bytes,
                        ev_timeline,
                        final_key,
                        precreated,
                    } => {
                        let (rendered, summary, w) = execute_pending_track_slot(
                            &item.node_id,
                            item.channels,
                            span_frames,
                            rate,
                            render_span,
                            args.warmup_ms,
                            rack_cache_dir.as_deref(),
                            &timeline,
                            rec,
                            &desc,
                            state_bytes.as_deref(),
                            &ev_timeline,
                            &final_key,
                            precreated,
                            &mut plugin_pool,
                            &mut retained_instances,
                            &rack_protected,
                            None,
                        )?;
                        let mut sums = Vec::with_capacity(1 + item.hit_insert_summaries.len());
                        sums.push(summary);
                        sums.extend(item.hit_insert_summaries);
                        (rendered, final_key, sums, w)
                    }
                };
                if !item.pending_inserts.is_empty() {
                    let mut pending_inserts = item.pending_inserts;
                    buf = run_prepared_insert_chain(
                        &item.node_id,
                        &mut pending_inserts,
                        buf,
                        stage_key,
                        item.channels,
                        span_frames,
                        rate,
                        render_span,
                        args.warmup_ms,
                        rack_cache_dir.as_deref(),
                        &plan,
                        &timeline,
                        &mut plugin_pool,
                        &mut retained_instances,
                        &rack_protected,
                        None,
                        &mut summaries,
                        &mut item_warnings,
                    )?;
                }
                phase1_results[idx] = Some(CompletedNodeItem {
                    node_id: item.node_id,
                    buf,
                    summaries,
                    warnings: item_warnings,
                });
            }
        } else {
            let mut item_slots: Vec<Option<PreparedTrackItem<'_>>> =
                prepared_tracks.into_iter().map(Some).collect();
            let mut item_pipe_comp: Vec<Option<usize>> = vec![None; item_slots.len()];
            for (c_idx, comp) in pipelined_components.iter().enumerate() {
                for &item_idx in comp {
                    item_pipe_comp[item_idx] = Some(c_idx);
                }
            }
            let mut item_has_deferred: Vec<bool> = vec![false; item_slots.len()];
            for comp in &deferred_components {
                for &item_idx in comp {
                    item_has_deferred[item_idx] = true;
                }
            }

            // Inside each track `plugin_id` group, render tracks that feed a
            // pipelined insert worker first so downstream inserts (e.g. NAM)
            // begin immediately without sitting idle.
            for group in track_groups.values_mut() {
                group.sort_by_key(|&idx| (item_pipe_comp[idx].is_none(), idx));
            }

            let mut deferred_inputs: BTreeMap<usize, PipelinedInsertMsg> = BTreeMap::new();
            let mut deferred_pending_map: BTreeMap<usize, Vec<PreparedInsertSlot<'_>>> =
                BTreeMap::new();
            for comp in &deferred_components {
                for &item_idx in comp {
                    if let Some(item) = item_slots[item_idx].as_mut() {
                        deferred_pending_map
                            .insert(item_idx, std::mem::take(&mut item.pending_inserts));
                    }
                }
            }

            // Pre-instantiate every plugin needed by Phase 1 workers on the
            // main thread so AUv2/VST3/CLAP (e.g. JUCE v8 BBCSO Discover) always
            // execute both creation and destruction on the main thread while
            // heavy DSP processing runs concurrently on worker threads.
            for item in item_slots.iter_mut().flatten() {
                if let PreparedTrackStage::Pending {
                    desc,
                    state_bytes,
                    precreated,
                    ..
                } = &mut item.stage
                {
                    *precreated = preinstantiate_slot_instance(
                        desc,
                        state_bytes.as_deref(),
                        rate,
                        &mut plugin_pool,
                    )?;
                }
                for slot in &mut item.pending_inserts {
                    slot.precreated = preinstantiate_slot_instance(
                        &slot.desc,
                        slot.state_bytes.as_deref(),
                        rate,
                        &mut plugin_pool,
                    )?;
                }
            }

            let sem = RenderSemaphore::new(worker_jobs);
            let mut first_err: Option<String> = None;

            std::thread::scope(|scope| {
                let mut pipe_txs: Vec<mpsc::Sender<PipelinedInsertMsg>> =
                    Vec::with_capacity(pipelined_components.len());
                let mut pipe_handles = Vec::with_capacity(pipelined_components.len());

                for comp in &pipelined_components {
                    let (tx, rx) = mpsc::channel::<PipelinedInsertMsg>();
                    pipe_txs.push(tx);

                    let mut comp_pending: BTreeMap<usize, Vec<PreparedInsertSlot<'_>>> =
                        BTreeMap::new();
                    let mut comp_pids: BTreeSet<String> = BTreeSet::new();
                    for &item_idx in comp {
                        if let Some(item) = item_slots[item_idx].as_mut() {
                            let pending = std::mem::take(&mut item.pending_inserts);
                            for slot in &pending {
                                comp_pids.insert(slot.desc.id.clone());
                            }
                            comp_pending.insert(item_idx, pending);
                        }
                    }
                    let mut local_pool: BTreeMap<String, Box<dyn PluginInstance>> = BTreeMap::new();
                    for pid in &comp_pids {
                        if let Some(inst) = plugin_pool.remove(pid) {
                            local_pool.insert(pid.clone(), inst);
                        }
                    }

                    let plan_ref = &plan;
                    let timeline_ref = &timeline;
                    let rack_cache_ref = rack_cache_dir.as_deref();
                    let rack_protected_ref = &rack_protected;
                    let sem_ref = &sem;
                    let warmup_ms = args.warmup_ms;

                    pipe_handles.push(scope.spawn(move || {
                        let mut local_retained: Vec<Box<dyn PluginInstance>> = Vec::new();
                        let mut done: Vec<(usize, CompletedNodeItem)> = Vec::new();
                        for mut msg in rx {
                            let mut pending =
                                comp_pending.remove(&msg.item_idx).unwrap_or_default();
                            let processed = run_prepared_insert_chain(
                                &msg.node_id,
                                &mut pending,
                                msg.buf,
                                msg.stage_key,
                                msg.channels,
                                span_frames,
                                rate,
                                render_span,
                                warmup_ms,
                                rack_cache_ref,
                                plan_ref,
                                timeline_ref,
                                &mut local_pool,
                                &mut local_retained,
                                rack_protected_ref,
                                Some(sem_ref),
                                &mut msg.summaries,
                                &mut msg.warnings,
                            );
                            for slot in pending {
                                if let Some(inst) = slot.precreated {
                                    local_retained.push(inst);
                                }
                            }
                            match processed {
                                Ok(buf) => {
                                    done.push((
                                        msg.item_idx,
                                        CompletedNodeItem {
                                            node_id: msg.node_id,
                                            buf,
                                            summaries: msg.summaries,
                                            warnings: msg.warnings,
                                        },
                                    ));
                                }
                                Err(e) => {
                                    for slots in comp_pending.into_values() {
                                        for slot in slots {
                                            if let Some(inst) = slot.precreated {
                                                local_retained.push(inst);
                                            }
                                        }
                                    }
                                    return (Err(e), local_pool, local_retained);
                                }
                            }
                        }
                        for slots in comp_pending.into_values() {
                            for slot in slots {
                                if let Some(inst) = slot.precreated {
                                    local_retained.push(inst);
                                }
                            }
                        }
                        (Ok(done), local_pool, local_retained)
                    }));
                }

                // Dispatch already-cached tracks immediately (either finished,
                // pushed into a pipelined insert channel, or staged for deferred inserts).
                for idx in 0..item_slots.len() {
                    let is_cached = matches!(
                        item_slots[idx].as_ref().map(|i| &i.stage),
                        Some(PreparedTrackStage::Cached { .. })
                    );
                    if !is_cached {
                        continue;
                    }
                    let item = item_slots[idx].take().unwrap();
                    let PreparedTrackStage::Cached {
                        buf,
                        stage_key,
                        summary,
                        warnings: item_warnings,
                    } = item.stage
                    else {
                        unreachable!()
                    };
                    let mut summaries = Vec::with_capacity(1 + item.hit_insert_summaries.len());
                    summaries.push(summary);
                    summaries.extend(item.hit_insert_summaries);
                    if let Some(c_idx) = item_pipe_comp[idx] {
                        let _ = pipe_txs[c_idx].send(PipelinedInsertMsg {
                            item_idx: idx,
                            node_id: item.node_id,
                            channels: item.channels,
                            buf,
                            stage_key,
                            summaries,
                            warnings: item_warnings,
                        });
                    } else if item_has_deferred[idx] {
                        deferred_inputs.insert(
                            idx,
                            PipelinedInsertMsg {
                                item_idx: idx,
                                node_id: item.node_id,
                                channels: item.channels,
                                buf,
                                stage_key,
                                summaries,
                                warnings: item_warnings,
                            },
                        );
                    } else {
                        phase1_results[idx] = Some(CompletedNodeItem {
                            node_id: item.node_id,
                            buf,
                            summaries,
                            warnings: item_warnings,
                        });
                    }
                }

                // Spawn one serialized worker per distinct pending track `plugin_id`.
                let mut track_handles = Vec::with_capacity(track_groups.len());
                for (pid, group_indices) in track_groups {
                    let mut group_jobs = Vec::with_capacity(group_indices.len());
                    for idx in group_indices {
                        let item = item_slots[idx].take().unwrap();
                        let tx_opt = item_pipe_comp[idx].map(|c| pipe_txs[c].clone());
                        let is_deferred = item_has_deferred[idx];
                        group_jobs.push((idx, item, tx_opt, is_deferred));
                    }
                    let mut local_pool: BTreeMap<String, Box<dyn PluginInstance>> = BTreeMap::new();
                    if let Some(inst) = plugin_pool.remove(&pid) {
                        local_pool.insert(pid, inst);
                    }
                    let timeline_ref = &timeline;
                    let rack_cache_ref = rack_cache_dir.as_deref();
                    let rack_protected_ref = &rack_protected;
                    let sem_ref = &sem;
                    let warmup_ms = args.warmup_ms;

                    track_handles.push(scope.spawn(move || {
                        let mut local_retained: Vec<Box<dyn PluginInstance>> = Vec::new();
                        let mut done: Vec<(usize, CompletedNodeItem)> = Vec::new();
                        let mut defer: Vec<PipelinedInsertMsg> = Vec::new();
                        let mut jobs_iter = group_jobs.into_iter();
                        while let Some((idx, item, tx_opt, is_deferred)) = jobs_iter.next() {
                            let PreparedTrackStage::Pending {
                                rec,
                                desc,
                                state_bytes,
                                ev_timeline,
                                final_key,
                                precreated,
                            } = item.stage
                            else {
                                unreachable!()
                            };
                            let rendered_res = execute_pending_track_slot(
                                &item.node_id,
                                item.channels,
                                span_frames,
                                rate,
                                render_span,
                                warmup_ms,
                                rack_cache_ref,
                                timeline_ref,
                                rec,
                                &desc,
                                state_bytes.as_deref(),
                                &ev_timeline,
                                &final_key,
                                precreated,
                                &mut local_pool,
                                &mut local_retained,
                                rack_protected_ref,
                                Some(sem_ref),
                            );
                            match rendered_res {
                                Ok((buf, summary, item_warnings)) => {
                                    let mut summaries =
                                        Vec::with_capacity(1 + item.hit_insert_summaries.len());
                                    summaries.push(summary);
                                    summaries.extend(item.hit_insert_summaries);
                                    if let Some(tx) = tx_opt {
                                        let _ = tx.send(PipelinedInsertMsg {
                                            item_idx: idx,
                                            node_id: item.node_id,
                                            channels: item.channels,
                                            buf,
                                            stage_key: final_key,
                                            summaries,
                                            warnings: item_warnings,
                                        });
                                    } else if is_deferred {
                                        defer.push(PipelinedInsertMsg {
                                            item_idx: idx,
                                            node_id: item.node_id,
                                            channels: item.channels,
                                            buf,
                                            stage_key: final_key,
                                            summaries,
                                            warnings: item_warnings,
                                        });
                                    } else {
                                        done.push((
                                            idx,
                                            CompletedNodeItem {
                                                node_id: item.node_id,
                                                buf,
                                                summaries,
                                                warnings: item_warnings,
                                            },
                                        ));
                                    }
                                }
                                Err(e) => {
                                    for (_, rem_item, _, _) in jobs_iter {
                                        if let PreparedTrackStage::Pending {
                                            precreated: Some(inst),
                                            ..
                                        } = rem_item.stage
                                        {
                                            local_retained.push(inst);
                                        }
                                    }
                                    return (Err(e), local_pool, local_retained);
                                }
                            }
                        }
                        (Ok((done, defer)), local_pool, local_retained)
                    }));
                }

                // Drop main-thread sender copies so insert channels close cleanly
                // as soon as all track workers finish.
                drop(pipe_txs);

                for handle in track_handles {
                    let (res, local_pool, local_retained) =
                        handle.join().expect("track render worker panicked");
                    merge_plugin_pools(
                        &mut plugin_pool,
                        &mut retained_instances,
                        local_pool,
                        local_retained,
                    );
                    match res {
                        Ok((done, defer)) => {
                            for (idx, item) in done {
                                phase1_results[idx] = Some(item);
                            }
                            for msg in defer {
                                deferred_inputs.insert(msg.item_idx, msg);
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                for handle in pipe_handles {
                    let (res, local_pool, local_retained) =
                        handle.join().expect("insert pipeline worker panicked");
                    merge_plugin_pools(
                        &mut plugin_pool,
                        &mut retained_instances,
                        local_pool,
                        local_retained,
                    );
                    match res {
                        Ok(done) => {
                            for (idx, item) in done {
                                phase1_results[idx] = Some(item);
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
            });

            if let Some(e) = first_err {
                return Err(e);
            }

            // Run any deferred chained-insert components (ones that shared a
            // `plugin_id` with a pending TrackInstrument) now that track pools
            // are returned.
            if !deferred_components.is_empty() {
                run_disjoint_insert_components(
                    &deferred_components,
                    &mut deferred_inputs,
                    &mut deferred_pending_map,
                    &mut phase1_results,
                    worker_jobs,
                    span_frames,
                    rate,
                    render_span,
                    args.warmup_ms,
                    rack_cache_dir.as_deref(),
                    &plan,
                    &timeline,
                    &mut plugin_pool,
                    &mut retained_instances,
                    &rack_protected,
                )?;
            }
        }

        for done in phase1_results.into_iter().flatten() {
            slot_summaries.extend(done.summaries);
            warnings.extend(done.warnings);
            replaced_ids.push(done.node_id);
            replaced_bufs.push(done.buf);
        }

        // Phase 2: Standalone NodeInsert chains targeting built-in synths or buses,
        // batched into topological dependency waves so independent buses (e.g.
        // parallel reverb sends) are captured in a single pruned DspEngine pass
        // and processed concurrently across disjoint `plugin_id` groups.
        let mut standalone_inserts: Vec<(usize, String, &[&RackSlotRecord])> =
            node_inserts_by_target
                .iter()
                .filter(|(node_id, _)| !handled_insert_nodes.contains(node_id.as_str()))
                .filter_map(|(node_id, slots)| {
                    probe_engine
                        .node_topo_position(node_id)
                        .map(|pos| (pos, node_id.clone(), slots.as_slice()))
                })
                .collect();
        standalone_inserts.sort_by_key(|(pos, _, _)| *pos);

        let standalone_waves = partition_standalone_waves(&probe_engine, standalone_inserts);
        for wave in standalone_waves {
            let mut wave_ports: Vec<PortRef> = Vec::with_capacity(wave.len());
            let mut wave_channels: Vec<usize> = Vec::with_capacity(wave.len());
            for (node_id, _) in &wave {
                let ch = probe_engine.node_channels(node_id).ok_or_else(|| {
                    format!("rack NodeInsert target node `{node_id}` does not exist in score")
                })?;
                let port = PortRef::new(node_id, "out").map_err(|e| {
                    format!("invalid NodeInsert port `{node_id}:out`: {}", e.message)
                })?;
                wave_ports.push(port);
                wave_channels.push(ch);
            }

            let (cap_res, _) = with_active_cache(maac_cache_cfg.clone(), || {
                let mut captured: Vec<Vec<f64>> = wave_channels
                    .iter()
                    .map(|&ch| Vec::with_capacity(span_frames * ch))
                    .collect();
                probe_engine
                    .render_ports_span_with_node_replacements(
                        &wave_ports,
                        render_span,
                        &replaced_ids,
                        |pos, frame_index, dst| {
                            let offset = (frame_index - render_span.start) as usize;
                            let rch = dst.len();
                            let src = &replaced_bufs[pos][offset * rch..(offset + 1) * rch];
                            dst.copy_from_slice(src);
                            Ok(())
                        },
                        |outputs| {
                            for (buf, frame) in captured.iter_mut().zip(outputs.iter()) {
                                buf.extend_from_slice(frame);
                            }
                            Ok(())
                        },
                    )
                    .map_err(|e| {
                        let names: Vec<&str> = wave.iter().map(|(id, _)| id.as_str()).collect();
                        format!(
                            "failed to capture NodeInsert inputs [{}]: {e}",
                            names.join(", ")
                        )
                    })?;
                Ok::<Vec<Vec<f64>>, String>(captured)
            });
            let captured_bufs = cap_res?;

            let mut wave_results: Vec<Option<CompletedNodeItem>> =
                (0..wave.len()).map(|_| None).collect();
            let mut wave_pending_inputs: BTreeMap<usize, PipelinedInsertMsg> = BTreeMap::new();
            let mut wave_pending_slots: BTreeMap<usize, Vec<PreparedInsertSlot<'_>>> =
                BTreeMap::new();
            let mut pending_indices: Vec<usize> = Vec::new();
            let mut pending_pids: Vec<BTreeSet<String>> = Vec::new();

            for (idx, (((node_id, inserts), ch), captured)) in wave
                .into_iter()
                .zip(wave_channels)
                .zip(captured_bufs)
                .enumerate()
            {
                let upstream_key = hash_f64_buffer_hex(&captured);
                let (after_buf, hit_sums, pending) = prepare_node_insert_chain(
                    &node_id,
                    inserts,
                    Some((captured, upstream_key)),
                    ch,
                    span_frames,
                    rate,
                    render_span,
                    rack_base_dir,
                    rack_cache_dir.as_deref(),
                    &plan,
                    &mut resolve_slot_desc,
                    &rack_protected,
                )?;
                let (buf, stage_key) = after_buf.expect("wave input buffer present");
                if pending.is_empty() {
                    wave_results[idx] = Some(CompletedNodeItem {
                        node_id,
                        buf,
                        summaries: hit_sums,
                        warnings: Vec::new(),
                    });
                } else {
                    let pids: BTreeSet<String> =
                        pending.iter().map(|s| s.desc.id.clone()).collect();
                    pending_indices.push(idx);
                    pending_pids.push(pids);
                    wave_pending_slots.insert(idx, pending);
                    wave_pending_inputs.insert(
                        idx,
                        PipelinedInsertMsg {
                            item_idx: idx,
                            node_id,
                            channels: ch,
                            buf,
                            stage_key,
                            summaries: hit_sums,
                            warnings: Vec::new(),
                        },
                    );
                }
            }

            if !pending_indices.is_empty() {
                let components: Vec<Vec<usize>> = group_disjoint_plugin_components(&pending_pids)
                    .into_iter()
                    .map(|comp| comp.into_iter().map(|pos| pending_indices[pos]).collect())
                    .collect();
                run_disjoint_insert_components(
                    &components,
                    &mut wave_pending_inputs,
                    &mut wave_pending_slots,
                    &mut wave_results,
                    worker_jobs,
                    span_frames,
                    rate,
                    render_span,
                    args.warmup_ms,
                    rack_cache_dir.as_deref(),
                    &plan,
                    &timeline,
                    &mut plugin_pool,
                    &mut retained_instances,
                    &rack_protected,
                )?;
            }

            for done in wave_results.into_iter().flatten() {
                slot_summaries.extend(done.summaries);
                warnings.extend(done.warnings);
                replaced_ids.push(done.node_id);
                replaced_bufs.push(done.buf);
            }
        }

        // Run MaaC graph with external track buffers injected & Axis 1 stem_cache active!
        if args.analyze && !has_master_inserts {
            let analyze_opts = AnalyzeOptions {
                sections: section_mode,
                window: parsed_window.clone(),
                preroll_seconds: args.preroll,
                leads: resolved_leads,
                ..AnalyzeOptions::default()
            };
            let (res, stats) = with_active_cache(maac_cache_cfg, || {
                analyze_artifact_with_pcm_and_node_replacements(
                    &plan,
                    meter.as_ref(),
                    &analyze_opts,
                    false,
                    &limits,
                    &replaced_ids,
                    |pos, frame_index, dst| {
                        let offset = (frame_index - render_span.start) as usize;
                        let ch = dst.len();
                        let src = &replaced_bufs[pos][offset * ch..(offset + 1) * ch];
                        dst.copy_from_slice(src);
                        Ok(())
                    },
                )
                .map_err(|e| format!("hybrid DSP render/analyze failed: {e}"))
            });
            maac_cache_stats = stats;
            let (report, pcm) = res?;
            if !report.leads.is_empty() {
                leads_inferred = Some(was_inferred);
            }
            warnings.extend(collect_partial_lead_burial_warnings(&report));
            full_analysis = Some(report);
            pcm
        } else {
            let (mix_res, stats) = with_active_cache(maac_cache_cfg.clone(), || {
                let mut out = Vec::with_capacity(span_frames * master_channels);
                probe_engine
                    .render_span_with_node_replacements(
                        render_span,
                        &replaced_ids,
                        |pos, frame_index, dst| {
                            let offset = (frame_index - render_span.start) as usize;
                            let ch = dst.len();
                            let src = &replaced_bufs[pos][offset * ch..(offset + 1) * ch];
                            dst.copy_from_slice(src);
                            Ok(())
                        },
                        |frame| {
                            out.extend_from_slice(frame);
                            Ok(())
                        },
                    )
                    .map_err(|e| format!("hybrid DSP render failed: {e}"))?;
                Ok::<Vec<f64>, String>(out)
            });
            maac_cache_stats = stats;
            let mut mix_buf = mix_res?;

            if args.analyze && has_master_inserts {
                let analyze_opts = AnalyzeOptions {
                    sections: section_mode,
                    window: parsed_window.clone(),
                    preroll_seconds: args.preroll,
                    leads: resolved_leads,
                    ..AnalyzeOptions::default()
                };
                let (report_res, _) = with_active_cache(maac_cache_cfg, || {
                    analyze_artifact_with_node_replacements(
                        &plan,
                        meter.as_ref(),
                        &analyze_opts,
                        &limits,
                        &replaced_ids,
                        |pos, frame_index, dst| {
                            let offset = (frame_index - render_span.start) as usize;
                            let ch = dst.len();
                            let src = &replaced_bufs[pos][offset * ch..(offset + 1) * ch];
                            dst.copy_from_slice(src);
                            Ok(())
                        },
                    )
                    .map_err(|e| format!("hybrid graph analysis failed: {e}"))
                });
                let report = report_res?;
                if !report.leads.is_empty() {
                    leads_inferred = Some(was_inferred);
                }
                warnings.extend(collect_partial_lead_burial_warnings(&report));
                full_analysis = Some(report);
                warnings.push(
                    "full_analysis reflects pre-MasterInsert graph sources while `analysis` loudness reflects post-MasterInsert output"
                        .into(),
                );
            }

            // Apply any external MasterInsert slots in order over `render_span`.
            for rec in &active_slots {
                if rec.target != SlotTarget::MasterInsert {
                    continue;
                }
                let slot_t0 = Instant::now();
                let desc = resolve_slot_desc(rec)?;
                let state_bytes = resolve_slot_state_bytes(rec, rack_base_dir)?;
                let mut inst = instantiate_plugin(&desc, f64::from(rate), BLOCK_FRAMES)?;
                inst.set_offline_render(true);
                if let Some(sb) = &state_bytes {
                    inst.load_state(sb)?;
                }
                for (&pid, &val) in &rec.params {
                    inst.set_param(pid, val);
                }
                warnings.extend(apply_named_params(&mut *inst, &rec.named_params));
                let mut param_lanes = resolve_param_automations(
                    &*inst,
                    &rec.param_automations,
                    &timeline,
                    &mut warnings,
                );
                apply_param_automations_at_frame(&mut *inst, &mut param_lanes, render_span.start);
                warmup_plugin(
                    &mut *inst,
                    rec.warmup_ms.unwrap_or(args.warmup_ms.min(500)),
                    f64::from(rate),
                );
                let mut cursor = 0usize;
                while cursor < span_frames {
                    let n = BLOCK_FRAMES.min(span_frames - cursor);
                    let frame_pos = render_span.start + cursor as u64;
                    apply_param_automations_at_frame(&mut *inst, &mut param_lanes, frame_pos);
                    let ctx = HostBlockContext {
                        start_frame: frame_pos,
                        frames: n,
                        sample_rate_hz: f64::from(rate),
                        tempo_bpm: timeline.bpm_at_frame(frame_pos),
                    };
                    let slice =
                        &mut mix_buf[cursor * master_channels..(cursor + n) * master_channels];
                    inst.process_effect(ctx, master_channels, slice);
                    cursor += n;
                }
                if let Some(db) = rec.gain_db.filter(|v| v.is_finite() && *v != 0.0) {
                    let gain = 10.0_f64.powf(f64::from(db) / 20.0);
                    for s in &mut mix_buf {
                        *s *= gain;
                    }
                }
                let (peak_dbfs, rms_dbfs) = measure_peak_rms(&mix_buf);
                slot_summaries.push(SlotRenderSummary {
                    target: "master".into(),
                    plugin_id: desc.id,
                    plugin_name: desc.name,
                    format: desc.format,
                    cached: false,
                    notes: 0,
                    keyswitches: 0,
                    cc_events: 0,
                    pitch_bends: 0,
                    peak_dbfs,
                    rms_dbfs,
                    silent: peak_dbfs.is_none(),
                    elapsed_ms: slot_t0.elapsed().as_millis() as u64,
                });
            }
            let slice_start =
                (win_start.saturating_sub(render_span.start)) as usize * master_channels;
            let slice_end = (win_end.saturating_sub(render_span.start)) as usize * master_channels;
            mix_buf[slice_start..slice_end.min(mix_buf.len())].to_vec()
        }
    } else {
        if args.analyze {
            warnings.push(
                "full per-source `maac::analyze` is skipped because a NodeInsert targets a feedback delay cycle (using whole-mix loudness summary only)"
                    .into(),
            );
        }
        // Fallback path only when a NodeInsert lies on a feedback delay cycle:
        // use DspEngine::render_chunk_with_host.
        let mut host_rack = HostRack::new(f64::from(rate), BLOCK_FRAMES);
        for rec in &active_slots {
            let desc = resolve_slot_desc(rec)?;
            let mut inst = instantiate_plugin(&desc, f64::from(rate), BLOCK_FRAMES)?;
            inst.set_offline_render(true);
            if let Some(sb) = resolve_slot_state_bytes(rec, rack_base_dir)? {
                inst.load_state(&sb)?;
            }
            for (&pid, &val) in &rec.params {
                inst.set_param(pid, val);
            }
            warnings.extend(apply_named_params(&mut *inst, &rec.named_params));
            warmup_plugin(
                &mut *inst,
                rec.warmup_ms.unwrap_or(args.warmup_ms),
                f64::from(rate),
            );
            let target_str = match &rec.target {
                SlotTarget::TrackInstrument(n) => format!("track:{n}"),
                SlotTarget::NodeInsert(n) => format!("insert:{n}"),
                SlotTarget::MasterInsert => "master".into(),
            };
            slot_summaries.push(SlotRenderSummary {
                target: target_str,
                plugin_id: desc.id,
                plugin_name: desc.name,
                format: desc.format,
                cached: false,
                notes: 0,
                keyswitches: 0,
                cc_events: 0,
                pitch_bends: 0,
                peak_dbfs: None,
                rms_dbfs: None,
                silent: false,
                elapsed_ms: 0,
            });
            host_rack.insert_instance(rec.target.clone(), inst);
        }
        let mut engine = DspEngine::new_artifact_with_limits(&plan, &limits)
            .map_err(|e| format!("DSP engine init failed: {e}"))?;
        let span_frames = (render_span.end - render_span.start) as usize;
        let mut out = Vec::with_capacity(span_frames * master_channels);
        let mut pos = render_span.start;
        while pos < render_span.end {
            let end = (pos + BLOCK_FRAMES as u64).min(render_span.end);
            let chunk = RenderSpan { start: pos, end };
            let cb = |frame: &[f64]| {
                out.extend_from_slice(frame);
                Ok(())
            };
            if render_span.start > 0 {
                engine
                    .render_preview_chunk_with_host(chunk, &mut host_rack, cb)
                    .map_err(|e| format!("host preview render failed: {e}"))?;
            } else {
                engine
                    .render_chunk_with_host(chunk, &mut host_rack, cb)
                    .map_err(|e| format!("host render failed: {e}"))?;
            }
            pos = end;
        }
        let slice_start = (win_start.saturating_sub(render_span.start)) as usize * master_channels;
        let slice_end = (win_end.saturating_sub(render_span.start)) as usize * master_channels;
        out[slice_start..slice_end.min(out.len())].to_vec()
    };

    let (final_samples_vec, mastering) =
        if args.target_lufs.is_some() || args.ceiling_dbtp.is_some() {
            let (mastered, summary) = apply_mastering(
                &final_samples_vec,
                rate,
                master_channels,
                args.target_lufs,
                args.ceiling_dbtp,
                &mut warnings,
            )?;
            (mastered, Some(summary))
        } else {
            (final_samples_vec, None)
        };

    let final_samples = final_samples_vec.as_slice();
    let final_frames = (final_samples.len() / master_channels) as u64;

    let out_format = args.format.unwrap_or_else(|| {
        if args
            .output
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("ogg"))
        {
            OutFormatArg::Ogg
        } else {
            OutFormatArg::Float32
        }
    });
    write_audio_output(
        args.output,
        out_format,
        rate,
        master_channels,
        final_samples,
    )?;

    let analysis = if args.analyze {
        if let Some(m) = &mastering {
            Some(MixAnalysisSummary {
                integrated_lufs: m.post_lufs,
                true_peak_dbtp: m.post_true_peak_dbtp,
                sample_peak_dbfs: m.post_sample_peak_dbfs,
                clipped_samples: m.post_clipped_samples,
            })
        } else if !has_master_inserts {
            if let Some(whole) = full_analysis
                .as_ref()
                .and_then(|r| r.sources.first())
                .map(|s| &s.whole)
            {
                Some(MixAnalysisSummary {
                    integrated_lufs: whole.integrated_lufs,
                    true_peak_dbtp: whole.true_peak_dbtp,
                    sample_peak_dbfs: whole.sample_peak_dbfs,
                    clipped_samples: whole.clipped_samples as usize,
                })
            } else {
                Some(analyze_buffer(final_samples, rate, master_channels)?)
            }
        } else {
            Some(analyze_buffer(final_samples, rate, master_channels)?)
        }
    } else {
        None
    };

    let fmt_str = match out_format {
        OutFormatArg::Float32 => "float32",
        OutFormatArg::Pcm16 => "pcm16",
        OutFormatArg::Pcm24 => "pcm24",
        OutFormatArg::Ogg => "ogg",
    };
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let seconds = final_frames as f64 / f64::from(rate);

    if args.json {
        let out = RenderOutput {
            ok: true,
            input: entry.display().to_string(),
            output: args.output.display().to_string(),
            format: fmt_str.into(),
            sample_rate_hz: rate,
            channels: master_channels,
            frames: final_frames,
            seconds,
            elapsed_ms,
            rack_file: rack_file_path.map(|p| p.display().to_string()),
            external_slots: slot_summaries,
            maac_stem_cache: (!maac_cache_stats.is_empty()).then_some(maac_cache_stats),
            mastering,
            analysis,
            leads_inferred,
            full_analysis,
            warnings,
        };
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "render {} -> {} ({:.2}s, {} frames, {}, {:.2}s wall)",
            entry.display(),
            args.output.display(),
            seconds,
            final_frames,
            fmt_str,
            elapsed_ms as f64 / 1000.0
        );
        if !maac_cache_stats.is_empty() {
            println!(
                "  maac stem cache: {}/{} built-in stems reused",
                maac_cache_stats.hits,
                maac_cache_stats.total()
            );
        }
        for s in &slot_summaries {
            let pk = s
                .peak_dbfs
                .map(|db| format!("{db:.1} dBFS"))
                .unwrap_or_else(|| "SILENT".into());
            let tag = if s.cached { "cached" } else { "rendered" };
            println!(
                "  {} [{}] {} | {} ({:.2}s) | {} notes, {} ks, {} cc | peak {}",
                s.target,
                s.format.label(),
                s.plugin_name,
                tag,
                s.elapsed_ms as f64 / 1000.0,
                s.notes,
                s.keyswitches,
                s.cc_events,
                pk
            );
        }
        if let Some(m) = &mastering {
            let pre_l = m
                .pre_lufs
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "n/a".into());
            let post_l = m
                .post_lufs
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "n/a".into());
            let post_tp = m
                .post_true_peak_dbtp
                .map(|v| format!("{v:.2} dBTP"))
                .unwrap_or_else(|| "n/a".into());
            let mode = if m.limited {
                format!("limited, maxGR -{:.2} dB", m.max_gain_reduction_db)
            } else {
                "linear, 0 limiting".into()
            };
            println!(
                "  mastering: {} -> {} LUFS | gain {:+.2} dB | ceiling {:.2} dBTP | {} | TP {} | clips {}",
                pre_l,
                post_l,
                m.applied_gain_db,
                m.ceiling_dbtp,
                mode,
                post_tp,
                m.post_clipped_samples
            );
        }
        if let Some(a) = &analysis {
            let lufs = a
                .integrated_lufs
                .map(|v| format!("{v:.2} LUFS"))
                .unwrap_or_else(|| "n/a".into());
            let tp = a
                .true_peak_dbtp
                .map(|v| format!("{v:.2} dBTP"))
                .unwrap_or_else(|| "n/a".into());
            println!(
                "  mix: {} | true peak {} | clips {}",
                lufs, tp, a.clipped_samples
            );
        }
        if let Some(report) = &full_analysis {
            if let Some(out_src) = report.sources.first() {
                if !out_src.sections.is_empty() {
                    println!("  sections ({}):", out_src.sections.len());
                    for sec in &out_src.sections {
                        let lufs = sec
                            .measures
                            .integrated_lufs
                            .map(|v| format!("{v:.2} LUFS"))
                            .unwrap_or_else(|| "n/a".into());
                        let tp = sec
                            .measures
                            .true_peak_dbtp
                            .map(|v| format!("{v:.2} dBTP"))
                            .unwrap_or_else(|| "n/a".into());
                        let bal = sec
                            .measures
                            .stereo
                            .as_ref()
                            .and_then(|s| s.balance_db)
                            .map(|v| format!("{v:+.2} dB"))
                            .unwrap_or_else(|| "n/a".into());
                        let sm = sec
                            .measures
                            .stereo
                            .as_ref()
                            .and_then(|s| s.side_to_mid_db)
                            .map(|v| format!("{v:.2} dB"))
                            .unwrap_or_else(|| "n/a".into());
                        println!(
                            "    {:<14} {} | TP {} | bal {} | S/M {}",
                            sec.section, lufs, tp, bal, sm
                        );
                    }
                }
            }
            if !report.leads.is_empty() {
                let tag = if leads_inferred == Some(true) {
                    " (auto-inferred)"
                } else {
                    ""
                };
                println!("  leads{tag}: {}", report.leads.join(", "));
                for source in &report.sources {
                    if !report.leads.contains(&source.port) {
                        continue;
                    }
                    for sec in &source.sections {
                        if let Some(lead) = &sec.measures.lead {
                            let med = lead
                                .median_db
                                .map(|v| format!("{v:+.2} dB"))
                                .unwrap_or_else(|| "clear".into());
                            let min = lead
                                .min_db
                                .map(|v| format!("{v:+.2} dB"))
                                .unwrap_or_else(|| "n/a".into());
                            println!(
                                "    lead {} [{}] vs {}: median {}, min {}, {}/{} under -8.5 dB",
                                source.port,
                                sec.section,
                                lead.mix_point,
                                med,
                                min,
                                lead.under,
                                lead.notes
                            );
                        }
                    }
                }
            }
            if report.findings.is_empty() {
                println!("  findings: 0");
            } else {
                println!("  findings ({}):", report.findings.len());
                for f in &report.findings {
                    let sec = f
                        .section
                        .as_deref()
                        .map(|s| format!(" [{s}]"))
                        .unwrap_or_default();
                    println!(
                        "    [{}] {} ({}){}: {}",
                        f.severity, f.kind, f.source, sec, f.message
                    );
                }
            }
        }
        for w in &warnings {
            println!("  warning: {w}");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_external_instrument_slot(
    desc: &PluginDescriptor,
    rec: &RackSlotRecord,
    state_bytes: Option<&[u8]>,
    default_warmup_ms: u64,
    rate: u32,
    channels: usize,
    span: RenderSpan,
    timeline: &ScoreTimeline,
    ev_timeline: &TrackEventTimeline,
    precreated: Option<Box<dyn PluginInstance>>,
    plugin_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
    retained_instances: &mut Vec<Box<dyn PluginInstance>>,
    warnings: &mut Vec<String>,
) -> Result<Vec<f64>, String> {
    let reuse_pooled = state_bytes.is_some();
    let mut param_lanes;
    let mut inst = {
        let _init_guard = PLUGIN_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut inst = if let Some(existing) = precreated {
            existing
        } else if reuse_pooled {
            if let Some(mut existing) = plugin_pool.remove(&desc.id) {
                existing.reset();
                existing
            } else {
                instantiate_plugin(desc, f64::from(rate), BLOCK_FRAMES)?
            }
        } else {
            instantiate_plugin(desc, f64::from(rate), BLOCK_FRAMES)?
        };
        inst.set_offline_render(true);
        if let Some(sb) = state_bytes {
            inst.load_state(sb)?;
        }
        for (&pid, &val) in &rec.params {
            inst.set_param(pid, val);
        }
        warnings.extend(apply_named_params(&mut *inst, &rec.named_params));
        param_lanes = resolve_param_automations(&*inst, &rec.param_automations, timeline, warnings);
        apply_param_automations_at_frame(&mut *inst, &mut param_lanes, span.start);
        inst
    };
    warmup_plugin(
        &mut *inst,
        rec.warmup_ms.unwrap_or(default_warmup_ms),
        f64::from(rate),
    );
    let out = render_instance_over_span_with_automations(
        &mut *inst,
        f64::from(rate),
        channels,
        span,
        timeline,
        ev_timeline,
        rec.gain_db,
        &mut param_lanes,
    );
    inst.reset();
    if !plugin_pool.contains_key(&desc.id) {
        plugin_pool.insert(desc.id.clone(), inst);
    } else {
        retained_instances.push(inst);
    }
    Ok(out)
}

enum PreparedTrackStage<'a> {
    Cached {
        buf: Vec<f64>,
        stage_key: String,
        summary: SlotRenderSummary,
        warnings: Vec<String>,
    },
    Pending {
        rec: &'a RackSlotRecord,
        desc: PluginDescriptor,
        state_bytes: Option<Vec<u8>>,
        ev_timeline: TrackEventTimeline,
        final_key: String,
        precreated: Option<Box<dyn PluginInstance>>,
    },
}

struct PreparedTrackItem<'a> {
    node_id: String,
    channels: usize,
    stage: PreparedTrackStage<'a>,
    hit_insert_summaries: Vec<SlotRenderSummary>,
    pending_inserts: Vec<PreparedInsertSlot<'a>>,
}

struct PreparedInsertSlot<'a> {
    rec: &'a RackSlotRecord,
    desc: PluginDescriptor,
    state_bytes: Option<Vec<u8>>,
    cache_plugin_id: String,
    precreated: Option<Box<dyn PluginInstance>>,
}

/// Pre-instantiate an external plugin on the main thread before spawning worker
/// threads so plugins with main-thread creation/disposal affinity (e.g. JUCE v8
/// AUv2 instruments such as Spitfire BBCSO Discover) never deadlock on drop.
fn preinstantiate_slot_instance(
    desc: &PluginDescriptor,
    state_bytes: Option<&[u8]>,
    rate: u32,
    plugin_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
) -> Result<Option<Box<dyn PluginInstance>>, String> {
    if state_bytes.is_some() {
        if !plugin_pool.contains_key(&desc.id) {
            let inst = instantiate_plugin(desc, f64::from(rate), BLOCK_FRAMES)?;
            plugin_pool.insert(desc.id.clone(), inst);
        }
        Ok(None)
    } else {
        Ok(Some(instantiate_plugin(
            desc,
            f64::from(rate),
            BLOCK_FRAMES,
        )?))
    }
}

struct PipelinedInsertMsg {
    item_idx: usize,
    node_id: String,
    channels: usize,
    buf: Vec<f64>,
    stage_key: String,
    summaries: Vec<SlotRenderSummary>,
    warnings: Vec<String>,
}

struct CompletedNodeItem {
    node_id: String,
    buf: Vec<f64>,
    summaries: Vec<SlotRenderSummary>,
    warnings: Vec<String>,
}

fn merge_plugin_pools(
    dst_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
    dst_retained: &mut Vec<Box<dyn PluginInstance>>,
    src_pool: BTreeMap<String, Box<dyn PluginInstance>>,
    src_retained: Vec<Box<dyn PluginInstance>>,
) {
    for (pid, inst) in src_pool {
        if let std::collections::btree_map::Entry::Vacant(e) = dst_pool.entry(pid) {
            e.insert(inst);
        } else {
            dst_retained.push(inst);
        }
    }
    dst_retained.extend(src_retained);
}

/// Partition topologically sorted standalone `NodeInsert` targets into waves
/// such that no target in a wave reaches any other target in the same wave.
fn partition_standalone_waves<'a>(
    probe_engine: &DspEngine<'_>,
    standalone: Vec<(usize, String, &'a [&'a RackSlotRecord])>,
) -> Vec<Vec<(String, &'a [&'a RackSlotRecord])>> {
    let mut waves: Vec<Vec<(String, &'a [&'a RackSlotRecord])>> = Vec::new();
    let mut placed: Vec<(usize, String)> = Vec::with_capacity(standalone.len());
    for (_, node_id, inserts) in standalone {
        let mut wave_idx = 0usize;
        for (prev_wave, prev_id) in &placed {
            if probe_engine.node_reaches(prev_id, &node_id) {
                wave_idx = wave_idx.max(prev_wave + 1);
            }
        }
        while waves.len() <= wave_idx {
            waves.push(Vec::new());
        }
        waves[wave_idx].push((node_id.clone(), inserts));
        placed.push((wave_idx, node_id));
    }
    waves
}

/// Group items into connected components whose `plugin_id` sets are pairwise
/// disjoint, preserving ascending item index order within each component and
/// ordering components by their minimum item index.
fn group_disjoint_plugin_components(item_plugins: &[BTreeSet<String>]) -> Vec<Vec<usize>> {
    let n = item_plugins.len();
    if n == 0 {
        return Vec::new();
    }
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut owner: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, pids) in item_plugins.iter().enumerate() {
        for pid in pids {
            if let Some(&prev) = owner.get(pid.as_str()) {
                let ra = find(&mut parent, prev);
                let rb = find(&mut parent, idx);
                if ra != rb {
                    parent[rb] = ra;
                }
            } else {
                owner.insert(pid.as_str(), idx);
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..n {
        let root = find(&mut parent, idx);
        groups.entry(root).or_default().push(idx);
    }
    let mut out: Vec<Vec<usize>> = groups.into_values().collect();
    out.sort_by_key(|g| g[0]);
    out
}

#[allow(clippy::too_many_arguments)]
fn execute_pending_track_slot(
    node_id: &str,
    channels: usize,
    span_frames: usize,
    rate: u32,
    render_span: RenderSpan,
    default_warmup_ms: u64,
    rack_cache_dir: Option<&Path>,
    timeline: &ScoreTimeline,
    rec: &RackSlotRecord,
    desc: &PluginDescriptor,
    state_bytes: Option<&[u8]>,
    ev_timeline: &TrackEventTimeline,
    final_key: &str,
    precreated: Option<Box<dyn PluginInstance>>,
    plugin_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
    retained_instances: &mut Vec<Box<dyn PluginInstance>>,
    rack_protected: &Mutex<BTreeSet<PathBuf>>,
    sem: Option<&RenderSemaphore>,
) -> Result<(Vec<f64>, SlotRenderSummary, Vec<String>), String> {
    let mut item_warnings = Vec::new();
    let permit = sem.map(RenderSemaphore::acquire);
    let slot_t0 = Instant::now();
    let rendered = render_external_instrument_slot(
        desc,
        rec,
        state_bytes,
        default_warmup_ms,
        rate,
        channels,
        render_span,
        timeline,
        ev_timeline,
        precreated,
        plugin_pool,
        retained_instances,
        &mut item_warnings,
    )?;
    drop(permit);
    if let Some(dir) = rack_cache_dir {
        write_rack_stem_cache_sync(
            dir,
            final_key,
            channels,
            span_frames as u64,
            &rendered,
            rack_protected,
        );
    }
    let (peak_dbfs, rms_dbfs) = measure_peak_rms(&rendered);
    let silent = peak_dbfs.is_none();
    if silent && ev_timeline.musical_note_count > 0 {
        item_warnings.push(format!(
            "slot `{node_id}` ({}) rendered complete silence despite {} notes — try increasing --warmup-ms or checking preset/CC1",
            desc.name, ev_timeline.musical_note_count
        ));
    }
    let summary = SlotRenderSummary {
        target: format!("track:{node_id}"),
        plugin_id: desc.id.clone(),
        plugin_name: desc.name.clone(),
        format: desc.format,
        cached: false,
        notes: ev_timeline.musical_note_count,
        keyswitches: ev_timeline.keyswitch_count,
        cc_events: ev_timeline.cc_count,
        pitch_bends: ev_timeline.pitch_bend_count,
        peak_dbfs,
        rms_dbfs,
        silent,
        elapsed_ms: slot_t0.elapsed().as_millis() as u64,
    };
    Ok((rendered, summary, item_warnings))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn prepare_node_insert_chain<'a, F>(
    node_id: &str,
    inserts: &'a [&'a RackSlotRecord],
    mut current: Option<(Vec<f64>, String)>,
    channels: usize,
    span_frames: usize,
    rate: u32,
    render_span: RenderSpan,
    rack_base_dir: Option<&Path>,
    rack_cache_dir: Option<&Path>,
    plan: &PlanArtifact,
    resolve_slot_desc: &mut F,
    rack_protected: &Mutex<BTreeSet<PathBuf>>,
) -> Result<
    (
        Option<(Vec<f64>, String)>,
        Vec<SlotRenderSummary>,
        Vec<PreparedInsertSlot<'a>>,
    ),
    String,
>
where
    F: FnMut(&RackSlotRecord) -> Result<PluginDescriptor, String>,
{
    let mut hit_summaries = Vec::new();
    let mut pending = Vec::new();
    let mut missed = current.is_none();

    for &rec in inserts {
        let slot_t0 = Instant::now();
        let state_bytes = resolve_slot_state_bytes(rec, rack_base_dir)?;
        let direct_id = (!rec.plugin_id.trim().is_empty()).then_some(rec.plugin_id.as_str());
        let mut resolved_desc: Option<PluginDescriptor> = None;
        let cache_plugin_id = if let Some(id) = direct_id {
            id.to_owned()
        } else {
            let desc = resolve_slot_desc(rec)?;
            let id = desc.id.clone();
            resolved_desc = Some(desc);
            id
        };

        if !missed {
            if let (Some(dir), Some((_, upstream_key))) = (rack_cache_dir, current.as_ref()) {
                let insert_key = compute_rack_insert_key(
                    upstream_key,
                    &cache_plugin_id,
                    rec.format,
                    rec,
                    state_bytes.as_deref(),
                    rate,
                    channels,
                    render_span,
                    plan,
                );
                if let Some(hit_buf) = read_rack_stem_cache(
                    dir,
                    &insert_key,
                    channels,
                    span_frames as u64,
                    span_frames,
                ) {
                    rack_protected
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(dir.join(format!("{insert_key}.{RACK_STEM_EXT}")));
                    let (slot_plugin_id, slot_plugin_name, slot_format) = match resolved_desc {
                        Some(d) => (d.id, d.name, d.format),
                        None => (cache_plugin_id, rec.plugin_name.clone(), rec.format),
                    };
                    let (peak_dbfs, rms_dbfs) = measure_peak_rms(&hit_buf);
                    hit_summaries.push(SlotRenderSummary {
                        target: format!("insert:{node_id}"),
                        plugin_id: slot_plugin_id,
                        plugin_name: slot_plugin_name,
                        format: slot_format,
                        cached: true,
                        notes: 0,
                        keyswitches: 0,
                        cc_events: 0,
                        pitch_bends: 0,
                        peak_dbfs,
                        rms_dbfs,
                        silent: peak_dbfs.is_none(),
                        elapsed_ms: slot_t0.elapsed().as_millis() as u64,
                    });
                    current = Some((hit_buf, insert_key));
                    continue;
                }
            }
            missed = true;
        }

        let desc = match resolved_desc.take() {
            Some(d) => d,
            None => resolve_slot_desc(rec)?,
        };
        pending.push(PreparedInsertSlot {
            rec,
            desc,
            state_bytes,
            cache_plugin_id,
            precreated: None,
        });
    }

    Ok((current, hit_summaries, pending))
}

#[allow(clippy::too_many_arguments)]
fn run_prepared_insert_chain(
    node_id: &str,
    pending: &mut [PreparedInsertSlot<'_>],
    mut buf: Vec<f64>,
    mut upstream_key: String,
    channels: usize,
    span_frames: usize,
    rate: u32,
    render_span: RenderSpan,
    default_warmup_ms: u64,
    rack_cache_dir: Option<&Path>,
    plan: &PlanArtifact,
    timeline: &ScoreTimeline,
    plugin_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
    retained_instances: &mut Vec<Box<dyn PluginInstance>>,
    rack_protected: &Mutex<BTreeSet<PathBuf>>,
    sem: Option<&RenderSemaphore>,
    slot_summaries: &mut Vec<SlotRenderSummary>,
    warnings: &mut Vec<String>,
) -> Result<Vec<f64>, String> {
    for slot in pending.iter_mut() {
        let mut slot_t0 = Instant::now();
        let insert_key = compute_rack_insert_key(
            &upstream_key,
            &slot.cache_plugin_id,
            slot.rec.format,
            slot.rec,
            slot.state_bytes.as_deref(),
            rate,
            channels,
            render_span,
            plan,
        );

        let mut cached_hit = false;
        let mut next_key = insert_key.clone();
        buf = if let Some(dir) = rack_cache_dir {
            if let Some(hit_buf) =
                read_rack_stem_cache(dir, &insert_key, channels, span_frames as u64, span_frames)
            {
                if let Some(inst) = slot.precreated.take() {
                    retained_instances.push(inst);
                }
                rack_protected
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(dir.join(format!("{insert_key}.{RACK_STEM_EXT}")));
                cached_hit = true;
                hit_buf
            } else {
                let final_key = if slot.desc.id == slot.cache_plugin_id {
                    insert_key
                } else {
                    compute_rack_insert_key(
                        &upstream_key,
                        &slot.desc.id,
                        slot.desc.format,
                        slot.rec,
                        slot.state_bytes.as_deref(),
                        rate,
                        channels,
                        render_span,
                        plan,
                    )
                };
                next_key = final_key.clone();
                let precreated = slot.precreated.take();
                let permit = sem.map(RenderSemaphore::acquire);
                slot_t0 = Instant::now();
                let rendered = render_external_effect_slot(
                    &slot.desc,
                    slot.rec,
                    slot.state_bytes.as_deref(),
                    default_warmup_ms,
                    rate,
                    channels,
                    render_span,
                    timeline,
                    &buf,
                    precreated,
                    plugin_pool,
                    retained_instances,
                    warnings,
                )?;
                drop(permit);
                write_rack_stem_cache_sync(
                    dir,
                    &final_key,
                    channels,
                    span_frames as u64,
                    &rendered,
                    rack_protected,
                );
                rendered
            }
        } else {
            let precreated = slot.precreated.take();
            let permit = sem.map(RenderSemaphore::acquire);
            slot_t0 = Instant::now();
            let rendered = render_external_effect_slot(
                &slot.desc,
                slot.rec,
                slot.state_bytes.as_deref(),
                default_warmup_ms,
                rate,
                channels,
                render_span,
                timeline,
                &buf,
                precreated,
                plugin_pool,
                retained_instances,
                warnings,
            )?;
            drop(permit);
            rendered
        };

        let (peak_dbfs, rms_dbfs) = measure_peak_rms(&buf);
        slot_summaries.push(SlotRenderSummary {
            target: format!("insert:{node_id}"),
            plugin_id: slot.desc.id.clone(),
            plugin_name: slot.desc.name.clone(),
            format: slot.desc.format,
            cached: cached_hit,
            notes: 0,
            keyswitches: 0,
            cc_events: 0,
            pitch_bends: 0,
            peak_dbfs,
            rms_dbfs,
            silent: peak_dbfs.is_none(),
            elapsed_ms: slot_t0.elapsed().as_millis() as u64,
        });
        upstream_key = next_key;
    }
    Ok(buf)
}

#[allow(clippy::too_many_arguments)]
fn run_disjoint_insert_components(
    components: &[Vec<usize>],
    inputs: &mut BTreeMap<usize, PipelinedInsertMsg>,
    pending_slots: &mut BTreeMap<usize, Vec<PreparedInsertSlot<'_>>>,
    results: &mut [Option<CompletedNodeItem>],
    worker_jobs: usize,
    span_frames: usize,
    rate: u32,
    render_span: RenderSpan,
    default_warmup_ms: u64,
    rack_cache_dir: Option<&Path>,
    plan: &PlanArtifact,
    timeline: &ScoreTimeline,
    plugin_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
    retained_instances: &mut Vec<Box<dyn PluginInstance>>,
    rack_protected: &Mutex<BTreeSet<PathBuf>>,
) -> Result<(), String> {
    if worker_jobs <= 1 || components.len() <= 1 {
        for comp in components {
            for &item_idx in comp {
                let mut msg = inputs.remove(&item_idx).expect("insert component input");
                let mut pending = pending_slots.remove(&item_idx).unwrap_or_default();
                let buf = run_prepared_insert_chain(
                    &msg.node_id,
                    &mut pending,
                    msg.buf,
                    msg.stage_key,
                    msg.channels,
                    span_frames,
                    rate,
                    render_span,
                    default_warmup_ms,
                    rack_cache_dir,
                    plan,
                    timeline,
                    plugin_pool,
                    retained_instances,
                    rack_protected,
                    None,
                    &mut msg.summaries,
                    &mut msg.warnings,
                )?;
                results[item_idx] = Some(CompletedNodeItem {
                    node_id: msg.node_id,
                    buf,
                    summaries: msg.summaries,
                    warnings: msg.warnings,
                });
            }
        }
        return Ok(());
    }

    // Pre-instantiate every insert plugin on the main thread before spawning
    // parallel workers so creation and drop stay main-thread-affine.
    for comp in components {
        for &item_idx in comp {
            if let Some(slots) = pending_slots.get_mut(&item_idx) {
                for slot in slots.iter_mut() {
                    slot.precreated = preinstantiate_slot_instance(
                        &slot.desc,
                        slot.state_bytes.as_deref(),
                        rate,
                        plugin_pool,
                    )?;
                }
            }
        }
    }

    let sem = RenderSemaphore::new(worker_jobs);
    let mut first_err: Option<String> = None;

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(components.len());
        for comp in components {
            let mut comp_jobs = Vec::with_capacity(comp.len());
            let mut comp_pids: BTreeSet<String> = BTreeSet::new();
            for &item_idx in comp {
                let msg = inputs.remove(&item_idx).expect("insert component input");
                let pending = pending_slots.remove(&item_idx).unwrap_or_default();
                for slot in &pending {
                    comp_pids.insert(slot.desc.id.clone());
                }
                comp_jobs.push((item_idx, msg, pending));
            }
            let mut local_pool: BTreeMap<String, Box<dyn PluginInstance>> = BTreeMap::new();
            for pid in &comp_pids {
                if let Some(inst) = plugin_pool.remove(pid) {
                    local_pool.insert(pid.clone(), inst);
                }
            }
            let sem_ref = &sem;
            handles.push(scope.spawn(move || {
                let mut local_retained: Vec<Box<dyn PluginInstance>> = Vec::new();
                let mut done: Vec<(usize, CompletedNodeItem)> = Vec::new();
                let mut jobs_iter = comp_jobs.into_iter();
                while let Some((item_idx, mut msg, mut pending)) = jobs_iter.next() {
                    let res = run_prepared_insert_chain(
                        &msg.node_id,
                        &mut pending,
                        msg.buf,
                        msg.stage_key,
                        msg.channels,
                        span_frames,
                        rate,
                        render_span,
                        default_warmup_ms,
                        rack_cache_dir,
                        plan,
                        timeline,
                        &mut local_pool,
                        &mut local_retained,
                        rack_protected,
                        Some(sem_ref),
                        &mut msg.summaries,
                        &mut msg.warnings,
                    );
                    for slot in pending {
                        if let Some(inst) = slot.precreated {
                            local_retained.push(inst);
                        }
                    }
                    match res {
                        Ok(buf) => {
                            done.push((
                                item_idx,
                                CompletedNodeItem {
                                    node_id: msg.node_id,
                                    buf,
                                    summaries: msg.summaries,
                                    warnings: msg.warnings,
                                },
                            ));
                        }
                        Err(e) => {
                            for (_, _, rem_pending) in jobs_iter {
                                for slot in rem_pending {
                                    if let Some(inst) = slot.precreated {
                                        local_retained.push(inst);
                                    }
                                }
                            }
                            return (Err(e), local_pool, local_retained);
                        }
                    }
                }
                (Ok(done), local_pool, local_retained)
            }));
        }

        for handle in handles {
            let (res, local_pool, local_retained) =
                handle.join().expect("standalone insert worker panicked");
            merge_plugin_pools(plugin_pool, retained_instances, local_pool, local_retained);
            match res {
                Ok(done) => {
                    for (idx, item) in done {
                        results[idx] = Some(item);
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    });

    if let Some(e) = first_err {
        return Err(e);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_external_effect_slot(
    desc: &PluginDescriptor,
    rec: &RackSlotRecord,
    state_bytes: Option<&[u8]>,
    default_warmup_ms: u64,
    rate: u32,
    channels: usize,
    span: RenderSpan,
    timeline: &ScoreTimeline,
    input: &[f64],
    precreated: Option<Box<dyn PluginInstance>>,
    plugin_pool: &mut BTreeMap<String, Box<dyn PluginInstance>>,
    retained_instances: &mut Vec<Box<dyn PluginInstance>>,
    warnings: &mut Vec<String>,
) -> Result<Vec<f64>, String> {
    let reuse_pooled = state_bytes.is_some();
    let mut param_lanes;
    let mut inst = {
        let _init_guard = PLUGIN_INIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut inst = if let Some(existing) = precreated {
            existing
        } else if reuse_pooled {
            if let Some(mut existing) = plugin_pool.remove(&desc.id) {
                existing.reset();
                existing
            } else {
                instantiate_plugin(desc, f64::from(rate), BLOCK_FRAMES)?
            }
        } else {
            instantiate_plugin(desc, f64::from(rate), BLOCK_FRAMES)?
        };
        inst.set_offline_render(true);
        if let Some(sb) = state_bytes {
            inst.load_state(sb)?;
        }
        for (&pid, &val) in &rec.params {
            inst.set_param(pid, val);
        }
        warnings.extend(apply_named_params(&mut *inst, &rec.named_params));
        param_lanes = resolve_param_automations(&*inst, &rec.param_automations, timeline, warnings);
        apply_param_automations_at_frame(&mut *inst, &mut param_lanes, span.start);
        inst
    };
    warmup_plugin(
        &mut *inst,
        rec.warmup_ms.unwrap_or(default_warmup_ms.min(500)),
        f64::from(rate),
    );
    let mut out = input.to_vec();
    let span_frames = (span.end - span.start) as usize;
    let mut cursor = 0usize;
    while cursor < span_frames {
        let n = BLOCK_FRAMES.min(span_frames - cursor);
        let frame_pos = span.start + cursor as u64;
        apply_param_automations_at_frame(&mut *inst, &mut param_lanes, frame_pos);
        let ctx = HostBlockContext {
            start_frame: frame_pos,
            frames: n,
            sample_rate_hz: f64::from(rate),
            tempo_bpm: timeline.bpm_at_frame(frame_pos),
        };
        let slice = &mut out[cursor * channels..(cursor + n) * channels];
        inst.process_effect(ctx, channels, slice);
        cursor += n;
    }
    if let Some(db) = rec.gain_db.filter(|v| v.is_finite() && *v != 0.0) {
        let gain = 10.0_f64.powf(f64::from(db) / 20.0);
        for s in &mut out {
            *s = f64::from((*s * gain) as f32);
        }
    }
    inst.reset();
    if !plugin_pool.contains_key(&desc.id) {
        plugin_pool.insert(desc.id.clone(), inst);
    } else {
        retained_instances.push(inst);
    }
    Ok(out)
}

#[cfg(test)]
fn render_instance_over_span(
    inst: &mut dyn PluginInstance,
    sample_rate_hz: f64,
    channels: usize,
    span: RenderSpan,
    timeline: &ScoreTimeline,
    ev_timeline: &TrackEventTimeline,
    gain_db: Option<f32>,
) -> Vec<f64> {
    render_instance_over_span_with_automations(
        inst,
        sample_rate_hz,
        channels,
        span,
        timeline,
        ev_timeline,
        gain_db,
        &mut [],
    )
}

#[allow(clippy::too_many_arguments)]
fn render_instance_over_span_with_automations(
    inst: &mut dyn PluginInstance,
    sample_rate_hz: f64,
    channels: usize,
    span: RenderSpan,
    timeline: &ScoreTimeline,
    ev_timeline: &TrackEventTimeline,
    gain_db: Option<f32>,
    param_lanes: &mut [ResolvedParamLane],
) -> Vec<f64> {
    let total_frames = (span.end - span.start) as usize;
    let mut buf = vec![0.0_f64; total_frames * channels];
    let mut note_cursor = 0usize;
    let mut cc_cursor = 0usize;
    let mut pb_cursor = 0usize;
    let mut block_notes = Vec::new();
    let mut block_ccs = Vec::new();
    let mut block_pbs = Vec::new();
    let mut pos = span.start;

    while pos < span.end {
        let end = (pos + BLOCK_FRAMES as u64).min(span.end);
        let n = (end - pos) as usize;
        apply_param_automations_at_frame(inst, param_lanes, pos);
        block_notes.clear();
        while note_cursor < ev_timeline.notes.len() && ev_timeline.notes[note_cursor].0 < pos {
            note_cursor += 1;
        }
        let mut ni = note_cursor;
        while ni < ev_timeline.notes.len() && ev_timeline.notes[ni].0 < end {
            let (f, mut ev) = ev_timeline.notes[ni];
            ev.frame_offset = (f - pos) as usize;
            block_notes.push(ev);
            ni += 1;
        }
        note_cursor = ni;

        block_ccs.clear();
        while cc_cursor < ev_timeline.ccs.len() && ev_timeline.ccs[cc_cursor].0 < pos {
            cc_cursor += 1;
        }
        let mut ci = cc_cursor;
        while ci < ev_timeline.ccs.len() && ev_timeline.ccs[ci].0 < end {
            let (f, mut cc) = ev_timeline.ccs[ci];
            cc.frame_offset = (f - pos) as usize;
            block_ccs.push(cc);
            ci += 1;
        }
        cc_cursor = ci;

        block_pbs.clear();
        while pb_cursor < ev_timeline.pitch_bends.len()
            && ev_timeline.pitch_bends[pb_cursor].0 < pos
        {
            pb_cursor += 1;
        }
        let mut pi = pb_cursor;
        while pi < ev_timeline.pitch_bends.len() && ev_timeline.pitch_bends[pi].0 < end {
            let (f, mut pb) = ev_timeline.pitch_bends[pi];
            pb.frame_offset = (f - pos) as usize;
            block_pbs.push(pb);
            pi += 1;
        }
        pb_cursor = pi;

        let ctx = HostBlockContext {
            start_frame: pos,
            frames: n,
            sample_rate_hz,
            tempo_bpm: timeline.bpm_at_frame(pos),
        };
        let start_idx = (pos - span.start) as usize * channels;
        let slice = &mut buf[start_idx..start_idx + n * channels];
        inst.process_instrument_with_midi(
            ctx,
            &block_notes,
            &block_ccs,
            &block_pbs,
            channels,
            slice,
        );
        pos = end;
    }

    if let Some(db) = gain_db.filter(|v| v.is_finite() && *v != 0.0) {
        let gain = 10.0_f64.powf(f64::from(db) / 20.0);
        for s in &mut buf {
            *s = f64::from((*s * gain) as f32);
        }
    }
    buf
}

// ---- Audio measurements & atomic file writers ------------------------------

fn measure_peak_rms(samples: &[f64]) -> (Option<f64>, Option<f64>) {
    if samples.is_empty() {
        return (None, None);
    }
    let mut peak = 0.0_f64;
    let mut sq_sum = 0.0_f64;
    for &s in samples {
        if s.is_finite() {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            sq_sum += s * s;
        }
    }
    let peak_db = (peak > 0.0).then(|| 20.0 * peak.log10());
    let rms = (sq_sum / samples.len() as f64).sqrt();
    let rms_db = (rms > 0.0).then(|| 20.0 * rms.log10());
    (peak_db, rms_db)
}

fn analyze_buffer(
    samples: &[f64],
    rate: u32,
    channels: usize,
) -> Result<MixAnalysisSummary, String> {
    let mut analyzer =
        Analyzer::new(rate, channels as u8).map_err(|e| format!("analyzer init failed: {e}"))?;
    let mut clipped = 0usize;
    for frame in samples.chunks_exact(channels) {
        for &s in frame {
            if s.abs() >= 1.0 {
                clipped += 1;
            }
        }
        analyzer
            .push_frame(frame)
            .map_err(|e| format!("analyzer push failed: {e}"))?;
    }
    let report = analyzer
        .finish()
        .map_err(|e| format!("analyzer finish failed: {e}"))?;
    Ok(MixAnalysisSummary {
        integrated_lufs: report.integrated_loudness.value,
        true_peak_dbtp: report.true_peak.value,
        sample_peak_dbfs: report.sample_peak.value,
        clipped_samples: clipped,
    })
}

fn validate_mastering_args(
    target_lufs: Option<f64>,
    ceiling_dbtp: Option<f64>,
) -> Result<(), String> {
    if let Some(t) = target_lufs {
        if !t.is_finite() || !(-60.0..=-1.0).contains(&t) {
            return Err(format!(
                "--target-lufs must be finite and within [-60.0, -1.0] LUFS (got {t})"
            ));
        }
    }
    if let Some(c) = ceiling_dbtp {
        if !c.is_finite() || !(-24.0..=0.0).contains(&c) {
            return Err(format!(
                "--ceiling-dbtp must be finite and within [-24.0, 0.0] dBTP (got {c})"
            ));
        }
    }
    Ok(())
}

fn round2_master(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

const DEFAULT_MASTER_CEILING_DBTP: f64 = -1.0;
const MASTER_LIMITER_RELEASE_S: f64 = 0.08;

fn apply_mastering(
    samples: &[f64],
    rate: u32,
    channels: usize,
    target_lufs: Option<f64>,
    ceiling_dbtp: Option<f64>,
    warnings: &mut Vec<String>,
) -> Result<(Vec<f64>, MasteringSummary), String> {
    validate_mastering_args(target_lufs, ceiling_dbtp)?;
    let ceiling = ceiling_dbtp.unwrap_or(DEFAULT_MASTER_CEILING_DBTP);
    let pre = analyze_buffer(samples, rate, channels)?;

    if samples.is_empty() {
        return Ok((
            Vec::new(),
            MasteringSummary {
                target_lufs,
                ceiling_dbtp: ceiling,
                applied_gain_db: 0.0,
                max_gain_reduction_db: 0.0,
                limited: false,
                pre_lufs: pre.integrated_lufs,
                pre_true_peak_dbtp: pre.true_peak_dbtp,
                post_lufs: pre.integrated_lufs,
                post_true_peak_dbtp: pre.true_peak_dbtp,
                post_sample_peak_dbfs: pre.sample_peak_dbfs,
                post_clipped_samples: pre.clipped_samples,
            },
        ));
    }

    if let Some(target) = target_lufs {
        let Some(pre_lufs) = pre.integrated_lufs else {
            warnings.push(
                "--target-lufs skipped because rendered audio is silent or below BS.1770 loudness gate"
                    .into(),
            );
            return Ok((
                samples.to_vec(),
                MasteringSummary {
                    target_lufs,
                    ceiling_dbtp: ceiling,
                    applied_gain_db: 0.0,
                    max_gain_reduction_db: 0.0,
                    limited: false,
                    pre_lufs: pre.integrated_lufs,
                    pre_true_peak_dbtp: pre.true_peak_dbtp,
                    post_lufs: pre.integrated_lufs,
                    post_true_peak_dbtp: pre.true_peak_dbtp,
                    post_sample_peak_dbfs: pre.sample_peak_dbfs,
                    post_clipped_samples: pre.clipped_samples,
                },
            ));
        };

        let initial_gain_db = (target - pre_lufs).clamp(-36.0, 36.0);
        let projected_tp = pre.true_peak_dbtp.unwrap_or(-120.0) + initial_gain_db;
        if projected_tp <= ceiling - 0.01 {
            let lin = 10.0_f64.powf(initial_gain_db / 20.0);
            let out: Vec<f64> = samples.iter().map(|&s| s * lin).collect();
            let post = analyze_buffer(&out, rate, channels)?;
            if post.true_peak_dbtp.is_none_or(|tp| tp <= ceiling + 0.005) {
                return Ok((
                    out,
                    MasteringSummary {
                        target_lufs,
                        ceiling_dbtp: ceiling,
                        applied_gain_db: round2_master(initial_gain_db),
                        max_gain_reduction_db: 0.0,
                        limited: false,
                        pre_lufs: pre.integrated_lufs,
                        pre_true_peak_dbtp: pre.true_peak_dbtp,
                        post_lufs: post.integrated_lufs,
                        post_true_peak_dbtp: post.true_peak_dbtp,
                        post_sample_peak_dbfs: post.sample_peak_dbfs,
                        post_clipped_samples: post.clipped_samples,
                    },
                ));
            }
        }

        // Iterative gain + Annex 2 4x lookahead true-peak limiting so achieved
        // integrated loudness converges onto `target` while strictly holding `ceiling`.
        let mut gain_db = initial_gain_db;
        let mut best_buf = Vec::new();
        let mut best_post = pre.clone();
        let mut best_gr = 0.0_f64;
        let mut best_gain = gain_db;
        for iter in 0..3 {
            let mut buf = samples.to_vec();
            let gr = maac::production_limiter::limit_true_peak_offline(
                &mut buf,
                rate,
                channels as u8,
                gain_db,
                ceiling,
                MASTER_LIMITER_RELEASE_S,
            )
            .map_err(|e| format!("mastering limiter failed: {e}"))?;
            let post = analyze_buffer(&buf, rate, channels)?;
            best_buf = buf;
            best_gr = gr;
            best_gain = gain_db;
            best_post = post;
            let Some(post_lufs) = best_post.integrated_lufs else {
                break;
            };
            let err = target - post_lufs;
            if err.abs() <= 0.05 || iter == 2 {
                break;
            }
            gain_db = (gain_db + err.clamp(-6.0, 6.0)).clamp(-36.0, 36.0);
        }
        return Ok((
            best_buf,
            MasteringSummary {
                target_lufs,
                ceiling_dbtp: ceiling,
                applied_gain_db: round2_master(best_gain),
                max_gain_reduction_db: round2_master(best_gr),
                limited: best_gr > 0.001,
                pre_lufs: pre.integrated_lufs,
                pre_true_peak_dbtp: pre.true_peak_dbtp,
                post_lufs: best_post.integrated_lufs,
                post_true_peak_dbtp: best_post.true_peak_dbtp,
                post_sample_peak_dbfs: best_post.sample_peak_dbfs,
                post_clipped_samples: best_post.clipped_samples,
            },
        ));
    }

    // `--ceiling-dbtp` only (no loudness lift): transparent true-peak guard.
    if pre.true_peak_dbtp.is_some_and(|tp| tp > ceiling) {
        let mut buf = samples.to_vec();
        let gr = maac::production_limiter::limit_true_peak_offline(
            &mut buf,
            rate,
            channels as u8,
            0.0,
            ceiling,
            MASTER_LIMITER_RELEASE_S,
        )
        .map_err(|e| format!("mastering limiter failed: {e}"))?;
        let post = analyze_buffer(&buf, rate, channels)?;
        Ok((
            buf,
            MasteringSummary {
                target_lufs: None,
                ceiling_dbtp: ceiling,
                applied_gain_db: 0.0,
                max_gain_reduction_db: round2_master(gr),
                limited: gr > 0.001,
                pre_lufs: pre.integrated_lufs,
                pre_true_peak_dbtp: pre.true_peak_dbtp,
                post_lufs: post.integrated_lufs,
                post_true_peak_dbtp: post.true_peak_dbtp,
                post_sample_peak_dbfs: post.sample_peak_dbfs,
                post_clipped_samples: post.clipped_samples,
            },
        ))
    } else {
        Ok((
            samples.to_vec(),
            MasteringSummary {
                target_lufs: None,
                ceiling_dbtp: ceiling,
                applied_gain_db: 0.0,
                max_gain_reduction_db: 0.0,
                limited: false,
                pre_lufs: pre.integrated_lufs,
                pre_true_peak_dbtp: pre.true_peak_dbtp,
                post_lufs: pre.integrated_lufs,
                post_true_peak_dbtp: pre.true_peak_dbtp,
                post_sample_peak_dbfs: pre.sample_peak_dbfs,
                post_clipped_samples: pre.clipped_samples,
            },
        ))
    }
}

fn check_output_guard(path: &Path, force: bool) -> Result<(), String> {
    if path.exists() && !force {
        return Err(format!(
            "output {} already exists (pass --force to overwrite)",
            path.display()
        ));
    }
    Ok(())
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to publish {}: {e}", path.display())
    })
}

fn write_audio_output(
    path: &Path,
    format: OutFormatArg,
    rate: u32,
    channels: usize,
    samples: &[f64],
) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp-{}.part", std::process::id()));
    let write_res: Result<(), String> = match format {
        OutFormatArg::Ogg => (|| {
            let file = File::create(&tmp)
                .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
            let mut writer = BufWriter::new(file);
            maac::ogg_vorbis::write_f64_buffer_to_ogg(
                &mut writer,
                rate,
                channels as u8,
                samples,
                false,
                0.7,
            )
            .map_err(|e| format!("OGG encode failed: {e}"))?;
            Ok(())
        })(),
        OutFormatArg::Float32 => (|| {
            let spec = WavSpec {
                channels: channels as u16,
                sample_rate: rate,
                bits_per_sample: 32,
                sample_format: SampleFormat::Float,
            };
            let mut writer = WavWriter::create(&tmp, spec)
                .map_err(|e| format!("failed to create WAV {}: {e}", tmp.display()))?;
            for &s in samples {
                let v = if s.is_finite() { s as f32 } else { 0.0 };
                writer
                    .write_sample(v)
                    .map_err(|e| format!("WAV write failed: {e}"))?;
            }
            writer
                .finalize()
                .map_err(|e| format!("WAV finalize failed: {e}"))?;
            Ok(())
        })(),
        OutFormatArg::Pcm16 => (|| {
            let spec = WavSpec {
                channels: channels as u16,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            };
            let mut writer = WavWriter::create(&tmp, spec)
                .map_err(|e| format!("failed to create WAV {}: {e}", tmp.display()))?;
            for &s in samples {
                let clamped = if s.is_finite() {
                    s.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let v = (clamped * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
                writer
                    .write_sample(v)
                    .map_err(|e| format!("WAV write failed: {e}"))?;
            }
            writer
                .finalize()
                .map_err(|e| format!("WAV finalize failed: {e}"))?;
            Ok(())
        })(),
        OutFormatArg::Pcm24 => (|| {
            let spec = WavSpec {
                channels: channels as u16,
                sample_rate: rate,
                bits_per_sample: 24,
                sample_format: SampleFormat::Int,
            };
            let mut writer = WavWriter::create(&tmp, spec)
                .map_err(|e| format!("failed to create WAV {}: {e}", tmp.display()))?;
            for &s in samples {
                let clamped = if s.is_finite() {
                    s.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let v = (clamped * 8_388_607.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                writer
                    .write_sample(v)
                    .map_err(|e| format!("WAV write failed: {e}"))?;
            }
            writer
                .finalize()
                .map_err(|e| format!("WAV finalize failed: {e}"))?;
            Ok(())
        })(),
    };
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to publish {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use maac::bundle::SourceBundle;
    use maac::compiler::compile_bundle_artifact;
    use maac::stem_cache::StemCacheConfig;
    use std::io::{Seek, SeekFrom};

    fn make_desc(id: &str, name: &str, format: PluginFormat) -> PluginDescriptor {
        PluginDescriptor {
            id: id.into(),
            name: name.into(),
            vendor: "Test".into(),
            format,
            kind: PluginKind::Instrument,
            path: None,
        }
    }

    #[test]
    fn parse_midi_note_accepts_names_accidentals_negative_octaves_and_numbers() {
        assert_eq!(parse_midi_note("C-1").unwrap(), 0);
        assert_eq!(parse_midi_note("C4").unwrap(), 60);
        assert_eq!(parse_midi_note("A4").unwrap(), 69);
        assert_eq!(parse_midi_note("F#3").unwrap(), 54);
        assert_eq!(parse_midi_note("Bb2").unwrap(), 46);
        assert_eq!(parse_midi_note("127").unwrap(), 127);
        assert!(parse_midi_note("128").is_err());
        assert!(parse_midi_note("H4").is_err());
    }

    #[test]
    fn resolve_plugin_prefers_clap_over_au_over_vst3_for_same_name() {
        let catalog = vec![
            make_desc("vst3:bbc", "BBC Symphony Orchestra", PluginFormat::Vst3),
            make_desc("au:bbc", "BBC Symphony Orchestra", PluginFormat::Au),
            make_desc("vst3:surge", "Surge XT", PluginFormat::Vst3),
            make_desc("clap:surge", "Surge XT", PluginFormat::Clap),
            make_desc("au:surge", "Surge XT", PluginFormat::Au),
        ];
        assert_eq!(
            resolve_plugin_descriptor("BBC Symphony", None, &catalog)
                .unwrap()
                .format,
            PluginFormat::Au
        );
        assert_eq!(
            resolve_plugin_descriptor("BBC Symphony", Some(PluginFormat::Vst3), &catalog)
                .unwrap()
                .format,
            PluginFormat::Vst3
        );
        assert_eq!(
            resolve_plugin_descriptor("Surge XT", None, &catalog)
                .unwrap()
                .format,
            PluginFormat::Clap
        );
        assert_eq!(
            resolve_plugin_descriptor("au:surge", None, &catalog)
                .unwrap()
                .id,
            "au:surge"
        );
    }

    #[test]
    fn extract_vst3_component_state_unwraps_comp_chunk_and_ignores_non_vstpreset() {
        assert!(extract_vst3_component_state(b"plain raw state").is_none());

        let payload = b"HELLO_COMP_STATE";
        let list_offset = 48u64 + payload.len() as u64;
        let mut blob = Vec::new();
        blob.extend_from_slice(b"VST3");
        blob.extend_from_slice(&1i32.to_le_bytes());
        blob.extend_from_slice(&[b'0'; 32]);
        blob.extend_from_slice(&(list_offset as i64).to_le_bytes());
        blob.extend_from_slice(payload);
        blob.extend_from_slice(b"List");
        blob.extend_from_slice(&1i32.to_le_bytes());
        blob.extend_from_slice(b"Comp");
        blob.extend_from_slice(&48i64.to_le_bytes());
        blob.extend_from_slice(&(payload.len() as i64).to_le_bytes());

        assert_eq!(extract_vst3_component_state(&blob).unwrap(), payload);
    }

    #[test]
    fn rack_stem_cache_roundtrips_sparse_f32_and_self_heals_bitflip() {
        let dir = std::env::temp_dir().join(format!(
            "maac_rack_stem_cache_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let total_frames = 9000u64;
        let ch = 2usize;
        let mut samples = vec![0.0_f64; total_frames as usize * ch];
        // First 4096 frames are pure zero (sparse tag 0), second block has audio (tag 1).
        for f in 4500..6000 {
            let v = ((f as f64 * 0.01).sin() * 0.5) as f32;
            samples[f * 2] = f64::from(v);
            samples[f * 2 + 1] = f64::from(-v);
        }
        let mut protect = BTreeSet::new();
        write_rack_stem_cache(&dir, "testkey", ch, total_frames, &samples, &mut protect);
        let loaded = read_rack_stem_cache(&dir, "testkey", ch, total_frames, total_frames as usize)
            .expect("valid rack stem cache hit");
        assert_eq!(loaded, samples);

        // Partial prefix read (e.g. --window) returns exact slice.
        let prefix =
            read_rack_stem_cache(&dir, "testkey", ch, total_frames, 5000).expect("prefix hit");
        assert_eq!(prefix, samples[..5000 * ch]);

        // Corrupt 1 bit inside the cached file -> self-heals cleanly by returning None and deleting.
        let path = dir.join(format!("testkey.{RACK_STEM_EXT}"));
        {
            let mut f = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            f.seek(SeekFrom::Start(40)).unwrap();
            let mut b = [0u8; 1];
            f.read_exact(&mut b).unwrap();
            b[0] ^= 0x01;
            f.seek(SeekFrom::Start(40)).unwrap();
            f.write_all(&b).unwrap();
        }
        assert!(
            read_rack_stem_cache(&dir, "testkey", ch, total_frames, total_frames as usize)
                .is_none()
        );
        assert!(!path.exists(), "corrupt rack stem should be removed");
        let _ = fs::remove_dir_all(&dir);
    }

    struct RecordingMockInst {
        desc: PluginDescriptor,
        seen_notes: Vec<HostNoteEvent>,
        seen_ccs: Vec<HostMidiCc>,
        seen_pitch_bends: Vec<(u64, HostMidiPitchBend)>,
    }

    impl PluginInstance for RecordingMockInst {
        fn descriptor(&self) -> &PluginDescriptor {
            &self.desc
        }
        fn activate(&mut self, _sr: f64, _max: usize) -> Result<(), String> {
            Ok(())
        }
        fn reset(&mut self) {}
        fn params(&self) -> &[crate::plugins::PluginParamDescriptor] {
            &[]
        }
        fn get_param(&self, _id: u32) -> Option<f32> {
            None
        }
        fn set_param(&mut self, _id: u32, _v: f32) {}
        fn process_instrument(
            &mut self,
            ctx: HostBlockContext,
            events: &[HostNoteEvent],
            channels: usize,
            out: &mut [f64],
        ) {
            self.process_instrument_with_midi(ctx, events, &[], &[], channels, out);
        }
        fn process_instrument_with_cc(
            &mut self,
            ctx: HostBlockContext,
            events: &[HostNoteEvent],
            cc_events: &[HostMidiCc],
            channels: usize,
            out: &mut [f64],
        ) {
            self.process_instrument_with_midi(ctx, events, cc_events, &[], channels, out);
        }
        fn process_instrument_with_midi(
            &mut self,
            ctx: HostBlockContext,
            events: &[HostNoteEvent],
            cc_events: &[HostMidiCc],
            pitch_bends: &[HostMidiPitchBend],
            channels: usize,
            out: &mut [f64],
        ) {
            self.seen_notes.extend_from_slice(events);
            self.seen_ccs.extend_from_slice(cc_events);
            for &pb in pitch_bends {
                self.seen_pitch_bends
                    .push((ctx.start_frame + pb.frame_offset as u64, pb));
            }
            for f in 0..ctx.frames {
                let sample = 0.25 * ((ctx.start_frame + f as u64) as f64 * 0.05).sin();
                for c in 0..channels {
                    out[f * channels + c] = sample;
                }
            }
        }
        fn process_effect(&mut self, _ctx: HostBlockContext, _ch: usize, _io: &mut [f64]) {}
        fn save_state(&self) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }
        fn load_state(&mut self, _bytes: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn hybrid_replacement_injects_cc_keyswitches_and_reuses_maac_stem_cache() {
        let src = r#"maac 1;
import studio { builtin = "std/studio/1.2.0"; }
import orchestra { builtin = "std/orchestra/1.0.0"; }

project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node strings { instrument = &orchestra.violins; }
node piano   { instrument = &studio.piano; }
node mix     { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &strings:out; to = &mix:in; }
connect c2 { from = &piano:out;   to = &mix:in; }

pattern ps {
  length = 4q;
  note s1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.8; label = "long"; }
  note s2 { at = 2q; dur = 1/2q; pitch = C5; velocity = 0.9; label = "spiccato"; }
}
pattern pp {
  length = 4q;
  note p1 { at = 0q; dur = 4q; pitch = A3; velocity = 0.7; }
}
track ts { target = &strings:events; }
track tp { target = &piano:events; }
place pls { pattern = &ps; track = &ts; at = 0q; }
place plp { pattern = &pp; track = &tp; at = 0q; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let timeline = ScoreTimeline::from_plan(&plan);
        let all_events = plan
            .query_events_score_window_with_limits(
                &plan.output().score_start_q,
                &plan.output().score_end_q,
                &PlanLimits::default(),
            )
            .unwrap();
        let labels = SourceLabelIndex::from_source(src);
        let binding = TrackArticulationBinding::parse_spec("bbcso_strings").unwrap();
        let span = RenderSpan {
            start: 0,
            end: plan.output().total_frames,
        };
        let note_joins = plan.note_joins();
        let ev_tl = build_track_timeline(
            &all_events,
            "strings",
            span,
            &timeline,
            Some(&binding),
            &[],
            &labels,
            true,
            &note_joins,
            48_000.0,
            DEFAULT_PITCH_BEND_RANGE_SEMITONES,
        );
        assert_eq!(ev_tl.musical_note_count, 2);
        assert!(
            ev_tl.keyswitch_count >= 2,
            "expected keyswitches for long + spiccato, got {}",
            ev_tl.keyswitch_count
        );
        assert!(ev_tl.cc_count >= 2, "expected CC11 + CC1 dynamics events");
        assert_eq!(
            ev_tl.pitch_bend_count, 0,
            "plain notes without pitch expression or slide emit zero pitch bends"
        );

        let mut mock = RecordingMockInst {
            desc: make_desc("au:mock", "BBC Symphony Orchestra", PluginFormat::Au),
            seen_notes: Vec::new(),
            seen_ccs: Vec::new(),
            seen_pitch_bends: Vec::new(),
        };
        let ext_buf =
            render_instance_over_span(&mut mock, 48_000.0, 2, span, &timeline, &ev_tl, None);
        assert!(mock.seen_notes.len() >= 4, "notes + keyswitches delivered");
        assert!(mock.seen_ccs.iter().any(|c| c.cc == 1), "CC1 delivered");
        assert!(mock.seen_ccs.iter().any(|c| c.cc == 11), "CC11 delivered");

        // Now render hybrid graph TWICE with Axis 1 stem_cache active:
        // `strings` is replaced by `ext_buf`, while `piano` populates on pass 1 and HITS on pass 2!
        let cache_dir = std::env::temp_dir().join(format!(
            "maac_hybrid_cache_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let cfg = StemCacheConfig::new(cache_dir.clone());
        let replaced = vec!["strings".to_owned()];

        let (out1, stats1) = with_active_cache(Some(cfg.clone()), || {
            let mut engine = DspEngine::new_artifact(&plan).unwrap();
            let mut out = Vec::new();
            engine
                .render_span_with_node_replacements(
                    span,
                    &replaced,
                    |_pos, frame, dst| {
                        let o = frame as usize * 2;
                        dst.copy_from_slice(&ext_buf[o..o + 2]);
                        Ok(())
                    },
                    |frame| {
                        out.extend_from_slice(frame);
                        Ok(())
                    },
                )
                .unwrap();
            out
        });
        assert_eq!(
            stats1,
            StemCacheStats { hits: 0, misses: 1 },
            "only non-replaced piano should populate MaaC stem cache"
        );

        let (out2, stats2) = with_active_cache(Some(cfg), || {
            let mut engine = DspEngine::new_artifact(&plan).unwrap();
            let mut out = Vec::new();
            engine
                .render_span_with_node_replacements(
                    span,
                    &replaced,
                    |_pos, frame, dst| {
                        let o = frame as usize * 2;
                        dst.copy_from_slice(&ext_buf[o..o + 2]);
                        Ok(())
                    },
                    |frame| {
                        out.extend_from_slice(frame);
                        Ok(())
                    },
                )
                .unwrap();
            out
        });
        assert_eq!(
            stats2,
            StemCacheStats { hits: 1, misses: 0 },
            "piano should hit MaaC stem cache even when strings is replaced by external plugin"
        );
        assert_eq!(out1.len(), out2.len());
        for (i, (a, b)) in out1.iter().zip(out2.iter()).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "bit mismatch at sample {i}");
        }
        let _ = fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn dropped_automation_warnings_and_lead_resolution_cover_rack_slots() {
        let src = r#"maac 1;
project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &master:out;
  tail = 0s;
  requires = ["maac.production/1"];
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node melody_lead { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.25; }; }
node melody_overlap { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.25; }; }
node backing { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.5; }; }
node mel_sum { type = "core.sum/1"; config = { channels = 1; }; }
node mel_pres { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node backing_gain { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node mix_bus { type = "core.sum/1"; config = { channels = 1; }; }
node master { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
curve c_mel { clock = score; points = [(0q, 0.2, step), (2q, 0.6, step)]; }
curve c_bak { clock = score; points = [(0q, 0.5, step), (2q, 0.8, step)]; }
automation a_mel { target = &melody_lead.params.level; curve = &c_mel; at = 0q; }
automation a_bak { target = &backing_gain.params.gain; curve = &c_bak; at = 0q; }
connect c1 { from = &melody_lead:out; to = &mel_sum:in; }
connect c2 { from = &melody_overlap:out; to = &mel_sum:in; }
connect c3 { from = &mel_sum:out; to = &mel_pres:in; }
connect c4 { from = &mel_pres:out; to = &mix_bus:in; }
connect c5 { from = &backing:out; to = &backing_gain:in; }
connect c6 { from = &backing_gain:out; to = &mix_bus:in; }
connect c7 { from = &mix_bus:out; to = &master:in; }
pattern p_mel {
  length = 4q;
  note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.9; }
  note n2 { at = 1q; dur = 1q; pitch = B4; velocity = 0.9; }
  note n3 { at = 2q; dur = 1q; pitch = C5; velocity = 0.9; }
  note n4 { at = 3q; dur = 1q; pitch = D5; velocity = 0.9; }
}
pattern p_ov {
  length = 4q;
  note o1 { at = 3q; dur = 1q; pitch = E5; velocity = 0.9; }
}
pattern p_bak {
  length = 4q;
  note b1 { at = 0q; dur = 4q; pitch = A4; velocity = 0.9; }
}
track tm { target = &melody_lead:events; }
track to { target = &melody_overlap:events; }
track tb { target = &backing:events; }
place pm { pattern = &p_mel; track = &tm; at = 0q; }
place po { pattern = &p_ov;  track = &to; at = 0q; }
place pb { pattern = &p_bak; track = &tb; at = 0q; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let mel_slot = RackSlotRecord {
            target: SlotTarget::TrackInstrument("melody_lead".into()),
            plugin_id: "clap:test.lead".into(),
            plugin_name: "Test Lead".into(),
            format: PluginFormat::Clap,
            role: Some("lead".into()),
            ..RackSlotRecord::default_extras()
        };
        let bak_slot = RackSlotRecord {
            target: SlotTarget::TrackInstrument("backing".into()),
            plugin_id: "au:test.backing".into(),
            plugin_name: "Test Backing".into(),
            format: PluginFormat::Au,
            ..RackSlotRecord::default_extras()
        };
        let active = vec![&mel_slot, &bak_slot];

        // 1) Dropped automation warning fires for `melody_lead` (`a_mel`), NOT for `backing_gain` (`a_bak`).
        let auto_warnings = collect_dropped_automation_warnings(&plan, &active, &BTreeMap::new());
        assert_eq!(auto_warnings.len(), 1, "warnings: {auto_warnings:?}");
        assert!(auto_warnings[0].contains("a_mel"));
        assert!(auto_warnings[0].contains("melody_lead"));

        // 2) Rack slot role="lead" resolves through mel_sum -> mel_pres:out with inferred=false.
        let mut w = Vec::new();
        let (role_leads, inferred) =
            resolve_analyze_leads(&plan, &[], &active, false, &mut w).unwrap();
        assert!(!inferred);
        assert!(w.is_empty());
        assert_eq!(role_leads, vec![PortRef::new("mel_pres", "out").unwrap()]);

        // 3) Without role="lead" or --lead, auto-inference finds mel_pres:out with inferred=true.
        let active_no_role = vec![&bak_slot];
        let (auto_leads, inferred) =
            resolve_analyze_leads(&plan, &[], &active_no_role, false, &mut w).unwrap();
        assert!(inferred);
        assert_eq!(auto_leads, vec![PortRef::new("mel_pres", "out").unwrap()]);

        // 4) --no-auto-lead turns off auto-inference.
        let (disabled_leads, inferred) =
            resolve_analyze_leads(&plan, &[], &active_no_role, true, &mut w).unwrap();
        assert!(!inferred);
        assert!(disabled_leads.is_empty());

        // 5) Exact port `--lead melody_lead:out` is respected verbatim.
        let cli = vec!["melody_lead:out".to_owned()];
        let (exact_leads, inferred) =
            resolve_analyze_leads(&plan, &cli, &active_no_role, false, &mut w).unwrap();
        assert!(!inferred);
        assert_eq!(
            exact_leads,
            vec![PortRef::new("melody_lead", "out").unwrap()]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn node_insert_chains_and_standalone_bus_inserts_cache_and_run_full_analyze() {
        let au_plugins = scan_installed_plugins_for(&[PluginFormat::Au]);
        let Some(dls) = au_plugins.iter().find(|p| p.name == "DLSMusicDevice") else {
            return;
        };
        let Some(delay) = au_plugins.iter().find(|p| p.name == "AUDelay") else {
            return;
        };

        let tmp = std::env::temp_dir().join(format!(
            "maac_node_insert_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&tmp).unwrap();

        let src = r#"maac 1;
import basic { builtin = "std/basic/1.1.0"; }
project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &master:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
region chorus { span = [0q, 4q]; }
node melody_lead { instrument = &basic.synth_lead; params = { level = 0.8; }; }
node guitar { instrument = &basic.synth_lead; params = { level = 0.5; }; }
node backing { instrument = &basic.synth_lead; params = { level = 0.4; }; }
node backing_bus { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }
node mix_bus { type = "core.sum/1"; config = { channels = 2; }; }
node master { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }
connect c1 { from = &melody_lead:out; to = &mix_bus:in; }
connect c2 { from = &guitar:out;      to = &mix_bus:in; }
connect c3 { from = &backing:out;     to = &backing_bus:in; }
connect c4 { from = &backing_bus:out; to = &mix_bus:in; }
connect c5 { from = &mix_bus:out;     to = &master:in; }
pattern p_mel {
  length = 4q;
  note m1 { at = 0q; dur = 3/4q; pitch = A4; velocity = 0.9; }
  note m2 { at = 1q; dur = 3/4q; pitch = B4; velocity = 0.9; }
  note m3 { at = 2q; dur = 3/4q; pitch = C5; velocity = 0.9; }
  note m4 { at = 3q; dur = 3/4q; pitch = D5; velocity = 0.9; }
}
pattern p_gtr {
  length = 4q;
  note g1 { at = 0q; dur = 2q; pitch = E3; velocity = 0.85; }
  note g2 { at = 2q; dur = 2q; pitch = A3; velocity = 0.85; }
}
track tm { target = &melody_lead:events; }
track tg { target = &guitar:events; }
track tb { target = &backing:events; }
place pm { pattern = &p_mel; track = &tm; at = 0q; }
place pg { pattern = &p_gtr; track = &tg; at = 0q; }
place pb { pattern = &p_gtr; track = &tb; at = 0q; }
"#;
        let score_path = tmp.join("song.maac");
        fs::write(&score_path, src).unwrap();

        let rack = RackFile {
            version: 1,
            slots: vec![
                RackSlotRecord {
                    target: SlotTarget::TrackInstrument("guitar".into()),
                    plugin_id: dls.id.clone(),
                    plugin_name: dls.name.clone(),
                    format: PluginFormat::Au,
                    warmup_ms: Some(100),
                    ..RackSlotRecord::default_extras()
                },
                RackSlotRecord {
                    target: SlotTarget::NodeInsert("guitar".into()),
                    plugin_id: delay.id.clone(),
                    plugin_name: delay.name.clone(),
                    format: PluginFormat::Au,
                    warmup_ms: Some(50),
                    gain_db: Some(-1.0),
                    ..RackSlotRecord::default_extras()
                },
                RackSlotRecord {
                    target: SlotTarget::NodeInsert("backing_bus".into()),
                    plugin_id: delay.id.clone(),
                    plugin_name: delay.name.clone(),
                    format: PluginFormat::Au,
                    warmup_ms: Some(50),
                    gain_db: Some(-2.0),
                    ..RackSlotRecord::default_extras()
                },
            ],
        };
        let rack_path = tmp.join("song.maac-rack.json");
        fs::write(&rack_path, serde_json::to_vec_pretty(&rack).unwrap()).unwrap();

        let cache_dir = tmp.join("cache");
        let wav1 = tmp.join("out1.wav");
        let wav2 = tmp.join("out2.wav");

        // Cold render with --analyze: runs TrackInstrument + chained NodeInsert +
        // standalone bus NodeInsert + full `maac::analyze`.
        cmd_render(RenderArgs {
            input: Some(&score_path),
            rack: Some(&rack_path),
            project_root: Some(&tmp),
            output: &wav1,
            format: Some(OutFormatArg::Float32),
            target_lufs: None,
            ceiling_dbtp: None,
            window: None,
            preroll: None,
            warmup_ms: 100,
            profile: ProfileArg::Default,
            artic_map: None,
            analyze: true,
            leads: &[],
            no_auto_lead: false,
            section: "auto",
            no_cache: false,
            no_plugin_cache: false,
            cache_dir: Some(&cache_dir),
            jobs: 0,
            force: true,
            json: false,
        })
        .unwrap();

        // Verify rack-stems cache populated 3 entries (track:guitar, insert:guitar, insert:backing_bus).
        let cached_count = fs::read_dir(cache_dir.join("rack-stems"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some(RACK_STEM_EXT))
            .count();
        assert_eq!(
            cached_count, 3,
            "expected 3 cached rack-stem files (track + 2 inserts)"
        );

        // Warm render: hits all 3 rack-stems and writes identical WAV bytes!
        cmd_render(RenderArgs {
            input: Some(&score_path),
            rack: Some(&rack_path),
            project_root: Some(&tmp),
            output: &wav2,
            format: Some(OutFormatArg::Float32),
            target_lufs: None,
            ceiling_dbtp: None,
            window: None,
            preroll: None,
            warmup_ms: 100,
            profile: ProfileArg::Default,
            artic_map: None,
            analyze: true,
            leads: &[],
            no_auto_lead: false,
            section: "auto",
            no_cache: false,
            no_plugin_cache: false,
            cache_dir: Some(&cache_dir),
            jobs: 0,
            force: true,
            json: false,
        })
        .unwrap();

        let bytes1 = fs::read(&wav1).unwrap();
        let bytes2 = fs::read(&wav2).unwrap();
        assert!(!bytes1.is_empty());
        assert_eq!(
            bytes1, bytes2,
            "warm cached NodeInsert render must match cold render byte-for-byte"
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pitch_expression_vibrato_and_slide_compile_to_midi_pitch_bend() {
        let src = r#"maac 1;
import orchestra { builtin = "std/orchestra/1.0.0"; }

project p {
  score = [0q, 6q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &gtr:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node gtr { instrument = &orchestra.violins; }

vibrato lead_vib { rate = 5Hz; depth = 40ct; delay = 150ms; rise = 100ms; shape = up; }
curve bend_up { clock = seconds; points = [(0ms, -200ct, linear), (100ms, 0ct, step)]; }

pattern p_solo {
  length = 6q;
  // Whole-step bend into A4 (-200ct -> 0ct over 100ms) followed by 5Hz vibrato (+40ct up)!
  note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.9; expression b { kind = pitch; curve = &bend_up; vibrato = &lead_vib; } }
  // Connected slide from A4 up to C5 (+300ct, so starts at -300ct and slides to 0ct over 100ms)
  note n2 { at = 2q; dur = 2q; pitch = C5; velocity = 0.85; slur = true; slide = 100ms; }
  // Plain note must cleanly reset pitch bend back to CENTER (8192)
  note n3 { at = 4q; dur = 2q; pitch = G4; velocity = 0.8; }
}
track t_gtr { target = &gtr:events; }
place pl { pattern = &p_solo; track = &t_gtr; at = 0q; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let timeline = ScoreTimeline::from_plan(&plan);
        let all_events = plan
            .query_events_score_window_with_limits(
                &plan.output().score_start_q,
                &plan.output().score_end_q,
                &PlanLimits::default(),
            )
            .unwrap();
        let note_joins = plan.note_joins();
        let labels = SourceLabelIndex::from_source(src);
        let span = RenderSpan {
            start: 0,
            end: plan.output().total_frames,
        };
        let ev_tl = build_track_timeline(
            &all_events,
            "gtr",
            span,
            &timeline,
            None,
            &[],
            &labels,
            false,
            &note_joins,
            48_000.0,
            12.0,
        );
        assert_eq!(ev_tl.musical_note_count, 3);
        assert!(
            ev_tl.pitch_bend_count > 40,
            "expected smooth bend + vibrato + slide pitch bend events, got {}",
            ev_tl.pitch_bend_count
        );

        let mut mock = RecordingMockInst {
            desc: make_desc("au:mock_gtr", "Emilyguitar", PluginFormat::Au),
            seen_notes: Vec::new(),
            seen_ccs: Vec::new(),
            seen_pitch_bends: Vec::new(),
        };
        let _ = render_instance_over_span(&mut mock, 48_000.0, 2, span, &timeline, &ev_tl, None);
        assert_eq!(mock.seen_pitch_bends.len(), ev_tl.pitch_bend_count);

        // 1) n1 onset at frame 0 starts at -200ct on ±12 semitones (~6827).
        let (f0, pb0) = mock.seen_pitch_bends[0];
        assert_eq!(f0, 0);
        let expected_neg200 = HostMidiPitchBend::from_cents(0, -200.0, 12.0).value;
        assert_eq!(pb0.value, expected_neg200);

        // 2) n1 vibrato after 150ms (7200..48000 frames) rises above CENTER (8192) up toward +40ct.
        let max_n1_vib = mock
            .seen_pitch_bends
            .iter()
            .filter(|&&(f, _)| (7_200..48_000).contains(&f))
            .map(|&(_, pb)| pb.value)
            .max()
            .unwrap_or(0);
        assert!(
            max_n1_vib > HostMidiPitchBend::CENTER + 150,
            "expected positive up-vibrato swing on n1, got max={max_n1_vib}"
        );

        // 3) n2 onset at frame 48000 (2q @ 120 BPM) starts at -300ct slide from A4 -> C5 (~6144).
        let expected_neg300 = HostMidiPitchBend::from_cents(0, -300.0, 12.0).value;
        let pb_n2_start = mock
            .seen_pitch_bends
            .iter()
            .find(|&&(f, _)| f == 48_000)
            .map(|&(_, pb)| pb.value)
            .expect("pitch bend at n2 slide onset");
        assert!(
            (i32::from(pb_n2_start) - i32::from(expected_neg300)).abs() <= 2,
            "expected slide start near {expected_neg300}, got {pb_n2_start}"
        );

        // 4) By end of n2 slide (~53000..96000) bend settles at CENTER (8192) and stays neutral on n3!
        let pb_at_n3 = mock
            .seen_pitch_bends
            .iter()
            .rev()
            .find(|&&(f, _)| f <= 96_000)
            .map(|&(_, pb)| pb.value)
            .unwrap();
        assert_eq!(pb_at_n3, HostMidiPitchBend::CENTER);

        // 5) Cache key changes when pitch_bend_range changes.
        let rec_2 = RackSlotRecord {
            target: SlotTarget::TrackInstrument("gtr".into()),
            plugin_id: "au:mock_gtr".into(),
            plugin_name: "Emilyguitar".into(),
            format: PluginFormat::Au,
            pitch_bend_range: Some(2.0),
            ..RackSlotRecord::default_extras()
        };
        let rec_12 = RackSlotRecord {
            pitch_bend_range: Some(12.0),
            ..rec_2.clone()
        };
        let k2 = compute_rack_stem_key(
            "au:mock_gtr",
            PluginFormat::Au,
            &rec_2,
            None,
            48_000,
            2,
            span,
            &plan,
            &ev_tl,
        );
        let k12 = compute_rack_stem_key(
            "au:mock_gtr",
            PluginFormat::Au,
            &rec_12,
            None,
            48_000,
            2,
            span,
            &plan,
            &ev_tl,
        );
        assert_ne!(k2, k12, "pitch_bend_range must affect rack stem cache key");
    }

    #[test]
    fn pressure_phrase_emits_continuous_cc1_and_cc11_swells_and_resets_between_touching_notes() {
        let src = r#"maac 1;
import orchestra { builtin = "std/orchestra/1.0.0"; }

project p {
  score = [0q, 10q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &vln:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node vln { instrument = &orchestra.violins; }

// Continuous bow swell across 8 beats (4 seconds @ 120 BPM): soft -> lush peak -> taper!
curve bow_swell {
  clock = score;
  points = [(0q, 1/10, linear), (4q, 9/10, linear), (8q, 1/5, step)];
}

pattern p_strings {
  length = 10q;
  note n1 { at = 0q; dur = 4q; pitch = A4; velocity = 0.55; }
  note n2 { at = 4q; dur = 4q; pitch = C5; velocity = 0.55; slur = true; }
  // Unphrased forte note after the phrase must get clean velocity fallback!
  note n3 { at = 8q; dur = 2q; pitch = E5; velocity = 0.95; }
  phrase swell { at = 0q; length = 8q; pressure = &bow_swell; }
}
track t_vln { target = &vln:events; }
place pl { pattern = &p_strings; track = &t_vln; at = 0q; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let timeline = ScoreTimeline::from_plan(&plan);
        let all_events = plan
            .query_events_score_window_with_limits(
                &plan.output().score_start_q,
                &plan.output().score_end_q,
                &PlanLimits::default(),
            )
            .unwrap();
        let note_joins = plan.note_joins();
        let labels = SourceLabelIndex::from_source(src);
        let span = RenderSpan {
            start: 0,
            end: plan.output().total_frames,
        };
        let ev_tl = build_track_timeline(
            &all_events,
            "vln",
            span,
            &timeline,
            None,
            &[],
            &labels,
            true,
            &note_joins,
            48_000.0,
            2.0,
        );
        let cc1s: Vec<(u64, u8)> = ev_tl
            .ccs
            .iter()
            .filter(|(_, cc)| cc.cc == 1)
            .map(|&(f, cc)| (f, cc.value))
            .collect();
        let cc11s: Vec<(u64, u8)> = ev_tl
            .ccs
            .iter()
            .filter(|(_, cc)| cc.cc == 11)
            .map(|&(f, cc)| (f, cc.value))
            .collect();

        assert!(
            cc1s.len() > 60,
            "expected dense continuous CC1 swell events, got {}",
            cc1s.len()
        );
        assert!(
            cc11s.len() > 40,
            "expected dense continuous CC11 expression events, got {}",
            cc11s.len()
        );
        // Starts soft (~41), peaks high near beat 4 (frame 96000, ~107), tapers near beat 8 (frame ~191999, ~49),
        // then jumps up on forte unphrased n3 at beat 8 (frame 192000, ~122)!
        assert!(
            cc1s[0].1 < 50,
            "expected soft opening CC1, got {:?}",
            cc1s[0]
        );
        let peak_cc1 = cc1s
            .iter()
            .filter(|&&(f, _)| (80_000..112_000).contains(&f))
            .map(|&(_, v)| v)
            .max()
            .unwrap_or(0);
        assert!(
            peak_cc1 > 98,
            "expected strong mid-phrase CC1 peak near beat 4, got {peak_cc1}"
        );
        let taper_cc1 = cc1s
            .iter()
            .rev()
            .find(|&&(f, _)| f < 192_000)
            .map(|&(_, v)| v)
            .unwrap_or(127);
        assert!(
            taper_cc1 < 60,
            "expected tapered CC1 before beat 8, got {taper_cc1}"
        );
        let n3_cc1 = cc1s
            .iter()
            .find(|&&(f, _)| f == 192_000)
            .map(|&(_, v)| v)
            .expect("expected fallback CC1 at unphrased n3 onset");
        assert!(
            n3_cc1 >= 118,
            "expected forte fallback CC1 on n3, got {n3_cc1}"
        );

        // Verify mock plugin receives every continuous CC event during offline render.
        let mut mock = RecordingMockInst {
            desc: make_desc("au:mock_bbcso", "BBC Symphony Orchestra", PluginFormat::Au),
            seen_notes: Vec::new(),
            seen_ccs: Vec::new(),
            seen_pitch_bends: Vec::new(),
        };
        let _ = render_instance_over_span(&mut mock, 48_000.0, 2, span, &timeline, &ev_tl, None);
        assert_eq!(mock.seen_ccs.len(), ev_tl.cc_count);
    }

    #[test]
    fn gain_expression_emits_continuous_cc11_and_composes_with_pressure() {
        let src = r#"maac 1;
import orchestra { builtin = "std/orchestra/1.0.0"; }

project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &vln:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

node vln { instrument = &orchestra.violins; }

curve g_fade { clock = normalized; points = [(0, 1, linear), (1, 1/5, step)]; }
curve p_flat { clock = normalized; points = [(0, 4/5, step), (1, 4/5, step)]; }

pattern p_expr {
  length = 4q;
  note n1 {
    at = 0q; dur = 4q; pitch = A4; velocity = 0.8;
    expression p { kind = pressure; curve = &p_flat; }
    expression g { kind = gain; curve = &g_fade; }
  }
}
track t_vln { target = &vln:events; }
place pl { pattern = &p_expr; track = &t_vln; at = 0q; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let timeline = ScoreTimeline::from_plan(&plan);
        let all_events = plan
            .query_events_score_window_with_limits(
                &plan.output().score_start_q,
                &plan.output().score_end_q,
                &PlanLimits::default(),
            )
            .unwrap();
        let note_joins = plan.note_joins();
        let labels = SourceLabelIndex::from_source(src);
        let span = RenderSpan {
            start: 0,
            end: plan.output().total_frames,
        };
        let ev_tl = build_track_timeline(
            &all_events,
            "vln",
            span,
            &timeline,
            None,
            &[],
            &labels,
            true,
            &note_joins,
            48_000.0,
            2.0,
        );
        let cc11s: Vec<u8> = ev_tl
            .ccs
            .iter()
            .filter(|(_, cc)| cc.cc == 11)
            .map(|&(_, cc)| cc.value)
            .collect();
        assert!(
            cc11s.len() > 40,
            "expected smooth CC11 fade from composed gain+pressure, got {}",
            cc11s.len()
        );
        assert!(
            *cc11s.first().unwrap() > 100 && *cc11s.last().unwrap() < 30,
            "expected CC11 to fade from >100 down to <30, got first={} last={}",
            cc11s.first().unwrap(),
            cc11s.last().unwrap()
        );
    }

    struct AutomatedGainMockFx {
        desc: PluginDescriptor,
        params: Vec<crate::plugins::PluginParamDescriptor>,
        gain: f32,
        history: Vec<(u64, u32, f32)>,
    }

    impl PluginInstance for AutomatedGainMockFx {
        fn descriptor(&self) -> &PluginDescriptor {
            &self.desc
        }
        fn activate(&mut self, _sr: f64, _max: usize) -> Result<(), String> {
            Ok(())
        }
        fn reset(&mut self) {}
        fn params(&self) -> &[crate::plugins::PluginParamDescriptor] {
            &self.params
        }
        fn get_param(&self, id: u32) -> Option<f32> {
            (id == 7).then_some(self.gain)
        }
        fn set_param(&mut self, id: u32, val: f32) {
            if id == 7 {
                self.gain = val;
            }
            self.history.push((self.history.len() as u64, id, val));
        }
        fn process_instrument(
            &mut self,
            _ctx: HostBlockContext,
            _events: &[HostNoteEvent],
            _ch: usize,
            _out: &mut [f64],
        ) {
        }
        fn process_effect(&mut self, _ctx: HostBlockContext, _ch: usize, io: &mut [f64]) {
            let g = f64::from(self.gain);
            for s in io {
                *s *= g;
            }
        }
        fn save_state(&self) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }
        fn load_state(&mut self, _bytes: &[u8]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn param_automations_step_and_linear_drive_plugin_params_and_invalidate_cache() {
        use crate::plugins::rack_file::RackParamPoint;
        use crate::plugins::PluginParamDescriptor;

        let src = r#"maac 1;
project p {
  score = [0q, 4q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &osc:out;
  tail = 0s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node osc { type = "core.sine/1"; config = { voices = 1; }; }
pattern pat { length = 4q; note n1 { at = 0q; dur = 4q; pitch = A4; velocity = 0.8; } }
track t { target = &osc:events; }
place pl { pattern = &pat; track = &t; at = 0q; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let timeline = ScoreTimeline::from_plan(&plan);
        let span = RenderSpan {
            start: 0,
            end: plan.output().total_frames,
        };

        let mut fx = AutomatedGainMockFx {
            desc: PluginDescriptor {
                id: "clap:test.gain".into(),
                name: "Test Gain".into(),
                vendor: "Test".into(),
                format: PluginFormat::Clap,
                kind: PluginKind::Effect,
                path: None,
            },
            params: vec![PluginParamDescriptor {
                id: 7,
                name: "Decay".into(),
                unit_label: "s".into(),
                min: 0.1,
                max: 5.0,
                default: 1.0,
                logarithmic: false,
            }],
            gain: 1.0,
            history: Vec::new(),
        };

        let autos = vec![
            RackParamAutomation {
                param: Some("decay".into()),
                param_id: None,
                points: vec![
                    RackParamPoint {
                        q: 0.0,
                        value: 1.0,
                        shape: RackParamShape::Linear,
                    },
                    RackParamPoint {
                        q: 2.0,
                        value: 3.0,
                        shape: RackParamShape::Step,
                    },
                    RackParamPoint {
                        q: 3.0,
                        value: 9.0, // clamped to max 5.0
                        shape: RackParamShape::Step,
                    },
                ],
            },
            RackParamAutomation {
                param: Some("Nonexistent Knob".into()),
                param_id: None,
                points: vec![RackParamPoint {
                    q: 0.0,
                    value: 0.5,
                    shape: RackParamShape::Step,
                }],
            },
        ];

        let mut warnings = Vec::new();
        let mut lanes = resolve_param_automations(&fx, &autos, &timeline, &mut warnings);
        assert_eq!(lanes.len(), 1);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Nonexistent Knob"));

        // At q=0 (frame 0): 1.0; at q=1 (frame 24000): linear midpoint 2.0;
        // at q=2.5 (frame 60000): step holds 3.0; at q=3.5 (frame 84000): clamped to 5.0.
        apply_param_automations_at_frame(&mut fx, &mut lanes, 0);
        assert!((fx.gain - 1.0).abs() < 1e-5);
        apply_param_automations_at_frame(&mut fx, &mut lanes, 24_000);
        assert!((fx.gain - 2.0).abs() < 1e-3, "midpoint gain={}", fx.gain);
        apply_param_automations_at_frame(&mut fx, &mut lanes, 60_000);
        assert!((fx.gain - 3.0).abs() < 1e-5);
        apply_param_automations_at_frame(&mut fx, &mut lanes, 84_000);
        assert!((fx.gain - 5.0).abs() < 1e-5);

        // Cache key changes when param_automations change, and stays unchanged without them.
        let rec_plain = RackSlotRecord {
            target: SlotTarget::NodeInsert("osc".into()),
            plugin_id: "clap:test.gain".into(),
            plugin_name: "Test Gain".into(),
            format: PluginFormat::Clap,
            ..RackSlotRecord::default_extras()
        };
        let mut rec_auto_a = rec_plain.clone();
        rec_auto_a.param_automations = vec![autos[0].clone()];
        let mut rec_auto_b = rec_auto_a.clone();
        rec_auto_b.param_automations[0].points[1].value = 3.5;

        let k_plain = compute_rack_insert_key(
            "up",
            "clap:test.gain",
            PluginFormat::Clap,
            &rec_plain,
            None,
            48_000,
            2,
            span,
            &plan,
        );
        let k_a = compute_rack_insert_key(
            "up",
            "clap:test.gain",
            PluginFormat::Clap,
            &rec_auto_a,
            None,
            48_000,
            2,
            span,
            &plan,
        );
        let k_b = compute_rack_insert_key(
            "up",
            "clap:test.gain",
            PluginFormat::Clap,
            &rec_auto_b,
            None,
            48_000,
            2,
            span,
            &plan,
        );
        assert_ne!(k_plain, k_a);
        assert_ne!(k_a, k_b);
    }

    #[test]
    fn pcm24_wav_roundtrips_24bit_signed_samples_and_cli_accepts_negative_lufs_flags() {
        let cli = RackCli::try_parse_from([
            "maac-rack",
            "render",
            "song.maac",
            "-o",
            "out.wav",
            "--format",
            "pcm24",
            "--target-lufs",
            "-14.0",
            "--ceiling-dbtp",
            "-1.0",
        ])
        .expect("clap parses negative mastering flags and pcm24 format");
        match cli.command {
            RackCommand::Render {
                format,
                target_lufs,
                ceiling_dbtp,
                ..
            } => {
                assert_eq!(format, Some(OutFormatArg::Pcm24));
                assert_eq!(target_lufs, Some(-14.0));
                assert_eq!(ceiling_dbtp, Some(-1.0));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let wav_path =
            std::env::temp_dir().join(format!("maac-rack-pcm24-test-{}.wav", std::process::id()));
        let input = [0.0_f64, 0.5, -0.5, 1.0, -1.0, 0.1234567];
        write_audio_output(&wav_path, OutFormatArg::Pcm24, 48_000, 2, &input).unwrap();

        let mut reader = hound::WavReader::open(&wav_path).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.bits_per_sample, 24);
        assert_eq!(spec.sample_format, SampleFormat::Int);
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.sample_rate, 48_000);
        let decoded: Vec<f64> = reader
            .samples::<i32>()
            .map(|s| f64::from(s.unwrap()) / 8_388_607.0)
            .collect();
        let _ = fs::remove_file(&wav_path);
        assert_eq!(decoded.len(), input.len());
        for (a, b) in input.iter().zip(decoded.iter()) {
            assert!((a - b).abs() < 1e-6, "expected {a}, got {b}");
        }
    }

    #[test]
    fn apply_mastering_supports_lossless_linear_lift_and_true_peak_limited_target_lufs() {
        // 1.2s stereo 440 Hz sine at -24 dBFS peak (~ -24 LUFS) with realistic transient peaks.
        let sr = 48_000_u32;
        let frames = (sr as usize) * 12 / 10;
        let mut raw = Vec::with_capacity(frames * 2);
        for n in 0..frames {
            let t = n as f64 / f64::from(sr);
            let env = if n % 12_000 < 200 { 3.5 } else { 1.0 };
            let s = (0.06 * env * (2.0 * std::f64::consts::PI * 440.0 * t).sin()).clamp(-0.9, 0.9);
            raw.push(s);
            raw.push(s * 0.95);
        }

        // Case 1: Linear lift within ceiling (-18 LUFS / -3 dBTP) -> 0 limiting.
        let mut warnings = Vec::new();
        let (_, lin_sum) =
            apply_mastering(&raw, sr, 2, Some(-18.0), Some(-3.0), &mut warnings).unwrap();
        assert!(warnings.is_empty());
        assert!(!lin_sum.limited);
        assert_eq!(lin_sum.max_gain_reduction_db, 0.0);
        let post_lufs = lin_sum.post_lufs.unwrap();
        assert!((post_lufs - (-18.0)).abs() <= 0.1, "got {post_lufs}");
        assert!(lin_sum.post_true_peak_dbtp.unwrap() <= -2.99);
        assert_eq!(lin_sum.post_clipped_samples, 0);

        // Case 2: Hot target (-10 LUFS / -1 dBTP) -> iterative lookahead true-peak limiting.
        let (_, lim_sum) =
            apply_mastering(&raw, sr, 2, Some(-10.0), Some(-1.0), &mut warnings).unwrap();
        assert!(lim_sum.limited);
        assert!(lim_sum.max_gain_reduction_db > 1.0);
        let post_lim_lufs = lim_sum.post_lufs.unwrap();
        assert!(
            (post_lim_lufs - (-10.0)).abs() <= 0.15,
            "got {post_lim_lufs}"
        );
        assert!(
            lim_sum.post_true_peak_dbtp.unwrap() <= -0.95,
            "got {:?}",
            lim_sum.post_true_peak_dbtp
        );
        assert_eq!(lim_sum.post_clipped_samples, 0);

        // Case 3: Ceiling-only guard on already-quiet signal is a no-op.
        let (_, noop_sum) = apply_mastering(&raw, sr, 2, None, Some(-1.0), &mut warnings).unwrap();
        assert!(!noop_sum.limited);
        assert_eq!(noop_sum.applied_gain_db, 0.0);
        assert_eq!(noop_sum.max_gain_reduction_db, 0.0);
    }

    #[test]
    fn resolve_worker_jobs_defaults_and_overrides() {
        let auto = resolve_worker_jobs(0);
        assert!(
            (1..=4).contains(&auto),
            "auto jobs should be in 1..=4, got {auto}"
        );
        assert_eq!(resolve_worker_jobs(1), 1);
        assert_eq!(resolve_worker_jobs(6), 6);
    }

    #[test]
    fn group_disjoint_plugin_components_merges_overlapping_plugins() {
        let sets: Vec<BTreeSet<String>> = vec![
            ["p_a".into(), "p_b".into()].into_iter().collect(),
            ["p_c".into()].into_iter().collect(),
            ["p_b".into(), "p_d".into()].into_iter().collect(),
            ["p_e".into()].into_iter().collect(),
            ["p_d".into()].into_iter().collect(),
        ];
        let comps = group_disjoint_plugin_components(&sets);
        assert_eq!(comps, vec![vec![0, 2, 4], vec![1], vec![3]]);
    }

    #[test]
    fn partition_standalone_waves_batches_independent_buses_and_orders_downstream() {
        let src = r#"maac 1;
import basic { builtin = "std/basic/1.1.0"; }
project p {
  score = [0q, 2q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node src_a { instrument = &basic.synth_lead; params = { level = 0.5; }; }
node src_b { instrument = &basic.synth_lead; params = { level = 0.5; }; }
node bus_a { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }
node bus_b { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }
node glue_sum { type = "core.sum/1"; config = { channels = 2; }; }
node glue { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }
node master { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }
connect c1 { from = &src_a:out; to = &bus_a:in; }
connect c2 { from = &src_b:out; to = &bus_b:in; }
connect c3 { from = &bus_a:out; to = &glue_sum:in; }
connect c4 { from = &bus_b:out; to = &glue_sum:in; }
connect c5 { from = &glue_sum:out; to = &glue:in; }
connect c6 { from = &glue:out; to = &master:in; }
"#;
        let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src)).unwrap();
        let engine = DspEngine::new_artifact(&plan).unwrap();
        let empty: [&RackSlotRecord; 0] = [];
        let mut standalone = vec![
            (
                engine.node_topo_position("bus_a").unwrap(),
                "bus_a".to_owned(),
                empty.as_slice(),
            ),
            (
                engine.node_topo_position("bus_b").unwrap(),
                "bus_b".to_owned(),
                empty.as_slice(),
            ),
            (
                engine.node_topo_position("glue").unwrap(),
                "glue".to_owned(),
                empty.as_slice(),
            ),
        ];
        standalone.sort_by_key(|(pos, _, _)| *pos);
        let waves = partition_standalone_waves(&engine, standalone);
        assert_eq!(
            waves.len(),
            2,
            "independent buses must batch into wave 0 before downstream glue"
        );
        let wave0: BTreeSet<&str> = waves[0].iter().map(|(id, _)| id.as_str()).collect();
        let wave1: Vec<&str> = waves[1].iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(wave0, BTreeSet::from(["bus_a", "bus_b"]));
        assert_eq!(wave1, vec!["glue"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn parallel_jobs_and_wave_batching_match_sequential_bit_for_bit() {
        let au_catalog = scan_installed_plugins_for(&[PluginFormat::Au]);
        let dls = au_catalog
            .iter()
            .find(|p| p.kind == PluginKind::Instrument && p.name.contains("DLSMusicDevice"))
            .expect("built-in macOS DLSMusicDevice AU");
        let midisynth = au_catalog
            .iter()
            .find(|p| p.kind == PluginKind::Instrument && p.name.contains("AUMIDISynth"));
        let delay = au_catalog
            .iter()
            .find(|p| p.kind == PluginKind::Effect && p.name.contains("AUDelay"))
            .expect("built-in macOS AUDelay AU");
        let lowpass = au_catalog
            .iter()
            .find(|p| p.kind == PluginKind::Effect && p.name.contains("AULowpass"))
            .expect("built-in macOS AULowpass AU");
        let hipass = au_catalog
            .iter()
            .find(|p| p.kind == PluginKind::Effect && p.name.contains("AUHipass"))
            .expect("built-in macOS AUHipass AU");

        let tmp = std::env::temp_dir().join(format!(
            "maac-rack-parallel-wave-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let src = r#"maac 1;
import basic { builtin = "std/basic/1.1.0"; }

project p {
  score = [0q, 2q];
  rate = 48000Hz;
  tempo = &clock;
  meter = &metre;
  output = &master:out;
  tail = 1/4s;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
region chorus { span = [0q, 2q]; }

node lead_a { instrument = &basic.synth_lead; params = { level = 0.6; }; }
node lead_b { instrument = &basic.synth_lead; params = { level = 0.5; }; }
node pad { instrument = &basic.synth_lead; params = { level = 0.4; }; }
node bus_a { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.8; }; }
node bus_b { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.8; }; }
node glue_sum { type = "core.sum/1"; config = { channels = 2; }; }
node glue { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.9; }; }
node master { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1; }; }

connect c1 { from = &lead_a:out; to = &glue_sum:in; }
connect c2 { from = &lead_b:out; to = &bus_a:in; }
connect c3 { from = &pad:out; to = &bus_b:in; }
connect c4 { from = &bus_a:out; to = &glue_sum:in; }
connect c5 { from = &bus_b:out; to = &glue_sum:in; }
connect c6 { from = &glue_sum:out; to = &glue:in; }
connect c7 { from = &glue:out; to = &master:in; }

pattern p_a {
  length = 2q;
  note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.85; }
  note n2 { at = 1q; dur = 1q; pitch = C5; velocity = 0.85; }
}
pattern p_b {
  length = 2q;
  note n1 { at = 0q; dur = 2q; pitch = E4; velocity = 0.8; }
}
track ta { target = &lead_a:events; }
track tb { target = &lead_b:events; }
track tp { target = &pad:events; }
place pa { pattern = &p_a; track = &ta; at = 0q; }
place pb { pattern = &p_b; track = &tb; at = 0q; }
place pp { pattern = &p_b; track = &tp; at = 0q; }
"#;
        let score_path = tmp.join("song.maac");
        fs::write(&score_path, src).unwrap();

        let mut slots = vec![
            RackSlotRecord {
                target: SlotTarget::TrackInstrument("lead_a".into()),
                plugin_id: dls.id.clone(),
                plugin_name: dls.name.clone(),
                format: PluginFormat::Au,
                warmup_ms: Some(50),
                ..RackSlotRecord::default_extras()
            },
            RackSlotRecord {
                target: SlotTarget::NodeInsert("lead_a".into()),
                plugin_id: delay.id.clone(),
                plugin_name: delay.name.clone(),
                format: PluginFormat::Au,
                warmup_ms: Some(25),
                gain_db: Some(-1.0),
                ..RackSlotRecord::default_extras()
            },
            RackSlotRecord {
                target: SlotTarget::NodeInsert("bus_a".into()),
                plugin_id: lowpass.id.clone(),
                plugin_name: lowpass.name.clone(),
                format: PluginFormat::Au,
                warmup_ms: Some(25),
                ..RackSlotRecord::default_extras()
            },
            RackSlotRecord {
                target: SlotTarget::NodeInsert("bus_b".into()),
                plugin_id: hipass.id.clone(),
                plugin_name: hipass.name.clone(),
                format: PluginFormat::Au,
                warmup_ms: Some(25),
                ..RackSlotRecord::default_extras()
            },
            RackSlotRecord {
                target: SlotTarget::NodeInsert("glue".into()),
                plugin_id: delay.id.clone(),
                plugin_name: delay.name.clone(),
                format: PluginFormat::Au,
                warmup_ms: Some(25),
                gain_db: Some(-0.5),
                ..RackSlotRecord::default_extras()
            },
        ];
        if let Some(ms) = midisynth {
            slots.insert(
                1,
                RackSlotRecord {
                    target: SlotTarget::TrackInstrument("lead_b".into()),
                    plugin_id: ms.id.clone(),
                    plugin_name: ms.name.clone(),
                    format: PluginFormat::Au,
                    warmup_ms: Some(50),
                    ..RackSlotRecord::default_extras()
                },
            );
        }
        let rack = RackFile { version: 1, slots };
        let rack_path = tmp.join("song.maac-rack.json");
        fs::write(&rack_path, serde_json::to_vec_pretty(&rack).unwrap()).unwrap();

        let wav_seq = tmp.join("seq.wav");
        let wav_par = tmp.join("par.wav");
        let wav_par_an = tmp.join("par_an.wav");
        let wav_seq_an = tmp.join("seq_an.wav");

        for (out_path, jobs, analyze) in [
            (&wav_seq, 1usize, false),
            (&wav_par, 4usize, false),
            (&wav_seq_an, 1usize, true),
            (&wav_par_an, 4usize, true),
        ] {
            cmd_render(RenderArgs {
                input: Some(&score_path),
                rack: Some(&rack_path),
                project_root: Some(&tmp),
                output: out_path,
                format: Some(OutFormatArg::Float32),
                target_lufs: None,
                ceiling_dbtp: None,
                window: None,
                preroll: None,
                warmup_ms: 50,
                profile: ProfileArg::Default,
                artic_map: None,
                analyze,
                leads: &[],
                no_auto_lead: false,
                section: "auto",
                no_cache: true,
                no_plugin_cache: true,
                cache_dir: None,
                jobs,
                force: true,
                json: false,
            })
            .unwrap();
        }

        let seq_bytes = fs::read(&wav_seq).unwrap();
        let par_bytes = fs::read(&wav_par).unwrap();
        let seq_an_bytes = fs::read(&wav_seq_an).unwrap();
        let par_an_bytes = fs::read(&wav_par_an).unwrap();
        assert!(!seq_bytes.is_empty());
        assert_eq!(
            seq_bytes, par_bytes,
            "--jobs 4 parallel + wave-batched render must match --jobs 1 byte-for-byte"
        );
        assert_eq!(
            seq_bytes, seq_an_bytes,
            "--analyze path must produce identical audio to non-analyze path"
        );
        assert_eq!(
            seq_an_bytes, par_an_bytes,
            "--jobs 4 --analyze render must match --jobs 1 --analyze byte-for-byte"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}
