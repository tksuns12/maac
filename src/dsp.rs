//! Sample based execution for MaaC foundation processors and reusable instruments.
//!
//! The plan is the execution boundary.  [`DspEngine::new`] validates it before
//! allocating render state, and [`DspEngine::render`] resets that state before
//! every render.  A callback receives one interleaved output frame at a time;
//! the slice is valid until the callback returns.

use crate::audio_buffer::OwnedAudioSlice;
use crate::audio_clip::{prepare_clip, PreparedAudioClip};
use crate::convolve::{PartitionedConvolver, PreparedIr};
use crate::expression::ExpressionRuntime;
use crate::graph::ParameterRate;
use crate::kit::{KitRuntime, KitSample};
use crate::kit_instrument::KitInstrumentRuntime;
use crate::plan::{
    AutomationAnchorView, AutomationClock, EventKind, EventView, GainExpression, Interpolation,
    PitchExpression, Plan, PlanError, PlanLimits, PlanView, PortRef, PressureExpression, Processor,
    ProcessorView, Rational, TimbreExpression,
};
use crate::plan_artifact::PlanArtifact;
use crate::plan_v3::{TimingContext, VersionedPlan};
use crate::production_compressor::{Compressor, CompressorParams};
use crate::production_eq::Eq;
use crate::production_limiter::{Limiter, LimiterParams};
use crate::production_reverb::Reverb;
use crate::tempo::TimeValue;
use crate::voice::{CompiledEffect, EffectRuntime};
use crate::voice::{CompiledInstrument, InstrumentRuntime};
use crate::wavetable::TableBank;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock};

/// Result type used by the streaming renderer and its callback.
pub type Result<T> = std::result::Result<T, RenderError>;

/// Errors raised before or during a render.
#[derive(Clone, Debug, PartialEq)]
pub enum RenderError {
    /// The plan was rejected at the execution boundary.
    Plan(PlanError),
    /// A graph or port was not executable despite passing the plan validator.
    RenderState(String),
    /// A processor parameter or computed value was not finite or was outside
    /// the processor's declared range.
    Nonfinite(String),
    /// A polyphonic node has no free voice at a note-on. Release tails count as
    /// allocated voices until their envelope reaches zero.
    VoiceLimit { node: String, address: String },
    /// The caller stopped a render through its callback.
    Callback(String),
}

impl RenderError {
    /// Stable wire-style code useful to a CLI or test harness.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Plan(error) => match error.code.as_str() {
                "E_VERSION" => "E_VERSION",
                "E_ASSET" => "E_ASSET",
                "E_HASH" => "E_HASH",
                "E_UNKNOWN_FIELD" => "E_UNKNOWN_FIELD",
                "E_UNKNOWN_KIND" => "E_UNKNOWN_KIND",
                "E_REFERENCE" => "E_REFERENCE",
                "E_RANGE" => "E_RANGE",
                "E_SCHEDULE" => "E_SCHEDULE",
                "E_TEMPO" => "E_TEMPO",
                "E_INTERVAL" => "E_INTERVAL",
                "E_TIME_PRECISION" => "E_TIME_PRECISION",
                "E_SUBSAMPLE_NOTE" => "E_SUBSAMPLE_NOTE",
                "E_AUTOMATION_WRITER" => "E_AUTOMATION_WRITER",
                "E_CAPABILITY" => "E_CAPABILITY",
                "E_PORT_TYPE" | "E_PORT_CARDINALITY" => "E_PORT_TYPE",
                "E_ALGEBRAIC_LOOP" => "E_ALGEBRAIC_LOOP",
                "E_VOICE_LIMIT" => "E_VOICE_LIMIT",
                "E_NONFINITE" => "E_NONFINITE",
                "E_IO" => "E_IO",
                "E_RESOURCE_LIMIT" | "E_RATIONAL_LIMIT" => "E_RESOURCE_LIMIT",
                _ => "E_RENDER_STATE",
            },
            Self::RenderState(_) => "E_RENDER_STATE",
            Self::Nonfinite(_) => "E_NONFINITE",
            Self::VoiceLimit { .. } => "E_VOICE_LIMIT",
            Self::Callback(_) => "E_RENDER_CALLBACK",
        }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Plan(error) => error.fmt(f),
            Self::RenderState(message) => write!(f, "E_RENDER_STATE: {message}"),
            Self::Nonfinite(message) => write!(f, "E_NONFINITE: {message}"),
            Self::VoiceLimit { node, address } => {
                write!(
                    f,
                    "E_VOICE_LIMIT at {node}: voice capacity exceeded for {address}"
                )
            }
            Self::Callback(message) => write!(f, "E_RENDER_CALLBACK: {message}"),
        }
    }
}

impl std::error::Error for RenderError {}

impl From<PlanError> for RenderError {
    fn from(value: PlanError) -> Self {
        Self::Plan(value)
    }
}

/// Runtime storage for validated embedded PCM samples.
///
/// Existing constructors use [`AudioStorageMode::Memory`]. Disk mode snapshots
/// the same validated PCM into a private temporary file and samples it through
/// a bounded page cache; it does not change artifact encoding or asset limits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioStorageMode {
    /// Decode all samples into memory when preparing the engine.
    #[default]
    Memory,
    /// Keep decoded PCM out of memory and read it through a bounded cache.
    Disk,
}

/// Render a validated plan to a frame callback.
pub fn render<F>(plan: &Plan, callback: F) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    render_with_limits(plan, &PlanLimits::default(), callback)
}

/// Validate and stream a plan under an explicit caller resource allowance.
pub fn render_with_limits<F>(plan: &Plan, limits: &PlanLimits, callback: F) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    DspEngine::new_with_limits(plan, limits)?.render(callback)
}

/// Alias with an explicit name for callers that prefer not to shadow a local
/// `render` function.
pub fn render_plan<F>(plan: &Plan, callback: F) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    render(plan, callback)
}

/// Explicit-name alias for streaming with caller-selected limits.
pub fn render_plan_with_limits<F>(plan: &Plan, limits: &PlanLimits, callback: F) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    render_with_limits(plan, limits, callback)
}

/// Resettable sample based renderer for one immutable performance plan.
pub struct DspEngine<'a> {
    plan: PlanView<'a>,
    limits: PlanLimits,
    rate: f64,
    channels: usize,
    nodes: Vec<NodeState>,
    node_indices: HashMap<String, usize>,
    topo_order: Vec<usize>,
    control_order: Vec<usize>,
    modulations: Vec<ModulationRuntime>,
    incoming_modulations: Vec<Vec<usize>>,
    incoming: Vec<Vec<usize>>,
    connections: Vec<ConnectionRuntime>,
    events: Vec<EventRuntime>,
    /// For each note of a connected line, the line and its place in it.
    lines: Vec<Option<LinePlace>>,
    on_events: BTreeMap<u64, Vec<usize>>,
    off_events: BTreeMap<u64, Vec<usize>>,
    tempo: TempoRuntime,
    frame: Vec<f64>,
    /// Nodes whose parameters cannot change during a render: no automation,
    /// no incoming modulation, and not a control source.
    fixed_parameters: Vec<bool>,
    /// Whether a fixed node's parameters have been evaluated, validated and
    /// applied since the last reset.
    parameters_settled: Vec<bool>,
    /// For a node with no modulation and no control: the first frame at which
    /// its automations may change a parameter. Until then re-evaluating,
    /// validating and applying its parameters would repeat the last frame.
    parameters_valid_until: Vec<u64>,
    /// Each node's frames with a note, hit or release, ascending.
    event_frames: Vec<Vec<u64>>,
    /// Block horizons stop at every multiple of this frame count, so an
    /// instrument holds nothing rendered ahead there; 0 means no checkpoints.
    checkpoint_rule: CheckpointRule,
    checkpoints: Vec<Checkpoint>,
    /// Set on an engine restored from a checkpoint: the frame it continues at.
    resume_frame: Option<u64>,
    /// Where an approximate (preview) render began: a chunk that continues it
    /// keeps skipping what a render from that frame never started.
    preview_origin: Option<u64>,
    /// How many threads render instrument blocks (1 renders on the caller's).
    threads: usize,
    /// How many batches of blocks went to several threads.
    parallel_batches: u64,
    /// The most jobs any batch was shared out in.
    widest_batch: usize,
    /// While a render hands its checkpoints on as they are taken, instead of
    /// keeping them in `checkpoints`.
    checkpoint_sink: Option<CheckpointSink>,
    /// Live real-time node mute targets (all false for normal offline renders).
    live_muted: Vec<bool>,
    /// Per-node smooth mute gain (1.0 = unmuted, 0.0 = muted), ramped over ~5 ms.
    live_mute_gain: Vec<f64>,
    /// Fast-path flag: true only while any node is muted or ramping.
    has_live_mutes: bool,
    /// Sticky flag set once live mutes, live parameter overrides, or an active
    /// external host processor have perturbed this engine since its last clean
    /// start, reset, or pure checkpoint restore.
    live_tainted: bool,
    /// Original plan `base_params` per node, captured lazily only when live
    /// parameter overrides are active so [`Self::clear_live_params`] can
    /// restore the plan's exact values.
    original_base_params: Option<Vec<BTreeMap<String, f64>>>,
    /// When the project output port is a kit piece tap rather than `:out`,
    /// its piece index on the output node.
    output_piece: Option<usize>,
}

type CheckpointSink = Box<dyn FnMut(Checkpoint) -> Result<()> + Send + Sync>;

/// The state of a render just before `frame`: every node's processors, voices
/// and buffers. It owns its state and borrows no plan, so it outlives the plan
/// it was taken from. [`DspEngine::restore_from`] continues the render from it
/// on an engine built for the same plan, or for an edited one when the edit
/// leaves everything before `frame` unchanged.
#[derive(Clone)]
pub struct Checkpoint {
    frame: u64,
    nodes: Vec<NodeState>,
    output: Vec<f64>,
}

impl Checkpoint {
    pub fn frame(&self) -> u64 {
        self.frame
    }
}

/// Where a render keeps checkpoints.
#[derive(Clone, Debug)]
enum CheckpointRule {
    Off,
    /// Before every multiple of this many frames.
    Every(u64),
    /// Before each of these frames, ascending.
    At(Vec<u64>),
}

impl CheckpointRule {
    fn due(&self, frame: u64) -> bool {
        match self {
            Self::Off => false,
            Self::Every(every) => frame.is_multiple_of(*every),
            Self::At(frames) => frames.binary_search(&frame).is_ok(),
        }
    }

    /// The first checkpoint frame after `frame`.
    fn next_after(&self, frame: u64) -> Option<u64> {
        match self {
            Self::Off => None,
            Self::Every(every) => Some((frame / every + 1) * every),
            Self::At(frames) => frames
                .get(frames.partition_point(|&at| at <= frame))
                .copied(),
        }
    }
}

/// Marks a restored engine whose resumed render has started: its state is no
/// longer a checkpoint's.
const RESUME_SPENT: u64 = u64::MAX;

/// The closest two checkpoints may be. Each one copies the engine, so a spacing
/// of a few frames would spend the render copying.
const MIN_CHECKPOINT_SPACING: u64 = 32;

/// Instrument blocks end on multiples of this many frames.
const BLOCK_GRID: u64 = 128;

/// How many threads an engine renders on unless told otherwise: the number in
/// `MAAC_RENDER_THREADS`, else the machine's cores up to four. The output is
/// the same whatever the number, so this only trades time for cores.
fn default_threads() -> usize {
    std::env::var("MAAC_RENDER_THREADS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|&threads| threads >= 1)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .min(4)
        })
}

/// How much work, besides the costliest instrument's, a batch of blocks needs
/// before it is rendered on several threads: 100 000 ns, or the number in
/// `MAAC_PARALLEL_MIN_NANOS` (the tests set 0 to parallelise every batch).
pub(crate) fn parallel_batch_min_nanos() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("MAAC_PARALLEL_MIN_NANOS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(100_000)
    })
}

#[cfg(feature = "native")]
mod background;
mod checkpoint;
mod host;
#[cfg(feature = "native")]
mod playback;
pub(crate) mod pool;
mod session;
#[cfg(feature = "native")]
pub use background::{BackgroundSession, SessionStatus};
pub use checkpoint::{CheckpointSet, Resumed, Reuse};
pub use host::{HostBlockContext, HostNoteEvent, HostProcessor};
#[cfg(feature = "native")]
pub use playback::{Playback, PlaybackConfig, PlaybackStatus, PlaybackSwitch};
pub use session::{RenderReport, RenderSession, SessionPolicy, ESTIMATED_CHECKPOINT_BYTES};

type NodeReplacementFill<'a> = dyn FnMut(usize, u64, &mut [f64]) -> Result<()> + 'a;

/// The frames a render produces, `start .. end`. A span from frame 0 renders
/// exactly as the full plan does, up to `end`. A span that starts later is a
/// preview: the engine starts from reset state at `start`, restarts there any
/// note still sounding, and drops earlier hits, so its frames only
/// approximate a full render's. (An engine made by [`DspEngine::restore_from`] is
/// the exception: it continues the exact render from its checkpoint frame.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderSpan {
    pub start: u64,
    pub end: u64,
}

struct NodeReplacement<'a> {
    indices: Vec<usize>,
    fill: &'a mut NodeReplacementFill<'a>,
}

struct RenderStage {
    audio_nodes: Vec<usize>,
    delay_nodes: Vec<usize>,
    insert_target: Option<usize>,
}

struct StagedSchedule {
    cut_delays: Vec<usize>,
    cut_delay_inserts: Vec<usize>,
    max_sub_block: usize,
    stages: Vec<RenderStage>,
}

/// Immutable compiled plan resources (decoded audio assets, FFT wavetable
/// mipmaps, pitched sample playbacks, Cranelift-JIT compiled instruments, and
/// compiled effects) that can be shared across edits whenever a resource's
/// definition is unchanged.
#[derive(Clone, Default)]
pub(crate) struct CompiledResources {
    storage_mode: AudioStorageMode,
    kit_samples: BTreeMap<String, (AudioAssetKey, Arc<KitSample>)>,
    table_banks: BTreeMap<String, ([u8; 32], Arc<TableBank>)>,
    samples: BTreeMap<String, ([u8; 32], Arc<crate::sample_instrument::SamplePlayback>)>,
    prepared_irs: BTreeMap<PreparedIrKey, Arc<PreparedIr>>,
    instruments: BTreeMap<String, (ProgramKey, Arc<CompiledInstrument>)>,
    effects: BTreeMap<String, (EffectKey, Arc<CompiledEffect>)>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PreparedIrKey {
    Synth {
        digest: [u8; 32],
        node_channels: u8,
    },
    FxSingle {
        asset_hash: String,
        rate_hz: u32,
        asset_channels: u8,
        slice: [u64; 2],
        node_channels: u8,
    },
    FxTrueStereo {
        left_hash: String,
        left_slice: [u64; 2],
        right_hash: String,
        right_slice: [u64; 2],
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AudioAssetKey {
    format: String,
    rate_hz: u32,
    channels: u8,
    frames: u64,
    hash: String,
    byte_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProgramKey {
    id: String,
    voice: crate::graph::GraphProgram,
    shared: Option<crate::graph::GraphProgram>,
    controls: BTreeMap<String, crate::graph::Control>,
    jit_enabled: bool,
    table_digests: Vec<(String, [u8; 32])>,
    sample_digests: Vec<(String, [u8; 32])>,
    impulse_digests: Vec<(String, [u8; 32])>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EffectKey {
    id: String,
    input_channels: u8,
    graph: crate::graph::GraphProgram,
    controls: BTreeMap<String, crate::graph::Control>,
    impulse_digests: Vec<(String, [u8; 32])>,
}

fn wavetable_digest(wavetable: &crate::wavetable::Wavetable) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"maac-wt-1\0");
    hasher.update(wavetable.id.as_bytes());
    hasher.update([0]);
    hasher.update(wavetable.cycle_length.to_le_bytes());
    hasher.update((wavetable.samples.len() as u64).to_le_bytes());
    for &sample in &wavetable.samples {
        hasher.update(sample.to_bits().to_le_bytes());
    }
    hasher.finalize().into()
}

fn sample_digest(
    sample: &crate::sample_instrument::InstrumentSample,
    asset_key: Option<&AudioAssetKey>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"maac-sample-1\0");
    hasher.update(sample.id.as_bytes());
    hasher.update([0]);
    hasher.update(sample.rate_hz.to_le_bytes());
    hasher.update([sample.channels]);
    hasher.update(sample.root_key.to_le_bytes());
    match sample.loop_frames {
        Some([start, end]) => {
            hasher.update([1]);
            hasher.update(start.to_le_bytes());
            hasher.update(end.to_le_bytes());
        }
        None => hasher.update([0]),
    }
    hasher.update(sample.loop_crossfade_frames.to_le_bytes());
    hasher.update((sample.samples.len() as u64).to_le_bytes());
    for &value in &sample.samples {
        hasher.update(value.to_bits().to_le_bytes());
    }
    match (&sample.asset, asset_key) {
        (Some(asset), Some(key)) => {
            hasher.update([1]);
            hasher.update(asset.id.as_bytes());
            hasher.update([0]);
            hasher.update(asset.offset().to_le_bytes());
            hasher.update(asset.frames.to_le_bytes());
            hasher.update(key.hash.as_bytes());
            hasher.update([0]);
            hasher.update(key.rate_hz.to_le_bytes());
            hasher.update([key.channels]);
            hasher.update(key.frames.to_le_bytes());
        }
        _ => hasher.update([0]),
    }
    hasher.finalize().into()
}

fn impulse_digest(
    ir: &crate::convolve::ImpulseResponse,
    asset_key: Option<&AudioAssetKey>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"maac-ir-1\0");
    hasher.update(ir.id.as_bytes());
    hasher.update([0]);
    hasher.update(ir.rate_hz.to_le_bytes());
    hasher.update([ir.channels]);
    hasher.update((ir.samples.len() as u64).to_le_bytes());
    for &value in &ir.samples {
        hasher.update(value.to_bits().to_le_bytes());
    }
    match (&ir.asset, asset_key) {
        (Some(asset), Some(key)) => {
            hasher.update([1]);
            hasher.update(asset.id.as_bytes());
            hasher.update([0]);
            hasher.update(asset.offset().to_le_bytes());
            hasher.update(asset.frames.to_le_bytes());
            hasher.update(key.hash.as_bytes());
            hasher.update([0]);
            hasher.update(key.rate_hz.to_le_bytes());
            hasher.update([key.channels]);
            hasher.update(key.frames.to_le_bytes());
        }
        _ => hasher.update([0]),
    }
    hasher.finalize().into()
}

fn collect_graph_dependencies(
    graph: &crate::graph::GraphProgram,
    tables: &mut BTreeSet<String>,
    samples: &mut BTreeSet<String>,
    impulses: &mut BTreeSet<(String, u8)>,
) {
    for node in &graph.nodes {
        match &node.processor {
            crate::graph::GraphProcessor::Wavetable { table } => {
                tables.insert(table.clone());
            }
            crate::graph::GraphProcessor::Sample { zones, .. } => {
                for zone in zones {
                    samples.insert(zone.sample.clone());
                }
            }
            crate::graph::GraphProcessor::Convolve { channels, ir } => {
                impulses.insert((ir.clone(), *channels));
            }
            _ => {}
        }
    }
}

/// Live state of a [`DspEngine`] detached from its borrowed [`PlanView`], so
/// playback can move an already-caught-up engine alongside its owning
/// [`PlanArtifact`] into `run_plan` and re-attach in O(1) without checkpointing,
/// dropping, or rebuilding.
#[cfg(feature = "native")]
pub(crate) struct DetachedEngine {
    limits: PlanLimits,
    rate: f64,
    channels: usize,
    nodes: Vec<NodeState>,
    node_indices: HashMap<String, usize>,
    topo_order: Vec<usize>,
    control_order: Vec<usize>,
    modulations: Vec<ModulationRuntime>,
    incoming_modulations: Vec<Vec<usize>>,
    incoming: Vec<Vec<usize>>,
    connections: Vec<ConnectionRuntime>,
    events: Vec<EventRuntime>,
    lines: Vec<Option<LinePlace>>,
    on_events: BTreeMap<u64, Vec<usize>>,
    off_events: BTreeMap<u64, Vec<usize>>,
    tempo: TempoRuntime,
    frame: Vec<f64>,
    fixed_parameters: Vec<bool>,
    parameters_settled: Vec<bool>,
    parameters_valid_until: Vec<u64>,
    event_frames: Vec<Vec<u64>>,
    checkpoint_rule: CheckpointRule,
    checkpoints: Vec<Checkpoint>,
    resume_frame: Option<u64>,
    preview_origin: Option<u64>,
    threads: usize,
    parallel_batches: u64,
    widest_batch: usize,
    checkpoint_sink: Option<CheckpointSink>,
    live_muted: Vec<bool>,
    live_mute_gain: Vec<f64>,
    has_live_mutes: bool,
    live_tainted: bool,
    original_base_params: Option<Vec<BTreeMap<String, f64>>>,
    output_piece: Option<usize>,
}

#[cfg(feature = "native")]
impl DetachedEngine {
    /// Re-attach this engine to the [`PlanArtifact`] it was built from.
    pub(crate) fn attach<'a>(self, plan: &'a PlanArtifact) -> DspEngine<'a> {
        DspEngine {
            plan: plan.view(),
            limits: self.limits,
            rate: self.rate,
            channels: self.channels,
            nodes: self.nodes,
            node_indices: self.node_indices,
            topo_order: self.topo_order,
            control_order: self.control_order,
            modulations: self.modulations,
            incoming_modulations: self.incoming_modulations,
            incoming: self.incoming,
            connections: self.connections,
            events: self.events,
            lines: self.lines,
            on_events: self.on_events,
            off_events: self.off_events,
            tempo: self.tempo,
            frame: self.frame,
            fixed_parameters: self.fixed_parameters,
            parameters_settled: self.parameters_settled,
            parameters_valid_until: self.parameters_valid_until,
            event_frames: self.event_frames,
            checkpoint_rule: self.checkpoint_rule,
            checkpoints: self.checkpoints,
            resume_frame: self.resume_frame,
            preview_origin: self.preview_origin,
            threads: self.threads,
            parallel_batches: self.parallel_batches,
            widest_batch: self.widest_batch,
            checkpoint_sink: self.checkpoint_sink,
            live_muted: self.live_muted,
            live_mute_gain: self.live_mute_gain,
            has_live_mutes: self.has_live_mutes,
            live_tainted: self.live_tainted,
            original_base_params: self.original_base_params,
            output_piece: self.output_piece,
        }
    }
}

impl<'a> DspEngine<'a> {
    /// Validate and prepare a plan.  No render state is accepted from a
    /// previous invocation.
    pub fn new(plan: &'a Plan) -> Result<Self> {
        Self::new_with_limits(plan, &PlanLimits::default())
    }

    /// Validate under caller limits before preparing any render state.
    pub fn new_with_limits(plan: &'a Plan, limits: &PlanLimits) -> Result<Self> {
        Self::new_for_view(plan.view(), limits)
    }

    /// Prepare either supported plan representation with default limits.
    pub fn new_versioned(plan: &'a VersionedPlan) -> Result<Self> {
        Self::new_versioned_with_limits(plan, &PlanLimits::default())
    }

    /// Prepare either supported plan representation under caller limits.
    pub fn new_versioned_with_limits(plan: &'a VersionedPlan, limits: &PlanLimits) -> Result<Self> {
        Self::new_for_view(
            match plan {
                VersionedPlan::Legacy(plan) => plan.view(),
                VersionedPlan::V3(plan) => plan.view(),
            },
            limits,
        )
    }

    /// Prepare an opaque artifact, independently validating before allocation.
    pub fn new_artifact(plan: &'a PlanArtifact) -> Result<Self> {
        Self::new_artifact_with_limits(plan, &PlanLimits::default())
    }
    /// Prepare an opaque artifact under caller resource limits.
    pub fn new_artifact_with_limits(plan: &'a PlanArtifact, limits: &PlanLimits) -> Result<Self> {
        Self::new_for_view(plan.view(), limits)
    }

    /// Prepare an opaque artifact using caller-selected runtime PCM storage.
    ///
    /// This is opt-in; [`DspEngine::new_artifact`] and all other existing
    /// constructors remain memory-backed.
    pub fn new_artifact_with_storage_mode(
        plan: &'a PlanArtifact,
        storage_mode: AudioStorageMode,
    ) -> Result<Self> {
        Self::new_artifact_with_limits_and_storage_mode(plan, &PlanLimits::default(), storage_mode)
    }

    /// Prepare an opaque artifact under caller limits and selected PCM storage.
    pub fn new_artifact_with_limits_and_storage_mode(
        plan: &'a PlanArtifact,
        limits: &PlanLimits,
        storage_mode: AudioStorageMode,
    ) -> Result<Self> {
        Self::new_for_view_with_storage_mode(plan.view(), limits, storage_mode)
    }

    pub(crate) fn new_artifact_with_resources(
        plan: &'a PlanArtifact,
        limits: &PlanLimits,
        cache: Option<&CompiledResources>,
    ) -> Result<(Self, CompiledResources)> {
        Self::new_for_view_with_storage_mode_and_cache(
            plan.view(),
            limits,
            AudioStorageMode::Memory,
            cache,
        )
    }

    /// Build two [`DspEngine`] instances for the same [`PlanArtifact`] (e.g.
    /// exact catch-up + approximate preview in live playback) while validating
    /// the plan and compiling shared resources only once.
    #[cfg(feature = "native")]
    pub(crate) fn new_artifact_pair_with_resources(
        plan: &'a PlanArtifact,
        limits: &PlanLimits,
        cache: Option<&CompiledResources>,
    ) -> Result<(Self, Self, CompiledResources)> {
        let view = plan.view();
        let timing = view
            .validate_and_timing(limits)
            .map_err(RenderError::Plan)?;
        let (first, next_cache) = Self::new_for_view_validated(
            view,
            limits,
            AudioStorageMode::Memory,
            timing.as_ref(),
            cache,
        )?;
        let (second, _) = Self::new_for_view_validated(
            view,
            limits,
            AudioStorageMode::Memory,
            timing.as_ref(),
            Some(&next_cache),
        )?;
        Ok((first, second, next_cache))
    }

    #[cfg(feature = "native")]
    pub(crate) fn detach(self) -> DetachedEngine {
        DetachedEngine {
            limits: self.limits,
            rate: self.rate,
            channels: self.channels,
            nodes: self.nodes,
            node_indices: self.node_indices,
            topo_order: self.topo_order,
            control_order: self.control_order,
            modulations: self.modulations,
            incoming_modulations: self.incoming_modulations,
            incoming: self.incoming,
            connections: self.connections,
            events: self.events,
            lines: self.lines,
            on_events: self.on_events,
            off_events: self.off_events,
            tempo: self.tempo,
            frame: self.frame,
            fixed_parameters: self.fixed_parameters,
            parameters_settled: self.parameters_settled,
            parameters_valid_until: self.parameters_valid_until,
            event_frames: self.event_frames,
            checkpoint_rule: self.checkpoint_rule,
            checkpoints: self.checkpoints,
            resume_frame: self.resume_frame,
            preview_origin: self.preview_origin,
            threads: self.threads,
            parallel_batches: self.parallel_batches,
            widest_batch: self.widest_batch,
            checkpoint_sink: self.checkpoint_sink,
            live_muted: self.live_muted,
            live_mute_gain: self.live_mute_gain,
            has_live_mutes: self.has_live_mutes,
            live_tainted: self.live_tainted,
            original_base_params: self.original_base_params,
            output_piece: self.output_piece,
        }
    }

    pub(crate) fn new_for_view(plan: PlanView<'a>, limits: &PlanLimits) -> Result<Self> {
        Self::new_for_view_with_storage_mode(plan, limits, AudioStorageMode::Memory)
    }

    fn new_for_view_with_storage_mode(
        plan: PlanView<'a>,
        limits: &PlanLimits,
        storage_mode: AudioStorageMode,
    ) -> Result<Self> {
        Self::new_for_view_with_storage_mode_and_cache(plan, limits, storage_mode, None)
            .map(|(engine, _)| engine)
    }

    fn new_for_view_with_storage_mode_and_cache(
        plan: PlanView<'a>,
        limits: &PlanLimits,
        storage_mode: AudioStorageMode,
        prev_cache: Option<&CompiledResources>,
    ) -> Result<(Self, CompiledResources)> {
        let timing = plan
            .validate_and_timing(limits)
            .map_err(RenderError::Plan)?;
        Self::new_for_view_validated(plan, limits, storage_mode, timing.as_ref(), prev_cache)
    }

    fn new_for_view_validated(
        plan: PlanView<'a>,
        limits: &PlanLimits,
        storage_mode: AudioStorageMode,
        timing: Option<&TimingContext>,
        prev_cache: Option<&CompiledResources>,
    ) -> Result<(Self, CompiledResources)> {
        let rate = f64::from(plan.output.sample_rate_hz);
        let channels = usize::from(plan.output.channels);
        let tempo = TempoRuntime::new(&plan, timing)?;

        let usable_prev = prev_cache.filter(|cache| cache.storage_mode == storage_mode);
        let mut next_cache = CompiledResources {
            storage_mode,
            ..CompiledResources::default()
        };

        let mut kit_samples = BTreeMap::new();
        let mut asset_keys = BTreeMap::new();
        for asset in plan.audio_assets.unwrap_or(&[]) {
            let key = AudioAssetKey {
                format: asset.format.clone(),
                rate_hz: asset.rate_hz,
                channels: asset.channels,
                frames: asset.frames,
                hash: asset.hash.clone(),
                byte_len: asset.bytes.len(),
            };
            let buffer = match usable_prev.and_then(|cache| cache.kit_samples.get(&asset.id)) {
                Some((cached_key, cached)) if *cached_key == key => Arc::clone(cached),
                _ => Arc::new(match storage_mode {
                    AudioStorageMode::Memory => KitSample::from_asset(asset)?,
                    AudioStorageMode::Disk => KitSample::from_asset_disk(asset)?,
                }),
            };
            asset_keys.insert(asset.id.clone(), key.clone());
            next_cache
                .kit_samples
                .insert(asset.id.clone(), (key, Arc::clone(&buffer)));
            kit_samples.insert(asset.id.clone(), buffer);
        }
        let mut table_banks = BTreeMap::new();
        let mut table_digests = BTreeMap::new();
        let mut instrument_programs = BTreeMap::new();
        let mut prepared_synth_irs: BTreeMap<(String, u8), Arc<PreparedIr>> = BTreeMap::new();
        let mut impulse_digests: BTreeMap<String, [u8; 32]> = BTreeMap::new();
        if let Some(resources) = &plan.instruments {
            for wavetable in &resources.wavetables {
                let digest = wavetable_digest(wavetable);
                let bank = match prev_cache.and_then(|cache| cache.table_banks.get(&wavetable.id)) {
                    Some((cached_digest, cached)) if *cached_digest == digest => Arc::clone(cached),
                    _ => Arc::new(TableBank::new(wavetable).map_err(RenderError::Plan)?),
                };
                table_digests.insert(wavetable.id.clone(), digest);
                next_cache
                    .table_banks
                    .insert(wavetable.id.clone(), (digest, Arc::clone(&bank)));
                table_banks.insert(wavetable.id.clone(), bank);
            }
            // Asset-backed samples share the plan's audio buffers, including
            // disk-backed storage; embedded samples carry their own values.
            let mut samples = BTreeMap::new();
            let mut sample_digests = BTreeMap::new();
            for sample in &resources.samples {
                let asset_key = sample
                    .asset
                    .as_ref()
                    .and_then(|asset| asset_keys.get(&asset.id));
                let digest = sample_digest(sample, asset_key);
                let playback = match usable_prev.and_then(|cache| cache.samples.get(&sample.id)) {
                    Some((cached_digest, cached)) if *cached_digest == digest => Arc::clone(cached),
                    _ => {
                        let built = match &sample.asset {
                            None => {
                                crate::sample_instrument::SamplePlayback::embedded(sample.clone())
                            }
                            Some(asset) => {
                                let buffer =
                                    kit_samples.get(&asset.id).cloned().ok_or_else(|| {
                                        RenderError::RenderState(format!(
                                            "sample {} asset {} is missing",
                                            sample.id, asset.id
                                        ))
                                    })?;
                                crate::sample_instrument::SamplePlayback::from_buffer(
                                    sample.clone(),
                                    buffer,
                                )?
                            }
                        };
                        Arc::new(built)
                    }
                };
                sample_digests.insert(sample.id.clone(), digest);
                next_cache
                    .samples
                    .insert(sample.id.clone(), (digest, Arc::clone(&playback)));
                samples.insert(sample.id.clone(), playback);
            }
            let mut needed_impulses: BTreeSet<(String, u8)> = BTreeSet::new();
            for program in &resources.programs {
                if let Some(shared) = &program.shared {
                    let mut dummy_t = BTreeSet::new();
                    let mut dummy_s = BTreeSet::new();
                    collect_graph_dependencies(
                        shared,
                        &mut dummy_t,
                        &mut dummy_s,
                        &mut needed_impulses,
                    );
                }
            }
            for effect in &resources.effects {
                let mut dummy_t = BTreeSet::new();
                let mut dummy_s = BTreeSet::new();
                collect_graph_dependencies(
                    &effect.graph,
                    &mut dummy_t,
                    &mut dummy_s,
                    &mut needed_impulses,
                );
            }
            let impulse_map: BTreeMap<&str, &crate::convolve::ImpulseResponse> = resources
                .impulses
                .iter()
                .map(|ir| (ir.id.as_str(), ir))
                .collect();
            for ir in &resources.impulses {
                let asset_key = ir
                    .asset
                    .as_ref()
                    .and_then(|asset| asset_keys.get(&asset.id));
                impulse_digests.insert(ir.id.clone(), impulse_digest(ir, asset_key));
            }
            for (ir_id, node_channels) in needed_impulses {
                let ir = impulse_map.get(ir_id.as_str()).copied().ok_or_else(|| {
                    RenderError::RenderState(format!("impulse {ir_id} is missing"))
                })?;
                let digest = impulse_digests[&ir.id];
                let cache_key = PreparedIrKey::Synth {
                    digest,
                    node_channels,
                };
                let prepared = match prev_cache
                    .and_then(|cache| cache.prepared_irs.get(&cache_key))
                    .or_else(|| next_cache.prepared_irs.get(&cache_key))
                {
                    Some(cached) => Arc::clone(cached),
                    None => {
                        let built = match &ir.asset {
                            None => PreparedIr::from_interleaved_f32(
                                node_channels,
                                ir.channels,
                                &ir.samples,
                            )
                            .map_err(RenderError::Plan)?,
                            Some(asset) => {
                                let buffer = kit_samples.get(&asset.id).ok_or_else(|| {
                                    RenderError::RenderState(format!(
                                        "impulse {} asset {} is missing",
                                        ir.id, asset.id
                                    ))
                                })?;
                                let start = asset.offset();
                                let end = start.checked_add(asset.frames).ok_or_else(|| {
                                    RenderError::RenderState(format!(
                                        "impulse {} asset slice overflow",
                                        ir.id
                                    ))
                                })?;
                                let slice = buffer
                                    .read_interleaved_f32(start, end)
                                    .map_err(RenderError::Plan)?;
                                PreparedIr::from_interleaved_f32(node_channels, ir.channels, &slice)
                                    .map_err(RenderError::Plan)?
                            }
                        };
                        Arc::new(built)
                    }
                };
                next_cache
                    .prepared_irs
                    .insert(cache_key, Arc::clone(&prepared));
                prepared_synth_irs.insert((ir_id, node_channels), prepared);
            }
            let jit_enabled = crate::voice::jit_enabled();
            for program in &resources.programs {
                let mut ref_tables = BTreeSet::new();
                let mut ref_samples = BTreeSet::new();
                let mut ref_impulses = BTreeSet::new();
                collect_graph_dependencies(
                    &program.voice,
                    &mut ref_tables,
                    &mut ref_samples,
                    &mut ref_impulses,
                );
                if let Some(shared) = &program.shared {
                    collect_graph_dependencies(
                        shared,
                        &mut ref_tables,
                        &mut ref_samples,
                        &mut ref_impulses,
                    );
                }
                let ref_impulse_ids: BTreeSet<String> =
                    ref_impulses.into_iter().map(|(id, _)| id).collect();
                let program_key = ProgramKey {
                    id: program.id.clone(),
                    voice: program.voice.clone(),
                    shared: program.shared.clone(),
                    controls: program.controls.clone(),
                    jit_enabled,
                    table_digests: ref_tables
                        .into_iter()
                        .filter_map(|id| table_digests.get(&id).copied().map(|d| (id, d)))
                        .collect(),
                    sample_digests: ref_samples
                        .into_iter()
                        .filter_map(|id| sample_digests.get(&id).copied().map(|d| (id, d)))
                        .collect(),
                    impulse_digests: ref_impulse_ids
                        .into_iter()
                        .filter_map(|id| impulse_digests.get(&id).copied().map(|d| (id, d)))
                        .collect(),
                };
                let compiled = match usable_prev
                    .and_then(|cache| cache.instruments.get(&program.id))
                {
                    Some((cached_key, cached)) if *cached_key == program_key => Arc::clone(cached),
                    _ => Arc::new(CompiledInstrument::compile_with_resources(
                        program,
                        &table_banks,
                        &samples,
                        &prepared_synth_irs,
                    )?),
                };
                next_cache
                    .instruments
                    .insert(program.id.clone(), (program_key, Arc::clone(&compiled)));
                instrument_programs.insert(program.id.clone(), compiled);
            }
        }

        let node_indices: HashMap<String, usize> = plan
            .nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.id.clone(), index))
            .collect();
        let mut reset_instrument_nodes = vec![false; plan.nodes.len()];
        for edge in plan.modulations {
            let target_index = node_indices[&edge.target.node];
            let target = plan
                .nodes
                .get(target_index)
                .expect("validated modulation target exists");
            if plan
                .instrument_control_spec(target, &edge.target.port)
                .is_some_and(|spec| spec.rate == ParameterRate::Reset)
            {
                reset_instrument_nodes[target_index] = true;
            }
        }
        let mut nodes = Vec::with_capacity(plan.nodes.len());
        let mut effect_tempo: Option<Arc<crate::delay::TempoCurve>> = None;
        for (index, node) in plan.nodes.iter().enumerate() {
            let (mut state, compiled) = match node.processor {
                ProcessorView::Lfo(config) => {
                    let context = timing
                        .ok_or_else(|| RenderError::RenderState("LFO timing missing".into()))?;
                    let lfo =
                        crate::core_control::prepare_lfo(config, plan.output, context, limits)?;
                    (
                        NodeState::new_control(node.id.clone(), ControlRuntime::Lfo(lfo)),
                        None,
                    )
                }
                ProcessorView::Constant => (
                    NodeState::new_control(node.id.clone(), ControlRuntime::Constant),
                    None,
                ),
                ProcessorView::Audio(_) | ProcessorView::WarpRate(_) => {
                    let clip = node.processor.clips()[0];
                    let runtime = prepare_transport(clip, &kit_samples, timing, plan.output)?;
                    (
                        NodeState::new_audio(node.id.clone(), TransportRuntime::Single(runtime)),
                        None,
                    )
                }
                ProcessorView::Clips { channels, .. } => {
                    let members = node
                        .processor
                        .clips()
                        .into_iter()
                        .map(|clip| prepare_transport(clip, &kit_samples, timing, plan.output))
                        .collect::<Result<Vec<_>>>()?;
                    let set = ClipSetRuntime::new(members, plan.output.total_frames);
                    (
                        NodeState::new_audio(
                            node.id.clone(),
                            TransportRuntime::Set { channels, set },
                        ),
                        None,
                    )
                }
                ProcessorView::Core(processor) => {
                    let compiled = match processor {
                        Processor::Instrument { program, .. } => {
                            Some(instrument_programs.get(program).cloned().ok_or_else(|| {
                                RenderError::RenderState(format!(
                                    "instrument node {} refers to missing program {program}",
                                    node.id
                                ))
                            })?)
                        }
                        _ => None,
                    };
                    (
                        NodeState::new(
                            node.id.clone(),
                            processor.clone(),
                            rate,
                            compiled.as_ref(),
                        )?,
                        compiled,
                    )
                }
                ProcessorView::Kit {
                    channels,
                    voices,
                    samples,
                } => {
                    let mapping = samples
                        .iter()
                        .map(|sample| {
                            let asset =
                                kit_samples.get(&sample.asset).cloned().ok_or_else(|| {
                                    RenderError::RenderState(format!(
                                        "kit asset {} missing",
                                        sample.asset
                                    ))
                                })?;
                            Ok((sample.key.clone(), asset))
                        })
                        .collect::<Result<BTreeMap<_, _>>>()?;
                    (
                        NodeState::new_kit(
                            node.id.clone(),
                            channels,
                            KitRuntime::new(channels, voices, mapping)?,
                        )?,
                        None,
                    )
                }
                ProcessorView::Convolve {
                    channels,
                    ir,
                    predelay_frames,
                } => {
                    let prepared = match ir {
                        crate::plan_v8::ConvolveIrRef::Single { asset, slice } => {
                            let key = asset_keys.get(asset).ok_or_else(|| {
                                RenderError::RenderState(format!(
                                    "convolve node {} IR asset {asset} missing",
                                    node.id
                                ))
                            })?;
                            let range = slice.unwrap_or([0, key.frames]);
                            let cache_key = PreparedIrKey::FxSingle {
                                asset_hash: key.hash.clone(),
                                rate_hz: key.rate_hz,
                                asset_channels: key.channels,
                                slice: range,
                                node_channels: channels,
                            };
                            let ir = match prev_cache
                                .and_then(|cache| cache.prepared_irs.get(&cache_key))
                                .or_else(|| next_cache.prepared_irs.get(&cache_key))
                            {
                                Some(cached) => Arc::clone(cached),
                                None => {
                                    let buffer = kit_samples.get(asset).ok_or_else(|| {
                                        RenderError::RenderState(format!(
                                            "convolve node {} IR buffer {asset} missing",
                                            node.id
                                        ))
                                    })?;
                                    let pcm = buffer
                                        .read_interleaved_f32(range[0], range[1])
                                        .map_err(RenderError::Plan)?;
                                    Arc::new(
                                        PreparedIr::from_interleaved_f32(
                                            channels,
                                            buffer.channels(),
                                            &pcm,
                                        )
                                        .map_err(RenderError::Plan)?,
                                    )
                                }
                            };
                            next_cache.prepared_irs.insert(cache_key, Arc::clone(&ir));
                            ir
                        }
                        crate::plan_v8::ConvolveIrRef::TrueStereo {
                            left,
                            right,
                            slice_left,
                            slice_right,
                        } => {
                            let left_key = asset_keys.get(left).ok_or_else(|| {
                                RenderError::RenderState(format!(
                                    "convolve node {} IR asset {left} missing",
                                    node.id
                                ))
                            })?;
                            let right_key = asset_keys.get(right).ok_or_else(|| {
                                RenderError::RenderState(format!(
                                    "convolve node {} IR asset {right} missing",
                                    node.id
                                ))
                            })?;
                            let l_range = slice_left.unwrap_or([0, left_key.frames]);
                            let r_range = slice_right.unwrap_or([0, right_key.frames]);
                            let cache_key = PreparedIrKey::FxTrueStereo {
                                left_hash: left_key.hash.clone(),
                                left_slice: l_range,
                                right_hash: right_key.hash.clone(),
                                right_slice: r_range,
                            };
                            let ir = match prev_cache
                                .and_then(|cache| cache.prepared_irs.get(&cache_key))
                                .or_else(|| next_cache.prepared_irs.get(&cache_key))
                            {
                                Some(cached) => Arc::clone(cached),
                                None => {
                                    let l_buf = kit_samples.get(left).ok_or_else(|| {
                                        RenderError::RenderState(format!(
                                            "convolve node {} IR buffer {left} missing",
                                            node.id
                                        ))
                                    })?;
                                    let r_buf = kit_samples.get(right).ok_or_else(|| {
                                        RenderError::RenderState(format!(
                                            "convolve node {} IR buffer {right} missing",
                                            node.id
                                        ))
                                    })?;
                                    let l_pcm = l_buf
                                        .read_interleaved_f32(l_range[0], l_range[1])
                                        .map_err(RenderError::Plan)?;
                                    let r_pcm = r_buf
                                        .read_interleaved_f32(r_range[0], r_range[1])
                                        .map_err(RenderError::Plan)?;
                                    Arc::new(
                                        PreparedIr::from_true_stereo_f32(&l_pcm, &r_pcm)
                                            .map_err(RenderError::Plan)?,
                                    )
                                }
                            };
                            next_cache.prepared_irs.insert(cache_key, Arc::clone(&ir));
                            ir
                        }
                    };
                    let convolver = PartitionedConvolver::new(prepared, predelay_frames as usize)
                        .map_err(RenderError::Plan)?;
                    (
                        NodeState::new_convolve(node.id.clone(), channels, convolver),
                        None,
                    )
                }
            };
            let resolved_params = plan.resolved_node_params(node).map_err(RenderError::Plan)?;
            for (parameter, value) in &resolved_params {
                let value = rational_f64(value, "node parameter")?;
                state.base_params.insert(parameter.clone(), value);
                state.current_params.insert(parameter.clone(), value);
            }
            state.validate_current_parameters(rate)?;
            if !reset_instrument_nodes[index] {
                state.initialize_instrument(compiled, rate)?;
            }
            if let ProcessorView::Core(Processor::KitInstrument { kit, .. }) = node.processor {
                let kit = plan.kit_program(kit).ok_or_else(|| {
                    RenderError::RenderState(format!(
                        "kit node {} refers to a missing kit {kit}",
                        node.id
                    ))
                })?;
                state.kit_instrument = Some(KitInstrumentRuntime::new(
                    kit,
                    &instrument_programs,
                    plan.output.sample_rate_hz,
                    &state.current_params,
                )?);
            }
            if let ProcessorView::Core(Processor::Effect { effect, .. }) = node.processor {
                let program = plan.effect_program(effect).ok_or_else(|| {
                    RenderError::RenderState(format!(
                        "effect node {} refers to a missing effect {effect}",
                        node.id
                    ))
                })?;
                let tempo = match &effect_tempo {
                    Some(tempo) => Arc::clone(tempo),
                    None => {
                        let tempo =
                            Arc::new(crate::delay::TempoCurve::new(plan.tempo, plan.output)?);
                        effect_tempo = Some(Arc::clone(&tempo));
                        tempo
                    }
                };
                let compiled = if let Some((_, cached)) = next_cache.effects.get(effect) {
                    Arc::clone(cached)
                } else {
                    let mut dummy_t = BTreeSet::new();
                    let mut dummy_s = BTreeSet::new();
                    let mut ref_impulses = BTreeSet::new();
                    collect_graph_dependencies(
                        &program.graph,
                        &mut dummy_t,
                        &mut dummy_s,
                        &mut ref_impulses,
                    );
                    let ref_impulse_ids: BTreeSet<String> =
                        ref_impulses.into_iter().map(|(id, _)| id).collect();
                    let key = EffectKey {
                        id: program.id.clone(),
                        input_channels: program.input_channels,
                        graph: program.graph.clone(),
                        controls: program.controls.clone(),
                        impulse_digests: ref_impulse_ids
                            .into_iter()
                            .filter_map(|id| impulse_digests.get(&id).copied().map(|d| (id, d)))
                            .collect(),
                    };
                    let compiled = match prev_cache.and_then(|cache| cache.effects.get(effect)) {
                        Some((cached_key, cached)) if *cached_key == key => Arc::clone(cached),
                        _ => Arc::new(CompiledEffect::compile_with_impulses(
                            program,
                            &prepared_synth_irs,
                        )?),
                    };
                    next_cache
                        .effects
                        .insert(effect.clone(), (key, Arc::clone(&compiled)));
                    compiled
                };
                state.effect = Some(EffectRuntime::new(
                    compiled,
                    rate,
                    &state.current_params,
                    &tempo,
                )?);
            }
            nodes.push(state);
        }

        let mut connections: Vec<ConnectionRuntime> = plan
            .connections
            .iter()
            .map(|connection| {
                let from = *node_indices.get(&connection.from.node).ok_or_else(|| {
                    RenderError::RenderState(format!(
                        "connection {} has no source node",
                        connection.id
                    ))
                })?;
                let to = *node_indices.get(&connection.to.node).ok_or_else(|| {
                    RenderError::RenderState(format!(
                        "connection {} has no destination node",
                        connection.id
                    ))
                })?;
                let from_piece = nodes[from].resolve_output_piece(&connection.from.port)?;
                Ok(ConnectionRuntime {
                    id: connection.id.clone(),
                    from,
                    from_piece,
                    to,
                    to_port: connection.to.port.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;

        // The graph's reduction order is part of the MaaC contract.  A
        // destination's list is sorted independently from declaration order.
        connections.sort_by(|left, right| left.id.as_bytes().cmp(right.id.as_bytes()));
        let mut incoming = vec![Vec::new(); nodes.len()];
        for (index, connection) in connections.iter().enumerate() {
            incoming[connection.to].push(index);
        }

        let mut modulations = plan
            .modulations
            .iter()
            .map(|edge| {
                let to = node_indices[&edge.target.node];
                let rate = plan
                    .nodes
                    .get(to)
                    .and_then(|target| plan.instrument_control_spec(target, &edge.target.port))
                    .map_or(ParameterRate::Sample, |spec| spec.rate);
                Ok(ModulationRuntime {
                    id: edge.id.clone(),
                    from: node_indices[&edge.from.node],
                    to,
                    parameter: edge.target.port.clone(),
                    amount: rational_f64(&edge.amount, "modulation amount")?,
                    rate,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        modulations.sort_by(|a, b| a.id.as_bytes().cmp(b.id.as_bytes()));
        let mut incoming_modulations = vec![Vec::new(); nodes.len()];
        for (i, edge) in modulations.iter().enumerate() {
            incoming_modulations[edge.to].push(i);
        }
        let order = stable_topological_order(&nodes, &connections, &modulations)?;
        let control_order: Vec<usize> = order
            .iter()
            .copied()
            .filter(|i| nodes[*i].control.is_some())
            .collect();
        let topo_order = order
            .into_iter()
            .filter(|i| nodes[*i].control.is_none() && nodes[*i].delay.is_none())
            .collect();
        let automation = build_automations(&plan, &node_indices, &tempo, rate, timing)?;
        for lane in automation {
            let parameter = lane.parameter.clone();
            nodes[lane.node].automations.insert(parameter, lane);
        }

        if reset_instrument_nodes.iter().any(|targeted| *targeted) {
            bootstrap_reset_instruments(
                &plan,
                &mut nodes,
                &control_order,
                &modulations,
                &incoming_modulations,
                &instrument_programs,
                &tempo,
                rate,
            )?;
        }

        let mut events = Vec::with_capacity(plan.events().len());
        let mut on_events: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        let mut off_events: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for event in plan.events() {
            let node = *node_indices.get(&event.target.node).ok_or_else(|| {
                RenderError::RenderState(format!("event {} has no target node", event.address))
            })?;
            events.push(EventRuntime::from_event(
                &event,
                node,
                plan.output.sample_rate_hz,
            )?);
        }
        let lines = connected_lines(&events)?;
        for (index, runtime) in events.iter().enumerate() {
            on_events.entry(runtime.on_frame).or_default().push(index);
            // A note that another continues hands its voice over instead of
            // releasing it.
            let continued = lines[index]
                .as_ref()
                .is_some_and(|(line, place)| place + 1 < line.notes.len());
            if let Some(frame) = runtime.off_frame.filter(|_| !continued) {
                off_events.entry(frame).or_default().push(index);
            }
        }
        sort_event_indices(&mut on_events, &events);
        sort_event_indices(&mut off_events, &events);

        let output_node = *node_indices
            .get(&plan.output.output.node)
            .ok_or_else(|| RenderError::RenderState("output node does not exist".into()))?;
        let output_piece = nodes[output_node].resolve_output_piece(&plan.output.output.port)?;
        if nodes[output_node].output.len() != channels {
            return Err(RenderError::RenderState(
                "output port or channel count does not match the plan".into(),
            ));
        }

        let fixed_parameters = nodes
            .iter()
            .zip(&incoming_modulations)
            .map(|(node, incoming)| {
                node.automations.is_empty() && incoming.is_empty() && node.control.is_none()
            })
            .collect();
        let parameters_settled = vec![false; nodes.len()];
        let parameters_valid_until = vec![0; nodes.len()];
        let mut event_frames = vec![Vec::new(); nodes.len()];
        for (frame, indices) in on_events.iter().chain(off_events.iter()) {
            for &index in indices {
                event_frames[events[index].node].push(*frame);
            }
        }
        for frames in &mut event_frames {
            frames.sort_unstable();
            frames.dedup();
        }
        let node_count = nodes.len();
        Ok((
            Self {
                plan,
                limits: *limits,
                rate,
                channels,
                nodes,
                node_indices,
                topo_order,
                control_order,
                modulations,
                incoming_modulations,
                incoming,
                connections,
                events,
                lines,
                on_events,
                off_events,
                tempo,
                frame: vec![0.0; channels],
                fixed_parameters,
                parameters_settled,
                parameters_valid_until,
                event_frames,
                checkpoint_rule: CheckpointRule::Off,
                checkpoints: Vec::new(),
                resume_frame: None,
                preview_origin: None,
                threads: default_threads(),
                parallel_batches: 0,
                widest_batch: 0,
                checkpoint_sink: None,
                live_muted: vec![false; node_count],
                live_mute_gain: vec![1.0; node_count],
                has_live_mutes: false,
                live_tainted: false,
                original_base_params: None,
                output_piece,
            },
            next_cache,
        ))
    }

    /// Render all frames, resetting processors and voices first.
    pub fn render<F>(&mut self, mut callback: F) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        let output = self.plan.output.output.clone();
        self.render_ports_inner(&[output], &[], false, None, None, |outputs, _| {
            callback(&outputs[0])
        })
    }

    /// How many times blocks of several instruments were rendered side by
    /// side (always 0 on one thread).
    pub fn parallel_batches(&self) -> u64 {
        self.parallel_batches
    }

    /// The most jobs any batch of instrument blocks was shared out in. It
    /// never exceeds the number of render threads.
    pub fn widest_batch(&self) -> usize {
        self.widest_batch
    }

    /// Render instrument blocks on `threads` threads (1 renders on the
    /// caller's alone). Every sample is the same whatever the number: the
    /// instruments that start their blocks together render them side by side
    /// and the engine reads them in its own order.
    pub fn set_render_threads(&mut self, threads: usize) {
        self.threads = threads.max(1);
    }

    /// Mute or unmute graph nodes in real time during live playback.
    ///
    /// Affected nodes fade smoothly over ~5 ms to prevent clicks while leaving
    /// downstream effects (such as reverb and delay tails) free to decay
    /// naturally. When no nodes are muted and all fades have settled,
    /// rendering executes the exact same bit-identical path as an offline
    /// render.
    pub fn set_muted_nodes(&mut self, muted: &HashSet<String>) {
        self.apply_muted_nodes(muted, true);
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn set_muted_nodes_immediate(&mut self, muted: &HashSet<String>) {
        self.apply_muted_nodes(muted, false);
    }

    fn apply_muted_nodes(&mut self, muted: &HashSet<String>, ramp: bool) {
        let mut active = false;
        for (index, node) in self.nodes.iter().enumerate() {
            if node.control.is_some() || node.delay.is_some() {
                self.live_muted[index] = false;
                self.live_mute_gain[index] = 1.0;
                continue;
            }
            let is_muted = muted.contains(&node.id);
            self.live_muted[index] = is_muted;
            if !ramp {
                self.live_mute_gain[index] = if is_muted { 0.0 } else { 1.0 };
            }
            if is_muted || self.live_mute_gain[index] < 1.0 {
                active = true;
            }
        }
        self.has_live_mutes = active;
        if active {
            self.live_tainted = true;
        }
    }

    /// Whether any node currently has an active live mute or mute fade.
    pub fn has_live_mutes(&self) -> bool {
        self.has_live_mutes
    }

    /// Whether live mutes, live parameter overrides, or an active host
    /// processor have perturbed this engine since its last clean start,
    /// [`Self::reset`], or [`Self::restore_from`].
    pub fn is_live_tainted(&self) -> bool {
        self.live_tainted
    }

    /// Override a node parameter in real time for live preview (for example,
    /// while dragging a mixer or effect slider). Returns `true` if the node
    /// and parameter exist and passed range validation; returns `false`
    /// without mutating engine state otherwise.
    pub fn set_live_param(&mut self, node_id: &str, param: &str, value: f64) -> bool {
        if !value.is_finite() {
            return false;
        }
        let Some(&index) = self.node_indices.get(node_id) else {
            return false;
        };
        if !self.nodes[index].base_params.contains_key(param)
            || !self.nodes[index].current_params.contains_key(param)
        {
            return false;
        }
        let node = &mut self.nodes[index];
        let old_current = node.current_params[param];
        let old_base = node.base_params[param];
        node.current_params.insert(param.to_owned(), value);
        let valid = node.validate_current_parameters(self.rate).is_ok()
            && node
                .instrument
                .as_mut()
                .is_none_or(|inst| inst.update_controls(&node.current_params).is_ok())
            && node
                .kit_instrument
                .as_mut()
                .is_none_or(|kit| kit.update_controls(&node.current_params).is_ok())
            && node
                .effect
                .as_mut()
                .is_none_or(|fx| fx.update_controls(&node.current_params).is_ok());
        if !valid {
            node.current_params.insert(param.to_owned(), old_current);
            node.base_params.insert(param.to_owned(), old_base);
            if let Some(inst) = &mut node.instrument {
                let _ = inst.update_controls(&node.current_params);
            }
            if let Some(kit) = &mut node.kit_instrument {
                let _ = kit.update_controls(&node.current_params);
            }
            if let Some(fx) = &mut node.effect {
                let _ = fx.update_controls(&node.current_params);
            }
            return false;
        }
        if self.original_base_params.is_none() {
            self.original_base_params = Some(
                self.nodes
                    .iter()
                    .map(|node| node.base_params.clone())
                    .collect(),
            );
        }
        self.nodes[index]
            .base_params
            .insert(param.to_owned(), value);
        self.parameters_settled[index] = false;
        self.parameters_valid_until[index] = 0;
        self.live_tainted = true;
        true
    }

    /// Restore all node parameters to the plan's original values, clearing any
    /// real-time overrides set by [`Self::set_live_param`].
    pub fn clear_live_params(&mut self) {
        let Some(originals) = self.original_base_params.take() else {
            return;
        };
        for (index, (node, orig)) in self.nodes.iter_mut().zip(originals).enumerate() {
            node.base_params = orig;
            node.current_params.clone_from(&node.base_params);
            self.parameters_settled[index] = false;
            self.parameters_valid_until[index] = 0;
        }
    }

    /// Whether any live parameter overrides are currently active on this engine.
    pub fn has_live_params(&self) -> bool {
        self.original_base_params.is_some()
    }

    /// Render the plan's output over `span` only, like [`Self::render`]: a
    /// span from frame 0 gives exactly the full render's frames up to its end,
    /// and a later start is a preview (see [`RenderSpan`]), except on an engine
    /// from [`Self::restore`], whose first render continues the exact render.
    pub fn render_span<F>(&mut self, span: RenderSpan, mut callback: F) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        let output = self.plan.output.output.clone();
        self.render_ports_inner(&[output], &[], false, None, Some(span), |outputs, _| {
            callback(&outputs[0])
        })
    }

    /// Return the audio output channel count of a project node by ID.
    pub fn node_channels(&self, node_id: &str) -> Option<usize> {
        let &index = self.node_indices.get(node_id)?;
        Some(self.nodes[index].output.len())
    }

    /// Return a node's position in topological execution order (`None` if the
    /// node does not exist or is a delay feedback cut node).
    pub fn node_topo_position(&self, node_id: &str) -> Option<usize> {
        let &index = self.node_indices.get(node_id)?;
        self.topo_order.iter().position(|&idx| idx == index)
    }

    /// Return `true` when `node_id` lies on a directed audio feedback cycle
    /// (for example through a delay node).
    pub fn node_in_cycle(&self, node_id: &str) -> bool {
        let Some(&start) = self.node_indices.get(node_id) else {
            return false;
        };
        let mut seen = vec![false; self.nodes.len()];
        let mut pending: Vec<usize> = self
            .connections
            .iter()
            .filter(|edge| edge.from == start)
            .map(|edge| edge.to)
            .collect();
        while let Some(cur) = pending.pop() {
            if cur == start {
                return true;
            }
            if seen[cur] {
                continue;
            }
            seen[cur] = true;
            for edge in self.connections.iter().filter(|edge| edge.from == cur) {
                pending.push(edge.to);
            }
        }
        false
    }

    /// Returns `true` if `from_id` reaches `to_id` along any audio, sidechain,
    /// modulation, or delay connection in this plan's graph.
    pub fn node_reaches(&self, from_id: &str, to_id: &str) -> bool {
        let (Some(&start), Some(&target)) =
            (self.node_indices.get(from_id), self.node_indices.get(to_id))
        else {
            return false;
        };
        if start == target {
            return true;
        }
        let mut seen = vec![false; self.nodes.len()];
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(cur) = stack.pop() {
            for edge in self.connections.iter().filter(|e| e.from == cur) {
                if edge.to == target {
                    return true;
                }
                if !seen[edge.to] {
                    seen[edge.to] = true;
                    stack.push(edge.to);
                }
            }
            for edge in self.modulations.iter().filter(|e| e.from == cur) {
                if edge.to == target {
                    return true;
                }
                if !seen[edge.to] {
                    seen[edge.to] = true;
                    stack.push(edge.to);
                }
            }
        }
        false
    }

    /// Render `span` and capture multiple `ports` simultaneously while replacing
    /// the audio output of every node in `node_ids` via `fill(position, frame_index, dst)`.
    ///
    /// Only nodes in the backward-reachable upstream cone of `ports` (stopping at
    /// replaced nodes) are evaluated, yielding bit-identical port audio without
    /// stepping dead branches or downstream buses.
    pub fn render_ports_span_with_node_replacements<F, R>(
        &mut self,
        ports: &[PortRef],
        span: RenderSpan,
        node_ids: &[String],
        mut fill: R,
        callback: F,
    ) -> Result<()>
    where
        R: FnMut(usize, u64, &mut [f64]) -> Result<()>,
        F: FnMut(&[Vec<f64>]) -> Result<()>,
    {
        let mut indices = Vec::with_capacity(node_ids.len());
        for id in node_ids {
            let index = *self.node_indices.get(id).ok_or_else(|| {
                RenderError::RenderState(format!("replacement node `{id}` does not exist"))
            })?;
            indices.push(index);
        }
        let replacement = if indices.is_empty() {
            None
        } else {
            Some(NodeReplacement {
                indices,
                fill: &mut fill,
            })
        };
        let mut cb = callback;
        self.render_ports_inner_impl(
            ports,
            &[],
            false,
            replacement,
            Some(span),
            true,
            |outputs, _| cb(outputs),
        )
    }

    /// Render `span` and capture a single `port` while replacing the audio
    /// output of every node in `node_ids` via `fill(position, frame_index, dst)`.
    pub fn render_port_span_with_node_replacements<F, R>(
        &mut self,
        port: &PortRef,
        span: RenderSpan,
        node_ids: &[String],
        fill: R,
        mut callback: F,
    ) -> Result<()>
    where
        R: FnMut(usize, u64, &mut [f64]) -> Result<()>,
        F: FnMut(&[f64]) -> Result<()>,
    {
        self.render_ports_span_with_node_replacements(
            std::slice::from_ref(port),
            span,
            node_ids,
            fill,
            |outputs| callback(&outputs[0]),
        )
    }

    /// Render `span` while replacing the audio output of every node in `node_ids`
    /// via `fill(position_in_node_ids, frame_index, dst)`.
    ///
    /// Replaced nodes skip built-in synthesis/event dispatch, while all other
    /// independent MaaC instruments and kits continue to use the active per-node
    /// stem cache when rendering from frame 0.
    pub fn render_span_with_node_replacements<F, R>(
        &mut self,
        span: RenderSpan,
        node_ids: &[String],
        fill: R,
        callback: F,
    ) -> Result<()>
    where
        R: FnMut(usize, u64, &mut [f64]) -> Result<()>,
        F: FnMut(&[f64]) -> Result<()>,
    {
        let output = self.plan.output.output.clone();
        self.render_port_span_with_node_replacements(&output, span, node_ids, fill, callback)
    }

    /// Capture selected ports from one complete graph execution. Buffers are reused each frame.
    pub fn render_ports<F>(&mut self, ports: &[PortRef], mut callback: F) -> Result<()>
    where
        F: FnMut(&[Vec<f64>]) -> Result<()>,
    {
        self.render_ports_inner(ports, &[], true, None, None, |outputs, _| callback(outputs))
    }

    /// Capture selected ports over `span` only; see [`RenderSpan`].
    pub fn render_ports_span<F>(
        &mut self,
        ports: &[PortRef],
        span: RenderSpan,
        mut callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[Vec<f64>]) -> Result<()>,
    {
        self.render_ports_inner(ports, &[], true, None, Some(span), |outputs, _| {
            callback(outputs)
        })
    }

    /// Capture selected ports, over `span` or the whole plan, and with each
    /// frame the gain reduction in dB of each node in `taps`: a compressor's
    /// before its makeup, or a limiter's leaving out its drive. Reading the
    /// reduction does not change the audio.
    pub(crate) fn render_ports_tapped<F>(
        &mut self,
        ports: &[PortRef],
        taps: &[String],
        span: Option<RenderSpan>,
        callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[Vec<f64>], &[f64]) -> Result<()>,
    {
        let tap_indices = self.resolve_tap_indices(taps)?;
        self.render_ports_inner(ports, &tap_indices, true, None, span, callback)
    }

    /// Like [`Self::render_ports_tapped`], replacing the audio output of every
    /// node in `node_ids` with external samples provided by `fill`.
    pub(crate) fn render_ports_tapped_with_node_replacements<R, F>(
        &mut self,
        ports: &[PortRef],
        taps: &[String],
        span: Option<RenderSpan>,
        node_ids: &[String],
        mut fill: R,
        callback: F,
    ) -> Result<()>
    where
        R: FnMut(usize, u64, &mut [f64]) -> Result<()>,
        F: FnMut(&[Vec<f64>], &[f64]) -> Result<()>,
    {
        let tap_indices = self.resolve_tap_indices(taps)?;
        let mut indices = Vec::with_capacity(node_ids.len());
        for id in node_ids {
            let index = *self.node_indices.get(id).ok_or_else(|| {
                RenderError::RenderState(format!("replacement node `{id}` does not exist"))
            })?;
            indices.push(index);
        }
        let replacement = if indices.is_empty() {
            None
        } else {
            Some(NodeReplacement {
                indices,
                fill: &mut fill,
            })
        };
        let prune_unneeded = replacement.is_some();
        self.render_ports_inner_impl(
            ports,
            &tap_indices,
            true,
            replacement,
            span,
            prune_unneeded,
            callback,
        )
    }

    fn resolve_tap_indices(&self, taps: &[String]) -> Result<Vec<usize>> {
        taps.iter()
            .map(|id| {
                self.node_indices
                    .get(id)
                    .copied()
                    .filter(|&index| {
                        let node = &self.nodes[index];
                        node.compressor.is_some() || node.limiter.is_some()
                    })
                    .ok_or_else(|| {
                        RenderError::RenderState(format!(
                            "{id} is not a project compressor or limiter"
                        ))
                    })
            })
            .collect()
    }

    /// Check that a boundary is one project-level native effect's audio output.
    /// The returned width is the number of samples required per replacement frame.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn validate_node_freeze_boundary(&self, boundary: &PortRef) -> Result<usize> {
        if boundary.port != "out" {
            return Err(RenderError::RenderState(
                "node freeze boundary must be an :out port".into(),
            ));
        }
        let index = *self.node_indices.get(&boundary.node).ok_or_else(|| {
            RenderError::RenderState("node freeze boundary is not a project node".into())
        })?;
        let node = self.plan.nodes.get(index).ok_or_else(|| {
            RenderError::RenderState("node freeze boundary is not a project node".into())
        })?;
        if !matches!(
            node.processor,
            ProcessorView::Core(
                Processor::Eq { .. } | Processor::Compressor { .. } | Processor::Reverb { .. }
            )
        ) || !self.topo_order.contains(&index)
        {
            return Err(RenderError::RenderState(
                "node freeze boundary must be a project-level native effect".into(),
            ));
        }
        let output = *self
            .node_indices
            .get(&self.plan.output.output.node)
            .ok_or_else(|| RenderError::RenderState("project output node is missing".into()))?;
        let mut seen = vec![false; self.nodes.len()];
        let mut pending = vec![index];
        seen[index] = true;
        let mut reaches_output = false;
        while let Some(current) = pending.pop() {
            for edge in self.connections.iter().filter(|edge| edge.from == current) {
                if edge.to == output {
                    reaches_output = true;
                    break;
                }
                if !seen[edge.to] {
                    seen[edge.to] = true;
                    pending.push(edge.to);
                }
            }
            if reaches_output {
                break;
            }
        }
        if !reaches_output || index == output {
            return Err(RenderError::RenderState(
                "node freeze boundary must feed the project output through another node".into(),
            ));
        }
        Ok(usize::from(
            self.plan
                .audio_output_channels(boundary)
                .map_err(RenderError::Plan)?,
        ))
    }

    /// Validate independent native effects and return their boundaries in a
    /// stable order. A path through audio, sidechain, modulation, or delayed
    /// feedback edges makes two selected effects dependent.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn validate_node_freeze_group(
        &self,
        boundaries: &[PortRef],
    ) -> Result<Vec<(PortRef, usize)>> {
        if !(2..=16).contains(&boundaries.len()) {
            return Err(RenderError::RenderState(
                "node freeze group must contain 2..16 boundaries".into(),
            ));
        }
        let mut ordered = Vec::with_capacity(boundaries.len());
        let mut selected = BTreeSet::new();
        for boundary in boundaries {
            let channels = self.validate_node_freeze_boundary(boundary)?;
            let index = self.node_indices[&boundary.node];
            if !selected.insert(index) {
                return Err(RenderError::RenderState(
                    "node freeze group contains a duplicate boundary".into(),
                ));
            }
            ordered.push((boundary.clone(), channels));
        }
        for &origin in &selected {
            let mut seen = vec![false; self.nodes.len()];
            let mut pending = vec![origin];
            seen[origin] = true;
            while let Some(current) = pending.pop() {
                for next in self
                    .connections
                    .iter()
                    .filter(|edge| edge.from == current)
                    .map(|edge| edge.to)
                    .chain(
                        self.modulations
                            .iter()
                            .filter(|edge| edge.from == current)
                            .map(|edge| edge.to),
                    )
                {
                    if next != origin && selected.contains(&next) {
                        return Err(RenderError::RenderState(
                            "node freeze group contains dependent boundaries".into(),
                        ));
                    }
                    if !seen[next] {
                        seen[next] = true;
                        pending.push(next);
                    }
                }
            }
        }
        ordered.sort_by(|left, right| left.0.node.as_bytes().cmp(right.0.node.as_bytes()));
        Ok(ordered)
    }

    /// Capture the exact f64 output of one validated native effect each frame.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn render_node_freeze_boundary<F>(
        &mut self,
        boundary: &PortRef,
        mut callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        self.validate_node_freeze_boundary(boundary)?;
        self.render_ports(std::slice::from_ref(boundary), |outputs| {
            callback(&outputs[0])
        })
    }

    /// Replace one native effect's output at its topological position. Its
    /// processor is not stepped; other nodes and the normal schedule still run.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn render_with_node_replacement<R, F>(
        &mut self,
        boundary: &PortRef,
        mut replacement: R,
        mut callback: F,
    ) -> Result<()>
    where
        R: FnMut(u64, &mut [f64]) -> Result<()>,
        F: FnMut(&[f64]) -> Result<()>,
    {
        self.validate_node_freeze_boundary(boundary)?;
        let index = self.node_indices[&boundary.node];
        let output = self.plan.output.output.clone();
        let mut indexed_replacement =
            |_: usize, frame: u64, samples: &mut [f64]| replacement(frame, samples);
        self.render_ports_inner(
            &[output],
            &[],
            false,
            Some(NodeReplacement {
                indices: vec![index],
                fill: &mut indexed_replacement,
            }),
            None,
            |outputs, _| callback(&outputs[0]),
        )
    }

    /// Capture all selected native-effect outputs in one reset-origin render.
    /// Frames contain one slice per boundary in canonical group order.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn render_node_freeze_group<F>(
        &mut self,
        boundaries: &[PortRef],
        callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[Vec<f64>]) -> Result<()>,
    {
        let ordered = self.validate_node_freeze_group(boundaries)?;
        let ports: Vec<_> = ordered.into_iter().map(|(port, _)| port).collect();
        self.render_ports(&ports, callback)
    }

    /// Replace each selected processor at its normal topological position.
    /// The replacement index is its position in canonical group order.
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn render_with_node_replacements<R, F>(
        &mut self,
        boundaries: &[PortRef],
        mut replacement: R,
        mut callback: F,
    ) -> Result<()>
    where
        R: FnMut(usize, u64, &mut [f64]) -> Result<()>,
        F: FnMut(&[f64]) -> Result<()>,
    {
        let ordered = self.validate_node_freeze_group(boundaries)?;
        let indices = ordered
            .iter()
            .map(|(port, _)| self.node_indices[&port.node])
            .collect();
        let output = self.plan.output.output.clone();
        self.render_ports_inner(
            &[output],
            &[],
            false,
            Some(NodeReplacement {
                indices,
                fill: &mut replacement,
            }),
            None,
            |outputs, _| callback(&outputs[0]),
        )
    }

    fn render_ports_inner<F>(
        &mut self,
        ports: &[PortRef],
        taps: &[usize],
        charge_capture: bool,
        replacement: Option<NodeReplacement<'_>>,
        span: Option<RenderSpan>,
        callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[Vec<f64>], &[f64]) -> Result<()>,
    {
        self.render_ports_inner_impl(
            ports,
            taps,
            charge_capture,
            replacement,
            span,
            false,
            callback,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ports_inner_impl<F>(
        &mut self,
        ports: &[PortRef],
        taps: &[usize],
        charge_capture: bool,
        mut replacement: Option<NodeReplacement<'_>>,
        span: Option<RenderSpan>,
        prune_unneeded: bool,
        mut callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[Vec<f64>], &[f64]) -> Result<()>,
    {
        let resource_error = || {
            RenderError::Plan(PlanError {
                code: "E_RESOURCE_LIMIT".into(),
                path: "capture".into(),
                message: "capture count, allocation, or aggregate work exceeds its bound".into(),
                span: None,
            })
        };
        if ports.len() > crate::production_data::MAX_TARGETS {
            return Err(resource_error());
        }
        let channels = ports.iter().try_fold(0u64, |sum, port| {
            sum.checked_add(u64::from(
                self.plan
                    .audio_output_channels(port)
                    .map_err(RenderError::Plan)?,
            ))
            .ok_or_else(resource_error)
        })?;
        let replacement_channels = replacement.as_ref().map_or(0u64, |replacement| {
            replacement
                .indices
                .iter()
                .map(|&index| self.nodes[index].output.len() as u64)
                .sum()
        });
        let extra_channels = (if charge_capture { channels } else { 0 })
            .checked_add(replacement_channels)
            .ok_or_else(resource_error)?;
        if extra_channels != 0 {
            let work = self
                .plan
                .execution_work(&self.limits)
                .map_err(RenderError::Plan)?;
            let copy_work = self
                .plan
                .output
                .total_frames
                .checked_mul(extra_channels)
                .ok_or_else(resource_error)?;
            if work.checked_add(copy_work).ok_or_else(resource_error)?
                > self
                    .limits
                    .max_execution_work
                    .min(PlanLimits::MAX_SONG_EXECUTION_WORK)
            {
                return Err(resource_error());
            }
        }
        if ports.is_empty() {
            return Err(RenderError::RenderState(
                "at least one capture port is required".into(),
            ));
        }
        let mut selections = Vec::new();
        let mut outputs = Vec::new();
        selections
            .try_reserve_exact(ports.len())
            .map_err(|_| resource_error())?;
        outputs
            .try_reserve_exact(ports.len())
            .map_err(|_| resource_error())?;
        for port in ports {
            let channels = self
                .plan
                .audio_output_channels(port)
                .map_err(RenderError::Plan)?;
            let node_index = *self
                .node_indices
                .get(&port.node)
                .ok_or_else(|| RenderError::RenderState("capture node missing".into()))?;
            let piece = self.nodes[node_index].resolve_output_piece(&port.port)?;
            selections.push((node_index, piece));
            let mut samples = Vec::new();
            samples
                .try_reserve_exact(usize::from(channels))
                .map_err(|_| resource_error())?;
            samples.resize(usize::from(channels), 0.0);
            outputs.push(samples);
        }
        let mut reductions = vec![0.0; taps.len()];
        let resume_frame = self.resume_frame;
        if resume_frame.is_none() {
            self.reset();
        }
        let output_node = *self
            .node_indices
            .get(&self.plan.output.output.node)
            .ok_or_else(|| RenderError::RenderState("output node does not exist".into()))?;

        let total = self.plan.output.total_frames;
        let span = span.unwrap_or(RenderSpan {
            start: 0,
            end: total,
        });
        if span.start >= span.end || span.end > total {
            return Err(RenderError::Plan(PlanError {
                code: "E_RANGE".into(),
                path: "span".into(),
                message: format!(
                    "render span {}..{} must be nonempty and end within {total} frames",
                    span.start, span.end
                ),
                span: None,
            }));
        }
        if resume_frame.is_some_and(|frame| frame != span.start) {
            return Err(RenderError::RenderState(
                "a restored engine renders once, from its checkpoint frame; \
                 restore it again or reset it"
                    .into(),
            ));
        }
        // From here the restored state is being consumed. If the render stops
        // early the engine is left half-way, so it stays refused until it is
        // reset or restored again, rather than silently rendering a preview.
        if resume_frame.is_some() {
            self.resume_frame = Some(RESUME_SPENT);
        }
        // A resumed render continues the exact render; only a preview that
        // starts cold restarts the notes sounding at its first frame.
        let first = resume_frame.is_none();
        let preview_origin = if first {
            (span.start > 0).then_some(span.start)
        } else {
            self.preview_origin
        };
        self.preview_origin = preview_origin;
        let preview = preview_origin.is_some();
        let origin = preview_origin.unwrap_or(0);
        // A preview restarts, at its first frame, every note that sounds
        // through it, in the order the score would have started them.
        let mut carried: Vec<usize> = if preview {
            self.events
                .iter()
                .enumerate()
                .filter(|(_, event)| {
                    matches!(event.data, EventData::Note { .. })
                        && event.on_frame < origin
                        && event.off_frame.is_some_and(|off| off > origin)
                })
                .map(|(index, _)| index)
                .collect()
        } else {
            Vec::new()
        };
        // What a preview skips: a note that ended at or before its start was
        // never sounding, so it gets no note-off, and a note that joins one
        // must start its own voice.
        let carried_set: std::collections::HashSet<usize> = carried.iter().copied().collect();
        // A chunk that continues a preview does not restart them again.
        if !first {
            carried.clear();
        }
        let unstarted: std::collections::HashSet<(usize, String)> = if preview {
            self.events
                .iter()
                .enumerate()
                .filter(|(index, event)| {
                    matches!(event.data, EventData::Note { .. })
                        && event.on_frame < origin
                        && !carried_set.contains(index)
                })
                .map(|(_, event)| (event.node, event.address.clone()))
                .collect()
        } else {
            std::collections::HashSet::new()
        };
        carried.sort_by(|&left, &right| {
            let (left, right) = (&self.events[left], &self.events[right]);
            (left.on_frame, left.order, left.address.as_bytes()).cmp(&(
                right.on_frame,
                right.order,
                right.address.as_bytes(),
            ))
        });

        let mut skip_synth: Vec<bool> = vec![false; self.nodes.len()];
        let mut any_skipped = false;
        let mut replacement_pos: Vec<Option<usize>> = vec![None; self.nodes.len()];
        if let Some(repl) = &replacement {
            for (pos, &idx) in repl.indices.iter().enumerate() {
                if let Some(slot) = skip_synth.get_mut(idx) {
                    *slot = true;
                    any_skipped = true;
                }
                if let Some(slot) = replacement_pos.get_mut(idx) {
                    if slot.is_none() {
                        *slot = Some(pos);
                    }
                }
            }
        }

        // Exact upstream-cone pruning for multi-port capture with node replacements:
        // walk backward from `selections` and `taps` (audio, sidechain, modulation,
        // delay inputs) and stop at any replaced node, since replaced nodes ignore
        // their inputs and do not step their built-in processors.
        let active_mask: Option<Vec<bool>> =
            if prune_unneeded && matches!(self.checkpoint_rule, CheckpointRule::Off) {
                let mut mask = vec![false; self.nodes.len()];
                let mut stack: Vec<usize> = Vec::with_capacity(selections.len() + taps.len());
                for &(node_index, _) in &selections {
                    if !mask[node_index] {
                        mask[node_index] = true;
                        stack.push(node_index);
                    }
                }
                for &tap_node in taps {
                    if !mask[tap_node] {
                        mask[tap_node] = true;
                        stack.push(tap_node);
                    }
                }
                while let Some(cur) = stack.pop() {
                    if replacement_pos[cur].is_some() {
                        continue;
                    }
                    for &conn_idx in &self.incoming[cur] {
                        let src = self.connections[conn_idx].from;
                        if !mask[src] {
                            mask[src] = true;
                            stack.push(src);
                        }
                    }
                    for &mod_idx in &self.incoming_modulations[cur] {
                        let src = self.modulations[mod_idx].from;
                        if !mask[src] {
                            mask[src] = true;
                            stack.push(src);
                        }
                    }
                }
                for (idx, &active) in mask.iter().enumerate() {
                    if !active {
                        skip_synth[idx] = true;
                        any_skipped = true;
                    }
                }
                Some(mask)
            } else {
                None
            };
        let eval_mask: Option<Vec<bool>> = active_mask.as_ref().map(|mask| {
            mask.iter()
                .enumerate()
                .map(|(idx, &active)| active && replacement_pos[idx].is_none())
                .collect()
        });
        let active_topo: Vec<usize> = match &active_mask {
            Some(mask) => self
                .topo_order
                .iter()
                .copied()
                .filter(|&idx| mask[idx])
                .collect(),
            None => self.topo_order.clone(),
        };
        let active_delays: Vec<usize> = (0..self.nodes.len())
            .filter(|&idx| {
                self.nodes[idx].delay.is_some()
                    && replacement_pos[idx].is_none()
                    && active_mask.as_ref().is_none_or(|mask| mask[idx])
            })
            .collect();
        let active_voice_nodes: Vec<usize> = (0..self.nodes.len())
            .filter(|&idx| {
                !skip_synth[idx]
                    && (self.nodes[idx].instrument.is_some()
                        || self.nodes[idx].kit_instrument.is_some()
                        || matches!(
                            self.nodes[idx].processor,
                            RuntimeProcessor::Core(Processor::Sine { .. })
                        ))
            })
            .collect();

        #[cfg(feature = "native")]
        let stem_cache_cfg = if resume_frame.is_none()
            && span.start == 0
            && matches!(self.checkpoint_rule, CheckpointRule::Off)
            && !self.has_live_mutes
            && !self.live_tainted
        {
            crate::stem_cache::active_config()
        } else {
            None
        };
        #[cfg(feature = "native")]
        let mut stem_readers: Vec<Option<crate::stem_cache::StemReader>> =
            (0..self.nodes.len()).map(|_| None).collect();
        #[cfg(feature = "native")]
        let mut stem_writers: Vec<Option<crate::stem_cache::StemWriter>> =
            (0..self.nodes.len()).map(|_| None).collect();
        #[cfg(feature = "native")]
        let mut kit_piece_readers: Vec<Vec<(usize, crate::stem_cache::StemReader)>> =
            (0..self.nodes.len()).map(|_| Vec::new()).collect();
        #[cfg(feature = "native")]
        let mut kit_piece_writers: Vec<Vec<(usize, crate::stem_cache::StemWriter)>> =
            (0..self.nodes.len()).map(|_| Vec::new()).collect();
        #[cfg(feature = "native")]
        let mut stem_protected: std::collections::BTreeSet<std::path::PathBuf> =
            std::collections::BTreeSet::new();
        #[cfg(feature = "native")]
        let (mut stem_hits, mut stem_misses) = (0usize, 0usize);
        #[cfg(feature = "native")]
        if let Some(cfg) = &stem_cache_cfg {
            for &node_index in &self.topo_order {
                if skip_synth[node_index] {
                    continue;
                }
                let node = &self.nodes[node_index];
                if (node.instrument.is_none() && node.kit_instrument.is_none())
                    || node.effect.is_some()
                    || node.matrix.is_some()
                    || node.control.is_some()
                    || !self.incoming[node_index].is_empty()
                    || !self.incoming_modulations[node_index].is_empty()
                {
                    continue;
                }
                let Some(key) = crate::stem_cache::compute_node_stem_key(self.plan, node_index)
                else {
                    continue;
                };
                let ch = node.output.len();
                if let Some(kit) = &node.kit_instrument {
                    // Collect only the piece sub-ports actually read by downstream connections,
                    // project output, or render_ports selections so unused kit pieces take 0 bytes.
                    let mut needed_pieces: Vec<usize> = self
                        .connections
                        .iter()
                        .filter(|c| c.from == node_index)
                        .filter_map(|c| c.from_piece)
                        .chain(
                            (output_node == node_index)
                                .then_some(self.output_piece)
                                .flatten(),
                        )
                        .chain(
                            selections
                                .iter()
                                .filter(|&&(idx, _)| idx == node_index)
                                .filter_map(|&(_, piece)| piece),
                        )
                        .collect();
                    needed_pieces.sort_unstable();
                    needed_pieces.dedup();

                    let mut all_ok = true;
                    let out_reader = crate::stem_cache::StemReader::open(&cfg.dir, &key, ch, total);
                    if out_reader.is_none() {
                        all_ok = false;
                    }
                    let mut p_readers = Vec::with_capacity(needed_pieces.len());
                    let mut p_keys = Vec::with_capacity(needed_pieces.len());
                    for &piece_idx in &needed_pieces {
                        let pkey =
                            crate::stem_cache::derive_kit_piece_key(&key, kit.piece_id(piece_idx));
                        if all_ok {
                            if let Some(r) =
                                crate::stem_cache::StemReader::open(&cfg.dir, &pkey, ch, total)
                            {
                                p_readers.push((piece_idx, r));
                            } else {
                                all_ok = false;
                            }
                        }
                        p_keys.push((piece_idx, pkey));
                    }
                    if all_ok {
                        skip_synth[node_index] = true;
                        any_skipped = true;
                        stem_readers[node_index] = out_reader;
                        kit_piece_readers[node_index] = p_readers;
                        stem_protected.insert(cfg.dir.join(format!("{key}.maac-stem")));
                        for (_, pkey) in p_keys {
                            stem_protected.insert(cfg.dir.join(format!("{pkey}.maac-stem")));
                        }
                        stem_hits += 1;
                    } else {
                        stem_misses += 1;
                        if span.end == total {
                            stem_writers[node_index] =
                                crate::stem_cache::StemWriter::create(&cfg.dir, &key, ch, total);
                            for (piece_idx, pkey) in p_keys {
                                if let Some(w) = crate::stem_cache::StemWriter::create(
                                    &cfg.dir, &pkey, ch, total,
                                ) {
                                    kit_piece_writers[node_index].push((piece_idx, w));
                                }
                            }
                        }
                    }
                } else if let Some(reader) =
                    crate::stem_cache::StemReader::open(&cfg.dir, &key, ch, total)
                {
                    skip_synth[node_index] = true;
                    any_skipped = true;
                    stem_readers[node_index] = Some(reader);
                    stem_protected.insert(cfg.dir.join(format!("{key}.maac-stem")));
                    stem_hits += 1;
                } else {
                    stem_misses += 1;
                    // Only write complete full-length stems so partial `--window` renders
                    // never publish truncated files under the full-song hash.
                    if span.end == total {
                        stem_writers[node_index] =
                            crate::stem_cache::StemWriter::create(&cfg.dir, &key, ch, total);
                    }
                }
            }
        }

        for frame_index in span.start..span.end {
            if frame_index > span.start && self.checkpoint_rule.due(frame_index) {
                self.take_checkpoint(frame_index)?;
            }
            self.read_delays_for(&active_delays);
            self.evaluate_parameters_masked(frame_index, eval_mask.as_deref())?;

            // The score schedule requires every note-off to be applied before
            // any note-on at a shared frame.  This is also what makes a just
            // released tail available for a same-frame new voice.
            if let Some(events) = self.off_events.get(&frame_index).cloned() {
                for event_index in events {
                    let event = &self.events[event_index];
                    if skip_synth[event.node] {
                        continue;
                    }
                    if preview && event.on_frame < origin && !carried_set.contains(&event_index) {
                        continue;
                    }
                    self.release_event(event_index, frame_index)?;
                }
            }
            // A released tail remains allocated through the last sample with
            // nonzero envelope.  It must be retired before same-frame note-ons
            // so a voice whose envelope reaches zero at this frame is free for
            // the new event.
            for &idx in &active_voice_nodes {
                self.nodes[idx].prune_finished_voices(frame_index, self.rate)?;
            }
            if frame_index == span.start {
                for event_index in std::mem::take(&mut carried) {
                    if skip_synth[self.events[event_index].node] {
                        continue;
                    }
                    self.start_event(event_index, frame_index, true)?;
                }
            }
            if let Some(events) = self.on_events.get(&frame_index).cloned() {
                for event_index in events {
                    let event = &self.events[event_index];
                    if skip_synth[event.node] {
                        continue;
                    }
                    let predecessor_missing = event
                        .join
                        .as_ref()
                        .is_some_and(|join| unstarted.contains(&(event.node, join.from.clone())));
                    self.start_event(event_index, frame_index, predecessor_missing)?;
                }
            }

            if self.threads > 1 {
                if any_skipped {
                    self.prefill_instruments_skipping(frame_index, &skip_synth)?;
                } else {
                    self.prefill_instruments(frame_index)?;
                }
            }
            for &node_index in &active_topo {
                #[cfg(feature = "native")]
                if let Some(reader) = stem_readers[node_index].as_mut() {
                    let node = &mut self.nodes[node_index];
                    reader.next_frame(&mut node.output).map_err(|error| {
                        RenderError::RenderState(format!(
                            "stem cache read failed at frame {frame_index}: {error}"
                        ))
                    })?;
                    if !kit_piece_readers[node_index].is_empty() {
                        if let Some(kit) = &mut node.kit_instrument {
                            let ch = node.output.len();
                            let mut piece_buf = [0.0; 2];
                            for (piece_idx, piece_reader) in &mut kit_piece_readers[node_index] {
                                piece_reader
                                    .next_frame(&mut piece_buf[..ch])
                                    .map_err(|error| {
                                        RenderError::RenderState(format!(
                                        "kit stem cache read failed at frame {frame_index}: {error}"
                                    ))
                                    })?;
                                kit.set_piece_output(*piece_idx, &piece_buf[..ch]);
                            }
                        }
                    }
                    if self.has_live_mutes {
                        self.apply_live_mute_gain(node_index);
                    }
                    continue;
                }
                if let Some(position) = replacement_pos[node_index] {
                    if let Some(replacement) = &mut replacement {
                        let node = &mut self.nodes[node_index];
                        node.output.fill(f64::NAN);
                        (replacement.fill)(position, frame_index, &mut node.output)?;
                        if node.output.iter().any(|sample| !sample.is_finite()) {
                            return Err(RenderError::Nonfinite(format!(
                                "nonfinite node freeze replacement at frame {frame_index}"
                            )));
                        }
                        if self.has_live_mutes {
                            self.apply_live_mute_gain(node_index);
                        }
                        continue;
                    }
                }
                self.process_node(node_index, frame_index)?;
                #[cfg(feature = "native")]
                if let Some(writer) = stem_writers[node_index].as_mut() {
                    writer.push_frame(&self.nodes[node_index].output);
                }
                #[cfg(feature = "native")]
                if !kit_piece_writers[node_index].is_empty() {
                    if let Some(kit) = &self.nodes[node_index].kit_instrument {
                        for (piece_idx, writer) in &mut kit_piece_writers[node_index] {
                            writer.push_frame(kit.piece_output(*piece_idx));
                        }
                    }
                }
                if self.has_live_mutes {
                    self.apply_live_mute_gain(node_index);
                }
            }
            self.commit_delays_for(&active_delays)?;

            if active_mask.as_ref().is_none_or(|mask| mask[output_node]) {
                self.frame.copy_from_slice(
                    &self.nodes[output_node].port_output(self.output_piece)[..self.channels],
                );
                if self.frame.iter().any(|sample| !sample.is_finite()) {
                    return Err(RenderError::Nonfinite(format!(
                        "nonfinite output at frame {frame_index}"
                    )));
                }
            }
            for (output, &(index, piece)) in outputs.iter_mut().zip(&selections) {
                output.copy_from_slice(self.nodes[index].port_output(piece));
            }
            for (reduction, &index) in reductions.iter_mut().zip(taps) {
                *reduction = self.nodes[index].gain_reduction();
            }
            callback(&outputs, &reductions)?;
        }
        #[cfg(feature = "native")]
        if let Some(cfg) = &stem_cache_cfg {
            let mut committed_any = false;
            for writer in stem_writers.into_iter().flatten() {
                if let Some(path) = writer.commit() {
                    stem_protected.insert(path);
                    committed_any = true;
                }
            }
            for writers in kit_piece_writers {
                for (_, writer) in writers {
                    if let Some(path) = writer.commit() {
                        stem_protected.insert(path);
                        committed_any = true;
                    }
                }
            }
            if committed_any {
                crate::stem_cache::evict_lru(&cfg.dir, cfg.max_bytes, &stem_protected);
            }
            if stem_hits > 0 || stem_misses > 0 {
                crate::stem_cache::record_stats(stem_hits, stem_misses);
            }
        }
        if self.has_live_mutes
            && !self.live_muted.iter().any(|&muted| muted)
            && self.live_mute_gain.iter().all(|&gain| gain >= 1.0)
        {
            self.has_live_mutes = false;
        }
        if self.resume_frame == Some(RESUME_SPENT) {
            self.resume_frame = None;
        }
        Ok(())
    }

    /// Render the whole plan, keeping a checkpoint every `every` frames.
    pub fn render_with_checkpoints<F>(&mut self, every: u64, callback: F) -> Result<Vec<Checkpoint>>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        if every < MIN_CHECKPOINT_SPACING {
            return Err(RenderError::RenderState(format!(
                "checkpoint spacing must be at least {MIN_CHECKPOINT_SPACING} frames"
            )));
        }
        self.render_with_rule(CheckpointRule::Every(every), callback)
    }

    /// Render the whole plan, keeping a checkpoint just before each of
    /// `frames` (frame 0 is the start of every render and needs none).
    pub fn render_with_checkpoints_at<F>(
        &mut self,
        frames: &[u64],
        callback: F,
    ) -> Result<Vec<Checkpoint>>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        let mut frames: Vec<u64> = frames.iter().copied().filter(|&frame| frame > 0).collect();
        frames.sort_unstable();
        frames.dedup();
        self.render_with_rule(CheckpointRule::At(frames), callback)
    }

    /// Render `span`, keeping a checkpoint before every multiple of `every`
    /// frames after its start. The span must start at frame 0 or, on an engine
    /// from [`Self::restore_from`], at the checkpoint's frame: this is how a
    /// render that resumed lays down checkpoints for the frames it redoes.
    pub fn render_span_with_checkpoints<F>(
        &mut self,
        span: RenderSpan,
        every: u64,
        callback: F,
    ) -> Result<Vec<Checkpoint>>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        self.checkpoint_sink = None;
        let result = self.render_span_checkpointed(span, every, callback);
        let checkpoints = std::mem::take(&mut self.checkpoints);
        result.map(|()| checkpoints)
    }

    /// As [`Self::render_span_with_checkpoints`], but each checkpoint goes to
    /// `sink` as soon as it is taken, so a long render can publish them as it
    /// goes. If `sink` fails the render stops with its error.
    pub fn render_span_with_checkpoint_sink<F, S>(
        &mut self,
        span: RenderSpan,
        every: u64,
        callback: F,
        sink: S,
    ) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
        S: FnMut(Checkpoint) -> Result<()> + Send + Sync + 'static,
    {
        self.checkpoint_sink = Some(Box::new(sink));
        let result = self.render_span_checkpointed(span, every, callback);
        self.checkpoint_sink = None;
        result
    }

    fn render_span_checkpointed<F>(
        &mut self,
        span: RenderSpan,
        every: u64,
        callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        if every < MIN_CHECKPOINT_SPACING {
            return Err(RenderError::RenderState(format!(
                "checkpoint spacing must be at least {MIN_CHECKPOINT_SPACING} frames"
            )));
        }
        if span.start > 0 && self.resume_frame != Some(span.start) {
            return Err(RenderError::RenderState(
                "an exact render with checkpoints starts at frame 0 or at the \
                 frame this engine was restored to"
                    .into(),
            ));
        }
        self.checkpoint_rule = CheckpointRule::Every(every);
        self.checkpoints.clear();
        let result = self.render_span(span, callback);
        self.checkpoint_rule = CheckpointRule::Off;
        result
    }

    fn render_with_rule<F>(&mut self, rule: CheckpointRule, callback: F) -> Result<Vec<Checkpoint>>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        self.checkpoint_rule = rule;
        self.checkpoints.clear();
        let end = self.plan.output.total_frames;
        let result = self.render_span(RenderSpan { start: 0, end }, callback);
        self.checkpoint_rule = CheckpointRule::Off;
        let checkpoints = std::mem::take(&mut self.checkpoints);
        result.map(|()| checkpoints)
    }

    /// Make this engine continue the render from `checkpoint`: call
    /// [`Self::render_span`] with a span that starts at `checkpoint.frame()`.
    /// The engine must be built for the plan the checkpoint was taken from, or
    /// for an edit of it that changes nothing before that frame (the caller
    /// decides that; see [`CheckpointSet`]). The frames then equal
    /// what a fresh render of this engine's plan produces, bit for bit. The
    /// restored state serves one render: if that render fails, or the engine
    /// is reset, restore it again. A span that starts elsewhere is refused. The
    /// engine takes no checkpoints of its own while it resumes.
    pub fn restore_from(&mut self, checkpoint: &Checkpoint) -> Result<()> {
        let same_graph = checkpoint.nodes.len() == self.nodes.len()
            && checkpoint.output.len() == self.frame.len()
            && checkpoint
                .nodes
                .iter()
                .zip(&self.nodes)
                .all(|(saved, own)| saved.id == own.id && saved.output.len() == own.output.len());
        if !same_graph || checkpoint.frame >= self.plan.output.total_frames {
            return Err(RenderError::RenderState(
                "the checkpoint does not belong to this plan's graph".into(),
            ));
        }
        for (own, saved) in self.nodes.iter_mut().zip(&checkpoint.nodes) {
            // The schedule of automation is this plan's; everything else in
            // the node is state the render had built up.
            let automations = std::mem::take(&mut own.automations);
            *own = saved.clone();
            own.automations = automations;
        }
        self.frame.copy_from_slice(&checkpoint.output);
        self.parameters_settled.fill(false);
        self.parameters_valid_until.fill(0);
        self.checkpoint_rule = CheckpointRule::Off;
        self.checkpoints.clear();
        self.resume_frame = Some(checkpoint.frame);
        self.preview_origin = None;
        self.original_base_params = None;
        self.live_muted.fill(false);
        self.live_mute_gain.fill(1.0);
        self.has_live_mutes = false;
        self.live_tainted = false;
        Ok(())
    }

    /// Render `span` as one piece of an exact render that goes on in further
    /// calls: the first span starts at frame 0 (or at the frame of the
    /// checkpoint given to [`Self::restore_from`]) and each next one starts
    /// where the last ended. The frames are those a render of the whole plan
    /// gives, bit for bit, however it is cut. A span that starts elsewhere is
    /// refused, and so is every span after one that failed, until the engine is
    /// restored again.
    pub fn render_chunk<F>(&mut self, span: RenderSpan, callback: F) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        if span.start > 0 && self.resume_frame != Some(span.start) {
            return Err(RenderError::RenderState(
                "a chunk of an exact render starts at frame 0, at the frame this \
                 engine was restored to, or where the previous chunk ended"
                    .into(),
            ));
        }
        self.chunk(span, callback)
    }

    /// Render `span` as one piece of an *approximate* render that goes on in
    /// further calls: the first starts cold at `span.start` of a reset engine,
    /// as [`Self::render_span`] does for a preview, and each next one starts
    /// where the last ended. The frames are those of one preview render from
    /// the first start, bit for bit, however it is cut. Use
    /// [`Self::render_chunk`] for the exact render.
    pub fn render_preview_chunk<F>(&mut self, span: RenderSpan, callback: F) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        let continues = self.resume_frame == Some(span.start) && self.preview_origin.is_some();
        let begins = self.resume_frame.is_none() && span.start > 0;
        if !(continues || begins) {
            return Err(RenderError::RenderState(
                "a chunk of a preview starts on a reset engine, at a frame after 0, \
                 or where the previous chunk of the preview ended"
                    .into(),
            ));
        }
        self.chunk(span, callback)
    }

    fn chunk<F>(&mut self, span: RenderSpan, callback: F) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        // Block horizons stop at the end of the chunk, so no instrument holds
        // frames rendered ahead there and the state is a checkpoint's.
        self.checkpoint_rule = CheckpointRule::At(vec![span.end]);
        self.checkpoints.clear();
        let result = self.render_span(span, callback);
        self.checkpoint_rule = CheckpointRule::Off;
        if result.is_ok() {
            // Parameters read ahead were read for this chunk's horizon.
            self.parameters_settled.fill(false);
            self.parameters_valid_until.fill(0);
            self.resume_frame = Some(span.end);
        }
        result
    }

    /// Render `span` as one chunk of an exact render with an optional external
    /// [`HostProcessor`] hook (used by companion DAW hosts such as MaaC Studio).
    ///
    /// When `host.has_any_active()` is `false`, delegates directly to
    /// [`Self::render_chunk`] with zero extra overhead.
    pub fn render_chunk_with_host<F>(
        &mut self,
        span: RenderSpan,
        host: &mut dyn HostProcessor,
        callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        if !host.has_any_active() {
            return self.render_chunk(span, callback);
        }
        if span.start > 0 && self.resume_frame != Some(span.start) {
            return Err(RenderError::RenderState(
                "a chunk of an exact render starts at frame 0, at the frame this \
                 engine was restored to, or where the previous chunk ended"
                    .into(),
            ));
        }
        self.live_tainted = true;
        self.chunk_with_host(span, host, callback)
    }

    /// Render `span` as one chunk of an approximate preview with an optional
    /// external [`HostProcessor`] hook.
    pub fn render_preview_chunk_with_host<F>(
        &mut self,
        span: RenderSpan,
        host: &mut dyn HostProcessor,
        callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        if !host.has_any_active() {
            return self.render_preview_chunk(span, callback);
        }
        let continues = self.resume_frame == Some(span.start) && self.preview_origin.is_some();
        let begins = self.resume_frame.is_none() && span.start > 0;
        if !(continues || begins) {
            return Err(RenderError::RenderState(
                "a chunk of a preview starts on a reset engine, at a frame after 0, \
                 or where the previous chunk of the preview ended"
                    .into(),
            ));
        }
        self.live_tainted = true;
        self.chunk_with_host(span, host, callback)
    }

    fn apply_live_mute_gain(&mut self, node_index: usize) {
        let target = if self.live_muted[node_index] {
            0.0
        } else {
            1.0
        };
        let gain = &mut self.live_mute_gain[node_index];
        if *gain != target {
            let step = 1.0 / (self.rate * 0.005).max(1.0);
            if target < *gain {
                *gain = (*gain - step).max(0.0);
            } else {
                *gain = (*gain + step).min(1.0);
            }
        }
        if *gain < 1.0 {
            let g = *gain;
            for sample in &mut self.nodes[node_index].output {
                *sample *= g;
            }
            if let Some(kit) = &mut self.nodes[node_index].kit_instrument {
                kit.scale_piece_outputs(g);
            }
        }
    }

    fn bpm_at(&self, frame: u64) -> f64 {
        let frame_i64 = i64::try_from(frame).unwrap_or(i64::MAX);
        self.tempo
            .points
            .iter()
            .rev()
            .find(|p| p.frame <= frame_i64)
            .or_else(|| self.tempo.points.first())
            .map_or(120.0, |p| p.bpm)
    }

    fn collect_host_note_events(
        &self,
        node_index: usize,
        span: RenderSpan,
        include_carried: bool,
    ) -> Vec<HostNoteEvent> {
        let mut out = Vec::new();
        let frames = (span.end - span.start) as usize;
        if include_carried && span.start > 0 {
            for event in &self.events {
                if event.node == node_index
                    && event.on_frame < span.start
                    && event.off_frame.is_some_and(|off| off > span.start)
                {
                    if let EventData::Note {
                        pitch_hz, velocity, ..
                    } = &event.data
                    {
                        let midi = if *pitch_hz > 0.0 {
                            (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                                .round()
                                .clamp(0.0, 127.0) as u8
                        } else {
                            60
                        };
                        out.push(HostNoteEvent {
                            frame_offset: 0,
                            is_note_on: true,
                            midi_note: midi,
                            velocity: (*velocity as f32).clamp(0.0, 1.0),
                            pitch_hz: *pitch_hz,
                        });
                    }
                }
            }
        }
        for (&frame_index, indices) in self.off_events.range(span.start..span.end) {
            let offset = (frame_index - span.start) as usize;
            for &event_index in indices {
                let event = &self.events[event_index];
                if event.node != node_index {
                    continue;
                }
                if let EventData::Note { pitch_hz, .. } = &event.data {
                    let midi = if *pitch_hz > 0.0 {
                        (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                            .round()
                            .clamp(0.0, 127.0) as u8
                    } else {
                        60
                    };
                    out.push(HostNoteEvent {
                        frame_offset: offset,
                        is_note_on: false,
                        midi_note: midi,
                        velocity: 0.0,
                        pitch_hz: *pitch_hz,
                    });
                }
            }
        }
        for (&frame_index, indices) in self.on_events.range(span.start..span.end) {
            let offset = (frame_index - span.start) as usize;
            for &event_index in indices {
                let event = &self.events[event_index];
                if event.node != node_index {
                    continue;
                }
                match &event.data {
                    EventData::Note {
                        pitch_hz, velocity, ..
                    } => {
                        let midi = if *pitch_hz > 0.0 {
                            (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                                .round()
                                .clamp(0.0, 127.0) as u8
                        } else {
                            60
                        };
                        out.push(HostNoteEvent {
                            frame_offset: offset,
                            is_note_on: true,
                            midi_note: midi,
                            velocity: (*velocity as f32).clamp(0.0, 1.0),
                            pitch_hz: *pitch_hz,
                        });
                    }
                    EventData::Hit { key, velocity } => {
                        let midi = host::hit_key_to_midi(key);
                        let pitch_hz = 440.0 * 2.0_f64.powf((f64::from(midi) - 69.0) / 12.0);
                        out.push(HostNoteEvent {
                            frame_offset: offset,
                            is_note_on: true,
                            midi_note: midi,
                            velocity: (*velocity as f32).clamp(0.0, 1.0),
                            pitch_hz,
                        });
                        if frames > 1 {
                            out.push(HostNoteEvent {
                                frame_offset: (offset + 1).min(frames - 1),
                                is_note_on: false,
                                midi_note: midi,
                                velocity: 0.0,
                                pitch_hz,
                            });
                        }
                    }
                }
            }
        }
        out.sort_by_key(|ev| (ev.frame_offset, ev.is_note_on));
        out
    }

    fn chunk_with_host<F>(
        &mut self,
        span: RenderSpan,
        host: &mut dyn HostProcessor,
        mut callback: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64]) -> Result<()>,
    {
        let total = self.plan.output.total_frames;
        if span.start >= span.end || span.end > total {
            return Err(RenderError::Plan(PlanError {
                code: "E_RANGE".into(),
                path: "span".into(),
                message: format!(
                    "render span {}..{} must be nonempty and end within {total} frames",
                    span.start, span.end
                ),
                span: None,
            }));
        }
        let frames = (span.end - span.start) as usize;
        let ctx = HostBlockContext {
            start_frame: span.start,
            frames,
            sample_rate_hz: self.rate,
            tempo_bpm: self.bpm_at(span.start),
        };
        let include_carried = self.resume_frame.is_none() && span.start > 0;

        // 1. Pre-render any host-overridden instrument nodes for the whole chunk.
        let mut override_indices = Vec::new();
        let mut override_buffers: Vec<Vec<f64>> = Vec::new();
        for &node_index in &self.topo_order {
            if host.has_instrument_override(&self.nodes[node_index].id) {
                let ch = self.nodes[node_index].output.len();
                let events = self.collect_host_note_events(node_index, span, include_carried);
                let mut buf = vec![0.0_f64; frames * ch];
                host.process_instrument(&self.nodes[node_index].id, ctx, &events, ch, &mut buf);
                for sample in &mut buf {
                    if !sample.is_finite() {
                        *sample = 0.0;
                    }
                }
                override_indices.push(node_index);
                override_buffers.push(buf);
            }
        }

        // 2. Check whether any per-node insert effects are active (including on delay nodes).
        let insert_nodes: Vec<usize> = self
            .topo_order
            .iter()
            .copied()
            .chain(
                self.nodes
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, n)| n.delay.is_some().then_some(idx)),
            )
            .filter(|&idx| host.has_node_insert(&self.nodes[idx].id))
            .collect();

        self.checkpoint_rule = CheckpointRule::At(vec![span.end]);
        self.checkpoints.clear();

        let mut chunk_out = Vec::with_capacity(frames * self.channels);
        // Staged chunk execution: split the audio graph into causal stages around
        // hooked insert nodes (sub-blocking only when a short delay feeds back across
        // an insert) so external inserts run inline without breaking LFOs, events,
        // delays, or preview carried notes.
        let result = if insert_nodes.is_empty() {
            // Fast path: reuse render_ports_inner + NodeReplacement directly.
            let output_port = self.plan.output.output.clone();
            let mut fill = |pos: usize, frame_index: u64, dst: &mut [f64]| -> Result<()> {
                let offset = (frame_index - span.start) as usize;
                let ch = dst.len();
                let src = &override_buffers[pos][offset * ch..(offset + 1) * ch];
                dst.copy_from_slice(src);
                Ok(())
            };
            let replacement = if override_indices.is_empty() {
                None
            } else {
                Some(NodeReplacement {
                    indices: override_indices,
                    fill: &mut fill,
                })
            };
            self.render_ports_inner(
                &[output_port],
                &[],
                false,
                replacement,
                Some(span),
                |outputs, _| {
                    chunk_out.extend_from_slice(&outputs[0]);
                    Ok(())
                },
            )
        } else {
            self.render_staged_chunk_with_host(
                span,
                ctx,
                &override_indices,
                &override_buffers,
                &insert_nodes,
                host,
                &mut chunk_out,
            )
        };

        self.checkpoint_rule = CheckpointRule::Off;
        result?;

        // 3. Apply optional post-master insert chain.
        if host.has_master_insert() {
            host.process_master_insert(ctx, self.channels, &mut chunk_out);
            for sample in &mut chunk_out {
                if !sample.is_finite() {
                    *sample = 0.0;
                }
            }
        }

        // Emit frames to caller callback and update resume state.
        for frame_slice in chunk_out.chunks_exact(self.channels) {
            callback(frame_slice)?;
        }
        if let Some(last_frame) = chunk_out.chunks_exact(self.channels).next_back() {
            self.frame.copy_from_slice(last_frame);
        }
        self.parameters_settled.fill(false);
        self.parameters_valid_until.fill(0);
        self.resume_frame = Some(span.end);
        Ok(())
    }

    /// Build a causal staged schedule for `render_staged_chunk_with_host`.
    ///
    /// Delay nodes that are themselves inserted, have `delay.frames >= frames`,
    /// or lie on a feedback cycle crossing a host insert are cut across the
    /// sub-block: pre-read from delay history before stage 0 and committed after
    /// the last stage, capping the sub-block size at the minimum cut delay length.
    /// All remaining non-delay nodes and uncut delays are grouped by strongly
    /// connected component in topological order and split immediately after each
    /// non-delay insert node, keeping feedback loops that do not cross an insert
    /// intact within a single stage with zero sub-blocking.
    fn build_staged_schedule(&self, insert_nodes: &[usize], frames: usize) -> StagedSchedule {
        let n = self.nodes.len();
        let mut is_insert = vec![false; n];
        for &idx in insert_nodes {
            is_insert[idx] = true;
        }
        let mut is_delay = vec![false; n];
        let mut delay_nodes = Vec::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if node.delay.is_some() {
                is_delay[idx] = true;
                delay_nodes.push(idx);
            }
        }

        // 1. Cut delays that have host inserts or >= chunk length (zero sub-block cost).
        let mut is_cut = vec![false; n];
        for &d in &delay_nodes {
            let d_frames = self.nodes[d]
                .delay
                .as_ref()
                .expect("delay state exists")
                .frames;
            if is_insert[d] || d_frames >= frames {
                is_cut[d] = true;
            }
        }

        // 2. Break any remaining directed cycle containing a non-delay insert node
        //    by cutting the largest-delay node on such a cycle first.
        let non_delay_inserts: Vec<usize> = insert_nodes
            .iter()
            .copied()
            .filter(|&idx| !is_delay[idx])
            .collect();
        if !non_delay_inserts.is_empty() && delay_nodes.iter().any(|&d| !is_cut[d]) {
            let mut adj = vec![Vec::new(); n];
            let mut rev = vec![Vec::new(); n];
            let mut fwd = vec![false; n];
            let mut bwd = vec![false; n];
            let mut stack = Vec::new();
            loop {
                for list in &mut adj {
                    list.clear();
                }
                for list in &mut rev {
                    list.clear();
                }
                for c in &self.connections {
                    if is_cut[c.from] || is_cut[c.to] {
                        continue;
                    }
                    adj[c.from].push(c.to);
                    rev[c.to].push(c.from);
                }
                let mut best_delay: Option<(usize, usize)> = None;
                for &ins in &non_delay_inserts {
                    fwd.fill(false);
                    stack.clear();
                    fwd[ins] = true;
                    stack.push(ins);
                    while let Some(u) = stack.pop() {
                        for &v in &adj[u] {
                            if !fwd[v] {
                                fwd[v] = true;
                                stack.push(v);
                            }
                        }
                    }
                    bwd.fill(false);
                    stack.clear();
                    bwd[ins] = true;
                    stack.push(ins);
                    while let Some(u) = stack.pop() {
                        for &v in &rev[u] {
                            if !bwd[v] {
                                bwd[v] = true;
                                stack.push(v);
                            }
                        }
                    }
                    for &d in &delay_nodes {
                        if !is_cut[d] && fwd[d] && bwd[d] {
                            let d_frames = self.nodes[d]
                                .delay
                                .as_ref()
                                .expect("delay state exists")
                                .frames;
                            let replace = match best_delay {
                                None => true,
                                Some((best_frames, best_idx)) => {
                                    d_frames > best_frames
                                        || (d_frames == best_frames && d < best_idx)
                                }
                            };
                            if replace {
                                best_delay = Some((d_frames, d));
                            }
                        }
                    }
                }
                match best_delay {
                    Some((_, d)) => is_cut[d] = true,
                    None => break,
                }
            }
        }

        let cut_delays: Vec<usize> = delay_nodes.iter().copied().filter(|&d| is_cut[d]).collect();
        let cut_delay_inserts: Vec<usize> = cut_delays
            .iter()
            .copied()
            .filter(|&d| is_insert[d])
            .collect();
        let max_sub_block = cut_delays
            .iter()
            .map(|&d| {
                self.nodes[d]
                    .delay
                    .as_ref()
                    .expect("delay state exists")
                    .frames
            })
            .fold(frames, usize::min)
            .max(1);

        // 3. Build remaining audio graph (non-delay nodes + uncut delays) and
        //    compute SCCs via iterative Kosaraju so each non-delay insert is a
        //    singleton SCC and uncut feedback loops stay in a single SCC.
        let mut in_rem = vec![false; n];
        let mut topo_rank = vec![usize::MAX; n];
        let mut rem_nodes = Vec::with_capacity(self.topo_order.len() + delay_nodes.len());
        for (rank, &idx) in self.topo_order.iter().enumerate() {
            in_rem[idx] = true;
            topo_rank[idx] = rank;
            rem_nodes.push(idx);
        }
        for &d in &delay_nodes {
            if !is_cut[d] {
                in_rem[d] = true;
                topo_rank[d] = self.topo_order.len() + d;
                rem_nodes.push(d);
            }
        }

        let mut adj = vec![Vec::new(); n];
        let mut rev = vec![Vec::new(); n];
        for c in &self.connections {
            if in_rem[c.from] && in_rem[c.to] {
                adj[c.from].push(c.to);
                rev[c.to].push(c.from);
            }
        }

        let mut visited = vec![false; n];
        let mut finish_order = Vec::with_capacity(rem_nodes.len());
        let mut dfs_stack: Vec<(usize, usize)> = Vec::new();
        for &start in &rem_nodes {
            if visited[start] {
                continue;
            }
            visited[start] = true;
            dfs_stack.push((start, 0));
            while let Some((u, next_edge)) = dfs_stack.last_mut() {
                let u = *u;
                if *next_edge < adj[u].len() {
                    let v = adj[u][*next_edge];
                    *next_edge += 1;
                    if !visited[v] {
                        visited[v] = true;
                        dfs_stack.push((v, 0));
                    }
                } else {
                    dfs_stack.pop();
                    finish_order.push(u);
                }
            }
        }

        let mut comp_of = vec![usize::MAX; n];
        let mut comps: Vec<Vec<usize>> = Vec::new();
        let mut stack = Vec::new();
        for &start in finish_order.iter().rev() {
            if comp_of[start] != usize::MAX {
                continue;
            }
            let cid = comps.len();
            let mut members = Vec::new();
            comp_of[start] = cid;
            stack.push(start);
            while let Some(u) = stack.pop() {
                members.push(u);
                for &v in &rev[u] {
                    if comp_of[v] == usize::MAX {
                        comp_of[v] = cid;
                        stack.push(v);
                    }
                }
            }
            comps.push(members);
        }

        // 4. Deterministically topologically sort the condensation DAG, breaking
        //    ties by each component's earliest `topo_order` position.
        let num_comps = comps.len();
        let mut comp_adj = vec![Vec::new(); num_comps];
        for &u in &rem_nodes {
            let cu = comp_of[u];
            for &v in &adj[u] {
                let cv = comp_of[v];
                if cu != cv {
                    comp_adj[cu].push(cv);
                }
            }
        }
        let mut comp_indeg = vec![0usize; num_comps];
        for edges in &mut comp_adj {
            edges.sort_unstable();
            edges.dedup();
            for &cv in edges.iter() {
                comp_indeg[cv] += 1;
            }
        }
        let comp_rank: Vec<usize> = comps
            .iter()
            .map(|members| {
                members
                    .iter()
                    .map(|&idx| topo_rank[idx])
                    .min()
                    .unwrap_or(usize::MAX)
            })
            .collect();
        let mut ready: BTreeSet<(usize, usize)> = (0..num_comps)
            .filter(|&c| comp_indeg[c] == 0)
            .map(|c| (comp_rank[c], c))
            .collect();
        let mut scc_order = Vec::with_capacity(num_comps);
        while let Some((_, c)) = ready.pop_first() {
            scc_order.push(c);
            for &next in &comp_adj[c] {
                comp_indeg[next] -= 1;
                if comp_indeg[next] == 0 {
                    ready.insert((comp_rank[next], next));
                }
            }
        }
        debug_assert_eq!(scc_order.len(), num_comps);

        // 5. Partition SCCs into stages ending right after each non-delay insert.
        let mut stages = Vec::new();
        let mut current_audio = Vec::new();
        let mut current_delays = Vec::new();
        for cid in scc_order {
            let mut comp_insert = None;
            for &idx in &comps[cid] {
                if is_delay[idx] {
                    current_delays.push(idx);
                } else {
                    current_audio.push(idx);
                    if is_insert[idx] {
                        debug_assert_eq!(comps[cid].len(), 1);
                        comp_insert = Some(idx);
                    }
                }
            }
            if let Some(target) = comp_insert {
                current_audio.sort_by_key(|&idx| topo_rank[idx]);
                current_delays.sort_unstable();
                stages.push(RenderStage {
                    audio_nodes: std::mem::take(&mut current_audio),
                    delay_nodes: std::mem::take(&mut current_delays),
                    insert_target: Some(target),
                });
            }
        }
        if !current_audio.is_empty() || !current_delays.is_empty() {
            current_audio.sort_by_key(|&idx| topo_rank[idx]);
            current_delays.sort_unstable();
            stages.push(RenderStage {
                audio_nodes: current_audio,
                delay_nodes: current_delays,
                insert_target: None,
            });
        }

        StagedSchedule {
            cut_delays,
            cut_delay_inserts,
            max_sub_block,
            stages,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_staged_chunk_with_host(
        &mut self,
        span: RenderSpan,
        ctx: HostBlockContext,
        override_indices: &[usize],
        override_buffers: &[Vec<f64>],
        insert_nodes: &[usize],
        host: &mut dyn HostProcessor,
        chunk_out: &mut Vec<f64>,
    ) -> Result<()> {
        let resume_frame = self.resume_frame;
        if resume_frame.is_none() {
            self.reset();
        }
        if resume_frame.is_some_and(|frame| frame != span.start) {
            return Err(RenderError::RenderState(
                "a restored engine renders once, from its checkpoint frame; \
                 restore it again or reset it"
                    .into(),
            ));
        }
        if resume_frame.is_some() {
            self.resume_frame = Some(RESUME_SPENT);
        }
        let first = resume_frame.is_none();
        let preview_origin = if first {
            (span.start > 0).then_some(span.start)
        } else {
            self.preview_origin
        };
        self.preview_origin = preview_origin;
        let preview = preview_origin.is_some();
        let origin = preview_origin.unwrap_or(0);

        // Compute carried notes across every preview chunk so chunk 2+ keeps
        // recognizing carried note-offs and joined continuations; only the first
        // preview chunk restarts them.
        let mut carried: Vec<usize> = if preview {
            self.events
                .iter()
                .enumerate()
                .filter(|(_, event)| {
                    matches!(event.data, EventData::Note { .. })
                        && event.on_frame < origin
                        && event.off_frame.is_some_and(|off| off > origin)
                })
                .map(|(index, _)| index)
                .collect()
        } else {
            Vec::new()
        };
        let carried_set: HashSet<usize> = carried.iter().copied().collect();
        if !first {
            carried.clear();
        }
        let unstarted: HashSet<(usize, String)> = if preview {
            self.events
                .iter()
                .enumerate()
                .filter(|(index, event)| {
                    matches!(event.data, EventData::Note { .. })
                        && event.on_frame < origin
                        && !carried_set.contains(index)
                })
                .map(|(_, event)| (event.node, event.address.clone()))
                .collect()
        } else {
            HashSet::new()
        };
        carried.sort_by(|&left, &right| {
            let (left, right) = (&self.events[left], &self.events[right]);
            (left.on_frame, left.order, left.address.as_bytes()).cmp(&(
                right.on_frame,
                right.order,
                right.address.as_bytes(),
            ))
        });

        let frames = ctx.frames;
        let output_node = *self
            .node_indices
            .get(&self.plan.output.output.node)
            .ok_or_else(|| RenderError::RenderState("output node does not exist".into()))?;

        let schedule = self.build_staged_schedule(insert_nodes, frames);
        let max_sub = schedule.max_sub_block;

        let mut audio_node_stage: Vec<Option<usize>> = vec![None; self.nodes.len()];
        for (stage_idx, stage) in schedule.stages.iter().enumerate() {
            for &node_index in &stage.audio_nodes {
                audio_node_stage[node_index] = Some(stage_idx);
            }
        }

        let control_count = if self.plan.version >= 7 {
            self.control_order.len()
        } else {
            0
        };
        let mut control_slots: Vec<Option<usize>> = vec![None; self.nodes.len()];
        if control_count > 0 {
            for (pos, &node_index) in self.control_order.iter().enumerate() {
                control_slots[node_index] = Some(pos);
            }
        }
        let mut control_values = vec![0.0_f64; max_sub * control_count];

        // Per-node sub-block buffers storing outputs across stage boundaries.
        let mut node_bufs: Vec<Vec<f64>> = self
            .nodes
            .iter()
            .map(|n| vec![0.0_f64; max_sub * n.output.len()])
            .collect();
        let mut kit_piece_bufs: Vec<Vec<Vec<f64>>> = self
            .nodes
            .iter()
            .map(|n| match &n.kit_instrument {
                Some(kit) => (0..kit.piece_count())
                    .map(|_| vec![0.0_f64; max_sub * n.output.len()])
                    .collect(),
                None => Vec::new(),
            })
            .collect();
        let mut produced_nodes: Vec<usize> = Vec::with_capacity(self.nodes.len());

        let mut sub_offset = 0usize;
        while sub_offset < frames {
            let sub_frames = (frames - sub_offset).min(max_sub);
            let sub_start = span.start + sub_offset as u64;
            let sub_ctx = if sub_frames == frames {
                ctx
            } else {
                HostBlockContext {
                    start_frame: sub_start,
                    frames: sub_frames,
                    sample_rate_hz: self.rate,
                    tempo_bpm: self.bpm_at(sub_start),
                }
            };

            // 1. Evaluate all v7 control nodes (core.lfo/1, core.constant/1)
            //    EXACTLY ONCE per frame for this sub-block, independent of stage count.
            if control_count > 0 {
                for t in 0..sub_frames {
                    let frame_index = sub_start + t as u64;
                    self.evaluate_control_nodes_at(
                        frame_index,
                        &mut control_values[t * control_count..(t + 1) * control_count],
                    )?;
                }
            }

            // 2. Pre-read cut delay nodes from their ring history (valid because
            //    sub_frames <= delay.frames for every cut delay) and apply any
            //    insert directly attached to a delay node.
            produced_nodes.clear();
            for &d in &schedule.cut_delays {
                let delay = self.nodes[d].delay.as_ref().expect("delay state exists");
                let ch = delay.channels;
                let buf = &mut node_bufs[d];
                for t in 0..sub_frames {
                    let slot = (delay.cursor + t) % delay.frames;
                    let offset = slot * ch;
                    buf[t * ch..(t + 1) * ch].copy_from_slice(&delay.history[offset..offset + ch]);
                }
            }
            for &d in &schedule.cut_delay_inserts {
                let ch = self.nodes[d].output.len();
                let id = self.nodes[d].id.clone();
                host.process_node_insert(&id, sub_ctx, ch, &mut node_bufs[d][..sub_frames * ch]);
                for sample in &mut node_bufs[d][..sub_frames * ch] {
                    if !sample.is_finite() {
                        *sample = 0.0;
                    }
                }
            }
            produced_nodes.extend_from_slice(&schedule.cut_delays);

            // 3. Execute each stage frame-by-frame, dispatching parameters, events,
            //    pruning, prefill, processing, and uncut delays ONLY for this stage.
            for (stage_idx, stage) in schedule.stages.iter().enumerate() {
                for t in 0..sub_frames {
                    let chunk_t = sub_offset + t;
                    let frame_index = sub_start + t as u64;

                    // Populate upstream node outputs at frame `t` from earlier stages
                    // and pre-read cut delays.
                    for &prev_idx in &produced_nodes {
                        let ch = self.nodes[prev_idx].output.len();
                        self.nodes[prev_idx]
                            .output
                            .copy_from_slice(&node_bufs[prev_idx][t * ch..(t + 1) * ch]);
                        if let Some(kit) = &mut self.nodes[prev_idx].kit_instrument {
                            for (p, buf) in kit_piece_bufs[prev_idx].iter().enumerate() {
                                kit.set_piece_output(p, &buf[t * ch..(t + 1) * ch]);
                            }
                        }
                    }

                    // Read uncut delays belonging to this stage before processing nodes.
                    for &d in &stage.delay_nodes {
                        let output = self.nodes[d]
                            .delay
                            .as_ref()
                            .expect("delay state exists")
                            .read();
                        let ch = self.nodes[d].output.len();
                        self.nodes[d].output.copy_from_slice(&output[..ch]);
                        node_bufs[d][t * ch..(t + 1) * ch].copy_from_slice(&output[..ch]);
                    }

                    // Evaluate parameters only for audio nodes in this stage.
                    let frame_controls = if control_count > 0 {
                        &control_values[t * control_count..(t + 1) * control_count]
                    } else {
                        &[]
                    };
                    for &node_index in &stage.audio_nodes {
                        self.evaluate_audio_node_parameters(
                            node_index,
                            frame_index,
                            &control_slots,
                            frame_controls,
                        )?;
                    }

                    // Score events & voice pruning scoped strictly to this stage's nodes.
                    if let Some(events) = self.off_events.get(&frame_index).cloned() {
                        for event_index in events {
                            let event = &self.events[event_index];
                            if audio_node_stage[event.node] != Some(stage_idx) {
                                continue;
                            }
                            if preview
                                && event.on_frame < origin
                                && !carried_set.contains(&event_index)
                            {
                                continue;
                            }
                            self.release_event(event_index, frame_index)?;
                        }
                    }
                    for &node_index in &stage.audio_nodes {
                        self.nodes[node_index].prune_finished_voices(frame_index, self.rate)?;
                    }
                    if frame_index == span.start && !carried.is_empty() {
                        for &event_index in &carried {
                            if audio_node_stage[self.events[event_index].node] == Some(stage_idx) {
                                self.start_event(event_index, frame_index, true)?;
                            }
                        }
                    }
                    if let Some(events) = self.on_events.get(&frame_index).cloned() {
                        for event_index in events {
                            let event = &self.events[event_index];
                            if audio_node_stage[event.node] != Some(stage_idx) {
                                continue;
                            }
                            let predecessor_missing = event.join.as_ref().is_some_and(|join| {
                                unstarted.contains(&(event.node, join.from.clone()))
                            });
                            self.start_event(event_index, frame_index, predecessor_missing)?;
                        }
                    }
                    if self.threads > 1 {
                        self.prefill_instruments_for(
                            frame_index,
                            &stage.audio_nodes,
                            override_indices,
                        )?;
                    }

                    for &node_index in &stage.audio_nodes {
                        if let Some(pos) =
                            override_indices.iter().position(|&idx| idx == node_index)
                        {
                            let ch = self.nodes[node_index].output.len();
                            self.nodes[node_index].output.copy_from_slice(
                                &override_buffers[pos][chunk_t * ch..(chunk_t + 1) * ch],
                            );
                        } else {
                            self.process_node(node_index, frame_index)?;
                        }
                        if self.has_live_mutes {
                            self.apply_live_mute_gain(node_index);
                        }
                        let ch = self.nodes[node_index].output.len();
                        node_bufs[node_index][t * ch..(t + 1) * ch]
                            .copy_from_slice(&self.nodes[node_index].output);
                        if let Some(kit) = &self.nodes[node_index].kit_instrument {
                            for (p, buf) in kit_piece_bufs[node_index].iter_mut().enumerate() {
                                buf[t * ch..(t + 1) * ch].copy_from_slice(kit.piece_output(p));
                            }
                        }
                    }

                    // Stage and commit uncut delays in this stage after its audio nodes.
                    for &d in &stage.delay_nodes {
                        let channels = self.nodes[d]
                            .delay
                            .as_ref()
                            .expect("delay state exists")
                            .channels;
                        let connection = &self.connections[self.incoming[d][0]];
                        let mut input = [0.0; 2];
                        input[..channels].copy_from_slice(
                            &self.nodes[connection.from].port_output(connection.from_piece)
                                [..channels],
                        );
                        self.nodes[d]
                            .delay
                            .as_mut()
                            .expect("delay state exists")
                            .stage(&input[..channels])?;
                    }
                    for &d in &stage.delay_nodes {
                        self.nodes[d]
                            .delay
                            .as_mut()
                            .expect("delay state exists")
                            .commit();
                    }
                }

                if let Some(target_idx) = stage.insert_target {
                    let ch = self.nodes[target_idx].output.len();
                    let id = self.nodes[target_idx].id.clone();
                    host.process_node_insert(
                        &id,
                        sub_ctx,
                        ch,
                        &mut node_bufs[target_idx][..sub_frames * ch],
                    );
                    for sample in &mut node_bufs[target_idx][..sub_frames * ch] {
                        if !sample.is_finite() {
                            *sample = 0.0;
                        }
                    }
                    self.nodes[target_idx].output.copy_from_slice(
                        &node_bufs[target_idx][(sub_frames - 1) * ch..sub_frames * ch],
                    );
                }
                produced_nodes.extend_from_slice(&stage.audio_nodes);
                produced_nodes.extend_from_slice(&stage.delay_nodes);
            }

            // 4. Commit all cut delays in chronological frame order from their
            //    upstream buffers (including post-insert outputs).
            if !schedule.cut_delays.is_empty() {
                for t in 0..sub_frames {
                    for &d in &schedule.cut_delays {
                        let channels = self.nodes[d]
                            .delay
                            .as_ref()
                            .expect("delay state exists")
                            .channels;
                        let connection = &self.connections[self.incoming[d][0]];
                        let from_ch = self.nodes[connection.from].output.len();
                        let src_slice = match connection.from_piece {
                            Some(piece) => {
                                &kit_piece_bufs[connection.from][piece]
                                    [t * from_ch..t * from_ch + channels]
                            }
                            None => {
                                &node_bufs[connection.from][t * from_ch..t * from_ch + channels]
                            }
                        };
                        let mut input = [0.0; 2];
                        input[..channels].copy_from_slice(src_slice);
                        self.nodes[d]
                            .delay
                            .as_mut()
                            .expect("delay state exists")
                            .stage(&input[..channels])?;
                    }
                    for &d in &schedule.cut_delays {
                        self.nodes[d]
                            .delay
                            .as_mut()
                            .expect("delay state exists")
                            .commit();
                    }
                }
                for &d in &schedule.cut_delays {
                    let ch = self.nodes[d].output.len();
                    self.nodes[d]
                        .output
                        .copy_from_slice(&node_bufs[d][(sub_frames - 1) * ch..sub_frames * ch]);
                }
            }

            let out_slice = if let Some(piece) = self.output_piece {
                &kit_piece_bufs[output_node][piece][..sub_frames * self.channels]
            } else {
                &node_bufs[output_node][..sub_frames * self.channels]
            };
            for (t, frame_slice) in out_slice.chunks_exact(self.channels).enumerate() {
                if frame_slice.iter().any(|sample| !sample.is_finite()) {
                    return Err(RenderError::Nonfinite(format!(
                        "nonfinite output at frame {}",
                        sub_start + t as u64
                    )));
                }
            }
            chunk_out.extend_from_slice(out_slice);
            sub_offset += sub_frames;
        }

        if self.has_live_mutes
            && !self.live_muted.iter().any(|&muted| muted)
            && self.live_mute_gain.iter().all(|&gain| gain >= 1.0)
        {
            self.has_live_mutes = false;
        }
        if self.resume_frame == Some(RESUME_SPENT) {
            self.resume_frame = None;
        }
        Ok(())
    }

    /// The state after the last [`Self::render_chunk`] (or right after
    /// [`Self::restore_from`]), as a checkpoint that can be restored on an
    /// engine for the same plan, or for an edit that changes nothing before its
    /// frame.
    pub fn chunk_checkpoint(&self) -> Result<Checkpoint> {
        match self.resume_frame {
            Some(frame) if frame != RESUME_SPENT => self.snapshot(frame),
            _ => Err(RenderError::RenderState(
                "the engine is not between two chunks of an exact render".into(),
            )),
        }
    }

    fn snapshot(&self, frame: u64) -> Result<Checkpoint> {
        for node in &self.nodes {
            let ahead = node
                .instrument
                .as_ref()
                .is_some_and(|runtime| runtime.has_frames_ahead(frame))
                || node
                    .kit_instrument
                    .as_ref()
                    .is_some_and(|runtime| runtime.has_frames_ahead(frame));
            if ahead {
                return Err(RenderError::RenderState(format!(
                    "node {} holds frames rendered ahead at checkpoint frame {frame}",
                    node.id
                )));
            }
        }
        Ok(Checkpoint {
            frame,
            nodes: self.nodes.clone(),
            output: self.frame.clone(),
        })
    }

    fn take_checkpoint(&mut self, frame: u64) -> Result<()> {
        let checkpoint = self.snapshot(frame)?;
        match &mut self.checkpoint_sink {
            Some(sink) => sink(checkpoint),
            None => {
                self.checkpoints.push(checkpoint);
                Ok(())
            }
        }
    }

    /// Clear every processor, voice, phase accumulator, and output sample.
    pub fn reset(&mut self) {
        for node in &mut self.nodes {
            node.reset();
        }
        self.parameters_settled.fill(false);
        self.parameters_valid_until.fill(0);
        self.frame.fill(0.0);
        self.resume_frame = None;
        self.preview_origin = None;
        if self.has_live_mutes {
            let mut any = false;
            for (muted, gain) in self.live_muted.iter().zip(&mut self.live_mute_gain) {
                *gain = if *muted { 0.0 } else { 1.0 };
                if *muted {
                    any = true;
                }
            }
            self.has_live_mutes = any;
        }
        self.live_tainted = self.has_live_mutes || self.has_live_params();
    }

    fn read_delays_for(&mut self, indices: &[usize]) {
        for &index in indices {
            let node = &mut self.nodes[index];
            if let Some(delay) = &node.delay {
                let output = delay.read();
                node.output.copy_from_slice(&output[..delay.channels]);
            }
        }
    }

    fn commit_delays_for(&mut self, indices: &[usize]) -> Result<()> {
        for &index in indices {
            let Some(channels) = self.nodes[index].delay.as_ref().map(|delay| delay.channels)
            else {
                continue;
            };
            let connection = &self.connections[self.incoming[index][0]];
            let mut input = [0.0; 2];
            input[..channels].copy_from_slice(
                &self.nodes[connection.from].port_output(connection.from_piece)[..channels],
            );
            self.nodes[index]
                .delay
                .as_mut()
                .expect("delay state exists")
                .stage(&input[..channels])?;
        }
        for &index in indices {
            if let Some(delay) = &mut self.nodes[index].delay {
                delay.commit();
            }
        }
        Ok(())
    }

    fn evaluate_parameters_masked(&mut self, frame: u64, mask: Option<&[bool]>) -> Result<()> {
        if self.plan.version >= 7 {
            return self.evaluate_modulated_parameters_masked(frame, mask);
        }
        for (index, node) in self.nodes.iter_mut().enumerate() {
            if mask.is_some_and(|m| !m[index]) {
                continue;
            }
            // A fixed node's parameters equal its base parameters on every
            // frame, so evaluating them again would repeat the same work.
            if self.fixed_parameters[index] && self.parameters_settled[index] {
                continue;
            }
            if frame < self.parameters_valid_until[index] {
                continue;
            }
            // Only automated parameters differ from the base values, so they
            // are the only ones written.
            for (name, lane) in &node.automations {
                let value = lane.lane.value_at(frame, &self.tempo)?;
                if !value.is_finite() {
                    return Err(RenderError::Nonfinite(format!(
                        "automation {} on {} produced a nonfinite value",
                        lane.id, node.id
                    )));
                }
                match node.current_params.get_mut(name) {
                    Some(current) => *current = value,
                    None => {
                        node.current_params.insert(name.clone(), value);
                    }
                }
            }
            node.validate_current_parameters(self.rate)?;
            if let Some(instrument) = &mut node.instrument {
                instrument.update_controls(&node.current_params)?;
            }
            if let Some(kit) = &mut node.kit_instrument {
                kit.update_controls(&node.current_params)?;
            }
            if let Some(effect) = &mut node.effect {
                effect.update_controls(&node.current_params)?;
            }
            self.parameters_settled[index] = true;
            self.parameters_valid_until[index] =
                if self.incoming_modulations[index].is_empty() && node.control.is_none() {
                    node.automations
                        .values()
                        .map(|lane| lane.lane.stable_until(frame, self.tempo.score_end_frame))
                        .min()
                        .unwrap_or(u64::MAX)
                } else {
                    0
                };
        }
        Ok(())
    }

    /// V7 controls have only control parents. Evaluate their DAG before audio,
    /// then apply audio targets before the existing note-off/note-on sequence.
    fn evaluate_modulated_parameters_masked(
        &mut self,
        frame: u64,
        mask: Option<&[bool]>,
    ) -> Result<()> {
        for (index, node) in self.nodes.iter_mut().enumerate() {
            if mask.is_some_and(|m| !m[index]) {
                continue;
            }
            if (self.fixed_parameters[index] && self.parameters_settled[index])
                || frame < self.parameters_valid_until[index]
            {
                continue;
            }
            for (name, value) in &node.base_params {
                *node
                    .current_params
                    .get_mut(name)
                    .expect("prepared base parameter exists") = *value;
            }
            for (name, lane) in &node.automations {
                let value = lane.lane.value_at(frame, &self.tempo)?;
                if !value.is_finite() {
                    return Err(RenderError::Nonfinite(
                        "control automation is nonfinite".into(),
                    ));
                }
                *node.current_params.get_mut(name).ok_or_else(|| {
                    RenderError::RenderState("automation parameter missing".into())
                })? = value;
            }
        }
        for order_index in 0..self.control_order.len() {
            let index = self.control_order[order_index];
            if mask.is_some_and(|m| !m[index]) {
                continue;
            }
            self.apply_modulations(index)?;
            let node = &mut self.nodes[index];
            node.validate_modulated_parameters(self.rate)?;
            node.control_value = match node.control.as_ref() {
                Some(ControlRuntime::Lfo(lfo)) => lfo.value_at(frame)?,
                Some(ControlRuntime::Constant) => node.current_param("value"),
                None => return Err(RenderError::RenderState("control state missing".into())),
            };
            if !node.control_value.is_finite() {
                return Err(RenderError::Nonfinite("control output is nonfinite".into()));
            }
        }
        for index in 0..self.nodes.len() {
            if mask.is_some_and(|m| !m[index]) {
                continue;
            }
            if self.nodes[index].control.is_some()
                || (self.fixed_parameters[index] && self.parameters_settled[index])
                || frame < self.parameters_valid_until[index]
            {
                continue;
            }
            self.parameters_settled[index] = true;
            self.apply_modulations(index)?;
            let node = &mut self.nodes[index];
            node.validate_modulated_parameters(self.rate)?;
            if let Some(instrument) = &mut node.instrument {
                instrument
                    .update_controls(&node.current_params)
                    .map_err(|_| {
                        crate::plan::err(
                            "E_RANGE",
                            "modulations.target",
                            "instrument control is outside its declared range",
                        )
                    })?;
            }
            if let Some(kit) = &mut node.kit_instrument {
                kit.update_controls(&node.current_params).map_err(|_| {
                    crate::plan::err(
                        "E_RANGE",
                        "modulations.target",
                        "kit control is outside its declared range",
                    )
                })?;
            }
            if let Some(effect) = &mut node.effect {
                effect.update_controls(&node.current_params).map_err(|_| {
                    crate::plan::err(
                        "E_RANGE",
                        "modulations.target",
                        "effect control is outside its declared range",
                    )
                })?;
            }
            self.parameters_valid_until[index] = if self.incoming_modulations[index].is_empty() {
                self.nodes[index]
                    .automations
                    .values()
                    .map(|lane| lane.lane.stable_until(frame, self.tempo.score_end_frame))
                    .min()
                    .unwrap_or(u64::MAX)
            } else {
                0
            };
        }
        Ok(())
    }

    fn apply_modulations(&mut self, node: usize) -> Result<()> {
        for &index in &self.incoming_modulations[node] {
            apply_modulation_to_parameter(&mut self.nodes, &self.modulations[index])?;
        }
        Ok(())
    }

    /// Evaluate all v7 control nodes (`control_order`) once at `frame` and
    /// write their outputs into `out` (aligned with `self.control_order`).
    fn evaluate_control_nodes_at(&mut self, frame: u64, out: &mut [f64]) -> Result<()> {
        for pos in 0..self.control_order.len() {
            let index = self.control_order[pos];
            {
                let node = &mut self.nodes[index];
                for (name, value) in &node.base_params {
                    *node
                        .current_params
                        .get_mut(name)
                        .expect("prepared base parameter exists") = *value;
                }
                for (name, lane) in &node.automations {
                    let value = lane.lane.value_at(frame, &self.tempo)?;
                    if !value.is_finite() {
                        return Err(RenderError::Nonfinite(
                            "control automation is nonfinite".into(),
                        ));
                    }
                    *node.current_params.get_mut(name).ok_or_else(|| {
                        RenderError::RenderState("automation parameter missing".into())
                    })? = value;
                }
            }
            self.apply_modulations(index)?;
            let node = &mut self.nodes[index];
            node.validate_modulated_parameters(self.rate)?;
            node.control_value = match node.control.as_ref() {
                Some(ControlRuntime::Lfo(lfo)) => lfo.value_at(frame)?,
                Some(ControlRuntime::Constant) => node.current_param("value"),
                None => return Err(RenderError::RenderState("control state missing".into())),
            };
            if !node.control_value.is_finite() {
                return Err(RenderError::Nonfinite("control output is nonfinite".into()));
            }
            out[pos] = node.control_value;
        }
        Ok(())
    }

    /// Evaluate parameters for a single non-control audio node at `frame`,
    /// reading pre-evaluated v7 control outputs from `control_values`.
    fn evaluate_audio_node_parameters(
        &mut self,
        index: usize,
        frame: u64,
        control_slots: &[Option<usize>],
        control_values: &[f64],
    ) -> Result<()> {
        if (self.fixed_parameters[index] && self.parameters_settled[index])
            || frame < self.parameters_valid_until[index]
        {
            return Ok(());
        }
        if self.plan.version >= 7 {
            {
                let node = &mut self.nodes[index];
                for (name, value) in &node.base_params {
                    *node
                        .current_params
                        .get_mut(name)
                        .expect("prepared base parameter exists") = *value;
                }
                for (name, lane) in &node.automations {
                    let value = lane.lane.value_at(frame, &self.tempo)?;
                    if !value.is_finite() {
                        return Err(RenderError::Nonfinite(
                            "control automation is nonfinite".into(),
                        ));
                    }
                    *node.current_params.get_mut(name).ok_or_else(|| {
                        RenderError::RenderState("automation parameter missing".into())
                    })? = value;
                }
            }
            self.parameters_settled[index] = true;
            for &edge_index in &self.incoming_modulations[index] {
                let edge = &self.modulations[edge_index];
                let slot = control_slots[edge.from].ok_or_else(|| {
                    RenderError::RenderState("modulation source is not a control node".into())
                })?;
                let product = edge.amount * control_values[slot];
                if !product.is_finite() {
                    return Err(RenderError::Nonfinite(format!(
                        "modulation {} product is nonfinite",
                        edge.id
                    )));
                }
                let target = self.nodes[edge.to]
                    .current_params
                    .get_mut(&edge.parameter)
                    .ok_or_else(|| {
                        RenderError::RenderState("modulation parameter missing".into())
                    })?;
                let sum = *target + product;
                if !sum.is_finite() {
                    return Err(RenderError::Nonfinite(format!(
                        "modulation {} sum is nonfinite",
                        edge.id
                    )));
                }
                *target = sum;
            }
            let node = &mut self.nodes[index];
            node.validate_modulated_parameters(self.rate)?;
            if let Some(instrument) = &mut node.instrument {
                instrument
                    .update_controls(&node.current_params)
                    .map_err(|_| {
                        crate::plan::err(
                            "E_RANGE",
                            "modulations.target",
                            "instrument control is outside its declared range",
                        )
                    })?;
            }
            if let Some(kit) = &mut node.kit_instrument {
                kit.update_controls(&node.current_params).map_err(|_| {
                    crate::plan::err(
                        "E_RANGE",
                        "modulations.target",
                        "kit control is outside its declared range",
                    )
                })?;
            }
            if let Some(effect) = &mut node.effect {
                effect.update_controls(&node.current_params).map_err(|_| {
                    crate::plan::err(
                        "E_RANGE",
                        "modulations.target",
                        "effect control is outside its declared range",
                    )
                })?;
            }
            self.parameters_valid_until[index] = if self.incoming_modulations[index].is_empty() {
                self.nodes[index]
                    .automations
                    .values()
                    .map(|lane| lane.lane.stable_until(frame, self.tempo.score_end_frame))
                    .min()
                    .unwrap_or(u64::MAX)
            } else {
                0
            };
        } else {
            let node = &mut self.nodes[index];
            for (name, lane) in &node.automations {
                let value = lane.lane.value_at(frame, &self.tempo)?;
                if !value.is_finite() {
                    return Err(RenderError::Nonfinite(format!(
                        "automation {} on {} produced a nonfinite value",
                        lane.id, node.id
                    )));
                }
                match node.current_params.get_mut(name) {
                    Some(current) => *current = value,
                    None => {
                        node.current_params.insert(name.clone(), value);
                    }
                }
            }
            node.validate_current_parameters(self.rate)?;
            if let Some(instrument) = &mut node.instrument {
                instrument.update_controls(&node.current_params)?;
            }
            if let Some(kit) = &mut node.kit_instrument {
                kit.update_controls(&node.current_params)?;
            }
            if let Some(effect) = &mut node.effect {
                effect.update_controls(&node.current_params)?;
            }
            self.parameters_settled[index] = true;
            self.parameters_valid_until[index] =
                if self.incoming_modulations[index].is_empty() && node.control.is_none() {
                    node.automations
                        .values()
                        .map(|lane| lane.lane.stable_until(frame, self.tempo.score_end_frame))
                        .min()
                        .unwrap_or(u64::MAX)
                } else {
                    0
                };
        }
        Ok(())
    }

    /// Start an event at `frame`. A joined note continues its voice, unless
    /// it is `carried` into a render range, where the note it joins never
    /// started: then it starts its own voice for the rest of the line.
    fn start_event(&mut self, event_index: usize, frame: u64, carried: bool) -> Result<()> {
        let event = self
            .events
            .get(event_index)
            .ok_or_else(|| RenderError::RenderState("on-event index is invalid".into()))?
            .clone();
        let node = self
            .nodes
            .get_mut(event.node)
            .ok_or_else(|| RenderError::RenderState("event node index is invalid".into()))?;
        // A note a preview restarts midway continues its curves from where
        // the full render would be, not from their start. Values a voice
        // captures at its note-on are still read at the note's own onset.
        let shift = if carried {
            frame.saturating_sub(event.on_frame)
        } else {
            0
        };
        let (
            pitch_hz,
            velocity,
            pitch_expression,
            gain_expression,
            timbre_expression,
            pressure_expression,
        ) = match event.data {
            EventData::Hit { key, velocity } => {
                if let Some(kit) = &mut node.kit_instrument {
                    return kit.hit(frame, &key, velocity, &event.address);
                }
                let kit = node
                    .kit
                    .as_mut()
                    .ok_or_else(|| RenderError::RenderState("hit target lacks kit state".into()))?;
                return kit
                    .onset(frame, &key, velocity, &event.address)
                    .map_err(RenderError::Plan);
            }
            EventData::Note {
                pitch_hz,
                velocity,
                release_velocity: _,
                pitch_expression,
                gain_expression,
                timbre_expression,
                pressure_expression,
            } => (
                pitch_hz,
                velocity,
                pitch_expression,
                gain_expression,
                timbre_expression,
                pressure_expression,
            ),
        };
        if let Some(instrument) = &mut node.instrument {
            if let Some(join) = event.join.as_ref().filter(|_| !carried) {
                return instrument.note_join(
                    &join.from,
                    event.address.clone(),
                    pitch_hz,
                    velocity,
                    frame,
                    (join.slur, join.slide_seconds),
                    pitch_expression,
                    gain_expression,
                    timbre_expression,
                    pressure_expression,
                );
            }
            // A bowed section reads the line its voice plays: the notes from
            // this one to the end of its connected line, or the note alone.
            let line = instrument
                .plays_lines()
                .then(|| match &self.lines[event_index] {
                    Some((line, 0)) => Arc::clone(line),
                    Some((line, place)) => Arc::new(crate::bow::Line {
                        notes: line.notes[*place..].to_vec(),
                        address: event.address.clone(),
                    }),
                    None => Arc::new(crate::bow::Line {
                        notes: vec![crate::bow::LineNote {
                            on_frame: event.on_frame,
                            off_frame: event.off_frame.unwrap_or(u64::MAX),
                            pitch_hz,
                            slur: false,
                            slide_seconds: 0.0,
                        }],
                        address: event.address.clone(),
                    }),
                });
            return instrument
                .note_on_with_expressions(
                    event.address.clone(),
                    pitch_hz,
                    velocity,
                    frame,
                    pitch_expression,
                    gain_expression,
                    timbre_expression,
                    pressure_expression,
                    line,
                    shift,
                )
                .map_err(|error| match error {
                    RenderError::VoiceLimit { address, .. } => RenderError::VoiceLimit {
                        node: node.id.clone(),
                        address,
                    },
                    other => other,
                });
        }
        let attack = node.current_param("attack");
        let capacity = match node.processor {
            RuntimeProcessor::Core(Processor::Sine { voices }) => voices as usize,
            _ => {
                return Err(RenderError::RenderState(
                    "native note event targets a non-sine processor".into(),
                ))
            }
        };
        if node.voices.len() >= capacity {
            return Err(RenderError::VoiceLimit {
                node: node.id.clone(),
                address: event.address,
            });
        }
        let voice = Voice {
            address: event.address,
            pitch_hz,
            pitch_expression: pitch_expression.map(|expression| expression.shifted(shift)),
            gain_expression: gain_expression.map(|expression| expression.shifted(shift)),
            velocity,
            on_frame: frame,
            attack,
            // Release is an event-rate parameter sampled at note-off. It is
            // deliberately left unset until `release_event` captures it.
            release: 0.0,
            phase: 0.0,
            released: false,
            release_frame: frame,
            release_amplitude: 0.0,
        };
        let insertion = node
            .voices
            .binary_search_by(|existing| existing.address.as_bytes().cmp(voice.address.as_bytes()))
            .unwrap_or_else(|position| position);
        node.voices.insert(insertion, voice);
        Ok(())
    }

    fn release_event(&mut self, event_index: usize, frame: u64) -> Result<()> {
        let event = self
            .events
            .get(event_index)
            .ok_or_else(|| RenderError::RenderState("off-event index is invalid".into()))?
            .clone();
        let node = self
            .nodes
            .get_mut(event.node)
            .ok_or_else(|| RenderError::RenderState("event node index is invalid".into()))?;
        let EventData::Note {
            release_velocity, ..
        } = event.data
        else {
            return Err(RenderError::RenderState(
                "hit cannot receive note-off".into(),
            ));
        };
        if let Some(instrument) = &mut node.instrument {
            return instrument.note_off_with_velocity(&event.address, frame, release_velocity);
        }
        let position = node
            .voices
            .binary_search_by(|voice| voice.address.as_bytes().cmp(event.address.as_bytes()))
            .map_err(|_| {
                RenderError::RenderState(format!(
                    "note-off for {} has no allocated voice",
                    event.address
                ))
            })?;
        // Attack is sampled at note-on; release is sampled at note-off. This
        // matters when automation changes the release parameter while a note
        // is held.
        let release = node.current_param("release");
        if node.voices[position].released {
            return Err(RenderError::RenderState(format!(
                "note-off for {} was delivered twice",
                event.address
            )));
        }
        let attack_amplitude = node.voices[position].attack_amplitude(frame, self.rate);
        if release <= 0.0 {
            node.voices.remove(position);
        } else {
            let voice = &mut node.voices[position];
            voice.release = release;
            voice.release_frame = frame;
            voice.release_amplitude = attack_amplitude;
            voice.released = true;
        }
        Ok(())
    }

    /// The frame an instrument at `node_index` may render ahead to from
    /// `frame`: the first where something that reaches it may change.
    ///
    /// An instrument whose parameters cannot change renders ahead until its
    /// next event. A node with no modulation or control also renders ahead
    /// while its automations hold still, to the first frame where one may
    /// change. Blocks also end on multiples of [`BLOCK_GRID`], so that
    /// instruments that start together need their next blocks together and
    /// those can be rendered side by side.
    fn block_horizon(&self, node_index: usize, frame: u64) -> u64 {
        if self.incoming_modulations[node_index].is_empty()
            && self.nodes[node_index].control.is_none()
        {
            let frames = &self.event_frames[node_index];
            let mut horizon = frames
                .get(frames.partition_point(|&event| event <= frame))
                .copied()
                .unwrap_or(self.plan.output.total_frames)
                .min(self.plan.output.total_frames);
            for lane in self.nodes[node_index].automations.values() {
                if horizon <= frame + 1 {
                    break;
                }
                horizon = horizon.min(lane.lane.stable_until(frame, self.tempo.score_end_frame));
            }
            if let Some(next) = self.checkpoint_rule.next_after(frame) {
                horizon = horizon.min(next);
            }
            horizon = horizon.min((frame / BLOCK_GRID + 1) * BLOCK_GRID);
            horizon.max(frame + 1)
        } else {
            frame + 1
        }
    }

    /// Render, on several threads, the blocks that instruments need at
    /// `frame`, so that each node's own step finds its block done. Only
    /// instruments that nothing modulates are rendered this way; they read
    /// nothing but their own state, which an event at `frame` has already
    /// reached.
    fn prefill_instruments(&mut self, frame: u64) -> Result<()> {
        let mut work = Vec::new();
        for &node_index in &self.topo_order {
            let node = &self.nodes[node_index];
            let Some(runtime) = &node.instrument else {
                continue;
            };
            if node.effect.is_some()
                || node.matrix.is_some()
                || !self.incoming_modulations[node_index].is_empty()
                || node.control.is_some()
                || !runtime.needs_refill(frame)
            {
                continue;
            }
            work.push((node_index, self.block_horizon(node_index, frame)));
        }
        self.run_prefill_batch(frame, work)
    }

    fn prefill_instruments_skipping(&mut self, frame: u64, skip: &[bool]) -> Result<()> {
        let mut work = Vec::new();
        for &node_index in &self.topo_order {
            if skip.get(node_index).copied().unwrap_or(false) {
                continue;
            }
            let node = &self.nodes[node_index];
            let Some(runtime) = &node.instrument else {
                continue;
            };
            if node.effect.is_some()
                || node.matrix.is_some()
                || !self.incoming_modulations[node_index].is_empty()
                || node.control.is_some()
                || !runtime.needs_refill(frame)
            {
                continue;
            }
            work.push((node_index, self.block_horizon(node_index, frame)));
        }
        self.run_prefill_batch(frame, work)
    }

    fn prefill_instruments_for(
        &mut self,
        frame: u64,
        nodes: &[usize],
        skip: &[usize],
    ) -> Result<()> {
        let mut work = Vec::new();
        for &node_index in nodes {
            if skip.contains(&node_index) {
                continue;
            }
            let node = &self.nodes[node_index];
            let Some(runtime) = &node.instrument else {
                continue;
            };
            if node.effect.is_some()
                || node.matrix.is_some()
                || !self.incoming_modulations[node_index].is_empty()
                || node.control.is_some()
                || !runtime.needs_refill(frame)
            {
                continue;
            }
            work.push((node_index, self.block_horizon(node_index, frame)));
        }
        self.run_prefill_batch(frame, work)
    }

    fn run_prefill_batch(&mut self, frame: u64, work: Vec<(usize, u64)>) -> Result<()> {
        if work.len() < 2 {
            return Ok(());
        }
        // Handing blocks to other threads costs tens of microseconds of
        // waking and waiting. It pays only when the blocks besides the
        // costliest take longer than that, by the times the instruments last
        // took; with none known yet the nodes render them one by one, which
        // also tells their cost.
        let mut hints: Vec<u64> = work
            .iter()
            .map(|&(node_index, _)| {
                self.nodes[node_index]
                    .instrument
                    .as_ref()
                    .map_or(0, InstrumentRuntime::cost_hint)
            })
            .collect();
        hints.sort_unstable();
        hints.pop();
        if hints.iter().sum::<u64>() < parallel_batch_min_nanos() {
            return Ok(());
        }
        self.parallel_batches += 1;
        // Share the instruments out in at most `threads` jobs, the costliest
        // first, each to the job with the least so far. One job is the
        // caller's own.
        let threads = self.threads;
        type Entry = (usize, u64, InstrumentRuntime);
        let mut runtimes: Vec<Entry> = work
            .into_iter()
            .map(|(node_index, horizon)| {
                let runtime = self.nodes[node_index]
                    .instrument
                    .take()
                    .expect("checked above");
                (node_index, horizon, runtime)
            })
            .collect();
        runtimes.sort_by_key(|(_, _, runtime)| std::cmp::Reverse(runtime.cost_hint()));
        // Keep total concurrency strictly within `threads` (no nested
        // over-subscription): reserve multi-thread budgets for any dominant
        // heavy multi-voice instrument, and pack the rest into the remaining
        // threads.
        let total_cost: u64 = runtimes
            .iter()
            .map(|(_, _, runtime)| runtime.cost_hint().max(1))
            .sum();
        let target_per_thread = (total_cost / threads as u64).max(1);
        let total_entries = runtimes.len();
        let mut shares: Vec<(usize, Vec<Entry>)> = Vec::new();
        let mut rest: Vec<Entry> = Vec::new();
        let mut remaining_threads = threads;
        for (idx, entry) in runtimes.into_iter().enumerate() {
            let remaining_after = total_entries - idx - 1;
            let frames = entry.1.saturating_sub(frame).clamp(1, BLOCK_GRID) as usize;
            let cost = entry.2.cost_hint().max(1);
            let max_for_this = remaining_threads
                .saturating_sub(usize::from(remaining_after > 0 || !rest.is_empty()));
            if max_for_this >= 2
                && cost > target_per_thread
                && entry.2.can_parallelize_voices(frames)
            {
                let desired = ((cost + target_per_thread / 2) / target_per_thread) as usize;
                let assigned = desired
                    .clamp(2, entry.2.active_voice_count())
                    .min(max_for_this);
                remaining_threads -= assigned;
                shares.push((assigned, vec![entry]));
            } else {
                rest.push(entry);
            }
        }
        if !rest.is_empty() {
            let rest_jobs = remaining_threads.max(1).min(rest.len());
            let mut packed: Vec<(u64, usize, Vec<Entry>)> =
                (0..rest_jobs).map(|_| (0, 1, Vec::new())).collect();
            for entry in rest {
                let cost = entry.2.cost_hint().max(1);
                let share = packed
                    .iter_mut()
                    .min_by_key(|(total, _, _)| *total)
                    .expect("at least one job");
                share.0 += cost;
                share.2.push(entry);
            }
            // Donate any unused thread budget to shares that can parallelize voices.
            let mut extra = remaining_threads.saturating_sub(rest_jobs);
            while extra > 0 {
                let best = packed
                    .iter_mut()
                    .filter(|(_, share_threads, entries)| {
                        entries.iter().any(|(_, horizon, rt)| {
                            let frames =
                                horizon.saturating_sub(frame).clamp(1, BLOCK_GRID) as usize;
                            rt.can_parallelize_voices(frames)
                                && rt.active_voice_count() > *share_threads
                        })
                    })
                    .max_by_key(|(cost, share_threads, _)| *cost / (*share_threads as u64));
                let Some(share) = best else {
                    break;
                };
                share.1 += 1;
                extra -= 1;
            }
            for (_, share_threads, entries) in packed {
                shares.push((share_threads, entries));
            }
        }
        let batch_width: usize = shares.iter().map(|(share_threads, _)| *share_threads).sum();
        self.widest_batch = self.widest_batch.max(batch_width);
        type Done = Vec<(usize, InstrumentRuntime, bool)>;
        let jobs: Vec<Box<dyn FnOnce() -> Done + Send>> = shares
            .into_iter()
            .map(|(share_threads, share)| {
                Box::new(move || {
                    share
                        .into_iter()
                        .map(|(node_index, horizon, mut runtime)| {
                            // A panic is caught so that the runtime goes
                            // back to its node.
                            let panicked =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    runtime.prefill_with_threads(frame, horizon, share_threads);
                                    let _ = runtime.take_parallel_stats();
                                }))
                                .is_err();
                            (node_index, runtime, panicked)
                        })
                        .collect()
                }) as Box<dyn FnOnce() -> Done + Send>
            })
            .collect();
        let mut failed = false;
        for done in pool::map(jobs) {
            let Some(done) = done else {
                // Unreachable while the jobs catch their own panics.
                failed = true;
                continue;
            };
            for (node_index, runtime, panicked) in done {
                self.nodes[node_index].instrument = Some(runtime);
                failed |= panicked;
            }
        }
        if failed {
            return Err(RenderError::RenderState(
                "a render thread failed while rendering an instrument block".into(),
            ));
        }
        Ok(())
    }

    fn process_node(&mut self, node_index: usize, frame: u64) -> Result<()> {
        if self.nodes[node_index].effect.is_some() {
            let mut input = [0.0; 2];
            for &connection_index in &self.incoming[node_index] {
                let connection = &self.connections[connection_index];
                let source = self.nodes[connection.from].port_output(connection.from_piece);
                for (channel, sample) in source.iter().enumerate().take(2) {
                    input[channel] += sample;
                }
            }
            if input.iter().any(|sample| !sample.is_finite()) {
                return Err(RenderError::Nonfinite(format!(
                    "effect node {} input sum is nonfinite",
                    self.nodes[node_index].id
                )));
            }
            let node = &mut self.nodes[node_index];
            let output = node
                .effect
                .as_mut()
                .expect("checked above")
                .process(frame, input)?;
            let channels = node.output.len();
            node.output.copy_from_slice(&output[..channels]);
            return Ok(());
        }
        if let Some(matrix) = self.nodes[node_index].matrix {
            let connection = &self.connections[self.incoming[node_index][0]];
            let mut input = [0.0; 2];
            input[..matrix.inputs].copy_from_slice(
                &self.nodes[connection.from].port_output(connection.from_piece)[..matrix.inputs],
            );
            let mut output = [0.0; 2];
            for (output_channel, sample) in output.iter_mut().enumerate().take(matrix.outputs) {
                let mut sum = 0.0;
                for (input_channel, input) in input.iter().copied().enumerate().take(matrix.inputs)
                {
                    let product = matrix.coefficients[output_channel][input_channel] * input;
                    if !product.is_finite() {
                        return Err(RenderError::Nonfinite(format!(
                            "matrix node {} produced a nonfinite product",
                            self.nodes[node_index].id
                        )));
                    }
                    sum += product;
                    if !sum.is_finite() {
                        return Err(RenderError::Nonfinite(format!(
                            "matrix node {} produced a nonfinite sum",
                            self.nodes[node_index].id
                        )));
                    }
                }
                *sample = sum;
            }
            self.nodes[node_index]
                .output
                .copy_from_slice(&output[..matrix.outputs]);
            return Ok(());
        }
        // Instruments render first: their processor carries strings, and
        // cloning it every frame allocated. Compute `block_horizon` only for
        // instruments/kits that actually consume it.
        if matches!(
            self.nodes[node_index].processor,
            RuntimeProcessor::Core(Processor::Instrument { .. } | Processor::KitInstrument { .. })
        ) {
            let horizon = self.block_horizon(node_index, frame);
            let voice_threads = if self.threads > 1
                && self.incoming_modulations[node_index].is_empty()
                && self.nodes[node_index].control.is_none()
            {
                self.threads
            } else {
                1
            };
            let mut voice_stats = (0u64, 0usize);
            let node = &mut self.nodes[node_index];
            let pair = match node.processor {
                RuntimeProcessor::Core(Processor::Instrument { .. }) => {
                    let instrument = node.instrument.as_mut().ok_or_else(|| {
                        RenderError::RenderState(format!(
                            "instrument node {} has no runtime state",
                            node.id
                        ))
                    })?;
                    let rendered =
                        instrument.render_until_with_threads(frame, horizon, voice_threads)?;
                    let pair = [rendered[0], rendered.get(1).copied().unwrap_or(0.0)];
                    voice_stats = instrument.take_parallel_stats();
                    pair
                }
                RuntimeProcessor::Core(Processor::KitInstrument { .. }) => {
                    let rendered = node
                        .kit_instrument
                        .as_mut()
                        .ok_or_else(|| {
                            RenderError::RenderState(format!(
                                "kit node {} has no runtime state",
                                node.id
                            ))
                        })?
                        .render_until(frame, horizon)?;
                    [rendered[0], rendered.get(1).copied().unwrap_or(0.0)]
                }
                _ => unreachable!(),
            };
            let channels = node.output.len();
            node.output.copy_from_slice(&pair[..channels]);
            self.parallel_batches += voice_stats.0;
            self.widest_batch = self.widest_batch.max(voice_stats.1);
            return Ok(());
        }
        #[derive(Clone, Copy)]
        enum StepProcessor {
            Sine,
            OnePole(u8),
            Gain(u8),
            Fader(u8),
            Eq(u8),
            Compressor(u8),
            Reverb(u8),
            Limiter(u8),
            Convolve(u8),
            Pan,
            Sum(u8),
            Noise(u8),
        }
        let step = match &self.nodes[node_index].processor {
            RuntimeProcessor::Control => {
                return Err(RenderError::RenderState(
                    "control entered audio evaluation".into(),
                ))
            }
            RuntimeProcessor::Audio => {
                let node = &mut self.nodes[node_index];
                let output = node
                    .audio
                    .as_ref()
                    .ok_or_else(|| RenderError::RenderState("audio state missing".into()))?
                    .render_frame(frame)?;
                let channels = node.output.len();
                node.output.copy_from_slice(&output[..channels]);
                return Ok(());
            }
            RuntimeProcessor::Kit => {
                let node = &mut self.nodes[node_index];
                let level = node.current_param("level");
                let output = node
                    .kit
                    .as_mut()
                    .ok_or_else(|| RenderError::RenderState("kit state missing".into()))?
                    .render_frame(frame, level)?;
                let channels = node.output.len();
                node.output.copy_from_slice(&output[..channels]);
                return Ok(());
            }
            RuntimeProcessor::Convolve { channels } => StepProcessor::Convolve(*channels),
            RuntimeProcessor::Core(Processor::Sine { .. }) => StepProcessor::Sine,
            RuntimeProcessor::Core(Processor::OnePole { channels }) => {
                StepProcessor::OnePole(*channels)
            }
            RuntimeProcessor::Core(Processor::Gain { channels }) => StepProcessor::Gain(*channels),
            RuntimeProcessor::Core(Processor::Fader { channels }) => {
                StepProcessor::Fader(*channels)
            }
            RuntimeProcessor::Core(Processor::Eq { channels, .. }) => StepProcessor::Eq(*channels),
            RuntimeProcessor::Core(Processor::Compressor { channels, .. }) => {
                StepProcessor::Compressor(*channels)
            }
            RuntimeProcessor::Core(Processor::Reverb { channels, .. }) => {
                StepProcessor::Reverb(*channels)
            }
            RuntimeProcessor::Core(Processor::Limiter { channels, .. }) => {
                StepProcessor::Limiter(*channels)
            }
            RuntimeProcessor::Core(Processor::Pan) => StepProcessor::Pan,
            RuntimeProcessor::Core(Processor::Sum { channels }) => StepProcessor::Sum(*channels),
            RuntimeProcessor::Core(Processor::Noise { channels, .. }) => {
                StepProcessor::Noise(*channels)
            }
            RuntimeProcessor::Core(Processor::Matrix { .. }) => {
                unreachable!("matrix uses its prepared runtime")
            }
            RuntimeProcessor::Core(Processor::Delay { .. }) => {
                unreachable!("delay uses the frame scheduler")
            }
            RuntimeProcessor::Core(
                Processor::Instrument { .. } | Processor::KitInstrument { .. },
            ) => unreachable!("instruments render before the processor dispatch"),
            RuntimeProcessor::Core(Processor::Effect { .. }) => {
                unreachable!("effects process before the processor dispatch")
            }
        };
        let incoming = &self.incoming[node_index];
        match step {
            StepProcessor::Sine => {
                let level = self.nodes[node_index].current_param("level");
                let output = self.nodes[node_index].sine_sample(frame, self.rate, level)?;
                self.nodes[node_index].output[0] = output;
            }
            StepProcessor::OnePole(channels) => {
                let cutoff = self.nodes[node_index].current_param("cutoff");
                let mut input = [0.0; 2];
                for &connection_index in incoming {
                    let connection = &self.connections[connection_index];
                    let source = self.nodes[connection.from].port_output(connection.from_piece);
                    for (channel, sample) in
                        input.iter_mut().enumerate().take(usize::from(channels))
                    {
                        *sample += source[channel];
                    }
                }
                let node = &mut self.nodes[node_index];
                for (channel, input) in input
                    .iter()
                    .copied()
                    .enumerate()
                    .take(usize::from(channels))
                {
                    let output = one_pole_step(
                        input,
                        &mut node.onepole_previous[channel],
                        cutoff,
                        self.rate,
                    )?;
                    node.output[channel] = output;
                }
            }
            StepProcessor::Gain(channels) => {
                let gain = self.nodes[node_index].current_param("gain");
                let mut output = [0.0; 2];
                let connection = &self.connections[incoming[0]];
                let source = self.nodes[connection.from].port_output(connection.from_piece);
                for (channel, sample) in output.iter_mut().enumerate().take(usize::from(channels)) {
                    // Plan validation guarantees exactly one audio input.
                    *sample = gain * source[channel];
                    if !sample.is_finite() {
                        return Err(RenderError::Nonfinite(format!(
                            "gain node {} produced a nonfinite value",
                            self.nodes[node_index].id
                        )));
                    }
                }
                self.nodes[node_index]
                    .output
                    .copy_from_slice(&output[..usize::from(channels)]);
            }
            StepProcessor::Fader(channels) => {
                let level = self.nodes[node_index].current_param("level");
                let factor = 10.0_f64.powf(level / 20.0);
                if !factor.is_finite() {
                    return Err(RenderError::Nonfinite(format!(
                        "fader node {} produced a nonfinite factor",
                        self.nodes[node_index].id
                    )));
                }
                let mut output = [0.0; 2];
                let connection = &self.connections[incoming[0]];
                let source = self.nodes[connection.from].port_output(connection.from_piece);
                for (channel, sample) in output.iter_mut().enumerate().take(usize::from(channels)) {
                    // Plan validation guarantees exactly one audio input.
                    *sample = factor * source[channel];
                    if !sample.is_finite() {
                        return Err(RenderError::Nonfinite(format!(
                            "fader node {} produced a nonfinite value",
                            self.nodes[node_index].id
                        )));
                    }
                }
                self.nodes[node_index]
                    .output
                    .copy_from_slice(&output[..usize::from(channels)]);
            }
            StepProcessor::Eq(channels)
            | StepProcessor::Compressor(channels)
            | StepProcessor::Reverb(channels)
            | StepProcessor::Limiter(channels)
            | StepProcessor::Convolve(channels) => {
                let channels = usize::from(channels);
                let main = incoming
                    .iter()
                    .map(|i| &self.connections[*i])
                    .find(|c| c.to_port == "in")
                    .ok_or_else(|| RenderError::RenderState("native main input missing".into()))?;
                let mut input = [0.0; 2];
                input[..channels].copy_from_slice(
                    &self.nodes[main.from].port_output(main.from_piece)[..channels],
                );
                let side = incoming
                    .iter()
                    .map(|i| &self.connections[*i])
                    .find(|c| c.to_port == "sidechain");
                let mut side_input = [0.0; 2];
                let side_channels = side.map(|c| {
                    let output = self.nodes[c.from].port_output(c.from_piece);
                    side_input[..output.len()].copy_from_slice(output);
                    output.len()
                });
                let node = &mut self.nodes[node_index];
                let output = match step {
                    StepProcessor::Eq(_) => {
                        let frequency = node.current_param("frequency");
                        let q = node.current_params.get("q").copied().unwrap_or(1.0);
                        let gain = node.current_params.get("gain").copied().unwrap_or(0.0);
                        node.eq
                            .as_mut()
                            .ok_or_else(|| RenderError::RenderState("EQ state missing".into()))?
                            .process(&input[..channels], frequency, q, gain)?
                    }
                    StepProcessor::Compressor(_) => {
                        let params = CompressorParams {
                            threshold: node.current_param("threshold"),
                            ratio: node.current_param("ratio"),
                            knee: node.current_param("knee"),
                            attack: node.current_param("attack"),
                            release: node.current_param("release"),
                            makeup: node.current_param("makeup"),
                        };
                        node.compressor
                            .as_mut()
                            .ok_or_else(|| {
                                RenderError::RenderState("compressor state missing".into())
                            })?
                            .process(
                                &input[..channels],
                                side_channels.map(|n| &side_input[..n]),
                                params,
                            )?
                    }
                    StepProcessor::Reverb(_) => {
                        let decay = node.current_param("decay");
                        let mix = node.current_param("mix");
                        node.reverb
                            .as_mut()
                            .ok_or_else(|| RenderError::RenderState("reverb state missing".into()))?
                            .process(&input[..channels], decay, mix)?
                    }
                    StepProcessor::Limiter(_) => {
                        let params = LimiterParams {
                            gain: node.current_param("gain"),
                            ceiling: node.current_param("ceiling"),
                            release: node.current_param("release"),
                        };
                        node.limiter
                            .as_mut()
                            .ok_or_else(|| {
                                RenderError::RenderState("limiter state missing".into())
                            })?
                            .process(&input[..channels], params)?
                    }
                    StepProcessor::Convolve(_) => {
                        let mix = node.current_param("mix");
                        let gain_db = node.current_param("gain");
                        let wet_gain = 10.0_f64.powf(gain_db / 20.0);
                        node.convolve
                            .as_mut()
                            .ok_or_else(|| {
                                RenderError::RenderState("convolve state missing".into())
                            })?
                            .process_frame(input, mix, wet_gain, true)?
                    }
                    _ => unreachable!(),
                };
                node.output.copy_from_slice(&output[..channels]);
            }
            StepProcessor::Pan => {
                let mut input = 0.0;
                for &connection_index in incoming {
                    let connection = &self.connections[connection_index];
                    input += self.nodes[connection.from].port_output(connection.from_piece)[0];
                }
                let pan = self.nodes[node_index].current_param("pan");
                let pair = pan_sample(input, pan)?;
                self.nodes[node_index].output[0] = pair[0];
                self.nodes[node_index].output[1] = pair[1];
            }
            StepProcessor::Sum(channels) => {
                for channel in 0..usize::from(channels) {
                    let mut sum = 0.0;
                    for &connection_index in incoming {
                        let connection = &self.connections[connection_index];
                        sum +=
                            self.nodes[connection.from].port_output(connection.from_piece)[channel];
                    }
                    if !sum.is_finite() {
                        return Err(RenderError::Nonfinite(format!(
                            "sum node {} produced a nonfinite value",
                            self.nodes[node_index].id
                        )));
                    }
                    self.nodes[node_index].output[channel] = sum;
                }
            }
            StepProcessor::Noise(channels) => {
                let node = &mut self.nodes[node_index];
                let noise = node
                    .noise
                    .as_ref()
                    .ok_or_else(|| RenderError::RenderState("noise state missing".into()))?;
                for (channel, output) in node.output[..usize::from(channels)].iter_mut().enumerate()
                {
                    *output = noise.sample(frame, channel as u32);
                }
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn bootstrap_reset_instruments(
    plan: &PlanView<'_>,
    nodes: &mut [NodeState],
    control_order: &[usize],
    modulations: &[ModulationRuntime],
    incoming_modulations: &[Vec<usize>],
    instrument_programs: &BTreeMap<String, Arc<CompiledInstrument>>,
    tempo: &TempoRuntime,
    rate: f64,
) -> Result<()> {
    let mut required_controls = vec![false; nodes.len()];
    let mut target_nodes = vec![false; nodes.len()];
    let mut target_bounds: BTreeMap<usize, BTreeMap<String, ResetTargetBounds>> = BTreeMap::new();
    for edge in modulations {
        if edge.rate != ParameterRate::Reset {
            continue;
        }
        required_controls[edge.from] = true;
        target_nodes[edge.to] = true;
        let target = plan
            .nodes
            .get(edge.to)
            .ok_or_else(|| RenderError::RenderState("reset target node missing".into()))?;
        let spec = plan
            .instrument_control_spec(target, &edge.parameter)
            .filter(|spec| spec.rate == ParameterRate::Reset)
            .ok_or_else(|| RenderError::RenderState("reset target control missing".into()))?;
        target_bounds
            .entry(edge.to)
            .or_default()
            .entry(edge.parameter.clone())
            .or_insert(ResetTargetBounds {
                parameter: edge.parameter.clone(),
                min: rational_f64(&spec.min, "reset control minimum")?,
                max: rational_f64(&spec.max, "reset control maximum")?,
                min_open: spec.min_open,
                max_open: spec.max_open,
            });
    }

    for &index in control_order.iter().rev() {
        if !required_controls[index] {
            continue;
        }
        for &edge_index in &incoming_modulations[index] {
            required_controls[modulations[edge_index].from] = true;
        }
    }

    for &index in control_order {
        if !required_controls[index] {
            continue;
        }
        nodes[index]
            .current_params
            .clone_from(&nodes[index].base_params);
        for (name, lane) in &nodes[index].automations {
            let value = lane.lane.value_at(0, tempo)?;
            if !value.is_finite() {
                return Err(RenderError::Nonfinite(
                    "control automation is nonfinite".into(),
                ));
            }
            *nodes[index]
                .current_params
                .get_mut(name)
                .ok_or_else(|| RenderError::RenderState("automation parameter missing".into()))? =
                value;
        }
        for &edge_index in &incoming_modulations[index] {
            apply_modulation_to_parameter(nodes, &modulations[edge_index])?;
        }
        nodes[index].validate_modulated_parameters(rate)?;
        nodes[index].control_value = match nodes[index].control.as_ref() {
            Some(ControlRuntime::Lfo(lfo)) => lfo.value_at(0)?,
            Some(ControlRuntime::Constant) => nodes[index].current_param("value"),
            None => return Err(RenderError::RenderState("control state missing".into())),
        };
        if !nodes[index].control_value.is_finite() {
            return Err(RenderError::Nonfinite("control output is nonfinite".into()));
        }
    }

    for (index, targeted) in target_nodes.into_iter().enumerate() {
        if !targeted {
            continue;
        }
        nodes[index]
            .current_params
            .clone_from(&nodes[index].base_params);
        for &edge_index in &incoming_modulations[index] {
            let edge = &modulations[edge_index];
            if edge.rate != ParameterRate::Reset {
                continue;
            }
            apply_modulation_to_parameter(nodes, edge)?;
        }
        if let Some(bounds_by_parameter) = target_bounds.get(&index) {
            for bounds in bounds_by_parameter.values() {
                let value = nodes[index].current_param(&bounds.parameter);
                let below = if bounds.min_open {
                    value <= bounds.min
                } else {
                    value < bounds.min
                };
                let above = if bounds.max_open {
                    value >= bounds.max
                } else {
                    value > bounds.max
                };
                if !value.is_finite() || below || above {
                    return Err(crate::plan::err(
                        "E_RANGE",
                        "modulations.target",
                        "instrument control is outside its declared range",
                    )
                    .into());
                }
            }
        }
        let program = match &nodes[index].processor {
            RuntimeProcessor::Core(Processor::Instrument { program, .. }) => program,
            _ => {
                return Err(RenderError::RenderState(
                    "reset modulation target is not an instrument".into(),
                ))
            }
        };
        let compiled = instrument_programs.get(program).cloned().ok_or_else(|| {
            RenderError::RenderState(format!(
                "instrument node {} refers to missing program {program}",
                nodes[index].id
            ))
        })?;
        nodes[index].initialize_instrument(Some(compiled), rate)?;
    }
    Ok(())
}

fn apply_modulation_to_parameter(nodes: &mut [NodeState], edge: &ModulationRuntime) -> Result<()> {
    let product = edge.amount * nodes[edge.from].control_value;
    if !product.is_finite() {
        return Err(RenderError::Nonfinite(format!(
            "modulation {} product is nonfinite",
            edge.id
        )));
    }
    let target = nodes[edge.to]
        .current_params
        .get_mut(&edge.parameter)
        .ok_or_else(|| RenderError::RenderState("modulation parameter missing".into()))?;
    let sum = *target + product;
    if !sum.is_finite() {
        return Err(RenderError::Nonfinite(format!(
            "modulation {} sum is nonfinite",
            edge.id
        )));
    }
    *target = sum;
    Ok(())
}

#[derive(Debug)]
enum PreparedTransport {
    Rate(PreparedAudioClip),
    Warp(crate::warp_clip::PreparedWarpClip),
    /// `warp_preserve` through `core.stretch.ola/1`: grains advance `step`
    /// source frames per output frame, so pitch follows the source rate.
    Preserve {
        warp: crate::warp_clip::PreparedWarpClip,
        hop: u64,
        step: f64,
    },
}
impl PreparedTransport {
    fn coordinate(&self, frame: u64) -> Option<(u64, f64)> {
        match self {
            Self::Rate(prepared) => prepared.coordinate(frame),
            Self::Warp(prepared) => prepared
                .coordinate(frame)
                .map(|(index, fraction)| (index as u64, fraction)),
            Self::Preserve { .. } => unreachable!("preserve transports render grains"),
        }
    }
    fn gain_at(&self, frame: u64) -> f64 {
        match self {
            Self::Rate(prepared) => prepared.gain_at(frame),
            Self::Warp(prepared) | Self::Preserve { warp: prepared, .. } => prepared.gain_at(frame),
        }
    }
}

/// Core linear interpolation of a sliced source at a possibly negative or
/// out-of-range coordinate, with zeros outside the slice.
fn interpolate_signed(slice: &OwnedAudioSlice, coordinate: f64, channel: usize) -> Result<f64> {
    if coordinate < -1. {
        return Ok(0.);
    }
    if coordinate < 0. {
        // z[-1] is zero, so only the right neighbour contributes.
        return Ok((coordinate + 1.) * slice.interpolate(0, 0., channel)?);
    }
    let index = coordinate.floor();
    Ok(slice.interpolate(index as u64, coordinate - index, channel)?)
}

/// Prepare one rate or warp transport against the plan's shared asset buffers.
fn prepare_transport(
    clip: crate::plan::ClipRef<'_>,
    buffers: &BTreeMap<String, Arc<KitSample>>,
    timing: Option<&TimingContext>,
    output: &crate::plan::OutputSettings,
) -> Result<AudioRuntime> {
    let timing = timing.ok_or_else(|| RenderError::RenderState("clip timing missing".into()))?;
    match clip {
        crate::plan::ClipRef::WarpRate(clip) => {
            let sample = buffers
                .get(&clip.asset)
                .ok_or_else(|| RenderError::RenderState("clip asset missing".into()))?;
            let warp = crate::warp_clip::prepare_clip(clip, timing, output, sample.frames())?;
            let prepared = if clip.stretch.is_some() {
                // prepare_clip admitted only the core OLA identity.
                PreparedTransport::Preserve {
                    warp,
                    hop: crate::warp_clip::ola_hop(output.sample_rate_hz),
                    step: f64::from(sample.rate_hz()) / f64::from(output.sample_rate_hz),
                }
            } else {
                PreparedTransport::Warp(warp)
            };
            let slice =
                sample.owned_slice(clip.source_start_frame, clip.source_end_frame, false)?;
            Ok(AudioRuntime { slice, prepared })
        }
        crate::plan::ClipRef::Audio(clip) => {
            let sample = buffers
                .get(&clip.asset)
                .ok_or_else(|| RenderError::RenderState("clip asset missing".into()))?;
            let prepared = PreparedTransport::Rate(prepare_clip(
                clip,
                timing,
                output,
                sample.rate_hz(),
                sample.frames(),
            )?);
            let slice =
                sample.owned_slice(clip.source_start_frame, clip.source_end_frame, clip.reverse)?;
            Ok(AudioRuntime { slice, prepared })
        }
    }
}

/// A standalone clip, or a clip set summing its members in list order.
#[derive(Debug)]
enum TransportRuntime {
    Single(AudioRuntime),
    Set { channels: u8, set: ClipSetRuntime },
}
impl TransportRuntime {
    fn channels(&self) -> usize {
        match self {
            Self::Single(audio) => usize::from(audio.slice.channels()),
            Self::Set { channels, .. } => usize::from(*channels),
        }
    }
    fn render_frame(&self, frame: u64) -> Result<[f64; 2]> {
        match self {
            Self::Single(audio) => audio.render_frame(frame),
            Self::Set { set, .. } => set.render_frame(frame),
        }
    }
}

/// Clip-set members indexed by the fixed output-frame buckets their active
/// intervals touch. Members outside their interval render exact zeros, so
/// skipping them leaves the list-order sum unchanged.
#[derive(Debug)]
struct ClipSetRuntime {
    members: Vec<AudioRuntime>,
    buckets: Vec<Vec<u32>>,
}
impl ClipSetRuntime {
    fn new(members: Vec<AudioRuntime>, total_frames: u64) -> Self {
        let size = crate::plan::CLIP_BUCKET_FRAMES;
        let mut buckets = vec![Vec::new(); usize::try_from(total_frames / size + 1).unwrap_or(0)];
        for (index, member) in members.iter().enumerate() {
            let (start, end) = member.active();
            let end = end.min(total_frames);
            if start >= end {
                continue;
            }
            for bucket in (start / size)..=((end - 1) / size) {
                buckets[bucket as usize].push(index as u32);
            }
        }
        Self { members, buckets }
    }
    fn render_frame(&self, frame: u64) -> Result<[f64; 2]> {
        let mut output = [0.; 2];
        let Some(bucket) = self
            .buckets
            .get((frame / crate::plan::CLIP_BUCKET_FRAMES) as usize)
        else {
            return Ok(output);
        };
        for &index in bucket {
            let sample = self.members[index as usize].render_frame(frame)?;
            output[0] += sample[0];
            output[1] += sample[1];
        }
        if !output.iter().all(|sample| sample.is_finite()) {
            return Err(crate::plan::err(
                "E_NONFINITE",
                "nodes.clips",
                "clip set produced a nonfinite sum",
            )
            .into());
        }
        Ok(output)
    }
}

/// Stateless transport evaluated from the absolute output frame after preparation.
#[derive(Debug)]
struct AudioRuntime {
    slice: OwnedAudioSlice,
    prepared: PreparedTransport,
}
impl AudioRuntime {
    /// Output frames `[start, end)` outside which this transport is silent.
    fn active(&self) -> (u64, u64) {
        match &self.prepared {
            PreparedTransport::Rate(prepared) => (prepared.start_frame, prepared.end_frame),
            PreparedTransport::Warp(warp) | PreparedTransport::Preserve { warp, .. } => {
                (warp.start_frame, warp.end_frame)
            }
        }
    }
    fn render_frame(&self, frame: u64) -> Result<[f64; 2]> {
        let mut output = [0.; 2];
        if let PreparedTransport::Preserve { warp, hop, step } = &self.prepared {
            if let Some(grains) = warp.preserve_grains(frame, *hop, *step) {
                let gain = warp.gain_at(frame);
                for (channel, sample) in output
                    .iter_mut()
                    .enumerate()
                    .take(usize::from(self.slice.channels()))
                {
                    let mut sum = 0.;
                    for (coordinate, weight) in grains {
                        sum += weight * interpolate_signed(&self.slice, coordinate, channel)?;
                    }
                    *sample = sum * gain;
                    if !sample.is_finite() {
                        return Err(crate::plan::err(
                            "E_NONFINITE",
                            "nodes.audio",
                            "audio clip produced a nonfinite sample",
                        )
                        .into());
                    }
                }
            }
            return Ok(output);
        }
        if let Some((index, fraction)) = self.prepared.coordinate(frame) {
            let gain = self.prepared.gain_at(frame);
            for (channel, sample) in output
                .iter_mut()
                .enumerate()
                .take(usize::from(self.slice.channels()))
            {
                *sample = self.slice.interpolate(index, fraction, channel)? * gain;
                if !sample.is_finite() {
                    return Err(crate::plan::err(
                        "E_NONFINITE",
                        "nodes.audio",
                        "audio clip produced a nonfinite sample",
                    )
                    .into());
                }
            }
        }
        Ok(output)
    }
}

#[derive(Clone, Debug)]
enum RuntimeProcessor {
    Control,
    Core(Processor),
    Kit,
    Audio,
    Convolve { channels: u8 },
}

#[derive(Debug, Clone)]
enum ControlRuntime {
    Lfo(crate::core_control::PreparedLfo),
    Constant,
}
#[derive(Clone)]
struct ModulationRuntime {
    id: String,
    from: usize,
    to: usize,
    parameter: String,
    amount: f64,
    rate: ParameterRate,
}

#[derive(Clone, Debug)]
struct ResetTargetBounds {
    parameter: String,
    min: f64,
    max: f64,
    min_open: bool,
    max_open: bool,
}

#[derive(Clone, Copy, Debug)]
struct MatrixRuntime {
    inputs: usize,
    outputs: usize,
    coefficients: [[f64; 2]; 2],
}

impl MatrixRuntime {
    fn new(inputs: u8, outputs: u8, coefficients: &[Vec<Rational>]) -> Result<Self> {
        let inputs = usize::from(inputs);
        let outputs = usize::from(outputs);
        let mut prepared = [[0.0; 2]; 2];
        for (output, row) in prepared.iter_mut().enumerate().take(outputs) {
            let source = coefficients.get(output).ok_or_else(|| {
                RenderError::RenderState("matrix coefficient row is missing".into())
            })?;
            for (input, coefficient) in row.iter_mut().enumerate().take(inputs) {
                *coefficient = rational_f64(
                    source.get(input).ok_or_else(|| {
                        RenderError::RenderState("matrix coefficient is missing".into())
                    })?,
                    "matrix coefficient",
                )?;
            }
        }
        Ok(Self {
            inputs,
            outputs,
            coefficients: prepared,
        })
    }
}

#[derive(Debug, Clone)]
struct DelayRuntime {
    channels: usize,
    frames: usize,
    cursor: usize,
    history: Vec<f64>,
    pending: [f64; 2],
}

impl DelayRuntime {
    fn new(channels: u8, frames: u64) -> Result<Self> {
        let channels = usize::from(channels);
        let frames = usize::try_from(frames).map_err(|_| {
            delay_resource_error("delay frame count cannot be represented by this runtime")
        })?;
        let cells = frames.checked_mul(channels).ok_or_else(|| {
            delay_resource_error("delay storage arithmetic overflowed this runtime")
        })?;
        let mut history = Vec::new();
        history
            .try_reserve_exact(cells)
            .map_err(|_| delay_resource_error("delay storage allocation failed"))?;
        history.resize(cells, 0.0);
        Ok(Self {
            channels,
            frames,
            cursor: 0,
            history,
            pending: [0.0; 2],
        })
    }

    fn read(&self) -> [f64; 2] {
        let mut output = [0.0; 2];
        let offset = self.cursor * self.channels;
        output[..self.channels].copy_from_slice(&self.history[offset..offset + self.channels]);
        output
    }

    fn stage(&mut self, input: &[f64]) -> Result<()> {
        if input.iter().any(|sample| !sample.is_finite()) {
            return Err(RenderError::Nonfinite(
                "delay input contains a nonfinite sample".into(),
            ));
        }
        self.pending[..self.channels].copy_from_slice(input);
        Ok(())
    }

    fn commit(&mut self) {
        let offset = self.cursor * self.channels;
        self.history[offset..offset + self.channels]
            .copy_from_slice(&self.pending[..self.channels]);
        self.cursor = (self.cursor + 1) % self.frames;
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.history.fill(0.0);
        self.pending.fill(0.0);
    }
}

fn delay_resource_error(message: &str) -> RenderError {
    crate::plan::err("E_RESOURCE_LIMIT", "nodes.delay", message).into()
}

#[derive(Clone, Debug)]
struct NoiseRuntime {
    prefix: Sha256,
}

impl NoiseRuntime {
    fn new(node: &str, seed: u64) -> Self {
        let mut prefix = Sha256::new();
        prefix.update(b"maac-noise-1\0");
        prefix.update(seed.to_le_bytes());
        prefix.update(node.as_bytes());
        prefix.update([0]);
        Self { prefix }
    }

    fn sample(&self, frame: u64, channel: u32) -> f64 {
        let mut hasher = self.prefix.clone();
        hasher.update(frame.to_le_bytes());
        hasher.update(channel.to_le_bytes());
        let digest = hasher.finalize();
        let mut first = [0; 8];
        first.copy_from_slice(&digest[..8]);
        let random = u64::from_le_bytes(first) >> 11;
        2.0 * (random as f64 / 9_007_199_254_740_992.0) - 1.0
    }
}

#[derive(Debug, Clone)]
struct NodeState {
    id: String,
    processor: RuntimeProcessor,
    control: Option<ControlRuntime>,
    control_value: f64,
    kit: Option<KitRuntime>,
    audio: Option<Arc<TransportRuntime>>,
    base_params: BTreeMap<String, f64>,
    current_params: BTreeMap<String, f64>,
    automations: BTreeMap<String, AutomationBinding>,
    output: Vec<f64>,
    onepole_previous: Vec<f64>,
    voices: Vec<Voice>,
    instrument: Option<InstrumentRuntime>,
    kit_instrument: Option<KitInstrumentRuntime>,
    effect: Option<EffectRuntime>,
    eq: Option<Eq>,
    compressor: Option<Compressor>,
    reverb: Option<Reverb>,
    limiter: Option<Limiter>,
    convolve: Option<Box<PartitionedConvolver>>,
    noise: Option<NoiseRuntime>,
    matrix: Option<MatrixRuntime>,
    delay: Option<DelayRuntime>,
    native_bounds: BTreeMap<String, (f64, f64, bool)>,
}

impl NodeState {
    fn new(
        id: String,
        processor: Processor,
        rate: f64,
        compiled: Option<&Arc<CompiledInstrument>>,
    ) -> Result<Self> {
        let channels = match processor {
            Processor::Sine { .. } => 1,
            Processor::OnePole { channels }
            | Processor::Gain { channels }
            | Processor::Fader { channels }
            | Processor::Eq { channels, .. }
            | Processor::Compressor { channels, .. }
            | Processor::Reverb { channels, .. }
            | Processor::Limiter { channels, .. }
            | Processor::Sum { channels }
            | Processor::Noise { channels, .. } => usize::from(channels),
            Processor::Delay { channels, .. } => usize::from(channels),
            Processor::Matrix { outputs, .. } => usize::from(outputs),
            Processor::Pan => 2,
            Processor::Instrument { channels, .. }
            | Processor::KitInstrument { channels, .. }
            | Processor::Effect { channels, .. } => usize::from(channels),
        };
        let mut base_params = BTreeMap::new();
        match processor {
            Processor::Sine { .. } => {
                base_params.insert("attack".into(), 0.005);
                base_params.insert("release".into(), 0.080);
                base_params.insert("level".into(), 0.2);
            }
            Processor::OnePole { .. } => {
                base_params.insert("cutoff".into(), 1000.0);
            }
            Processor::Gain { .. } => {
                base_params.insert("gain".into(), 1.0);
            }
            Processor::Fader { .. } => {
                base_params.insert("level".into(), 0.0);
            }
            Processor::Pan => {
                base_params.insert("pan".into(), 0.0);
            }
            Processor::Sum { .. }
            | Processor::Noise { .. }
            | Processor::Matrix { .. }
            | Processor::Delay { .. } => {}
            Processor::Eq { .. }
            | Processor::Compressor { .. }
            | Processor::Reverb { .. }
            | Processor::Limiter { .. } => {
                for (name, value) in crate::plan::production_defaults(&processor) {
                    base_params.insert(name, rational_f64(&value, "native default")?);
                }
            }
            Processor::Instrument { .. } => {
                base_params = compiled
                    .ok_or_else(|| {
                        RenderError::RenderState("instrument program was not compiled".into())
                    })?
                    .default_controls();
            }
            // Kit and effect control defaults arrive with the plan's
            // resolved params.
            Processor::KitInstrument { .. } | Processor::Effect { .. } => {}
        }
        let eq = if let Processor::Eq { channels, mode } = processor {
            Some(Eq::new(channels, mode)?)
        } else {
            None
        };
        let compressor = if let Processor::Compressor {
            channels,
            sidechain_channels,
        } = processor
        {
            Some(Compressor::new(channels, sidechain_channels)?)
        } else {
            None
        };
        let reverb = if let Processor::Reverb {
            channels,
            predelay_frames,
            ref damping,
        } = processor
        {
            Some(Reverb::new(
                channels,
                predelay_frames as usize,
                rational_f64(damping, "damping")?,
            )?)
        } else {
            None
        };
        let limiter = if let Processor::Limiter {
            channels,
            lookahead_frames,
        } = processor
        {
            Some(Limiter::new(channels, lookahead_frames)?)
        } else {
            None
        };
        let matrix = if let Processor::Matrix {
            inputs,
            outputs,
            ref coefficients,
        } = processor
        {
            Some(MatrixRuntime::new(inputs, outputs, coefficients)?)
        } else {
            None
        };
        let noise = if let Processor::Noise { seed, .. } = processor {
            Some(NoiseRuntime::new(&id, seed))
        } else {
            None
        };
        let delay = if let Processor::Delay { channels, frames } = processor {
            Some(DelayRuntime::new(channels, frames)?)
        } else {
            None
        };
        let mut native_bounds = BTreeMap::new();
        for name in base_params.keys() {
            if let Some((min, max, open)) =
                crate::plan::production_parameter_bounds(&processor, name)
            {
                native_bounds.insert(
                    name.clone(),
                    (
                        rational_f64(&min, "native lower bound")?,
                        rational_f64(&max, "native upper bound")?,
                        open,
                    ),
                );
            }
        }
        let state = Self {
            id,
            processor: RuntimeProcessor::Core(processor),
            control: None,
            control_value: 0.,
            kit: None,
            audio: None,
            current_params: base_params.clone(),
            base_params,
            automations: BTreeMap::new(),
            output: vec![0.0; channels],
            onepole_previous: vec![0.0; channels],
            voices: Vec::new(),
            instrument: None,
            kit_instrument: None,
            effect: None,
            eq,
            compressor,
            reverb,
            limiter,
            convolve: None,
            noise,
            matrix,
            delay,
            native_bounds,
        };
        state.validate_current_parameters(rate)?;
        Ok(state)
    }

    fn new_kit(id: String, channels: u8, kit: KitRuntime) -> Result<Self> {
        let base_params = BTreeMap::from([("level".into(), 1.0)]);
        Ok(Self {
            id,
            processor: RuntimeProcessor::Kit,
            control: None,
            control_value: 0.,
            kit: Some(kit),
            audio: None,
            current_params: base_params.clone(),
            base_params,
            automations: BTreeMap::new(),
            output: vec![0.0; usize::from(channels)],
            onepole_previous: Vec::new(),
            voices: Vec::new(),
            instrument: None,
            kit_instrument: None,
            effect: None,
            eq: None,
            compressor: None,
            reverb: None,
            limiter: None,
            convolve: None,
            noise: None,
            matrix: None,
            delay: None,
            native_bounds: BTreeMap::new(),
        })
    }

    fn new_convolve(id: String, channels: u8, convolver: PartitionedConvolver) -> Self {
        let base_params = BTreeMap::from([("mix".into(), 1.0), ("gain".into(), 0.0)]);
        let native_bounds = BTreeMap::from([
            ("mix".into(), (0.0, 1.0, false)),
            ("gain".into(), (-48.0, 24.0, false)),
        ]);
        Self {
            id,
            processor: RuntimeProcessor::Convolve { channels },
            control: None,
            control_value: 0.,
            kit: None,
            audio: None,
            current_params: base_params.clone(),
            base_params,
            automations: BTreeMap::new(),
            output: vec![0.0; usize::from(channels)],
            onepole_previous: Vec::new(),
            voices: Vec::new(),
            instrument: None,
            kit_instrument: None,
            effect: None,
            eq: None,
            compressor: None,
            reverb: None,
            limiter: None,
            convolve: Some(Box::new(convolver)),
            noise: None,
            matrix: None,
            delay: None,
            native_bounds,
        }
    }

    fn new_audio(id: String, audio: TransportRuntime) -> Self {
        let channels = audio.channels();
        Self {
            id,
            processor: RuntimeProcessor::Audio,
            control: None,
            control_value: 0.,
            kit: None,
            audio: Some(Arc::new(audio)),
            base_params: BTreeMap::new(),
            current_params: BTreeMap::new(),
            automations: BTreeMap::new(),
            output: vec![0.; channels],
            onepole_previous: Vec::new(),
            voices: Vec::new(),
            instrument: None,
            kit_instrument: None,
            effect: None,
            eq: None,
            compressor: None,
            reverb: None,
            limiter: None,
            convolve: None,
            noise: None,
            matrix: None,
            delay: None,
            native_bounds: BTreeMap::new(),
        }
    }

    fn new_control(id: String, control: ControlRuntime) -> Self {
        let base_params = if matches!(control, ControlRuntime::Constant) {
            BTreeMap::from([("value".into(), 0.)])
        } else {
            BTreeMap::new()
        };
        Self {
            id,
            processor: RuntimeProcessor::Control,
            control: Some(control),
            control_value: 0.,
            kit: None,
            audio: None,
            current_params: base_params.clone(),
            base_params,
            automations: BTreeMap::new(),
            output: Vec::new(),
            onepole_previous: Vec::new(),
            voices: Vec::new(),
            instrument: None,
            kit_instrument: None,
            effect: None,
            eq: None,
            compressor: None,
            reverb: None,
            limiter: None,
            convolve: None,
            noise: None,
            matrix: None,
            delay: None,
            native_bounds: BTreeMap::new(),
        }
    }

    fn validate_modulated_parameters(&mut self, rate: f64) -> Result<()> {
        if self.current_params.values().any(|v| !v.is_finite()) {
            return Err(RenderError::Nonfinite(
                "combined parameter is nonfinite".into(),
            ));
        }
        // Pan is the core clamp-policy parameter; clamp only the final sum.
        if matches!(self.processor, RuntimeProcessor::Core(Processor::Pan)) {
            if let Some(pan) = self.current_params.get_mut("pan") {
                *pan = pan.clamp(-1., 1.);
            }
        }
        self.validate_current_parameters(rate).map_err(|_| {
            crate::plan::err(
                "E_RANGE",
                "modulations.target",
                "combined parameter is outside its declared range",
            )
            .into()
        })
    }

    fn initialize_instrument(
        &mut self,
        compiled: Option<Arc<CompiledInstrument>>,
        rate: f64,
    ) -> Result<()> {
        if let Some(compiled) = compiled {
            let capacity = match self.processor {
                RuntimeProcessor::Core(Processor::Instrument { voices, .. }) => voices,
                _ => {
                    return Err(RenderError::RenderState(
                        "compiled instrument attached to a legacy processor".into(),
                    ))
                }
            };
            self.instrument = Some(InstrumentRuntime::new(
                compiled,
                capacity,
                rate,
                &self.current_params,
            )?);
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.control_value = 0.;
        self.output.fill(0.0);
        self.onepole_previous.fill(0.0);
        self.voices.clear();
        if let Some(kit) = &mut self.kit {
            kit.reset();
        }
        if let Some(kit) = &mut self.kit_instrument {
            kit.reset_state();
        }
        if let Some(effect) = &mut self.effect {
            effect.reset_state();
        }
        if let Some(eq) = &mut self.eq {
            eq.reset();
        }
        if let Some(compressor) = &mut self.compressor {
            compressor.reset();
        }
        if let Some(reverb) = &mut self.reverb {
            reverb.reset();
        }
        if let Some(limiter) = &mut self.limiter {
            limiter.reset();
        }
        if let Some(convolve) = &mut self.convolve {
            convolve.reset();
        }
        if let Some(delay) = &mut self.delay {
            delay.reset();
        }
        self.current_params.clone_from(&self.base_params);
        if let Some(instrument) = &mut self.instrument {
            instrument.reset_state();
        }
    }

    fn current_param(&self, name: &str) -> f64 {
        self.current_params.get(name).copied().unwrap_or(0.0)
    }

    fn resolve_output_piece(&self, port: &str) -> Result<Option<usize>> {
        if port == "out" {
            return Ok(None);
        }
        if let Some(piece) = self
            .kit_instrument
            .as_ref()
            .and_then(|kit| kit.piece_index(port))
        {
            return Ok(Some(piece));
        }
        Err(RenderError::RenderState(format!(
            "node {} has no audio output port {port}",
            self.id
        )))
    }

    fn port_output(&self, piece: Option<usize>) -> &[f64] {
        match piece {
            Some(index) => self
                .kit_instrument
                .as_ref()
                .expect("kit piece index belongs to a kit node")
                .piece_output(index),
            None => &self.output,
        }
    }

    /// A compressor's or limiter's gain reduction on its last frame, in dB;
    /// 0 for any other node.
    fn gain_reduction(&self) -> f64 {
        match (&self.compressor, &self.limiter) {
            (Some(compressor), _) => compressor.reduction(),
            (None, Some(limiter)) => limiter.reduction(),
            (None, None) => 0.0,
        }
    }

    fn validate_current_parameters(&self, rate: f64) -> Result<()> {
        for (name, value) in &self.current_params {
            if !value.is_finite() {
                return Err(RenderError::Nonfinite(format!(
                    "parameter {name} on {} is nonfinite",
                    self.id
                )));
            }
            if let Some(&(min, max, open)) = self.native_bounds.get(name) {
                if if open {
                    *value <= min || *value >= max
                } else {
                    *value < min || *value > max
                } {
                    return Err(RenderError::Nonfinite(format!(
                        "native parameter {name} is outside its range"
                    )));
                }
            }
            match (&self.processor, name.as_str()) {
                (RuntimeProcessor::Kit, "level") if *value < 0.0 => {
                    return Err(RenderError::Nonfinite(format!(
                        "kit level on {} is negative",
                        self.id
                    )));
                }
                (RuntimeProcessor::Core(Processor::Gain { .. }), "gain") if *value < 0.0 => {
                    return Err(RenderError::Nonfinite(format!(
                        "gain on {} must be nonnegative",
                        self.id
                    )))
                }
                (
                    RuntimeProcessor::Core(Processor::Sine { .. }),
                    "attack" | "release" | "level",
                ) if *value < 0.0 => {
                    return Err(RenderError::RenderState(format!(
                        "parameter {name} on {} is negative",
                        self.id
                    )))
                }
                (RuntimeProcessor::Core(Processor::OnePole { .. }), "cutoff")
                    if *value <= 0.0 || *value >= rate / 2.0 =>
                {
                    return Err(RenderError::RenderState(format!(
                        "cutoff on {} is outside (0, Nyquist)",
                        self.id
                    )))
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn prune_finished_voices(&mut self, frame: u64, rate: f64) -> Result<()> {
        self.voices
            .retain(|voice| !voice.released || voice.envelope(frame, rate) > 0.0);
        if let Some(instrument) = &mut self.instrument {
            instrument.prune_finished(frame)?;
        }
        // Gates that end at this frame are released here, before its hits.
        if let Some(kit) = &mut self.kit_instrument {
            kit.prune_finished(frame)?;
        }
        Ok(())
    }

    fn sine_sample(&mut self, frame: u64, rate: f64, level: f64) -> Result<f64> {
        let mut sum = 0.0;
        for voice in &mut self.voices {
            let envelope = voice.envelope(frame, rate);
            let gain = if let Some(expression) = &voice.gain_expression {
                let gain = expression
                    .eval_at(voice.on_frame, frame)
                    .expect("validated gain expression");
                if !gain.is_finite() || gain < 0.0 {
                    return Err(RenderError::Nonfinite(format!(
                        "gain expression at {} produced an invalid value",
                        voice.address
                    )));
                }
                gain
            } else {
                1.0
            };
            let value = voice.velocity * gain * envelope * level * voice.phase.sin();
            if !value.is_finite() {
                return Err(RenderError::Nonfinite(format!(
                    "sine node {} produced a nonfinite value",
                    self.id
                )));
            }
            sum += value;
            let pitch_hz = if let Some(expression) = &voice.pitch_expression {
                let cents = expression.eval_at(voice.on_frame, frame).ok_or_else(|| {
                    RenderError::Nonfinite("pitch expression cents cannot be represented".into())
                })?;
                let frequency = voice.pitch_hz * 2.0_f64.powf(cents / 1200.0);
                if !frequency.is_finite() || frequency <= 0.0 || frequency >= rate / 2.0 {
                    return Err(RenderError::RenderState(format!(
                        "pitch expression at {} is outside (0, Nyquist)",
                        voice.address
                    )));
                }
                frequency
            } else {
                voice.pitch_hz
            };
            let phase_increment = 2.0 * std::f64::consts::PI * pitch_hz / rate;
            voice.phase = (voice.phase + phase_increment).rem_euclid(2.0 * std::f64::consts::PI);
        }
        // A release voice is retained through the frame at which its envelope
        // reaches zero, then freed.  This preserves the specified allocation
        // lifecycle while avoiding another frame of stale state.
        self.voices.retain(|voice| {
            if !voice.released {
                return true;
            }
            voice.envelope(frame, rate) > 0.0
        });
        if !sum.is_finite() {
            return Err(RenderError::Nonfinite(format!(
                "sine node {} produced a nonfinite sum",
                self.id
            )));
        }
        Ok(sum)
    }
}

#[derive(Clone, Debug)]
struct Voice {
    address: String,
    pitch_hz: f64,
    pitch_expression: Option<ExpressionRuntime<PitchExpression>>,
    gain_expression: Option<ExpressionRuntime<GainExpression>>,
    velocity: f64,
    on_frame: u64,
    attack: f64,
    release: f64,
    phase: f64,
    released: bool,
    release_frame: u64,
    release_amplitude: f64,
}

impl Voice {
    fn attack_amplitude(&self, frame: u64, rate: f64) -> f64 {
        if self.attack <= 0.0 {
            1.0
        } else {
            envelope_progress(frame.saturating_sub(self.on_frame), self.attack, rate).min(1.0)
        }
    }

    fn envelope(&self, frame: u64, rate: f64) -> f64 {
        if !self.released {
            return self.attack_amplitude(frame, rate);
        }
        if self.release <= 0.0 {
            0.0
        } else {
            self.release_amplitude
                * (1.0
                    - envelope_progress(
                        frame.saturating_sub(self.release_frame),
                        self.release,
                        rate,
                    ))
                .max(0.0)
        }
    }
}

fn envelope_progress(elapsed_frames: u64, seconds: f64, rate: f64) -> f64 {
    let elapsed = elapsed_frames as f64;
    let duration_frames = seconds * rate;
    if duration_frames.is_finite() {
        // Keep this operation order unchanged for ordinary durations so their
        // envelope samples remain bitwise stable. Split the division only when
        // the frame-duration product overflows.
        elapsed / duration_frames
    } else {
        (elapsed / rate) / seconds
    }
}

#[derive(Clone, Debug, PartialEq)]
struct EventRuntime {
    address: String,
    node: usize,
    data: EventData,
    on_frame: u64,
    off_frame: Option<u64>,
    order: i32,
    /// The note this one continues, if it is joined (§8.3).
    join: Option<JoinRuntime>,
}

/// A joined note: the address of the note it continues, and how.
#[derive(Clone, Debug, PartialEq)]
struct JoinRuntime {
    from: String,
    slur: bool,
    slide_seconds: f64,
}

#[derive(Clone, Debug, PartialEq)]
// Retain inline preallocated expression state without a new per-note heap allocation.
// Event count remains bounded by plan limits.
#[allow(clippy::large_enum_variant)]
enum EventData {
    Hit {
        key: String,
        velocity: f64,
    },
    Note {
        pitch_hz: f64,
        velocity: f64,
        release_velocity: f64,
        pitch_expression: Option<ExpressionRuntime<PitchExpression>>,
        gain_expression: Option<ExpressionRuntime<GainExpression>>,
        timbre_expression: Option<ExpressionRuntime<TimbreExpression>>,
        pressure_expression: Option<ExpressionRuntime<PressureExpression>>,
    },
}

/// A note's connected line, from the note that starts it, and its place in
/// the line.
type LinePlace = (Arc<crate::bow::Line>, usize);

/// Each joined note's connected line and place in it. Notes outside a line
/// have none.
fn connected_lines(events: &[EventRuntime]) -> Result<Vec<Option<LinePlace>>> {
    let by_address: HashMap<&str, usize> = events
        .iter()
        .enumerate()
        .map(|(index, event)| (event.address.as_str(), index))
        .collect();
    let mut next = vec![None; events.len()];
    for (index, event) in events.iter().enumerate() {
        if let Some(join) = &event.join {
            let from = *by_address.get(join.from.as_str()).ok_or_else(|| {
                RenderError::RenderState(format!(
                    "joined note {} has no note before it",
                    event.address
                ))
            })?;
            next[from] = Some(index);
        }
    }
    let mut lines = vec![None; events.len()];
    for (head, event) in events.iter().enumerate() {
        if event.join.is_some() || next[head].is_none() {
            continue;
        }
        let mut members = vec![head];
        while let Some(following) = next[*members.last().expect("a line has a head")] {
            members.push(following);
        }
        let notes = members
            .iter()
            .map(|&index| {
                let event = &events[index];
                let EventData::Note { pitch_hz, .. } = event.data else {
                    return Err(RenderError::RenderState(format!(
                        "connected line member {} is not a note",
                        event.address
                    )));
                };
                Ok(crate::bow::LineNote {
                    on_frame: event.on_frame,
                    off_frame: event.off_frame.unwrap_or(u64::MAX),
                    pitch_hz,
                    slur: event.join.as_ref().is_some_and(|join| join.slur),
                    slide_seconds: event.join.as_ref().map_or(0.0, |join| join.slide_seconds),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let line = Arc::new(crate::bow::Line {
            notes,
            address: event.address.clone(),
        });
        for (place, &index) in members.iter().enumerate() {
            lines[index] = Some((Arc::clone(&line), place));
        }
    }
    Ok(lines)
}

impl EventRuntime {
    fn from_event(event: &EventView<'_>, node: usize, rate: u32) -> Result<Self> {
        if let EventKind::Hit { key, velocity } = event.kind {
            return Ok(Self {
                address: event.address.clone(),
                node,
                data: EventData::Hit {
                    key: key.clone(),
                    velocity: rational_f64(velocity, "hit velocity")?,
                },
                on_frame: event.on_frame,
                off_frame: None,
                order: event.order,
                join: None,
            });
        }
        let EventKind::Note {
            pressure_expression,
            timbre_expression,
            pitch_hz,
            velocity,
            pitch_expression,
            gain_expression,
        } = &event.kind
        else {
            return Err(RenderError::RenderState(format!(
                "unsupported event kind at {}",
                event.address
            )));
        };
        let velocity = velocity.to_f64().ok_or_else(|| {
            RenderError::Nonfinite(format!(
                "velocity at {} cannot be represented",
                event.address
            ))
        })?;
        if !velocity.is_finite()
            || !pitch_hz.is_finite()
            || !event.release_velocity.is_finite()
            || !(0.0..=1.0).contains(&event.release_velocity)
        {
            return Err(RenderError::Nonfinite(format!(
                "event {} has a nonfinite value",
                event.address
            )));
        }
        Ok(Self {
            address: event.address.clone(),
            node,
            data: EventData::Note {
                pitch_hz: *pitch_hz,
                velocity,
                release_velocity: event.release_velocity,
                timbre_expression: timbre_expression.as_ref().map(|curve| {
                    ExpressionRuntime::new(
                        Arc::new(curve.clone()),
                        curve
                            .clock
                            .coordinate_for_view(event, event.on_frame + 1, rate),
                        event.off_frame.expect("validated note off") - event.on_frame,
                    )
                }),
                pressure_expression: pressure_expression.as_ref().map(|curve| {
                    ExpressionRuntime::new(
                        Arc::new(curve.clone()),
                        curve
                            .clock
                            .coordinate_for_view(event, event.on_frame + 1, rate),
                        event.off_frame.expect("validated note off") - event.on_frame,
                    )
                }),
                gain_expression: gain_expression.as_ref().map(|curve| {
                    ExpressionRuntime::new(
                        Arc::new(curve.clone()),
                        curve
                            .clock
                            .coordinate_for_view(event, event.on_frame + 1, rate),
                        event.off_frame.expect("validated note off") - event.on_frame,
                    )
                }),
                pitch_expression: pitch_expression.as_ref().map(|curve| {
                    ExpressionRuntime::new(
                        Arc::new(curve.clone()),
                        curve
                            .clock
                            .coordinate_for_view(event, event.on_frame + 1, rate),
                        event.off_frame.expect("validated note off") - event.on_frame,
                    )
                }),
            },
            on_frame: event.on_frame,
            off_frame: event.off_frame,
            order: event.order,
            join: event
                .join
                .map(|join| {
                    Ok::<_, RenderError>(JoinRuntime {
                        from: join.from.clone(),
                        slur: join.slur,
                        slide_seconds: join
                            .slide_seconds
                            .as_ref()
                            .map_or(Ok(0.0), |slide| rational_f64(slide, "join slide"))?,
                    })
                })
                .transpose()?,
        })
    }
}

#[derive(Clone, Debug)]
struct ConnectionRuntime {
    id: String,
    from: usize,
    from_piece: Option<usize>,
    to: usize,
    to_port: String,
}

fn sort_event_indices(events: &mut BTreeMap<u64, Vec<usize>>, all: &[EventRuntime]) {
    for indices in events.values_mut() {
        indices.sort_by(|left, right| {
            all[*left].order.cmp(&all[*right].order).then_with(|| {
                all[*left]
                    .address
                    .as_bytes()
                    .cmp(all[*right].address.as_bytes())
            })
        });
    }
}

fn stable_topological_order(
    nodes: &[NodeState],
    connections: &[ConnectionRuntime],
    modulations: &[ModulationRuntime],
) -> Result<Vec<usize>> {
    let mut indegree = vec![0usize; nodes.len()];
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for connection in connections {
        if nodes[connection.from].delay.is_some() || nodes[connection.to].delay.is_some() {
            continue;
        }
        indegree[connection.to] = indegree[connection.to].saturating_add(1);
        outgoing[connection.from].push(connection.to);
    }
    for edge in modulations {
        indegree[edge.to] = indegree[edge.to].saturating_add(1);
        outgoing[edge.from].push(edge.to);
    }
    let mut ready: BTreeSet<(Vec<u8>, usize)> = nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            (indegree[index] == 0).then_some((node.id.as_bytes().to_vec(), index))
        })
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    while let Some((_, node)) = ready.pop_first() {
        order.push(node);
        for destination in &outgoing[node] {
            indegree[*destination] -= 1;
            if indegree[*destination] == 0 {
                ready.insert((nodes[*destination].id.as_bytes().to_vec(), *destination));
            }
        }
    }
    if order.len() != nodes.len() {
        return Err(RenderError::RenderState(
            "same-sample graph contains a cycle".into(),
        ));
    }
    Ok(order)
}

#[derive(Clone)]
struct TempoRuntime {
    /// Absolute `T(score_start)` retained exactly. Seconds-clock automation
    /// anchors are authored in this global coordinate, while frame numbers
    /// are always relative to this reset origin.
    origin_seconds: Option<Rational>,
    points: Vec<TempoRuntimePoint>,
    rate: f64,
    score_end_relative_q: f64,
    score_end_seconds: Option<Rational>,
    score_end_frame: u64,
    rate_hz: u64,
}

#[derive(Clone, Debug)]
struct TempoRuntimePoint {
    /// These floating values are local coordinates. Exact rational
    /// differences are taken before conversion so a large absolute origin
    /// cannot erase a sample or automation boundary.
    q: f64,
    seconds: f64,
    bpm: f64,
    slope: f64,
    frame: i64,
}

impl TempoRuntime {
    fn new(plan: &PlanView<'_>, timing: Option<&TimingContext>) -> Result<Self> {
        if matches!(plan.version, 3..=8) {
            let timing = timing.ok_or_else(|| {
                RenderError::RenderState("certified plan validation omitted timing".into())
            })?;
            return Self::new_v3(plan, timing);
        }
        let score_start_q = plan.output.score_start_q.clone();
        let score_end_q = plan.output.score_end_q.clone();
        let origin_seconds = plan
            .tempo
            .seconds_at(&score_start_q)
            .map_err(RenderError::Plan)?;
        let score_end_seconds = plan
            .tempo
            .seconds_at(&score_end_q)
            .map_err(RenderError::Plan)?;
        let rate_hz = u64::from(plan.output.sample_rate_hz);
        let score_end_relative_seconds = score_end_seconds.clone() - origin_seconds.clone();
        let score_end_frame_i64 = ceil_rational_to_i64(
            &(score_end_relative_seconds * BigInt::from(rate_hz)),
            "score-end frame",
        )?;
        if score_end_frame_i64 < 0 {
            return Err(RenderError::RenderState(
                "score end precedes the reset origin".into(),
            ));
        }
        // Anchor the runtime at the reset origin. A tempo point far before a
        // huge score start can have an unrepresentable absolute frame even
        // though every rendered frame is ordinary; retaining its absolute
        // coordinate would also lose local score precision in binary64.
        let active_bpm = plan
            .tempo
            .points
            .iter()
            .take_while(|point| point.q <= score_start_q)
            .last()
            .or_else(|| plan.tempo.points.first())
            .expect("validated tempo map is nonempty")
            .bpm
            .clone();
        let mut points = Vec::with_capacity(plan.tempo.points.len());
        points.push(TempoRuntimePoint {
            q: 0.0,
            seconds: 0.0,
            bpm: rational_f64(&active_bpm, "tempo BPM")?,
            slope: 0.0,
            frame: 0,
        });
        for point in &plan.tempo.points {
            if point.q <= score_start_q || point.q >= score_end_q {
                continue;
            }
            let point_seconds = plan.tempo.seconds_at(&point.q).map_err(RenderError::Plan)?;
            let relative_seconds = point_seconds - origin_seconds.clone();
            let point_frame = ceil_rational_to_i64(
                &(relative_seconds.clone() * BigInt::from(rate_hz)),
                "tempo frame boundary",
            )?;
            let relative_q = point.q.clone() - score_start_q.clone();
            points.push(TempoRuntimePoint {
                q: rational_f64(&relative_q, "tempo position")?,
                seconds: rational_f64(&relative_seconds, "tempo time")?,
                bpm: rational_f64(&point.bpm, "tempo BPM")?,
                slope: 0.0,
                frame: point_frame,
            });
        }
        let score_end_relative_q = score_end_q - score_start_q;
        Ok(Self {
            origin_seconds: Some(origin_seconds),
            points,
            rate: f64::from(plan.output.sample_rate_hz),
            score_end_relative_q: rational_f64(&score_end_relative_q, "score end")?,
            score_end_seconds: Some(score_end_seconds),
            score_end_frame: u64::try_from(score_end_frame_i64)
                .map_err(|_| RenderError::RenderState("score-end frame exceeds u64".into()))?,
            rate_hz,
        })
    }

    fn new_v3(plan: &PlanView<'_>, timing: &TimingContext) -> Result<Self> {
        let origin = &plan.output.score_start_q;
        let end = &plan.output.score_end_q;
        let rate_hz = u64::from(plan.output.sample_rate_hz);
        let mut points = Vec::new();
        // Start at the exact reset coordinate, including a reset inside a ramp.
        // All score differences are rational before conversion to local doubles.
        let mut last_q: Option<&Rational> = None;
        for q in std::iter::once(origin).chain(
            plan.tempo
                .points
                .iter()
                .map(|p| &p.q)
                .filter(|q| *q > origin && *q < end),
        ) {
            if last_q == Some(q) {
                continue;
            }
            last_q = Some(q);
            let index = plan
                .tempo
                .points
                .partition_point(|p| &p.q <= q)
                .saturating_sub(1);
            let point = &plan.tempo.points[index];
            let slope = if q >= &point.q && point.shape == Interpolation::Linear {
                let next = &plan.tempo.points[index + 1];
                (&next.bpm - &point.bpm) / (&next.q - &point.q)
            } else {
                Rational::zero()
            };
            let bpm = &point.bpm + &slope * (q - &point.q);
            let relative = timing.relative_at_score(q, &Rational::zero())?;
            points.push(TempoRuntimePoint {
                q: rational_f64(&(q - origin), "tempo position")?,
                seconds: timing.approximate_time(&relative)?,
                bpm: rational_f64(&bpm, "tempo BPM")?,
                slope: rational_f64(&slope, "tempo slope")?,
                frame: saturating_frame(timing.ceil_time(&relative, rate_hz)?),
            });
        }
        let score_end_frame = timing
            .ceil_time(&timing.end, rate_hz)?
            .to_u64()
            .ok_or_else(|| RenderError::RenderState("score-end frame exceeds u64".into()))?;
        Ok(Self {
            origin_seconds: None,
            score_end_seconds: None,
            points,
            rate: f64::from(plan.output.sample_rate_hz),
            score_end_relative_q: rational_f64(&(end - origin), "score end")?,
            score_end_frame,
            rate_hz,
        })
    }

    fn score_at_frame(&self, frame: u64) -> Result<f64> {
        if self.points.is_empty() {
            return Ok(0.0);
        }
        if frame >= self.score_end_frame {
            return Ok(self.score_end_relative_q);
        }
        let frame_i64 = i64::try_from(frame).unwrap_or(i64::MAX);
        let point_index = self
            .points
            .partition_point(|point| point.frame <= frame_i64);
        let current_index = point_index.saturating_sub(1);
        let current = &self.points[current_index];
        let seconds = frame as f64 / self.rate;
        let elapsed = seconds - current.seconds;
        // Keep the legacy constant-segment operation order unchanged. For a
        // ramp, expm1(x)/x avoids division by a tiny slope and cancellation.
        let delta = elapsed * current.bpm / 60.0;
        let x = current.slope * elapsed / 60.0;
        let score = current.q
            + if x == 0.0 {
                delta
            } else {
                delta * (x.exp_m1() / x)
            };
        if !score.is_finite() {
            return Err(RenderError::Nonfinite("inverse tempo is nonfinite".into()));
        }
        // The local coordinate should already be before score end because the
        // exact frame boundary above handled the physical tail. The clamp is
        // only a finite guard for the final binary64 conversion.
        Ok(score.min(self.score_end_relative_q))
    }

    fn frame_for_score(&self, plan: &PlanView<'_>, q: &Rational) -> Result<i64> {
        let seconds = plan.tempo.seconds_at(q).map_err(RenderError::Plan)?
            - self.origin_seconds.as_ref().expect("legacy clock").clone();
        Ok(ceil_rational_saturating_to_i64(
            &(seconds * BigInt::from(self.rate_hz)),
        ))
    }

    fn frame_for_seconds(&self, absolute_seconds: &Rational) -> Result<i64> {
        let relative =
            absolute_seconds.clone() - self.origin_seconds.as_ref().expect("legacy clock").clone();
        Ok(ceil_rational_saturating_to_i64(
            &(relative * BigInt::from(self.rate_hz)),
        ))
    }
}

#[derive(Clone, Debug)]
struct AutomationBinding {
    id: String,
    node: usize,
    parameter: String,
    lane: AutomationLanes,
}

/// The automations on one parameter (§12). Several are in time order and do
/// not overlap: the latest to start applies, its final value holds until the
/// next starts, and before the first the node's base value applies. That is
/// the curve an author would get by joining their curves by hand.
#[derive(Clone, Debug, PartialEq)]
struct AutomationLanes {
    lanes: Vec<AutomationRuntime>,
    tail_value: f64,
}

impl AutomationLanes {
    fn new(lanes: Vec<AutomationRuntime>) -> Self {
        let tail_value = lanes
            .iter()
            .rev()
            .find(|lane| lane.starts_by_end)
            .map_or(lanes[0].base, |lane| lane.tail_value);
        Self { lanes, tail_value }
    }

    /// The first frame after `frame` at which the value may differ from its
    /// value at `frame`; `frame + 1` when that is not known to be later.
    fn stable_until(&self, frame: u64, end: u64) -> u64 {
        if let [lane] = self.lanes.as_slice() {
            return lane.stable_until(frame, end);
        }
        if frame >= end {
            return u64::MAX;
        }
        let frame_i64 = i64::try_from(frame).unwrap_or(i64::MAX);
        match self
            .lanes
            .iter()
            .rposition(|lane| lane.knot_frames[0] <= frame_i64)
        {
            Some(index) => {
                let own = self.lanes[index].stable_until(frame, end);
                match self.lanes.get(index + 1) {
                    Some(next) => own.min(next.knot_frames[0].max(0) as u64),
                    None => own,
                }
            }
            None => (self.lanes[0].knot_frames[0].max(0) as u64).min(end),
        }
    }

    fn value_at(&self, frame: u64, tempo: &TempoRuntime) -> Result<f64> {
        if let [lane] = self.lanes.as_slice() {
            return lane.value_at(frame, tempo);
        }
        if frame >= tempo.score_end_frame {
            return Ok(self.tail_value);
        }
        let frame_i64 = i64::try_from(frame).unwrap_or(i64::MAX);
        match self
            .lanes
            .iter()
            .rposition(|lane| lane.knot_frames[0] <= frame_i64)
        {
            Some(index) => self.lanes[index].value_at(frame, tempo),
            None => Ok(self.lanes[0].base),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct AutomationRuntime {
    clock: AutomationClock,
    /// Local floating anchor used only after exact frame selection. The
    /// authored seconds anchor itself remains absolute in the plan.
    at: f64,
    at_exact: Option<Rational>,
    points: Vec<AutomationPointRuntime>,
    point_positions_exact: Vec<Rational>,
    knot_frames: Vec<i64>,
    base: f64,
    tail_value: f64,
    /// Whether the lane starts at or before the score's end, so that its
    /// value, not an earlier one, holds through the tail.
    starts_by_end: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct AutomationPointRuntime {
    position: f64,
    value: f64,
    shape: Interpolation,
}

impl AutomationRuntime {
    /// The first frame after `frame` at which this lane's value may differ
    /// from its value at `frame`. Only spans whose value cannot move are
    /// reported (before the first knot, a step segment, after the last knot);
    /// inside a ramp the answer is `frame + 1`. It mirrors `value_at`.
    fn stable_until(&self, frame: u64, end: u64) -> u64 {
        if frame >= end {
            return u64::MAX;
        }
        let frame_i64 = i64::try_from(frame).unwrap_or(i64::MAX);
        let Some(mut index) = self.knot_frames.iter().rposition(|knot| *knot <= frame_i64) else {
            return (self.knot_frames[0].max(0) as u64).min(end);
        };
        if index >= self.points.len() {
            index = self.points.len() - 1;
        }
        if index + 1 >= self.points.len() {
            return end;
        }
        if self.points[index].shape == Interpolation::Step {
            (self.knot_frames[index + 1].max(0) as u64).min(end)
        } else {
            frame + 1
        }
    }

    fn value_at(&self, frame: u64, tempo: &TempoRuntime) -> Result<f64> {
        // Both score- and seconds-clock automation stop advancing when the
        // score reaches its physical end. Evaluate the lane at that exact end
        // coordinate so a later knot cannot become active during the tail.
        if frame >= tempo.score_end_frame {
            return Ok(self.tail_value);
        }
        let frame_i64 = i64::try_from(frame).unwrap_or(i64::MAX);
        let Some(mut index) = self.knot_frames.iter().rposition(|knot| *knot <= frame_i64) else {
            return Ok(self.base);
        };
        if index >= self.points.len() {
            index = self.points.len() - 1;
        }
        if index + 1 >= self.points.len() {
            return Ok(self.points[index].value);
        }
        let coordinate = match self.clock {
            AutomationClock::Score => tempo.score_at_frame(frame)?,
            AutomationClock::Seconds => frame as f64 / tempo.rate,
        };
        let left = &self.points[index];
        let right = &self.points[index + 1];
        let x = coordinate - self.at;
        let denominator = right.position - left.position;
        let u = if denominator == 0.0 {
            1.0
        } else {
            ((x - left.position) / denominator).clamp(0.0, 1.0)
        };
        let value = match left.shape {
            Interpolation::Step => left.value,
            Interpolation::Linear => left.value + (right.value - left.value) * u,
            Interpolation::Exponential => {
                if left.value <= 0.0 || right.value <= 0.0 {
                    return Err(RenderError::RenderState(
                        "exponential automation requires positive endpoints".into(),
                    ));
                }
                left.value * (right.value / left.value).powf(u)
            }
        };
        Ok(value)
    }

    fn value_at_exact(&self, coordinate: &Rational) -> Result<f64> {
        let relative = coordinate.clone() - self.at_exact.as_ref().expect("legacy anchor").clone();
        if relative.is_negative() {
            return Ok(self.base);
        }
        let mut index = self
            .point_positions_exact
            .partition_point(|position| position <= &relative)
            .saturating_sub(1);
        if index >= self.points.len() {
            index = self.points.len() - 1;
        }
        if index + 1 >= self.points.len() {
            return Ok(self.points[index].value);
        }
        let left_position = &self.point_positions_exact[index];
        let right_position = &self.point_positions_exact[index + 1];
        let denominator = right_position.clone() - left_position.clone();
        let u = rational_f64(
            &((relative - left_position.clone()) / denominator),
            "automation interpolation",
        )?
        .clamp(0.0, 1.0);
        let left = &self.points[index];
        let right = &self.points[index + 1];
        let value = match left.shape {
            Interpolation::Step => left.value,
            Interpolation::Linear => left.value + (right.value - left.value) * u,
            Interpolation::Exponential => {
                if left.value <= 0.0 || right.value <= 0.0 {
                    return Err(RenderError::RenderState(
                        "exponential automation requires positive endpoints".into(),
                    ));
                }
                left.value * (right.value / left.value).powf(u)
            }
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(RenderError::Nonfinite(
                "automation interpolation is nonfinite".into(),
            ))
        }
    }
}

fn build_automations(
    plan: &PlanView<'_>,
    node_indices: &HashMap<String, usize>,
    tempo: &TempoRuntime,
    rate: f64,
    timing: Option<&TimingContext>,
) -> Result<Vec<AutomationBinding>> {
    let mut runtimes = Vec::with_capacity(plan.automations().len());
    for automation in plan.automations() {
        let node = *node_indices.get(&automation.target.node).ok_or_else(|| {
            RenderError::RenderState(format!("automation {} has no target node", automation.id))
        })?;
        // An authored node parameter replaces the processor default before an
        // automation lane begins. The default applies only when the node did
        // not author that parameter at all.
        let resolved_params = plan
            .resolved_node_params(plan.nodes.get(node).expect("indexed node exists"))
            .map_err(RenderError::Plan)?;
        let base = match resolved_params.get(&automation.target.port) {
            Some(value) => rational_f64(value, "automation base parameter")?,
            None => match plan.nodes.get(node).expect("indexed node exists").processor {
                ProcessorView::Core(processor) => {
                    default_parameter(processor, &automation.target.port)
                }
                ProcessorView::Kit { .. } => 1.0,
                ProcessorView::Convolve { .. } => match automation.target.port.as_str() {
                    "mix" => 1.0,
                    "gain" => 0.0,
                    _ => 0.0,
                },
                ProcessorView::Constant => 0.0,
                ProcessorView::Lfo(_)
                | ProcessorView::Audio(_)
                | ProcessorView::WarpRate(_)
                | ProcessorView::Clips { .. } => {
                    return Err(crate::plan::err(
                        "E_CAPABILITY",
                        "nodes.audio",
                        "audio rendering is not supported at this boundary yet",
                    )
                    .into())
                }
            },
        };
        if let Some(timing) = timing {
            runtimes.push((
                node,
                build_automation_v3(&automation, base, timing, tempo, &plan.output.score_end_q)?,
            ));
            continue;
        }
        let anchor = match automation.anchor {
            AutomationAnchorView::Score(q) | AutomationAnchorView::Seconds(q) => q,
        };
        let at_exact = match automation.clock {
            AutomationClock::Score => anchor.clone() - plan.output.score_start_q.clone(),
            AutomationClock::Seconds => {
                anchor.clone() - tempo.origin_seconds.as_ref().expect("legacy clock").clone()
            }
        };
        let at = rational_f64(&at_exact, "automation anchor")?;
        let mut points = Vec::with_capacity(automation.points.len());
        let mut point_positions_exact = Vec::with_capacity(automation.points.len());
        let mut knot_frames = Vec::with_capacity(automation.points.len());
        for point in automation.points {
            let position = rational_f64(&point.position, "automation position")?;
            let value = rational_f64(&point.value, "automation value")?;
            let absolute = match automation.clock {
                AutomationClock::Score => anchor.clone() + point.position.clone(),
                AutomationClock::Seconds => anchor.clone() + point.position.clone(),
            };
            let frame = match automation.clock {
                AutomationClock::Score => tempo.frame_for_score(plan, &absolute)?,
                // `automation.at` is absolute T, while this frame is relative
                // to the reset origin T(score.start).
                AutomationClock::Seconds => tempo.frame_for_seconds(&absolute)?,
            };
            points.push(AutomationPointRuntime {
                position,
                value,
                shape: point.shape,
            });
            point_positions_exact.push(point.position.clone());
            knot_frames.push(frame);
        }
        let tail_coordinate = match automation.clock {
            AutomationClock::Score => {
                plan.output.score_end_q.clone() - plan.output.score_start_q.clone()
            }
            AutomationClock::Seconds => {
                tempo
                    .score_end_seconds
                    .as_ref()
                    .expect("legacy clock")
                    .clone()
                    - tempo.origin_seconds.as_ref().expect("legacy clock").clone()
            }
        };
        let starts_by_end = !(tail_coordinate.clone() - at_exact.clone()).is_negative();
        let lane = AutomationRuntime {
            clock: automation.clock,
            at,
            at_exact: Some(at_exact),
            points,
            point_positions_exact,
            knot_frames,
            base,
            tail_value: 0.0,
            starts_by_end,
        };
        let tail_value = lane.value_at_exact(&tail_coordinate)?;
        runtimes.push((node, AutomationRuntime { tail_value, ..lane }));
    }
    let _ = rate;
    let lanes: Vec<_> = plan.automations().collect();
    let mut runtimes: Vec<_> = runtimes.into_iter().map(Some).collect();
    plan.automation_order(timing)
        .map_err(RenderError::Plan)?
        .into_iter()
        .map(|order| {
            let first = &lanes[order[0]];
            let node = runtimes[order[0]].as_ref().expect("one runtime per lane").0;
            let id = order
                .iter()
                .map(|&index| lanes[index].id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let parameter = first.target.port.clone();
            let lanes = order
                .iter()
                .map(|&index| runtimes[index].take().expect("one runtime per lane").1)
                .collect();
            Ok(AutomationBinding {
                id,
                node,
                parameter,
                lane: AutomationLanes::new(lanes),
            })
        })
        .collect()
}

fn default_parameter(processor: &Processor, parameter: &str) -> f64 {
    if let Some(value) = crate::plan::production_defaults(processor).get(parameter) {
        return value.to_f64().expect("bounded native default");
    }
    match (processor, parameter) {
        (Processor::Sine { .. }, "attack") => 0.005,
        (Processor::Sine { .. }, "release") => 0.080,
        (Processor::Sine { .. }, "level") => 0.2,
        (Processor::OnePole { .. }, "cutoff") => 1000.0,
        (Processor::Gain { .. }, "gain") => 1.0,
        (Processor::Fader { .. }, "level") => 0.0,
        (Processor::Pan, "pan") => 0.0,
        _ => 0.0,
    }
}

fn rational_f64(value: &Rational, what: &str) -> Result<f64> {
    // Convert the rational as a value. Converting numerator and denominator
    // independently can turn both into infinities even when their ratio is a
    // finite binary64 value.
    let output = value.to_f64().ok_or_else(|| {
        RenderError::Nonfinite(format!("{what} cannot be represented as binary64"))
    })?;
    if output.is_finite() {
        Ok(output)
    } else {
        Err(RenderError::Nonfinite(format!("{what} is nonfinite")))
    }
}

fn ceil_rational_to_i64(value: &Rational, what: &str) -> Result<i64> {
    let (quotient, remainder) = value.numer().div_rem(value.denom());
    let rounded = if remainder.is_zero() {
        quotient
    } else if value.is_positive() {
        quotient + BigInt::from(1u8)
    } else {
        quotient
    };
    rounded
        .to_i64()
        .ok_or_else(|| RenderError::RenderState(format!("{what} frame boundary overflows i64")))
}

/// Automation knots outside the finite render horizon only need an ordering
/// sentinel for selecting the active interval. Their exact rational position
/// is still used for local interpolation and tail freezing. Saturating here
/// avoids rejecting a valid plan merely because an irrelevant global seconds
/// anchor is beyond signed-64 frame range.
fn ceil_rational_saturating_to_i64(value: &Rational) -> i64 {
    let (quotient, remainder) = value.numer().div_rem(value.denom());
    let rounded = if remainder.is_zero() {
        quotient
    } else if value.is_positive() {
        quotient + BigInt::from(1u8)
    } else {
        quotient
    };
    rounded.to_i64().unwrap_or_else(|| {
        if rounded.is_negative() {
            i64::MIN
        } else {
            i64::MAX
        }
    })
}

/// One sample of the reference one-pole filter.  The state is updated only
/// after the output has been calculated, matching section 18.6 exactly.
pub fn one_pole_step(
    input: f64,
    previous: &mut f64,
    cutoff_hz: f64,
    sample_rate_hz: f64,
) -> Result<f64> {
    if !input.is_finite()
        || !previous.is_finite()
        || !cutoff_hz.is_finite()
        || !sample_rate_hz.is_finite()
        || sample_rate_hz <= 0.0
        || cutoff_hz <= 0.0
        || cutoff_hz >= sample_rate_hz / 2.0
    {
        return Err(RenderError::Nonfinite(
            "one-pole input, state, or parameter is invalid".into(),
        ));
    }
    let a = (-2.0 * std::f64::consts::PI * cutoff_hz / sample_rate_hz).exp();
    let output = (1.0 - a) * input + a * *previous;
    if !output.is_finite() {
        return Err(RenderError::Nonfinite(
            "one-pole output is nonfinite".into(),
        ));
    }
    *previous = output;
    Ok(output)
}

/// Cosine and sine of a pan angle. The interpreter and the JIT both call this
/// one function, never inlined, so the compiler cannot fuse the two calls into
/// a single `sincos` in only one of them and change the last bit.
#[inline(never)]
pub(crate) fn pan_gains(theta: f64) -> [f64; 2] {
    [theta.cos(), theta.sin()]
}

/// One sample of the equal-power mono-to-stereo pan reference processor.
pub fn pan_sample(input: f64, pan: f64) -> Result<[f64; 2]> {
    if !input.is_finite() || !pan.is_finite() {
        return Err(RenderError::Nonfinite(
            "pan input or parameter is nonfinite".into(),
        ));
    }
    let clamped = pan.clamp(-1.0, 1.0);
    let theta = (clamped + 1.0) * std::f64::consts::PI / 4.0;
    let [cos, sin] = pan_gains(theta);
    let output = [input * cos, input * sin];
    if output.iter().any(|sample| !sample.is_finite()) {
        return Err(RenderError::Nonfinite("pan output is nonfinite".into()));
    }
    Ok(output)
}

/// Add connection inputs left-to-right.  The caller should provide them in
/// unsigned UTF-8 connection-ID order; this helper intentionally does not
/// reorder an already resolved stream.
pub fn sum_samples(inputs: &[f64]) -> Result<f64> {
    let mut sum = 0.0;
    for input in inputs {
        if !input.is_finite() {
            return Err(RenderError::Nonfinite("sum input is nonfinite".into()));
        }
        sum += input;
    }
    if sum.is_finite() {
        Ok(sum)
    } else {
        Err(RenderError::Nonfinite("sum output is nonfinite".into()))
    }
}

/// Render selected ports in requested order while preserving the entire graph and sidechains.
pub fn render_ports_with_limits<F>(
    plan: &Plan,
    limits: &PlanLimits,
    ports: &[PortRef],
    callback: F,
) -> Result<()>
where
    F: FnMut(&[Vec<f64>]) -> Result<()>,
{
    DspEngine::new_with_limits(plan, limits)?.render_ports(ports, callback)
}

/// Render a legacy or version 3 plan using the shared DSP engine.
pub fn render_versioned<F>(plan: &VersionedPlan, callback: F) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    render_versioned_with_limits(plan, &PlanLimits::default(), callback)
}
/// Render a versioned plan under explicit caller resource limits.
pub fn render_versioned_with_limits<F>(
    plan: &VersionedPlan,
    limits: &PlanLimits,
    callback: F,
) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    DspEngine::new_versioned_with_limits(plan, limits)?.render(callback)
}
/// Render an opaque plan artifact using the shared engine.
pub fn render_artifact<F>(plan: &PlanArtifact, callback: F) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    render_artifact_with_limits(plan, &PlanLimits::default(), callback)
}
/// Render an artifact under explicit caller limits.
pub fn render_artifact_with_limits<F>(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    callback: F,
) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    DspEngine::new_artifact_with_limits(plan, limits)?.render(callback)
}
/// Capture selected artifact ports while retaining complete graph context.
pub fn render_ports_artifact_with_limits<F>(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    ports: &[PortRef],
    callback: F,
) -> Result<()>
where
    F: FnMut(&[Vec<f64>]) -> Result<()>,
{
    DspEngine::new_artifact_with_limits(plan, limits)?.render_ports(ports, callback)
}

/// Capture selected artifact ports, over `span` or the whole plan, with the
/// gain reduction of the dynamics processors in `taps`; see
/// [`DspEngine::render_ports_tapped`].
pub(crate) fn render_ports_artifact_tapped_with_limits<F>(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    ports: &[PortRef],
    taps: &[String],
    span: Option<RenderSpan>,
    callback: F,
) -> Result<()>
where
    F: FnMut(&[Vec<f64>], &[f64]) -> Result<()>,
{
    DspEngine::new_artifact_with_limits(plan, limits)?
        .render_ports_tapped(ports, taps, span, callback)
}

/// Capture selected artifact ports with dynamics taps while replacing the audio
/// output of `node_ids` via `fill(position, frame_index, dst)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_ports_artifact_tapped_with_node_replacements_and_limits<R, F>(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    ports: &[PortRef],
    taps: &[String],
    span: Option<RenderSpan>,
    node_ids: &[String],
    fill: R,
    callback: F,
) -> Result<()>
where
    R: FnMut(usize, u64, &mut [f64]) -> Result<()>,
    F: FnMut(&[Vec<f64>], &[f64]) -> Result<()>,
{
    DspEngine::new_artifact_with_limits(plan, limits)?
        .render_ports_tapped_with_node_replacements(ports, taps, span, node_ids, fill, callback)
}

/// Capture selected ports over a [`RenderSpan`] of a plan artifact.
pub fn render_ports_artifact_span_with_limits<F>(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    ports: &[PortRef],
    span: RenderSpan,
    callback: F,
) -> Result<()>
where
    F: FnMut(&[Vec<f64>]) -> Result<()>,
{
    DspEngine::new_artifact_with_limits(plan, limits)?.render_ports_span(ports, span, callback)
}

#[allow(dead_code)] // Retained as the shared crate-internal IO boundary.
pub(crate) fn render_view_with_limits<F>(
    plan: PlanView<'_>,
    limits: &PlanLimits,
    callback: F,
) -> Result<()>
where
    F: FnMut(&[f64]) -> Result<()>,
{
    DspEngine::new_for_view(plan, limits)?.render(callback)
}

/// Capture selected ports from a versioned plan using caller limits.
pub fn render_ports_versioned_with_limits<F>(
    plan: &VersionedPlan,
    limits: &PlanLimits,
    ports: &[PortRef],
    callback: F,
) -> Result<()>
where
    F: FnMut(&[Vec<f64>]) -> Result<()>,
{
    DspEngine::new_versioned_with_limits(plan, limits)?.render_ports(ports, callback)
}

fn timing_error(error: crate::music::MusicError) -> RenderError {
    RenderError::Plan(PlanError {
        code: error.code.as_str().into(),
        path: "timing".into(),
        message: error.message,
        span: None,
    })
}
fn saturating_frame(frame: BigInt) -> i64 {
    frame.to_i64().unwrap_or_else(|| {
        if frame.is_negative() {
            i64::MIN
        } else {
            i64::MAX
        }
    })
}

fn build_automation_v3(
    lane: &crate::plan::AutomationView<'_>,
    base: f64,
    timing: &TimingContext,
    tempo: &TempoRuntime,
    score_end: &Rational,
) -> Result<AutomationRuntime> {
    let anchor = match (lane.clock, lane.anchor) {
        (AutomationClock::Score, AutomationAnchorView::Score(q)) => {
            TimeValue::from_rational(q - &timing.origin).map_err(timing_error)?
        }
        (AutomationClock::Seconds, AutomationAnchorView::Score(q)) => {
            timing.relative_at_score(q, &Rational::zero())?
        }
        (AutomationClock::Seconds, AutomationAnchorView::Seconds(s)) => {
            timing.relative_at_seconds(s)?
        }
        _ => {
            return Err(RenderError::RenderState(
                "score clock requires score anchor".into(),
            ))
        }
    };
    let mut points = Vec::with_capacity(lane.points.len());
    let mut knot_frames = Vec::with_capacity(lane.points.len());
    for point in lane.points {
        // Form each local knot coordinate exactly before binary64 conversion.
        // A distant anchor and compensating point offset must not erase the
        // small rendered coordinate used for continuous interpolation.
        let (frame, position) = match (lane.clock, lane.anchor) {
            (AutomationClock::Score, AutomationAnchorView::Score(q)) => {
                let absolute_q = q + &point.position;
                (
                    timing.frame_at_score(&absolute_q, &Rational::zero(), tempo.rate_hz)?,
                    rational_f64(&(absolute_q - &timing.origin), "automation score position")?,
                )
            }
            (AutomationClock::Seconds, AutomationAnchorView::Score(q)) => {
                let coordinate = timing.relative_at_score(q, &point.position)?;
                (
                    timing.ceil_time(&coordinate, tempo.rate_hz)?,
                    timing.approximate_time(&coordinate)?,
                )
            }
            (AutomationClock::Seconds, AutomationAnchorView::Seconds(s)) => {
                let coordinate = timing.relative_at_seconds(&(s + &point.position))?;
                (
                    timing.ceil_time(&coordinate, tempo.rate_hz)?,
                    timing.approximate_time(&coordinate)?,
                )
            }
            _ => unreachable!("validated anchor"),
        };
        knot_frames.push(saturating_frame(frame));
        points.push(AutomationPointRuntime {
            position,
            value: rational_f64(&point.value, "automation value")?,
            shape: point.shape,
        });
    }
    let end = match lane.clock {
        AutomationClock::Score => {
            TimeValue::from_rational(score_end - &timing.origin).map_err(timing_error)?
        }
        AutomationClock::Seconds => timing.end.clone(),
    };
    let relative_end = end.difference(&anchor).map_err(timing_error)?;
    // Select the held tail interval by certified comparisons, not rounded
    // doubles or a ceil-frame proxy (which cannot distinguish subframe knots).
    let mut active = None;
    for (index, point) in lane.points.iter().enumerate() {
        let position = TimeValue::from_rational(point.position.clone()).map_err(timing_error)?;
        if timing.compare_times(&relative_end, &position)? != std::cmp::Ordering::Less {
            active = Some(index);
        } else {
            break;
        }
    }
    let tail_value = if let Some(index) = active {
        let left = &points[index];
        if index + 1 == points.len() || left.shape == Interpolation::Step {
            left.value
        } else {
            let delta = relative_end
                .add_offset(&(-lane.points[index].position.clone()))
                .map_err(timing_error)?;
            let width = &lane.points[index + 1].position - &lane.points[index].position;
            let u = (timing.approximate_time(&delta)?
                / rational_f64(&width, "automation interval")?)
            .clamp(0.0, 1.0);
            let right = &points[index + 1];
            match left.shape {
                Interpolation::Linear => left.value + (right.value - left.value) * u,
                Interpolation::Exponential => left.value * (right.value / left.value).powf(u),
                Interpolation::Step => unreachable!(),
            }
        }
    } else {
        base
    };
    if !tail_value.is_finite() {
        return Err(RenderError::Nonfinite(
            "automation tail is nonfinite".into(),
        ));
    }
    Ok(AutomationRuntime {
        clock: lane.clock,
        at: 0.0,
        at_exact: None,
        points,
        point_positions_exact: Vec::new(),
        knot_frames,
        base,
        tail_value,
        starts_by_end: active.is_some(),
    })
}

#[cfg(test)]
mod reset_bootstrap_tests {
    use super::*;
    use crate::bundle::SourceBundle;

    fn source(outer_reset: bool) -> SourceBundle {
        let outer = if outer_reset {
            r#"
node cure { type = "core.constant/1"; params = { value = 1; }; }
modulate cure_phase { from = &cure:out; target = &sound.params.phase; amount = -1/2; }
"#
        } else {
            ""
        };
        SourceBundle::new(
            "reset-bootstrap.maac",
            format!(
                r#"maac 1;
project bootstrap {{ score = [0q, 1/48000q]; tail = 0s; rate = 48000Hz; tempo = &clock; meter = &metre; output = &sound:out; }}
tempo clock {{ points = [(0q, 60bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
instrument local {{
 channels = 1;
 voice v {{
  channels = 1; amplitude = &amp; output = &osc:out;
  node amp {{ type = "synth.adsr/1"; params = {{ attack = 0s; decay = 0s; sustain = 1; release = 0s; }}; }}
  node osc {{ type = "synth.sine/1"; params = {{ frequency = 0Hz; }}; }}
 }}
 shared fx {{
  channels = 1; output = &target:out;
  node source {{ type = "synth.lfo/1"; params = {{ frequency = 0Hz; phase = 1/4; level = 1; }}; }}
  node target {{ type = "synth.lfo/1"; params = {{ frequency = 0Hz; phase = 0; level = 1; }}; }}
  modulate internal_phase {{ from = &source:out; to = &target.params.phase; depth = 1/4; }}
 }}
 control phase {{ target = &fx.target.params.phase; default = 1; }}
 control source_level {{ target = &fx.source.params.level; default = 1; }}
}}
node sound {{ instrument = &local; params = {{ phase = 1; source_level = 1; }}; config = {{ voices = 1; }}; }}
curve source_level_values {{ clock = score; points = [(0q, 0, step), (1/48000q, 0, step)]; }}
automation source_level_at_origin {{ target = &sound.params.source_level; curve = &source_level_values; at = 0q; }}
{outer}"#
            ),
        )
    }

    #[test]
    fn outer_reset_capture_precedes_internal_reset_construction() {
        let plan = crate::compiler::compile_bundle_artifact(&source(true)).unwrap();
        let mut engine = DspEngine::new_artifact(&plan).unwrap();
        let mut samples = Vec::new();
        engine
            .render(|frame| {
                samples.push(frame[0]);
                Ok(())
            })
            .unwrap();
        assert_eq!(samples.len(), 1);
        assert!((samples[0] + 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn instrument_without_outer_reset_keeps_eager_error_timing() {
        let plan = crate::compiler::compile_bundle_artifact(&source(false)).unwrap();
        let error = match DspEngine::new_artifact(&plan) {
            Ok(_) => panic!("invalid internal reset capture unexpectedly prepared"),
            Err(error) => error,
        };
        assert_eq!(error.code(), "E_RANGE");
    }
}

#[cfg(test)]
mod delay_scheduler_tests {
    use super::*;

    #[test]
    fn published_delay_outputs_do_not_constrain_zero_delay_node_order() {
        let nodes = vec![
            NodeState::new("z_delay".into(), Processor::delay(1, 1), 48_000.0, None).unwrap(),
            NodeState::new("a_consumer".into(), Processor::gain(1), 48_000.0, None).unwrap(),
            NodeState::new("b_independent".into(), Processor::gain(1), 48_000.0, None).unwrap(),
        ];
        let connections = vec![ConnectionRuntime {
            id: "delay_consumer".into(),
            from: 0,
            from_piece: None,
            to: 1,
            to_port: "in".into(),
        }];
        let order = stable_topological_order(&nodes, &connections, &[]).unwrap();
        let processing = order
            .into_iter()
            .filter(|index| nodes[*index].delay.is_none())
            .map(|index| nodes[index].id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(processing, ["a_consumer", "b_independent"]);
    }
}

#[cfg(test)]
mod node_freeze_tests {
    use super::*;

    fn group_plan() -> Plan {
        let source = r#"maac 1;
project p { score=[0q,1/100q]; rate=48000Hz; tempo=&t; meter=&m; output=&sum:out; tail=0s; requires=["maac.production/1"]; }
tempo t { points=[(0q,120bpm,step)]; }
meter m { points=[(0q,4,4)]; }
node sine_a { type="core.sine/1"; params={attack=0s;release=0s;level=0.2;}; }
node sine_b { type="core.sine/1"; params={attack=0s;release=0s;level=0.1;}; }
node fx_a { type="fx.eq/1"; config={channels=1;mode=low_pass;}; params={frequency=12000Hz;q=1/2;}; }
node fx_b { type="fx.reverb/1"; config={channels=1;}; params={mix=0;}; }
node sum { type="core.sum/1"; config={channels=1;}; }
connect input_a { from=&sine_a:out; to=&fx_a:in; }
connect input_b { from=&sine_b:out; to=&fx_b:in; }
connect output_a { from=&fx_a:out; to=&sum:in; }
connect output_b { from=&fx_b:out; to=&sum:in; }
pattern phrase { length=1/100q; note n {at=0q;dur=1/100q;pitch=A4;velocity=1;} }
track notes_a { target=&sine_a:events; }
track notes_b { target=&sine_b:events; }
place play_a { pattern=&phrase;track=&notes_a;at=0q; }
place play_b { pattern=&phrase;track=&notes_b;at=0q; }
"#;
        crate::compile(&crate::parse(source).unwrap()).unwrap()
    }

    fn group_boundaries() -> [PortRef; 2] {
        [
            PortRef::new("fx_b", "out").unwrap(),
            PortRef::new("fx_a", "out").unwrap(),
        ]
    }

    #[test]
    fn group_capture_and_replay_use_canonical_order_and_skip_processors() {
        let plan = group_plan();
        let boundaries = group_boundaries();
        let mut engine = DspEngine::new(&plan).unwrap();
        assert_eq!(
            engine.validate_node_freeze_group(&boundaries).unwrap(),
            vec![
                (PortRef::new("fx_a", "out").unwrap(), 1),
                (PortRef::new("fx_b", "out").unwrap(), 1),
            ]
        );
        let mut captured = Vec::new();
        engine
            .render_node_freeze_group(&boundaries, |outputs| {
                assert_eq!(outputs.len(), 2);
                assert_eq!(outputs[0].len(), 1);
                assert_eq!(outputs[1].len(), 1);
                captured.push([outputs[0][0], outputs[1][0]]);
                Ok(())
            })
            .unwrap();
        assert!(captured.iter().any(|samples| samples[0] != samples[1]));
        let mut ordinary = Vec::new();
        engine
            .render(|frame| {
                ordinary.push(frame[0]);
                Ok(())
            })
            .unwrap();
        assert_eq!(ordinary.len(), captured.len());
        for (output, selected) in ordinary.iter().zip(&captured) {
            assert_eq!(*output, selected[0] + selected[1]);
        }
        let mut replay = Vec::new();
        engine
            .render_with_node_replacements(
                &boundaries,
                |index, frame, output| {
                    output[0] = captured[frame as usize][index];
                    Ok(())
                },
                |frame| {
                    replay.push(frame[0]);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(replay, ordinary);
        let eq_index = engine.node_indices["fx_a"];
        let mut fresh = Eq::new(1, crate::production_eq::EqMode::LowPass).unwrap();
        assert_eq!(
            engine.nodes[eq_index]
                .eq
                .as_mut()
                .unwrap()
                .process(&[1.0], 12_000.0, 0.5, 0.0)
                .unwrap(),
            fresh.process(&[1.0], 12_000.0, 0.5, 0.0).unwrap()
        );
        let mut altered = Vec::new();
        engine
            .render_with_node_replacements(
                &boundaries,
                |index, frame, output| {
                    output[0] = frame as f64 + index as f64;
                    Ok(())
                },
                |frame| {
                    altered.push(frame[0]);
                    Ok(())
                },
            )
            .unwrap();
        for (frame, output) in altered.iter().enumerate() {
            assert_eq!(*output, frame as f64 * 2.0 + 1.0);
        }
    }

    #[test]
    fn group_rejects_duplicates_dependencies_and_aggregate_work() {
        let plan = group_plan();
        let boundaries = group_boundaries();
        let engine = DspEngine::new(&plan).unwrap();
        assert_eq!(
            engine
                .validate_node_freeze_group(&[boundaries[0].clone(), boundaries[0].clone()])
                .unwrap_err()
                .code(),
            "E_RENDER_STATE"
        );
        assert_eq!(
            engine
                .validate_node_freeze_group(&boundaries[..1])
                .unwrap_err()
                .code(),
            "E_RENDER_STATE"
        );

        // Reversing caller order cannot hide a directed dependency.
        let mut dependent = plan.clone();
        dependent
            .connections
            .iter_mut()
            .find(|edge| edge.id == "input_b")
            .unwrap()
            .from = PortRef::new("fx_a", "out").unwrap();
        let dependent_engine = DspEngine::new(&dependent).unwrap();
        for order in [
            boundaries.clone(),
            [boundaries[1].clone(), boundaries[0].clone()],
        ] {
            assert_eq!(
                dependent_engine
                    .validate_node_freeze_group(&order)
                    .unwrap_err()
                    .code(),
                "E_RENDER_STATE"
            );
        }

        let baseline = plan.view().execution_work(&PlanLimits::default()).unwrap();
        let limits = PlanLimits {
            max_execution_work: baseline + plan.output.total_frames * 2 - 1,
            ..PlanLimits::default()
        };
        let mut limited = DspEngine::new_with_limits(&plan, &limits).unwrap();
        assert_eq!(
            limited
                .render_node_freeze_group(&boundaries, |_| Ok(()))
                .unwrap_err()
                .code(),
            "E_RESOURCE_LIMIT"
        );
        assert_eq!(
            limited
                .render_with_node_replacements(&boundaries, |_, _, _| Ok(()), |_| Ok(()))
                .unwrap_err()
                .code(),
            "E_RESOURCE_LIMIT"
        );
    }

    fn plan(kind: &str, config: &str, params: &str) -> Plan {
        let source = format!(
            r#"maac 1;
project p {{ score=[0q,1/100q]; rate=48000Hz; tempo=&t; meter=&m; output=&gain:out; tail=0s; requires=["maac.production/1"]; }}
tempo t {{ points=[(0q,120bpm,step)]; }}
meter m {{ points=[(0q,4,4)]; }}
node sine {{ type="core.sine/1"; params={{attack=0s;release=0s;level=0.2;}}; }}
node fx {{ type="{kind}"; config={{{config}}}; params={{{params}}}; }}
node gain {{ type="core.gain/1"; config={{channels=1;}}; params={{gain=2;}}; }}
connect input {{ from=&sine:out; to=&fx:in; }}
connect downstream {{ from=&fx:out; to=&gain:in; }}
pattern phrase {{ length=1/100q; note n {{at=0q;dur=1/100q;pitch=A4;velocity=1;}} }}
track notes {{ target=&sine:events; }}
place play {{ pattern=&phrase;track=&notes;at=0q; }}
"#
        );
        crate::compile(&crate::parse(&source).unwrap()).unwrap()
    }

    #[test]
    fn native_boundary_capture_and_replacement_preserve_downstream_execution() {
        for (kind, config, params) in [
            (
                "fx.eq/1",
                "channels=1;mode=low_pass;",
                "frequency=12000Hz;q=1/2;",
            ),
            ("fx.compressor/1", "channels=1;", "ratio=1;"),
            ("fx.reverb/1", "channels=1;", "mix=0;"),
        ] {
            let plan = plan(kind, config, params);
            let boundary = PortRef::new("fx", "out").unwrap();
            let mut engine = DspEngine::new(&plan).unwrap();
            assert_eq!(engine.validate_node_freeze_boundary(&boundary).unwrap(), 1);
            let mut captured = Vec::new();
            engine
                .render_node_freeze_boundary(&boundary, |frame| {
                    captured.push(frame[0]);
                    Ok(())
                })
                .unwrap();
            assert!(captured.iter().any(|sample| *sample != 0.0));
            let mut ordinary = Vec::new();
            engine
                .render(|frame| {
                    ordinary.push(frame[0]);
                    Ok(())
                })
                .unwrap();
            assert_eq!(ordinary.len(), captured.len());
            for (output, effect) in ordinary.iter().zip(&captured) {
                assert_eq!(*output, 2.0 * effect);
            }

            let mut replay = Vec::new();
            engine
                .render_with_node_replacement(
                    &boundary,
                    |index, frame| {
                        frame[0] = captured[index as usize];
                        Ok(())
                    },
                    |frame| {
                        replay.push(frame[0]);
                        Ok(())
                    },
                )
                .unwrap();
            assert_eq!(replay, ordinary);

            let mut altered = Vec::new();
            engine
                .render_with_node_replacement(
                    &boundary,
                    |index, frame| {
                        frame[0] = index as f64 / 1024.0;
                        Ok(())
                    },
                    |frame| {
                        altered.push(frame[0]);
                        Ok(())
                    },
                )
                .unwrap();
            for (index, sample) in altered.iter().enumerate() {
                assert_eq!(*sample, 2.0 * (index as f64 / 1024.0));
            }
        }
    }

    #[test]
    fn replacement_skips_effect_state_and_rejects_invalid_samples() {
        let plan = plan(
            "fx.eq/1",
            "channels=1;mode=low_pass;",
            "frequency=12000Hz;q=1/2;",
        );
        let boundary = PortRef::new("fx", "out").unwrap();
        let mut engine = DspEngine::new(&plan).unwrap();
        for final_node in ["fx", "sine"] {
            let mut outside_boundary = plan.clone();
            outside_boundary.output.output = PortRef::new(final_node, "out").unwrap();
            let engine = DspEngine::new(&outside_boundary).unwrap();
            assert_eq!(
                engine
                    .validate_node_freeze_boundary(&boundary)
                    .unwrap_err()
                    .code(),
                "E_RENDER_STATE"
            );
        }
        for invalid in [
            PortRef::new("sine", "out").unwrap(),
            PortRef::new("gain", "out").unwrap(),
            PortRef::new("fx", "in").unwrap(),
            PortRef::new("absent", "out").unwrap(),
        ] {
            assert_eq!(
                engine
                    .validate_node_freeze_boundary(&invalid)
                    .unwrap_err()
                    .code(),
                "E_RENDER_STATE"
            );
        }
        engine
            .render_with_node_replacement(
                &boundary,
                |_, frame| {
                    frame[0] = 0.0;
                    Ok(())
                },
                |_| Ok(()),
            )
            .unwrap();
        let index = engine.node_indices["fx"];
        let mut fresh = Eq::new(1, crate::production_eq::EqMode::LowPass).unwrap();
        assert_eq!(
            engine.nodes[index]
                .eq
                .as_mut()
                .unwrap()
                .process(&[1.0], 12_000.0, 0.5, 0.0)
                .unwrap(),
            fresh.process(&[1.0], 12_000.0, 0.5, 0.0).unwrap()
        );

        let mut calls = 0;
        let error = engine
            .render_with_node_replacement(
                &boundary,
                |_, frame| {
                    frame[0] = f64::NAN;
                    Ok(())
                },
                |_| {
                    calls += 1;
                    Ok(())
                },
            )
            .unwrap_err();
        assert_eq!(error.code(), "E_NONFINITE");
        assert_eq!(calls, 0);
    }

    #[test]
    fn the_gain_reduction_tap_leaves_the_audio_unchanged() {
        for (kind, params) in [
            (
                "fx.compressor/1",
                "threshold=-30dB;ratio=4;knee=0dB;attack=0s;release=0s;makeup=6dB;",
            ),
            ("fx.limiter/1", "gain=12dB;ceiling=-6dB;release=100ms;"),
        ] {
            let plan = plan(kind, "channels=1;", params);
            let ports = [plan.output.output.clone()];
            let mut plain = Vec::new();
            DspEngine::new(&plan)
                .unwrap()
                .render_ports(&ports, |frames| {
                    plain.push(frames[0][0].to_bits());
                    Ok(())
                })
                .unwrap();
            let mut tapped = Vec::new();
            let mut reductions = Vec::new();
            let mut engine = DspEngine::new(&plan).unwrap();
            engine
                .render_ports_tapped(&ports, &["fx".into()], None, |frames, taps| {
                    tapped.push(frames[0][0].to_bits());
                    reductions.push(taps[0]);
                    Ok(())
                })
                .unwrap();
            assert_eq!(tapped, plain, "{kind}");
            assert!(reductions.iter().all(|r| *r >= 0.0), "{kind}");
            assert!(reductions.iter().any(|r| *r > 3.0), "{kind}");
            let error = engine
                .render_ports_tapped(&ports, &["gain".into()], None, |_, _| Ok(()))
                .unwrap_err();
            assert_eq!(error.code(), "E_RENDER_STATE");
        }
    }
}

#[cfg(test)]
mod stable_until_tests {
    use super::*;

    fn lane(knots: &[(i64, f64, Interpolation)]) -> AutomationRuntime {
        AutomationRuntime {
            clock: AutomationClock::Seconds,
            at: 0.0,
            at_exact: None,
            points: knots
                .iter()
                .map(|&(frame, value, shape)| AutomationPointRuntime {
                    position: frame as f64,
                    value,
                    shape,
                })
                .collect(),
            point_positions_exact: Vec::new(),
            knot_frames: knots.iter().map(|knot| knot.0).collect(),
            base: 0.5,
            tail_value: 0.0,
            starts_by_end: true,
        }
    }

    const END: u64 = 1000;

    #[test]
    fn holds_before_the_first_knot_and_in_step_segments() {
        use Interpolation::{Linear, Step};
        let lane = lane(&[(100, 1.0, Step), (300, 2.0, Linear), (400, 3.0, Step)]);
        assert_eq!(lane.stable_until(0, END), 100);
        assert_eq!(lane.stable_until(99, END), 100);
        assert_eq!(lane.stable_until(100, END), 300);
        assert_eq!(lane.stable_until(299, END), 300);
    }

    #[test]
    fn a_ramp_never_looks_ahead() {
        use Interpolation::{Exponential, Linear, Step};
        let lane = lane(&[
            (100, 1.0, Linear),
            (300, 2.0, Exponential),
            (400, 3.0, Step),
        ]);
        assert_eq!(lane.stable_until(100, END), 101);
        assert_eq!(lane.stable_until(250, END), 251);
        assert_eq!(lane.stable_until(300, END), 301);
    }

    #[test]
    fn the_last_value_holds_to_the_end_and_the_tail_forever() {
        use Interpolation::Step;
        let lane = lane(&[(100, 1.0, Step), (400, 3.0, Step)]);
        assert_eq!(lane.stable_until(400, END), END);
        assert_eq!(lane.stable_until(999, END), END);
        assert_eq!(lane.stable_until(END, END), u64::MAX);
    }

    #[test]
    fn a_step_segment_stops_at_the_end_of_the_score() {
        use Interpolation::Step;
        let lane = lane(&[(100, 1.0, Step), (5000, 3.0, Step)]);
        assert_eq!(lane.stable_until(100, END), END);
    }

    #[test]
    fn several_lanes_stop_where_the_next_one_starts() {
        use Interpolation::Step;
        let first = lane(&[(100, 1.0, Step), (200, 2.0, Step)]);
        let second = lane(&[(500, 4.0, Step), (600, 5.0, Step)]);
        let lanes = AutomationLanes::new(vec![first, second]);
        assert_eq!(lanes.stable_until(0, END), 100);
        assert_eq!(lanes.stable_until(200, END), 500);
        assert_eq!(lanes.stable_until(500, END), 600);
        assert_eq!(lanes.stable_until(600, END), END);
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    fn plan() -> Plan {
        let source = r#"maac 1;
project p { score=[0q,1/50q]; rate=48000Hz; tempo=&t; meter=&m; output=&s:out; tail=0s; requires=["maac.production/1"]; }
tempo t { points=[(0q,120bpm,step)]; }
meter m { points=[(0q,4,4)]; }
node a { type="core.sine/1"; params={attack=0s;release=0s;level=0.2;}; }
node s { type="core.sum/1"; config={channels=1;}; }
connect c { from=&a:out; to=&s:in; }
pattern phrase { length=1/50q; note n {at=0q;dur=1/50q;pitch=A4;velocity=1;} }
track notes { target=&a:events; }
place play { pattern=&phrase;track=&notes;at=0q; }
"#;
        crate::compile(&crate::parse(source).unwrap()).unwrap()
    }

    /// A restored engine must not lay down checkpoints of its own while it
    /// resumes: nothing could reach them, and they would pile up.
    #[test]
    fn a_resumed_render_takes_no_checkpoints() {
        let plan = plan();
        let mut engine = DspEngine::new(&plan).unwrap();
        let checkpoints = engine.render_with_checkpoints(64, |_| Ok(())).unwrap();
        assert!(checkpoints.len() >= 2, "plan too short for the test");
        let total = plan.output.total_frames;
        let mut restored = DspEngine::new(&plan).unwrap();
        restored.checkpoint_rule = CheckpointRule::Every(64);
        restored.restore_from(&checkpoints[0]).unwrap();
        assert!(matches!(restored.checkpoint_rule, CheckpointRule::Off));
        restored
            .render_span(
                RenderSpan {
                    start: checkpoints[0].frame(),
                    end: total,
                },
                |_| Ok(()),
            )
            .unwrap();
        assert!(restored.checkpoints.is_empty());
    }

    #[test]
    fn pruned_multi_port_replacement_matches_unpruned_bit_for_bit() {
        let src = r#"maac 1;
project p {
  score = [0q, 1/4q];
  rate = 48000Hz;
  tail = 1/20s;
  tempo = &t;
  meter = &m;
  output = &master:out;
  requires = ["maac.production/1"];
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node a { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.4; }; }
node b { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.3; }; }
node pan_a { type = "core.pan/1"; params = { pan = -0.3; }; }
node pan_b { type = "core.pan/1"; params = { pan = 0.3; }; }
node bus_a { type = "fx.eq/1"; config = { channels = 2; mode = high_pass; }; params = { frequency = 120Hz; q = 0.707; }; }
node bus_b { type = "core.delay/1"; config = { channels = 2; frames = 4; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
node glue { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.85; }; }
node master { type = "fx.eq/1"; config = { channels = 2; mode = low_pass; }; params = { frequency = 8000Hz; q = 0.707; }; }
connect c1 { from = &a:out; to = &pan_a:in; }
connect c2 { from = &b:out; to = &pan_b:in; }
connect c3 { from = &pan_a:out; to = &bus_a:in; }
connect c4 { from = &pan_b:out; to = &bus_b:in; }
connect c5 { from = &bus_a:out; to = &mix:in; }
connect c6 { from = &bus_b:out; to = &mix:in; }
connect c7 { from = &mix:out; to = &glue:in; }
connect c8 { from = &glue:out; to = &master:in; }
pattern pa { length = 1/4q; note n { at = 0q; dur = 1/4q; pitch = A4; velocity = 0.8; } }
pattern pb { length = 1/4q; note n { at = 0q; dur = 1/4q; pitch = E5; velocity = 0.7; } }
track ta { target = &a:events; }
track tb { target = &b:events; }
place pla { pattern = &pa; track = &ta; at = 0q; }
place plb { pattern = &pb; track = &tb; at = 0q; }
"#;
        let bundle = crate::SourceBundle::new("main.maac", src);
        let plan = crate::compile_bundle_artifact(&bundle).unwrap();
        let total = plan.output().total_frames;
        let span = RenderSpan {
            start: 0,
            end: total,
        };

        let mut engine = DspEngine::new_artifact(&plan).unwrap();
        assert!(engine.node_reaches("bus_a", "glue"));
        assert!(engine.node_reaches("bus_b", "master"));
        assert!(!engine.node_reaches("bus_a", "bus_b"));
        assert!(!engine.node_reaches("bus_b", "bus_a"));

        let repl_ids = vec!["a".to_string()];
        let ext_a: Vec<f64> = (0..total).map(|f| 0.25 * (f as f64 * 0.09).sin()).collect();
        let ports = [
            PortRef::new("bus_a", "out").unwrap(),
            PortRef::new("bus_b", "out").unwrap(),
        ];

        // 1) Multi-port pruned capture vs unpruned capture must be bit-identical on every f64.
        let mut pruned_a = Vec::new();
        let mut pruned_b = Vec::new();
        engine
            .render_ports_span_with_node_replacements(
                &ports,
                span,
                &repl_ids,
                |pos, f, dst| {
                    assert_eq!(pos, 0);
                    dst[0] = ext_a[f as usize];
                    Ok(())
                },
                |outs| {
                    pruned_a.extend_from_slice(&outs[0]);
                    pruned_b.extend_from_slice(&outs[1]);
                    Ok(())
                },
            )
            .unwrap();

        let mut unpruned_a = Vec::new();
        let mut unpruned_b = Vec::new();
        engine
            .render_ports_tapped_with_node_replacements(
                &ports,
                &[],
                Some(span),
                &repl_ids,
                |pos, f, dst| {
                    assert_eq!(pos, 0);
                    dst[0] = ext_a[f as usize];
                    Ok(())
                },
                |outs, _| {
                    unpruned_a.extend_from_slice(&outs[0]);
                    unpruned_b.extend_from_slice(&outs[1]);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(pruned_a.len(), unpruned_a.len());
        assert_eq!(pruned_b.len(), unpruned_b.len());
        for (x, y) in pruned_a.iter().zip(&unpruned_a) {
            assert_eq!(x.to_bits(), y.to_bits());
        }
        for (x, y) in pruned_b.iter().zip(&unpruned_b) {
            assert_eq!(x.to_bits(), y.to_bits());
        }

        // 2) Replacing `glue` and capturing `master:out` (pruning everything upstream of `glue`)
        //    must match unpruned `master:out` bit-for-bit.
        let glue_ext: Vec<f64> = (0..total * 2)
            .map(|i| 0.3 * (i as f64 * 0.07).cos())
            .collect();
        let glue_ids = vec!["glue".to_string()];
        let master_port = PortRef::new("master", "out").unwrap();
        let mut pruned_m = Vec::new();
        engine
            .render_port_span_with_node_replacements(
                &master_port,
                span,
                &glue_ids,
                |_, f, dst| {
                    let i = f as usize * 2;
                    dst[0] = glue_ext[i];
                    dst[1] = glue_ext[i + 1];
                    Ok(())
                },
                |out| {
                    pruned_m.extend_from_slice(out);
                    Ok(())
                },
            )
            .unwrap();
        let mut unpruned_m = Vec::new();
        engine
            .render_ports_tapped_with_node_replacements(
                std::slice::from_ref(&master_port),
                &[],
                Some(span),
                &glue_ids,
                |_, f, dst| {
                    let i = f as usize * 2;
                    dst[0] = glue_ext[i];
                    dst[1] = glue_ext[i + 1];
                    Ok(())
                },
                |outs, _| {
                    unpruned_m.extend_from_slice(&outs[0]);
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(pruned_m.len(), unpruned_m.len());
        for (x, y) in pruned_m.iter().zip(&unpruned_m) {
            assert_eq!(x.to_bits(), y.to_bits());
        }
    }
}
