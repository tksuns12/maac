//! `maac analyze`: listening tools for AI producers.
//!
//! One render taps the project output and every source port that reaches it.
//! The report gives section-aware measurements named by authored IDs, a short
//! findings list, and optional spectrogram and piano-roll images. It never
//! changes the source, and the language and plan formats are unchanged. See
//! `docs/analyze.md`.

mod beat;
mod dynamics;
mod image;
mod lead;
mod meter;
mod notes;

pub use dynamics::Dynamics;
pub use lead::{LeadNote, LeadSummary};
pub use notes::{NoteReport, NoteSummary};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use num_traits::{ToPrimitive, Zero};
use serde::Serialize;

use crate::exact::Rational;
use crate::music::MeterMap;
use crate::plan::{
    AutomationAnchorView, AutomationClock, EventKind, EventView, Interpolation, PitchExpression,
    PlanError, PlanLimits, PlanView, PortRef, Processor, ProcessorView,
};
use crate::plan_artifact::PlanArtifact;
use crate::plan_v3::TimingContext;

use image::{Mark, Spectrogram};
use meter::{
    band_energy, block_range_lu, db_power, floor_blocks, floor_energy, floor_loudness, loudness_of,
    measures, presence, Block, SourceMeter,
};

pub const SCHEMA: &str = "maac.analysis-report/1";
pub const PROFILE: &str = "maac.analyze.default/10";
pub const BANDS: &str = "maac.analyze.octave-bands/1";
pub const BAND_CENTERS_HZ: [f64; 10] = [
    31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

// Findings profile `maac.analyze.default/10`: stated limits, not taste.
const TRUE_PEAK_LIMIT_DBTP: f64 = -1.0;
const LOUDNESS_JUMP_LU: f64 = 6.0;
const BALANCE_LIMIT_DB: f64 = 3.0;
const MONO_LOSS_LIMIT_DB: f64 = -6.0;
/// Stereo findings ignore passages quieter than this.
const AUDIBLE_RMS_DBFS: f64 = -50.0;
const DOMINANCE_DB: f64 = 9.0;
/// Dominance is checked from 125 Hz through 4 kHz, in bands within this many
/// dB of the output's strongest band, against sources holding at least 2% of
/// the band.
const DOMINANCE_BANDS: std::ops::Range<usize> = 2..8;
const DOMINANCE_BAND_FLOOR_DB: f64 = -12.0;
const DOMINANCE_MIN_SHARE: f64 = 0.02;
const MAX_FINDINGS: usize = 50;
/// A section mixes swing feels when one part plays at least this many
/// straight off-beat eighths (x + 1/2q) and another this many swung ones
/// (x + 2/3q).
const GROOVE_MIN_ONSETS: usize = 4;
/// A stem is steady when its block range is at most this many LU and it is
/// above -70 LUFS in at least this fraction of the section's blocks.
const NOISE_MAX_RANGE_LU: f64 = 6.0;
const NOISE_MIN_PRESENCE: f64 = 0.9;
/// In the output's floor blocks, a steady stem is exposed when it supplies at
/// least this share of its mix point's energy in a band within
/// `NOISE_BAND_SPAN_DB` of the mix point's strongest band...
const NOISE_MIN_SHARE: f64 = 0.1;
const NOISE_BAND_SPAN_DB: f64 = 30.0;
/// ...and the stem's estimated loudness at the output in those blocks is
/// above this.
const NOISE_AUDIBLE_LUFS: f64 = -50.0;
/// A note is silent when its target's K-weighted loudness over the note is
/// at most this.
const SILENT_NOTE_LUFS: f64 = -70.0;
/// A note is buried when its target holds at most this share of its mix
/// point in the written pitch's octave band (broadband for a hit), in dB.
const BURIED_NOTE_DB: f64 = -20.0;
/// A lone note sounds off its written pitch beyond this many cents.
const PITCH_LIMIT_CENTS: f64 = 50.0;
/// A lead is under its accompaniment in a section when the median of its
/// notes' margins is at most this many dB. The owner's listening round put it
/// between a lead that still led (-7.2 dB) and one that was buried (-10.1 dB).
const LEAD_UNDER_DB: f64 = -8.5;
/// ...over at least this many of the lead's notes in the section.
const LEAD_MIN_NOTES: usize = 4;
/// A keyed compressor pumps a section when it takes at least this many dB.
/// "Afterlight"'s pump takes 4 to 15 dB from its drops; the bass ducking in
/// `examples/production.maac` takes under 1 dB.
const PUMP_MIN_REDUCTION_DB: f64 = 3.0;
/// A pump is heard when the output's beat dip reaches this many dB. In T5
/// the owner heard no pump in drops that dip 4.7 to 5.8 dB and liked pumps
/// at 12.1 to 13.0 dB; the trials' songs without a pump dip at most 5.6 dB.
const PUMP_HEARD_DB: f64 = 8.0;
/// Below 120 Hz on the stereo project output, side energy above -6 dB relative
/// to mid or L/R correlation below +0.5 indicates muddy/phase-cancelling bass.
const LOW_END_SIDE_LIMIT_DB: f64 = -6.0;
const LOW_END_CORRELATION_MIN: f64 = 0.5;
/// An explicit climax section (e.g. `final_chorus`) sitting at least this many
/// LU below an earlier non-climax section triggers an informational notice.
const CLIMAX_DIP_LU: f64 = 1.0;

/// How the piece is divided into sections.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionMode {
    /// Regions when the source has any, otherwise 4-bar blocks.
    Auto,
    Regions,
    Bars(u32),
    /// No sections; only whole-piece measurements.
    Whole,
}

impl SectionMode {
    pub fn parse(text: &str) -> Result<Self, AnalyzeError> {
        match text {
            "auto" => Ok(Self::Auto),
            "regions" => Ok(Self::Regions),
            "whole" => Ok(Self::Whole),
            _ => text
                .strip_prefix("bars:")
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| *n > 0)
                .map(Self::Bars)
                .ok_or_else(|| {
                    AnalyzeError::new(
                        "E_USAGE",
                        "--section must be auto, regions, whole, or bars:N with N >= 1",
                    )
                }),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AnalyzeOptions {
    pub sections: SectionMode,
    /// Analyse only this score window instead of the whole piece.
    pub window: Option<Window>,
    /// With a window: start rendering this many seconds before it, from
    /// reset state, instead of at the start of the piece. Faster, but only
    /// approximate; see [`crate::dsp::RenderSpan`].
    pub preroll_seconds: Option<f64>,
    /// Ports to analyse besides the project output; empty selects every
    /// output port that reaches it.
    pub sources: Vec<PortRef>,
    /// Write spectrogram and piano-roll PNGs here.
    pub images: Option<PathBuf>,
    /// Replace existing image files.
    pub force: bool,
    /// List every measured note in the report.
    pub notes: bool,
    /// Parts meant to lead, each compared with the rest of its mix point.
    pub leads: Vec<PortRef>,
}

impl Default for AnalyzeOptions {
    fn default() -> Self {
        Self {
            sections: SectionMode::Auto,
            window: None,
            preroll_seconds: None,
            sources: Vec::new(),
            images: None,
            force: false,
            notes: false,
            leads: Vec::new(),
        }
    }
}

/// Optional WAV output written during the same render pass as analysis.
#[derive(Clone, Debug)]
pub struct AnalyzeWavExport {
    pub path: PathBuf,
    pub format: crate::export::WavFormat,
    pub force: bool,
    pub loop_wrap: bool,
}

/// Summary of the WAV file written during a single-pass `--write-wav` analysis.
#[derive(Clone, Debug, Serialize)]
pub struct WrittenWav {
    pub path: String,
    pub format: &'static str,
    pub frames: u64,
    pub channels: u8,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub loop_wrapped: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct AnalyzeError {
    pub code: String,
    pub message: String,
}

impl AnalyzeError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    fn plan(failure: PlanError) -> Self {
        Self::new(
            &failure.code,
            format!("{}: {}", failure.path, failure.message),
        )
    }

    fn export(failure: crate::export::ExportError) -> Self {
        let code = failure.code().to_owned();
        let raw = failure.to_string();
        let message = raw
            .strip_prefix(&code)
            .and_then(|rest| rest.strip_prefix(": ").or_else(|| rest.strip_prefix(' ')))
            .unwrap_or(&raw)
            .to_owned();
        Self { code, message }
    }
}

impl fmt::Display for AnalyzeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for AnalyzeError {}

#[derive(Clone, Debug, Serialize)]
pub struct AnalysisReport {
    pub schema: &'static str,
    pub profile: &'static str,
    pub loudness_analyzer: &'static str,
    pub true_peak_profile: &'static str,
    pub bands: &'static str,
    pub band_centers_hz: Vec<f64>,
    pub plan_sha256: String,
    pub sample_rate_hz: u32,
    pub frames: u64,
    pub seconds: f64,
    /// Measurements aggregate blocks of this many frames (100 ms).
    pub block_frames: u64,
    pub findings: Vec<Finding>,
    #[serde(skip_serializing_if = "is_zero")]
    pub findings_omitted: usize,
    pub sections: Vec<Section>,
    pub sources: Vec<SourceReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageFile>,
    /// Every measured note, with `--notes`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<NoteReport>,
    /// The ports named with `--lead`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub leads: Vec<String>,
    /// Every measured lead note, with `--notes`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lead_notes: Vec<LeadNote>,
    /// The compressors and limiters between the last mix point and the
    /// project output, in signal order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub master_chain: Vec<String>,
    /// The analysed window, when not the whole piece.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowReport>,
    /// WAV written during the same render pass when `--write-wav` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wav: Option<WrittenWav>,
}

/// A score window to analyse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Window {
    /// A declared region.
    Region(String),
    /// Bars `first` through `last`, inclusive.
    Bars(i64, i64),
}

impl Window {
    /// `region:ID` or `bars:FIRST-LAST`.
    pub fn parse(text: &str) -> Result<Self, AnalyzeError> {
        let usage = || {
            AnalyzeError::new(
                "E_USAGE",
                format!("window `{text}` must be region:ID or bars:FIRST-LAST"),
            )
        };
        if let Some(id) = text.strip_prefix("region:") {
            return if id.is_empty() {
                Err(usage())
            } else {
                Ok(Self::Region(id.to_owned()))
            };
        }
        let (first, last) = text
            .strip_prefix("bars:")
            .and_then(|range| range.split_once('-'))
            .ok_or_else(usage)?;
        let first: i64 = first.parse().map_err(|_| usage())?;
        let last: i64 = last.parse().map_err(|_| usage())?;
        if first < 1 || last < first {
            return Err(usage());
        }
        Ok(Self::Bars(first, last))
    }
}

/// The analysed window in the report.
#[derive(Clone, Debug, Serialize)]
pub struct WindowReport {
    pub start_q: String,
    pub end_q: String,
    pub start_frame: u64,
    pub end_frame: u64,
    /// The frame rendering started at: 0 for an exact window.
    pub render_start_frame: u64,
    /// True when rendering started after frame 0, so the measurements only
    /// approximate a full render's.
    pub approximate: bool,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Serialize)]
pub struct Section {
    pub id: String,
    /// `region`, `bars`, or `quarters` (fixed blocks when no meter is known).
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub start_q: String,
    pub end_q: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_bar: Option<i64>,
    pub start_frame: u64,
    pub end_frame: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SourceReport {
    /// `node:port`.
    pub port: String,
    /// `output` (the project output); `bus` (a mix point with two or more
    /// inputs, or a signal fed from one); `stem` (an independent source
    /// feeding a mix point or the output); or `chain` (an earlier stage of a
    /// source, such as a generator before its gain).
    pub role: &'static str,
    pub channels: u8,
    pub whole: Measures,
    pub sections: Vec<SectionMeasures>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SectionMeasures {
    pub section: String,
    #[serde(flatten)]
    pub measures: Measures,
}

#[derive(Clone, Debug, Serialize)]
pub struct Measures {
    pub integrated_lufs: Option<f64>,
    pub max_momentary_lufs: Option<f64>,
    pub max_short_term_lufs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub crest_db: Option<f64>,
    pub sample_peak_dbfs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub clipped_samples: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_clip: Option<Position>,
    /// Octave-band energy relative to this source's total, in dB.
    pub bands_db: Vec<Option<f64>>,
    /// This source's band energy as a share of the project output's. Shares
    /// are approximate, because later processing changes the sum.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub master_share: Option<Vec<Option<f64>>>,
    /// Loudness of the quietest tenth of the blocks above -70 LUFS: the floor
    /// that quiet passages fall to. `None` with under one second of them.
    pub floor_lufs: Option<f64>,
    /// The 95th percentile of block loudness minus the floor percentile. A
    /// steady source has a small range.
    pub block_range_lu: Option<f64>,
    /// Octave-band energy of the floor blocks, relative to their total.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub floor_bands_db: Option<Vec<Option<f64>>>,
    /// How far the level above 300 Hz dips over the beat, in dB: the quietest
    /// 24th of a quarter note under the upper quartile of the 24ths, folded
    /// over the span's whole quarter notes. `None` under four of them, or at
    /// or under -60 dBFS above 300 Hz.
    pub beat_dip_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stereo: Option<Stereo>,
    /// Score–audio agreement for the notes and hits this source receives.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<NoteSummary>,
    /// For a lead, its margin over the rest of its mix point.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead: Option<LeadSummary>,
    /// For a compressor or limiter, the gain it takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamics: Option<Dynamics>,
    pub active_fraction: f64,
    pub leading_silence_s: f64,
    pub trailing_silence_s: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Stereo {
    pub balance_db: Option<f64>,
    pub correlation: Option<f64>,
    pub side_to_mid_db: Option<f64>,
    pub mono_loss_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_side_to_mid_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_correlation: Option<f64>,
}

/// A rendered frame, with the bar and the quarter-note grid point at or
/// before it.
#[derive(Clone, Debug, Serialize)]
pub struct Position {
    pub frame: u64,
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<i64>,
    pub q: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Finding {
    pub kind: &'static str,
    /// The source address of the note a score–audio finding names first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// `error`, `warning`, or `info`.
    pub severity: &'static str,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<Position>,
    pub value: f64,
    pub threshold: f64,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImageFile {
    pub file: String,
    /// `spectrogram` or `piano_roll`.
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub width: usize,
    pub height: usize,
    pub frames_per_pixel: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_hz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hz: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_key: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_key: Option<i32>,
    pub sections: Vec<ImageSection>,
    /// Piano-roll colours by event target node, as `#rrggbb`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub legend: Vec<LegendEntry>,
}

#[derive(Clone, Debug, Serialize)]
pub struct LegendEntry {
    pub target: String,
    pub color: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImageSection {
    pub id: String,
    pub x0: usize,
    pub x1: usize,
}

pub(crate) fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

pub(crate) fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

/// Converts frames to bar and quarter-note positions on a 1q grid.
pub(crate) struct PositionMap<'a> {
    rate: u32,
    grid: Vec<(Rational, u64)>,
    meter: Option<&'a MeterMap>,
}

impl PositionMap<'_> {
    pub(crate) fn at(&self, frame: u64) -> Position {
        let index = self.grid.partition_point(|(_, start)| *start <= frame);
        let q = self
            .grid
            .get(index.saturating_sub(1))
            .map(|(q, _)| q.clone())
            .unwrap_or_else(Rational::zero);
        Position {
            frame,
            seconds: Position::seconds_of(frame, self.rate),
            bar: self
                .meter
                .and_then(|meter| meter.q_to_bar(&q).ok())
                .map(|coordinate| coordinate.bar),
            q: q.to_string(),
        }
    }
}

/// The meter map of a composition document, for bar positions and bar
/// sections; `None` when it has no explicit meter.
pub fn meter_of(document: &crate::syntax::Document) -> Option<MeterMap> {
    crate::production_identity::meter_map(document).ok()
}

/// Analyse a compiled plan. `meter` comes from the source document; without
/// it, bar sections fall back to 16q blocks and positions carry no bar.
pub fn analyze_artifact(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    analyze_artifact_inner(plan, meter, options, None, limits)
}

/// Analyse a compiled plan and write its master WAV during the exact same
/// single render pass (`--write-wav`, optionally with `--loop-wrap`).
pub fn analyze_artifact_with_wav(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    wav: &AnalyzeWavExport,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    analyze_artifact_inner(
        plan,
        meter,
        options,
        Some(AudioOutSpec {
            path: &wav.path,
            format: AudioOutFormat::Wav(wav.format),
            force: wav.force,
            loop_wrap: wav.loop_wrap,
        }),
        limits,
    )
}

/// Analyse a compiled plan and write its master Ogg Vorbis (`.ogg`) file
/// during the exact same single render pass (`--write-wav <OGG> --format ogg`).
pub fn analyze_artifact_with_ogg(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    path: &Path,
    force: bool,
    loop_wrap: bool,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    analyze_artifact_inner(
        plan,
        meter,
        options,
        Some(AudioOutSpec {
            path,
            format: AudioOutFormat::Ogg,
            force,
            loop_wrap,
        }),
        limits,
    )
}

/// Analyse a compiled plan and capture its interleaved master `f64` PCM in
/// the exact same single render pass (folding the tail onto bar 1 when
/// `loop_wrap` is true).
pub fn analyze_artifact_with_pcm(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    loop_wrap: bool,
    limits: &PlanLimits,
) -> Result<(AnalysisReport, Vec<f64>), AnalyzeError> {
    analyze_artifact_with_pcm_progress(plan, meter, options, loop_wrap, limits, |_, _| {})
}

/// Like [`analyze_artifact_with_pcm`], invoking `on_progress(done_frames, total_frames)`
/// periodically during rendering (at start, every 4096 frames, and upon completion).
pub fn analyze_artifact_with_pcm_progress<F>(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    loop_wrap: bool,
    limits: &PlanLimits,
    mut on_progress: F,
) -> Result<(AnalysisReport, Vec<f64>), AnalyzeError>
where
    F: FnMut(u64, u64),
{
    let mut pcm = Vec::new();
    let bytes = plan
        .to_json_with_limits(limits)
        .map_err(AnalyzeError::plan)?;
    let total_frames = plan.output().total_frames;
    let report = analyze_view(
        plan.view(),
        crate::bundle::sha256_digest(&bytes),
        meter,
        options,
        None,
        Some((&mut pcm, loop_wrap)),
        limits,
        |ports, taps, span, callback| {
            let span_total = span.map_or(total_frames, |s| s.end.saturating_sub(s.start));
            let mut done_frames = 0u64;
            on_progress(0, span_total);
            crate::dsp::render_ports_artifact_tapped_with_limits(
                plan,
                limits,
                ports,
                taps,
                span,
                &mut |frame: &[Vec<f64>], reductions: &[f64]| {
                    callback(frame, reductions)?;
                    done_frames += 1;
                    if (done_frames & 4095) == 0 {
                        on_progress(done_frames.min(span_total), span_total);
                    }
                    Ok(())
                },
            )?;
            on_progress(span_total, span_total);
            Ok(())
        },
    )?;
    Ok((report, pcm))
}

/// Analyse a compiled plan while replacing the audio output of every node in
/// `node_ids` with external samples provided by `fill(position, frame_index, dst)`.
pub fn analyze_artifact_with_node_replacements<R>(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    limits: &PlanLimits,
    node_ids: &[String],
    fill: R,
) -> Result<AnalysisReport, AnalyzeError>
where
    R: FnMut(usize, u64, &mut [f64]) -> crate::dsp::Result<()>,
{
    let bytes = plan
        .to_json_with_limits(limits)
        .map_err(AnalyzeError::plan)?;
    analyze_view(
        plan.view(),
        crate::bundle::sha256_digest(&bytes),
        meter,
        options,
        None,
        None,
        limits,
        |ports, taps, span, callback| {
            crate::dsp::render_ports_artifact_tapped_with_node_replacements_and_limits(
                plan, limits, ports, taps, span, node_ids, fill, callback,
            )
        },
    )
}

/// Analyse a compiled plan with external node replacements and capture its
/// interleaved master `f64` PCM over the analysed window in the same single
/// render pass.
pub fn analyze_artifact_with_pcm_and_node_replacements<R>(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    loop_wrap: bool,
    limits: &PlanLimits,
    node_ids: &[String],
    fill: R,
) -> Result<(AnalysisReport, Vec<f64>), AnalyzeError>
where
    R: FnMut(usize, u64, &mut [f64]) -> crate::dsp::Result<()>,
{
    let mut pcm = Vec::new();
    let bytes = plan
        .to_json_with_limits(limits)
        .map_err(AnalyzeError::plan)?;
    let report = analyze_view(
        plan.view(),
        crate::bundle::sha256_digest(&bytes),
        meter,
        options,
        None,
        Some((&mut pcm, loop_wrap)),
        limits,
        |ports, taps, span, callback| {
            crate::dsp::render_ports_artifact_tapped_with_node_replacements_and_limits(
                plan, limits, ports, taps, span, node_ids, fill, callback,
            )
        },
    )?;
    Ok((report, pcm))
}

fn has_lead_name_token(id: &str) -> bool {
    id.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| {
            matches!(
                tok.to_ascii_lowercase().as_str(),
                "melody"
                    | "mel"
                    | "lead"
                    | "vocal"
                    | "vox"
                    | "voice"
                    | "singer"
                    | "topline"
                    | "solo"
            )
        })
}

fn has_lead_program_token(program: &str) -> bool {
    program
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "lead" | "vocal" | "vox"))
}

fn inferred_lead_node_ids<'a>(
    view: &PlanView<'a>,
    upstream: &BTreeSet<&'a str>,
    note_targets: &BTreeSet<&'a str>,
) -> Vec<&'a str> {
    let output_node = view.output.output.node.as_str();
    let mut out = Vec::new();
    for node in view.nodes.iter() {
        let id = node.id.as_str();
        if id == output_node || !upstream.contains(id) || !note_targets.contains(id) {
            continue;
        }
        let program_is_lead = matches!(
            node.processor,
            ProcessorView::Core(Processor::Instrument { program, .. })
                if has_lead_program_token(program)
        );
        if has_lead_name_token(id) || program_is_lead {
            out.push(id);
        }
    }
    out
}

fn upstream_audio_generators<'a>(
    view: &PlanView<'a>,
    target_node: &'a str,
    generators: &BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::from([target_node]);
    let mut pending = vec![target_node];
    let mut found = BTreeSet::new();
    while let Some(current) = pending.pop() {
        if generators.contains(current) {
            found.insert(current);
        }
        for conn in view.connections {
            if conn.to.node == current
                && conn.to.port != "sidechain"
                && seen.insert(conn.from.node.as_str())
            {
                pending.push(conn.from.node.as_str());
            }
        }
    }
    found
}

fn upstream_note_nodes<'a>(
    view: &PlanView<'a>,
    target_node: &'a str,
    note_targets: &BTreeSet<&'a str>,
) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::from([target_node]);
    let mut pending = vec![target_node];
    while let Some(current) = pending.pop() {
        for conn in view.connections {
            if conn.to.node == current && seen.insert(conn.from.node.as_str()) {
                pending.push(conn.from.node.as_str());
            }
        }
    }
    seen.retain(|n| note_targets.contains(n));
    seen
}

fn walk_lead_stem_port<'a>(
    view: &PlanView<'a>,
    start_node: &'a str,
    upstream: &BTreeSet<&'a str>,
    note_targets: &BTreeSet<&'a str>,
    generators: &BTreeSet<&'a str>,
    allowed_leads: &BTreeSet<&'a str>,
) -> Option<PortRef> {
    let output = &view.output.output;
    if start_node == output.node || !upstream.contains(start_node) {
        return None;
    }
    let mut inputs: BTreeMap<&str, usize> = BTreeMap::new();
    for conn in view.connections {
        if conn.to.port != "sidechain" && upstream.contains(conn.from.node.as_str()) {
            *inputs.entry(conn.to.node.as_str()).or_default() += 1;
        }
    }

    let mut current = start_node;
    let mut visited = BTreeSet::from([current]);
    loop {
        let mut next_nodes: Vec<&str> = Vec::new();
        for conn in view.connections {
            if conn.from.node == current
                && conn.from.port == "out"
                && conn.to.port != "sidechain"
                && upstream.contains(conn.to.node.as_str())
                && !next_nodes.contains(&conn.to.node.as_str())
            {
                next_nodes.push(conn.to.node.as_str());
            }
        }
        // Stop right before any downstream mix point that blends in non-lead
        // accompaniment (or right before the project output, or when fanning
        // out into multiple parallel destinations such as main mix + reverb).
        if next_nodes.len() != 1 {
            break;
        }
        let next = next_nodes[0];
        if next == output.node || !visited.insert(next) {
            break;
        }
        let in_count = inputs.get(next).copied().unwrap_or(0);
        if in_count <= 1 {
            current = next;
            continue;
        }
        let next_gens = upstream_audio_generators(view, next, generators);
        if !next_gens.is_empty() && next_gens.iter().all(|g| allowed_leads.contains(g)) {
            // Pure lead submix (e.g. `melody_lead + melody_overlap -> mel_sum`):
            // keep walking so the lead is compared against the accompaniment mix,
            // not against its own secondary voice.
            current = next;
        } else {
            break;
        }
    }

    let port = PortRef::new(current, "out").ok()?;
    if &port == output {
        return None;
    }
    if !matches!(view.audio_output_channels(&port), Ok(1..=2)) {
        return None;
    }
    let reaches_output = view
        .connections
        .iter()
        .any(|c| c.from == port && upstream.contains(c.to.node.as_str()));
    if !reaches_output {
        return None;
    }
    let notes = upstream_note_nodes(view, current, note_targets);
    if notes.is_empty() {
        return None;
    }
    Some(port)
}

fn graph_lead_context<'a>(
    view: &PlanView<'a>,
) -> (BTreeSet<&'a str>, BTreeSet<&'a str>, BTreeSet<&'a str>) {
    let output = &view.output.output;
    let mut upstream = BTreeSet::from([output.node.as_str()]);
    loop {
        let before = upstream.len();
        for conn in view.connections {
            if upstream.contains(conn.to.node.as_str()) {
                upstream.insert(conn.from.node.as_str());
            }
        }
        if upstream.len() == before {
            break;
        }
    }
    let note_targets: BTreeSet<&str> = view
        .events()
        .filter(|event| matches!(event.kind, EventKind::Note { .. }))
        .map(|event| event.target.node.as_str())
        .collect();
    let mut has_incoming_audio: BTreeSet<&str> = BTreeSet::new();
    for conn in view.connections {
        if conn.to.port != "sidechain" {
            has_incoming_audio.insert(conn.to.node.as_str());
        }
    }
    let generators: BTreeSet<&str> = view
        .nodes
        .iter()
        .map(|n| n.id.as_str())
        .filter(|id| upstream.contains(id) && !has_incoming_audio.contains(id))
        .collect();
    (upstream, note_targets, generators)
}

/// Resolve a lead node ID (e.g. `melody_lead`) to its downstream stem `:out`
/// port right before it mixes with non-lead accompaniment (walking through
/// single-input FX chains and lead-only submixes such as `mel_sum -> mel_hpf
/// -> mel_pres`).
pub fn resolve_lead_stem_port(
    plan: &PlanArtifact,
    node_id: &str,
    extra_lead_nodes: &[String],
) -> Option<PortRef> {
    let view = plan.view();
    let (upstream, note_targets, generators) = graph_lead_context(&view);
    let mut allowed: BTreeSet<&str> = inferred_lead_node_ids(&view, &upstream, &note_targets)
        .into_iter()
        .collect();
    for extra in extra_lead_nodes {
        if let Some(node) = view.nodes.iter().find(|n| n.id.as_str() == extra.as_str()) {
            allowed.insert(node.id.as_str());
        }
    }
    let start = view
        .nodes
        .iter()
        .find(|n| n.id.as_str() == node_id)?
        .id
        .as_str();
    allowed.insert(start);
    walk_lead_stem_port(
        &view,
        start,
        &upstream,
        &note_targets,
        &generators,
        &allowed,
    )
}

/// Automatically infer candidate lead stem ports in `plan` based on node names
/// (`melody`, `lead`, `vocal`, `solo`, ...) or lead instrument program names,
/// resolved to each lead's stem port entering the accompaniment mix.
pub fn infer_lead_ports(plan: &PlanArtifact) -> Vec<PortRef> {
    let view = plan.view();
    let (upstream, note_targets, generators) = graph_lead_context(&view);
    let candidates = inferred_lead_node_ids(&view, &upstream, &note_targets);
    let allowed: BTreeSet<&str> = candidates.iter().copied().collect();

    let mut ports: Vec<PortRef> = Vec::new();
    let mut claimed_note_nodes: BTreeSet<&str> = BTreeSet::new();
    for node_id in candidates {
        let Some(port) = walk_lead_stem_port(
            &view,
            node_id,
            &upstream,
            &note_targets,
            &generators,
            &allowed,
        ) else {
            continue;
        };
        if ports.contains(&port) {
            continue;
        }
        let Some(port_node_id) = view
            .nodes
            .iter()
            .find(|n| n.id.as_str() == port.node.as_str())
            .map(|n| n.id.as_str())
        else {
            continue;
        };
        let port_notes = upstream_note_nodes(&view, port_node_id, &note_targets);
        if !port_notes.is_disjoint(&claimed_note_nodes) {
            continue;
        }
        claimed_note_nodes.extend(port_notes);
        ports.push(port);
    }
    ports
}

fn analyze_artifact_inner(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    audio_out: Option<AudioOutSpec<'_>>,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    let bytes = plan
        .to_json_with_limits(limits)
        .map_err(AnalyzeError::plan)?;
    analyze_view(
        plan.view(),
        crate::bundle::sha256_digest(&bytes),
        meter,
        options,
        audio_out,
        None,
        limits,
        |ports, taps, span, callback| {
            crate::dsp::render_ports_artifact_tapped_with_limits(
                plan, limits, ports, taps, span, callback,
            )
        },
    )
}

/// Analyse a disk-backed plan.
#[cfg(feature = "native")]
pub(crate) fn analyze_disk_media(
    plan: &crate::disk_media::DiskMediaPlan,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    analyze_disk_media_inner(plan, meter, options, None, limits)
}

/// Analyse a disk-backed plan and write its master WAV in the same render pass.
#[cfg(feature = "native")]
pub(crate) fn analyze_disk_media_with_wav(
    plan: &crate::disk_media::DiskMediaPlan,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    wav: &AnalyzeWavExport,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    analyze_disk_media_inner(
        plan,
        meter,
        options,
        Some(AudioOutSpec {
            path: &wav.path,
            format: AudioOutFormat::Wav(wav.format),
            force: wav.force,
            loop_wrap: wav.loop_wrap,
        }),
        limits,
    )
}

/// Analyse a disk-backed plan and write its master OGG in the same render pass.
#[cfg(feature = "native")]
pub(crate) fn analyze_disk_media_with_ogg(
    plan: &crate::disk_media::DiskMediaPlan,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    path: &Path,
    force: bool,
    loop_wrap: bool,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    analyze_disk_media_inner(
        plan,
        meter,
        options,
        Some(AudioOutSpec {
            path,
            format: AudioOutFormat::Ogg,
            force,
            loop_wrap,
        }),
        limits,
    )
}

#[cfg(feature = "native")]
fn analyze_disk_media_inner(
    plan: &crate::disk_media::DiskMediaPlan,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    audio_out: Option<AudioOutSpec<'_>>,
    limits: &PlanLimits,
) -> Result<AnalysisReport, AnalyzeError> {
    let bytes = plan
        .artifact()
        .to_json_with_limits(limits)
        .map_err(AnalyzeError::plan)?;
    analyze_view(
        plan.view(),
        crate::bundle::sha256_digest(&bytes),
        meter,
        options,
        audio_out,
        None,
        limits,
        |ports, taps, span, callback| plan.render_ports_tapped(ports, taps, span, callback),
    )
}

type RenderPorts<'c> = &'c mut dyn FnMut(&[Vec<f64>], &[f64]) -> crate::dsp::Result<()>;

#[derive(Clone, Copy)]
enum AudioOutFormat {
    Wav(crate::export::WavFormat),
    Ogg,
}

#[derive(Clone, Copy)]
struct AudioOutSpec<'a> {
    path: &'a Path,
    format: AudioOutFormat,
    force: bool,
    loop_wrap: bool,
}

enum WavSink<'a> {
    Stream {
        path: &'a Path,
        publisher: crate::export::StreamingWavPublisher,
    },
    CollectOgg {
        spec: AudioOutSpec<'a>,
        channels: u8,
        planar: Vec<Vec<f32>>,
    },
    LoopWrap {
        spec: AudioOutSpec<'a>,
        loop_frames: u64,
        channels: u8,
        folded: Vec<f64>,
    },
    MemoryPcm {
        out: &'a mut Vec<f64>,
        loop_frames: Option<u64>,
        channels: u8,
    },
}

#[allow(clippy::too_many_arguments)]
fn analyze_view(
    view: PlanView<'_>,
    plan_sha256: String,
    meter: Option<&MeterMap>,
    options: &AnalyzeOptions,
    wav: Option<AudioOutSpec<'_>>,
    pcm_out: Option<(&mut Vec<f64>, bool)>,
    limits: &PlanLimits,
    render: impl FnOnce(
        &[PortRef],
        &[String],
        Option<crate::dsp::RenderSpan>,
        RenderPorts<'_>,
    ) -> crate::dsp::Result<()>,
) -> Result<AnalysisReport, AnalyzeError> {
    let rate = view.output.sample_rate_hz;
    let frames = view.output.total_frames;
    if rate < 10 || frames == 0 {
        return Err(AnalyzeError::new(
            "E_RANGE",
            "analysis needs a sample rate of at least 10 Hz and at least one frame",
        ));
    }
    if let Some(export) = wav {
        if export.loop_wrap && options.window.is_some() {
            return Err(AnalyzeError::new(
                "E_USAGE",
                "--loop-wrap cannot be combined with --window",
            ));
        }
    }
    let hop = u64::from(rate / 10);
    let timing = TimingContext::new_with_limits(view.tempo, view.output, limits)
        .map_err(AnalyzeError::plan)?;
    let frame_at = |q: &Rational| -> Result<u64, AnalyzeError> {
        let frame = timing
            .frame_at_score(q, &Rational::zero(), u64::from(rate))
            .map_err(AnalyzeError::plan)?;
        Ok(frame.to_u64().unwrap_or(0).min(frames))
    };
    let positions = position_map(&view, meter, rate, &frame_at)?;
    let window = match &options.window {
        Some(window) => Some(resolve_window(&view, meter, window, &frame_at)?),
        None => None,
    };
    if options.preroll_seconds.is_some() && window.is_none() {
        return Err(AnalyzeError::new("E_USAGE", "--preroll needs --window"));
    }
    let (window_start, window_end) = window
        .as_ref()
        .map_or((0, frames), |(_, _, start, end)| (*start, *end));
    if window_start >= window_end {
        return Err(AnalyzeError::new("E_RANGE", "the analysis window is empty"));
    }
    let render_start = match options.preroll_seconds {
        Some(seconds) if seconds.is_finite() && seconds >= 0.0 => {
            window_start.saturating_sub((seconds * f64::from(rate)).round() as u64)
        }
        Some(_) => {
            return Err(AnalyzeError::new(
                "E_USAGE",
                "--preroll must be a nonnegative number of seconds",
            ))
        }
        None => 0,
    };
    let span = window.as_ref().map(|_| crate::dsp::RenderSpan {
        start: render_start,
        end: window_end,
    });
    let sections = clip_sections(
        sections(&view, meter, &options.sections, &frame_at)?,
        window.as_ref(),
    );
    let mut lead_ports: Vec<PortRef> = Vec::new();
    for port in &options.leads {
        if !lead_ports.contains(port) {
            lead_ports.push(port.clone());
        }
    }
    let master_chain = dynamics::master_chain(&view);
    let sources = sources(&view, &options.sources, &lead_ports, &master_chain)?;
    let leads = resolve_leads(&sources, &lead_ports)?;
    let analysed_frames = window_end - window_start;

    let mut wav_sink = match wav {
        Some(spec) if spec.loop_wrap => {
            if !spec.force && crate::export::path_exists(spec.path).map_err(AnalyzeError::export)? {
                return Err(AnalyzeError::export(
                    crate::export::ExportError::OutputExists {
                        path: spec.path.to_path_buf(),
                    },
                ));
            }
            let loop_frames =
                crate::export::score_loop_frames(view, limits).map_err(AnalyzeError::export)?;
            let ch = usize::from(view.output.channels);
            let loop_frames_usize = usize::try_from(loop_frames).map_err(|_| {
                AnalyzeError::new("E_WAV", "loop-wrap frame count exceeds memory addressing")
            })?;
            let total_samples = loop_frames_usize
                .checked_mul(ch)
                .ok_or_else(|| AnalyzeError::new("E_WAV", "loop-wrap buffer size overflowed"))?;
            Some(WavSink::LoopWrap {
                spec,
                loop_frames,
                channels: view.output.channels,
                folded: vec![0.0_f64; total_samples],
            })
        }
        Some(spec) => match spec.format {
            AudioOutFormat::Wav(wav_fmt) => {
                let publisher = crate::export::StreamingWavPublisher::create(
                    spec.path,
                    rate,
                    view.output.channels,
                    wav_fmt,
                    spec.force,
                )
                .map_err(AnalyzeError::export)?;
                Some(WavSink::Stream {
                    path: spec.path,
                    publisher,
                })
            }
            AudioOutFormat::Ogg => {
                if !spec.force
                    && crate::export::path_exists(spec.path).map_err(AnalyzeError::export)?
                {
                    return Err(AnalyzeError::export(
                        crate::export::ExportError::OutputExists {
                            path: spec.path.to_path_buf(),
                        },
                    ));
                }
                let ch = usize::from(view.output.channels);
                let cap = usize::try_from(analysed_frames).unwrap_or(0);
                Some(WavSink::CollectOgg {
                    spec,
                    channels: view.output.channels,
                    planar: (0..ch).map(|_| Vec::with_capacity(cap)).collect(),
                })
            }
        },
        None => match pcm_out {
            Some((out, true)) => {
                if options.window.is_some() {
                    return Err(AnalyzeError::new(
                        "E_USAGE",
                        "--loop-wrap cannot be combined with --window",
                    ));
                }
                let loop_frames =
                    crate::export::score_loop_frames(view, limits).map_err(AnalyzeError::export)?;
                let ch = usize::from(view.output.channels);
                let loop_frames_usize = usize::try_from(loop_frames).map_err(|_| {
                    AnalyzeError::new("E_WAV", "loop-wrap frame count exceeds memory addressing")
                })?;
                let total_samples = loop_frames_usize.checked_mul(ch).ok_or_else(|| {
                    AnalyzeError::new("E_WAV", "loop-wrap buffer size overflowed")
                })?;
                out.clear();
                out.resize(total_samples, 0.0_f64);
                Some(WavSink::MemoryPcm {
                    out,
                    loop_frames: Some(loop_frames),
                    channels: view.output.channels,
                })
            }
            Some((out, false)) => {
                let ch = usize::from(view.output.channels);
                let cap = usize::try_from(analysed_frames)
                    .ok()
                    .and_then(|f| f.checked_mul(ch))
                    .unwrap_or(0);
                out.clear();
                out.reserve(cap);
                Some(WavSink::MemoryPcm {
                    out,
                    loop_frames: None,
                    channels: view.output.channels,
                })
            }
            None => None,
        },
    };

    let columns_hop = image::frames_per_column(analysed_frames);
    let ports: Vec<PortRef> = sources.iter().map(|source| source.port.clone()).collect();
    let mut meters: Vec<SourceMeter> = sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let spectrogram = options
                .images
                .as_ref()
                .map(|_| Spectrogram::new(rate, columns_hop));
            let meter = SourceMeter::new(rate, source.channels, hop, spectrogram)
                .starting_at(window_start)
                .with_sections(sections.len());
            if index == 0 {
                meter.with_low_end_stereo(rate)
            } else {
                meter
            }
        })
        .collect();
    let mut windows = note_windows(&view, &sources, rate, window_start, window_end);
    let mut next_window = 0;
    let mut active: Vec<usize> = Vec::new();
    let mut lead_windows = lead_windows(&view, &sources, &leads, rate, window_start, window_end);
    let mut next_lead = 0;
    let mut lead_active: Vec<usize> = Vec::new();
    let mut taps: Vec<dynamics::Tap> = sources
        .iter()
        .enumerate()
        .filter(|(_, source)| dynamics::is_dynamics(&view, &source.port.node))
        .map(|(index, _)| dynamics::Tap::new(index, sections.len()))
        .collect();
    let tap_nodes: Vec<String> = taps
        .iter()
        .map(|tap| sources[tap.source].port.node.clone())
        .collect();
    // The sections each frame lies in.
    let mut section_order: Vec<usize> = (0..sections.len()).collect();
    section_order.sort_by_key(|&index| sections[index].start_frame);
    let section_bounds: std::sync::Arc<Vec<(usize, u64, u64)>> = std::sync::Arc::new(
        section_order
            .iter()
            .map(|&index| {
                (
                    index,
                    sections[index].start_frame,
                    sections[index].end_frame,
                )
            })
            .collect(),
    );
    let mut next_section = 0;
    let mut in_sections: Vec<usize> = Vec::new();
    let mut values = vec![notes::FrameValues::default(); meters.len()];
    let mut fold = beat::BeatFold::new(
        rate,
        quarter_notes(&view, &frame_at, window_start, window_end)?,
        meters.len(),
    );
    let mut pending_pitch: Vec<(usize, notes::PitchJob)> = Vec::new();

    const METER_BATCH_FRAMES: usize = 1024;
    const PITCH_BATCH_SIZE: usize = 16;
    let use_parallel_meters = cfg!(not(target_arch = "wasm32")) && meters.len() >= 2;
    let port_channels: Vec<usize> = sources.iter().map(|s| usize::from(s.channels)).collect();
    let mut batch_samples: Vec<Vec<f64>> = if use_parallel_meters {
        port_channels
            .iter()
            .map(|&ch| Vec::with_capacity(METER_BATCH_FRAMES * ch))
            .collect()
    } else {
        Vec::new()
    };
    let mut batch_values: Vec<Vec<notes::FrameValues>> = if use_parallel_meters {
        (0..meters.len())
            .map(|_| Vec::with_capacity(METER_BATCH_FRAMES))
            .collect()
    } else {
        Vec::new()
    };
    let mut batch_reductions: Vec<f64> = if use_parallel_meters {
        Vec::with_capacity(METER_BATCH_FRAMES * taps.len())
    } else {
        Vec::new()
    };
    let mut batch_start_frame = 0u64;
    let mut batch_len = 0usize;
    let mut meter_worker_failed = false;

    let mut frame_index = render_start;
    let mut wav_error: Option<crate::export::ExportError> = None;
    let render_result = render(&ports, &tap_nodes, span, &mut |frame, reductions| {
        if let Some(sink) = wav_sink.as_mut() {
            match sink {
                WavSink::Stream { publisher, .. } => {
                    if frame_index >= window_start {
                        if let Err(err) = publisher.push_frame(&frame[0]) {
                            wav_error = Some(err);
                            return Err(crate::dsp::RenderError::Callback(
                                "WAV export failed during analysis".into(),
                            ));
                        }
                    }
                }
                WavSink::CollectOgg {
                    channels, planar, ..
                } => {
                    if frame_index >= window_start {
                        let ch = usize::from(*channels);
                        if frame[0].len() != ch {
                            wav_error = Some(crate::export::ExportError::FrameShape {
                                expected: ch,
                                actual: frame[0].len(),
                            });
                            return Err(crate::dsp::RenderError::Callback(
                                "audio frame channel count mismatch".into(),
                            ));
                        }
                        for (channel, &sample) in frame[0].iter().enumerate() {
                            let f = sample as f32;
                            if !sample.is_finite() || !f.is_finite() {
                                wav_error = Some(crate::export::ExportError::Nonfinite {
                                    frame: frame_index,
                                    channel,
                                });
                                return Err(crate::dsp::RenderError::Callback(
                                    "nonfinite audio sample".into(),
                                ));
                            }
                            planar[channel].push(f);
                        }
                    }
                }
                WavSink::LoopWrap {
                    loop_frames,
                    channels,
                    folded,
                    ..
                } => {
                    let ch = usize::from(*channels);
                    if frame[0].len() != ch {
                        wav_error = Some(crate::export::ExportError::FrameShape {
                            expected: ch,
                            actual: frame[0].len(),
                        });
                        return Err(crate::dsp::RenderError::Callback(
                            "WAV frame channel count mismatch".into(),
                        ));
                    }
                    let target_frame = (frame_index % *loop_frames) as usize;
                    let base = target_frame * ch;
                    for (channel, &sample) in frame[0].iter().enumerate() {
                        if !sample.is_finite() {
                            wav_error = Some(crate::export::ExportError::Nonfinite {
                                frame: frame_index,
                                channel,
                            });
                            return Err(crate::dsp::RenderError::Callback(
                                "nonfinite WAV sample".into(),
                            ));
                        }
                        folded[base + channel] += sample;
                    }
                }
                WavSink::MemoryPcm {
                    out,
                    loop_frames,
                    channels,
                } => {
                    let ch = usize::from(*channels);
                    if frame[0].len() != ch {
                        wav_error = Some(crate::export::ExportError::FrameShape {
                            expected: ch,
                            actual: frame[0].len(),
                        });
                        return Err(crate::dsp::RenderError::Callback(
                            "audio frame channel count mismatch".into(),
                        ));
                    }
                    if let Some(loop_len) = loop_frames {
                        let target_frame = (frame_index % *loop_len) as usize;
                        let base = target_frame * ch;
                        for (channel, &sample) in frame[0].iter().enumerate() {
                            if !sample.is_finite() {
                                wav_error = Some(crate::export::ExportError::Nonfinite {
                                    frame: frame_index,
                                    channel,
                                });
                                return Err(crate::dsp::RenderError::Callback(
                                    "nonfinite audio sample".into(),
                                ));
                            }
                            out[base + channel] += sample;
                        }
                    } else if frame_index >= window_start {
                        for (channel, &sample) in frame[0].iter().enumerate() {
                            if !sample.is_finite() {
                                wav_error = Some(crate::export::ExportError::Nonfinite {
                                    frame: frame_index,
                                    channel,
                                });
                                return Err(crate::dsp::RenderError::Callback(
                                    "nonfinite audio sample".into(),
                                ));
                            }
                            out.push(sample);
                        }
                    }
                }
            }
        }
        if frame_index >= window_start {
            let can_batch = use_parallel_meters
                && frame.len() == port_channels.len()
                && frame
                    .iter()
                    .zip(&port_channels)
                    .all(|(f, &ch)| f.len() == ch)
                && reductions.len() == taps.len();
            if can_batch {
                if batch_len == 0 {
                    batch_start_frame = frame_index;
                }
                for (buf, port_frame) in batch_samples.iter_mut().zip(frame) {
                    buf.extend_from_slice(port_frame);
                }
                batch_reductions.extend_from_slice(reductions);
                batch_len += 1;
                if batch_len == METER_BATCH_FRAMES {
                    if !flush_parallel_meter_batch(
                        &mut meters,
                        &mut batch_samples,
                        &mut batch_values,
                        &mut batch_reductions,
                        batch_start_frame,
                        batch_len,
                        &section_bounds,
                        &sections,
                        &section_order,
                        &mut next_section,
                        &mut in_sections,
                        &mut values,
                        &mut taps,
                        &mut fold,
                        &mut windows,
                        &mut next_window,
                        &mut active,
                        &mut pending_pitch,
                        PITCH_BATCH_SIZE,
                        &mut lead_windows,
                        &mut next_lead,
                        &mut lead_active,
                        rate,
                    ) {
                        meter_worker_failed = true;
                        return Err(crate::dsp::RenderError::Callback(
                            "parallel metering worker failed".into(),
                        ));
                    }
                    batch_len = 0;
                }
            } else {
                if batch_len > 0 {
                    if !flush_parallel_meter_batch(
                        &mut meters,
                        &mut batch_samples,
                        &mut batch_values,
                        &mut batch_reductions,
                        batch_start_frame,
                        batch_len,
                        &section_bounds,
                        &sections,
                        &section_order,
                        &mut next_section,
                        &mut in_sections,
                        &mut values,
                        &mut taps,
                        &mut fold,
                        &mut windows,
                        &mut next_window,
                        &mut active,
                        &mut pending_pitch,
                        PITCH_BATCH_SIZE,
                        &mut lead_windows,
                        &mut next_lead,
                        &mut lead_active,
                        rate,
                    ) {
                        meter_worker_failed = true;
                        return Err(crate::dsp::RenderError::Callback(
                            "parallel metering worker failed".into(),
                        ));
                    }
                    batch_len = 0;
                }
                while next_section < section_order.len()
                    && sections[section_order[next_section]].start_frame <= frame_index
                {
                    in_sections.push(section_order[next_section]);
                    next_section += 1;
                }
                in_sections.retain(|&index| frame_index < sections[index].end_frame);
                for ((meter, frame), value) in meters.iter_mut().zip(frame).zip(values.iter_mut()) {
                    *value = meter.push(frame, &in_sections);
                }
                aggregate_metered_frame(
                    frame_index,
                    &values,
                    reductions,
                    &in_sections,
                    &mut taps,
                    &mut fold,
                    &mut windows,
                    &mut next_window,
                    &mut active,
                    &mut pending_pitch,
                    PITCH_BATCH_SIZE,
                    &mut lead_windows,
                    &mut next_lead,
                    &mut lead_active,
                    rate,
                );
            }
        }
        frame_index += 1;
        Ok(())
    });
    if let Some(error) = wav_error {
        return Err(AnalyzeError::export(error));
    }
    if meter_worker_failed {
        return Err(AnalyzeError::new(
            "E_RENDER",
            "parallel metering worker failed",
        ));
    }
    render_result.map_err(|failure| AnalyzeError::new("E_RENDER", failure.to_string()))?;
    if batch_len > 0
        && !flush_parallel_meter_batch(
            &mut meters,
            &mut batch_samples,
            &mut batch_values,
            &mut batch_reductions,
            batch_start_frame,
            batch_len,
            &section_bounds,
            &sections,
            &section_order,
            &mut next_section,
            &mut in_sections,
            &mut values,
            &mut taps,
            &mut fold,
            &mut windows,
            &mut next_window,
            &mut active,
            &mut pending_pitch,
            PITCH_BATCH_SIZE,
            &mut lead_windows,
            &mut next_lead,
            &mut lead_active,
            rate,
        )
    {
        return Err(AnalyzeError::new(
            "E_RENDER",
            "parallel metering worker failed",
        ));
    }
    for &index in &active {
        if let Some(job) = windows[index].take_pitch_job(true) {
            pending_pitch.push((index, job));
        }
    }
    flush_pitch_jobs(&mut pending_pitch, &mut windows, rate);
    let mut blocks = Vec::with_capacity(meters.len());
    let mut section_sums = Vec::with_capacity(meters.len());
    let mut spectrograms = Vec::with_capacity(meters.len());
    for meter in meters {
        let (source_blocks, source_sections, spectrogram) = meter
            .finish(&in_sections)
            .map_err(|message| AnalyzeError::new("E_NONFINITE", message))?;
        blocks.push(source_blocks);
        section_sums.push(source_sections);
        spectrograms.push(spectrogram);
    }

    let available = meter::available_bands(rate);
    let ranges: Vec<std::ops::Range<usize>> = sections
        .iter()
        .map(|section| block_range(&blocks[0], section.start_frame, section.end_frame))
        .collect();
    let output_whole = Block::total(&blocks[0]);
    let mut reports: Vec<SourceReport> = sources
        .iter()
        .zip(blocks.iter().zip(&section_sums))
        .enumerate()
        .map(|(index, (source, (source_blocks, source_sections)))| {
            let output = index != 0;
            SourceReport {
                port: port_name(&source.port),
                role: source.role,
                channels: source.channels,
                whole: measures(
                    source_blocks,
                    &Block::total(source_blocks),
                    source.channels,
                    rate,
                    hop,
                    available,
                    output.then_some(&output_whole),
                    &positions,
                ),
                sections: sections
                    .iter()
                    .zip(&ranges)
                    .enumerate()
                    .map(|(at, (section, range))| SectionMeasures {
                        section: section.id.clone(),
                        measures: measures(
                            &source_blocks[range.clone()],
                            &source_sections[at],
                            source.channels,
                            rate,
                            hop,
                            available,
                            output.then(|| &section_sums[0][at]),
                            &positions,
                        ),
                    })
                    .collect(),
            }
        })
        .collect();
    let note_list = note_reports(&windows, &sources, &sections, rate);
    let mut extra = note_findings(&note_list, &positions);
    attach_note_summaries(&mut reports, &note_list);
    let lead_notes = lead_reports(&lead_windows, &leads, &sections);
    extra.extend(lead_findings(&lead_notes, &leads, &positions));
    attach_lead_summaries(&mut reports, &lead_notes, &leads);
    for tap in &taps {
        let report = &mut reports[tap.source];
        report.whole.dynamics = Some(tap.whole.summary());
        for (section, span) in report.sections.iter_mut().zip(&tap.sections) {
            section.measures.dynamics = Some(span.summary());
        }
    }
    for (index, report) in reports.iter_mut().enumerate() {
        report.whole.beat_dip_db = fold.dip(index, window_start, window_end);
        for (measures, section) in report.sections.iter_mut().zip(&sections) {
            measures.measures.beat_dip_db = fold.dip(index, section.start_frame, section.end_frame);
        }
    }
    extra.extend(pump_findings(&view, &reports, &sections, &positions));
    extra.extend(automation_cut_findings(
        &view,
        &timing,
        &sections,
        &positions,
        (window_start, window_end),
    ));
    let noise = noise_findings(
        &sources, &blocks, &sections, &ranges, hop, available, &positions,
    );
    extra.extend(noise);
    let (findings, findings_omitted) = findings(
        extra,
        &reports,
        &sections,
        &positions,
        &view,
        (window_start, window_end),
    );

    let images = match &options.images {
        Some(directory) => write_images(
            directory,
            options.force,
            &view,
            &reports,
            &spectrograms,
            &sections,
            window_start,
            analysed_frames,
            columns_hop,
        )?,
        None => Vec::new(),
    };

    let written_wav = match wav_sink {
        Some(WavSink::Stream { path, publisher }) => {
            let stats = publisher.finish().map_err(AnalyzeError::export)?;
            Some(WrittenWav {
                path: path.display().to_string(),
                format: stats.format.as_str(),
                frames: stats.frames,
                channels: stats.channels,
                loop_wrapped: false,
            })
        }
        Some(WavSink::CollectOgg {
            spec,
            channels,
            planar,
        }) => {
            let frames = crate::export::write_planar_f32_to_ogg_path(
                spec.path, rate, channels, spec.force, planar, false,
            )
            .map_err(AnalyzeError::export)?;
            Some(WrittenWav {
                path: spec.path.display().to_string(),
                format: "ogg",
                frames,
                channels,
                loop_wrapped: false,
            })
        }
        Some(WavSink::LoopWrap {
            spec,
            channels,
            folded,
            ..
        }) => match spec.format {
            AudioOutFormat::Wav(wav_fmt) => {
                let stats = crate::export::write_f64_buffer_to_wav_path(
                    spec.path, rate, channels, wav_fmt, spec.force, &folded, true,
                )
                .map_err(AnalyzeError::export)?;
                Some(WrittenWav {
                    path: spec.path.display().to_string(),
                    format: stats.format.as_str(),
                    frames: stats.frames,
                    channels: stats.channels,
                    loop_wrapped: true,
                })
            }
            AudioOutFormat::Ogg => {
                let frames = crate::export::write_f64_buffer_to_ogg_path(
                    spec.path, rate, channels, spec.force, &folded, true,
                )
                .map_err(AnalyzeError::export)?;
                Some(WrittenWav {
                    path: spec.path.display().to_string(),
                    format: "ogg",
                    frames,
                    channels,
                    loop_wrapped: true,
                })
            }
        },
        Some(WavSink::MemoryPcm { .. }) | None => None,
    };

    Ok(AnalysisReport {
        schema: SCHEMA,
        profile: PROFILE,
        loudness_analyzer: crate::production_analysis::ANALYZER_ID,
        true_peak_profile: crate::production_analysis::TRUE_PEAK_PROFILE,
        bands: BANDS,
        band_centers_hz: BAND_CENTERS_HZ.to_vec(),
        plan_sha256,
        sample_rate_hz: rate,
        frames: analysed_frames,
        seconds: round3(analysed_frames as f64 / f64::from(rate)),
        block_frames: hop,
        findings,
        findings_omitted,
        sections,
        sources: reports,
        images,
        notes: if options.notes { note_list } else { Vec::new() },
        leads: leads.iter().map(|lead| lead.port.clone()).collect(),
        lead_notes: if options.notes {
            lead_notes
        } else {
            Vec::new()
        },
        master_chain,
        window: window.map(|(start_q, end_q, start_frame, end_frame)| WindowReport {
            start_q: start_q.to_string(),
            end_q: end_q.to_string(),
            start_frame,
            end_frame,
            render_start_frame: render_start,
            approximate: render_start > 0,
        }),
        wav: written_wav,
    })
}

/// The score's whole quarter notes that lie in `[start, end)`, as their first
/// frame and the frame after them.
fn quarter_notes(
    view: &PlanView<'_>,
    frame_at: &dyn Fn(&Rational) -> Result<u64, AnalyzeError>,
    start: u64,
    end: u64,
) -> Result<Vec<(u64, u64)>, AnalyzeError> {
    let one = Rational::from_integer(1.into());
    let mut beats = Vec::new();
    let mut q = view.output.score_start_q.ceil();
    while &q + &one <= view.output.score_end_q {
        let next = &q + &one;
        let (from, to) = (frame_at(&q)?, frame_at(&next)?);
        if start <= from && from < to && to <= end {
            beats.push((from, to));
        }
        q = next;
    }
    Ok(beats)
}

/// Resolve a score window (`region:ID` or `bars:FIRST-LAST`) into its exact
/// `[start_frame, end_frame)` engine-frame interval for a compiled artifact.
pub fn resolve_window_frames(
    plan: &PlanArtifact,
    meter: Option<&MeterMap>,
    window: &Window,
    limits: &PlanLimits,
) -> Result<(u64, u64), AnalyzeError> {
    resolve_view_window_frames(&plan.view(), meter, window, limits)
}

#[cfg(feature = "native")]
pub(crate) fn resolve_disk_media_window_frames(
    plan: &crate::disk_media::DiskMediaPlan,
    meter: Option<&MeterMap>,
    window: &Window,
    limits: &PlanLimits,
) -> Result<(u64, u64), AnalyzeError> {
    resolve_view_window_frames(&plan.view(), meter, window, limits)
}

fn resolve_view_window_frames(
    view: &PlanView<'_>,
    meter: Option<&MeterMap>,
    window: &Window,
    limits: &PlanLimits,
) -> Result<(u64, u64), AnalyzeError> {
    let rate = view.output.sample_rate_hz;
    let frames = view.output.total_frames;
    let timing = TimingContext::new_with_limits(view.tempo, view.output, limits)
        .map_err(AnalyzeError::plan)?;
    let frame_at = |q: &Rational| -> Result<u64, AnalyzeError> {
        let frame = timing
            .frame_at_score(q, &Rational::zero(), u64::from(rate))
            .map_err(AnalyzeError::plan)?;
        Ok(frame.to_u64().unwrap_or(0).min(frames))
    };
    let (_, _, start, end) = resolve_window(view, meter, window, &frame_at)?;
    if start >= end {
        return Err(AnalyzeError::new("E_RANGE", "the window is empty"));
    }
    Ok((start, end))
}

/// The window's score bounds and frames, within the score.
fn resolve_window(
    view: &PlanView<'_>,
    meter: Option<&MeterMap>,
    window: &Window,
    frame_at: &dyn Fn(&Rational) -> Result<u64, AnalyzeError>,
) -> Result<(Rational, Rational, u64, u64), AnalyzeError> {
    let (start, end) = match window {
        Window::Region(id) => {
            let region = view
                .regions
                .iter()
                .find(|region| &region.id == id)
                .ok_or_else(|| {
                    AnalyzeError::new("E_REFERENCE", format!("no region `{id}` to analyse"))
                })?;
            (region.start_q.clone(), region.end_q.clone())
        }
        Window::Bars(first, last) => {
            let meter = meter.ok_or_else(|| {
                AnalyzeError::new("E_RANGE", "a bars window needs the source's meter")
            })?;
            let one = Rational::from_integer(1.into());
            let at = |bar: i64| {
                meter
                    .bar_to_q(bar, &one)
                    .map_err(|e| AnalyzeError::new("E_RANGE", e.to_string()))
            };
            (at(*first)?, at(*last + 1)?)
        }
    };
    let start = start.max(view.output.score_start_q.clone());
    let end = end.min(view.output.score_end_q.clone());
    if start >= end {
        return Err(AnalyzeError::new(
            "E_RANGE",
            "the analysis window does not overlap the score",
        ));
    }
    let (start_frame, end_frame) = (frame_at(&start)?, frame_at(&end)?);
    Ok((start, end, start_frame, end_frame))
}

/// Keep the sections that overlap the window, cut to it.
fn clip_sections(
    sections: Vec<Section>,
    window: Option<&(Rational, Rational, u64, u64)>,
) -> Vec<Section> {
    let Some((start_q, end_q, start, end)) = window else {
        return sections;
    };
    sections
        .into_iter()
        .filter(|section| section.end_frame > *start && section.start_frame < *end)
        .map(|mut section| {
            if section.start_frame < *start {
                section.start_frame = *start;
                section.start_q = start_q.to_string();
            }
            if section.end_frame > *end {
                section.end_frame = *end;
                section.end_q = end_q.to_string();
            }
            section
        })
        .collect()
}

fn position_map<'m>(
    view: &PlanView<'_>,
    meter: Option<&'m MeterMap>,
    rate: u32,
    frame_at: &dyn Fn(&Rational) -> Result<u64, AnalyzeError>,
) -> Result<PositionMap<'m>, AnalyzeError> {
    let one = Rational::from_integer(1.into());
    let mut grid = Vec::new();
    let mut q = view.output.score_start_q.clone();
    while q < view.output.score_end_q {
        grid.push((q.clone(), frame_at(&q)?));
        q += &one;
    }
    Ok(PositionMap { rate, grid, meter })
}

fn sections(
    view: &PlanView<'_>,
    meter: Option<&MeterMap>,
    mode: &SectionMode,
    frame_at: &dyn Fn(&Rational) -> Result<u64, AnalyzeError>,
) -> Result<Vec<Section>, AnalyzeError> {
    let start = &view.output.score_start_q;
    let end = &view.output.score_end_q;
    let bar_of = |q: &Rational| {
        meter
            .and_then(|meter| meter.q_to_bar(q).ok())
            .map(|c| c.bar)
    };
    let make = |id: String, kind, label, from: &Rational, to: &Rational| {
        Ok(Section {
            id,
            kind,
            label,
            start_q: from.to_string(),
            end_q: to.to_string(),
            start_bar: bar_of(from),
            start_frame: frame_at(from)?,
            end_frame: frame_at(to)?,
        })
    };
    let regions = || -> Result<Vec<Section>, AnalyzeError> {
        let mut regions: Vec<_> = view.regions.iter().collect();
        regions.sort_by(|a, b| (&a.start_q, &a.id).cmp(&(&b.start_q, &b.id)));
        regions
            .into_iter()
            .map(|region| {
                make(
                    region.id.clone(),
                    "region",
                    region.label.clone(),
                    &region.start_q,
                    &region.end_q,
                )
            })
            .collect()
    };
    let blocks = |bars: u32| -> Result<Vec<Section>, AnalyzeError> {
        let mut result = Vec::new();
        match meter {
            Some(meter) => {
                let one = Rational::from_integer(1.into());
                let mut bar = meter
                    .q_to_bar(start)
                    .map_err(|e| AnalyzeError::new("E_RANGE", e.to_string()))?
                    .bar;
                let mut from = start.clone();
                while &from < end {
                    let last = bar + i64::from(bars) - 1;
                    let to = meter
                        .bar_to_q(last + 1, &one)
                        .map_err(|e| AnalyzeError::new("E_RANGE", e.to_string()))?;
                    let to = if &to > end { end.clone() } else { to };
                    result.push(make(
                        format!("bars-{bar}-{last}"),
                        "bars",
                        None,
                        &from,
                        &to,
                    )?);
                    bar = last + 1;
                    from = to;
                }
            }
            None => {
                let width = Rational::from_integer((4 * i64::from(bars)).into());
                let mut from = start.clone();
                while &from < end {
                    let next = &from + &width;
                    let to = if &next > end { end.clone() } else { next };
                    result.push(make(format!("q{from}-{to}"), "quarters", None, &from, &to)?);
                    from = to;
                }
            }
        }
        Ok(result)
    };
    match mode {
        SectionMode::Whole => Ok(Vec::new()),
        SectionMode::Regions => regions(),
        SectionMode::Bars(n) => blocks(*n),
        SectionMode::Auto if !view.regions.is_empty() => regions(),
        SectionMode::Auto => blocks(4),
    }
}

/// The blocks that lie wholly in `[start, end)`.
fn block_range(blocks: &[Block], start: u64, end: u64) -> std::ops::Range<usize> {
    let first = blocks.partition_point(|block| block.start < start);
    let last = blocks.partition_point(|block| block.start + block.frames <= end);
    first..last.max(first)
}

struct Source {
    port: PortRef,
    channels: u8,
    role: &'static str,
    /// For a stem, the mix-point nodes it feeds directly.
    mixes: Vec<String>,
    /// The first mix point downstream of this port, or the output.
    mix_point: Option<String>,
    /// Whether a node that receives score events lies at or upstream of this
    /// port, so that notes or hits drive what it plays.
    driven: bool,
    /// For a port named with `--lead`, where it is read and whose notes it
    /// plays.
    lead: Option<LeadRoute>,
}

struct LeadRoute {
    /// The mix point the lead is compared at.
    mix: String,
    /// The nodes at or upstream of the lead that receive notes.
    nodes: BTreeSet<String>,
}

fn port_name(port: &PortRef) -> String {
    format!("{}:{}", port.node, port.port)
}

/// The project output first, then every connected output port upstream of it
/// (or the requested ports, the leads and their mix points, and the master
/// chain), in name order.
fn sources(
    view: &PlanView<'_>,
    requested: &[PortRef],
    leads: &[PortRef],
    chain: &[String],
) -> Result<Vec<Source>, AnalyzeError> {
    let output = &view.output.output;
    let mut upstream = BTreeSet::from([output.node.clone()]);
    loop {
        let before = upstream.len();
        for connection in view.connections {
            if upstream.contains(&connection.to.node) {
                upstream.insert(connection.from.node.clone());
            }
        }
        if upstream.len() == before {
            break;
        }
    }
    let mut inputs: BTreeMap<&str, usize> = BTreeMap::new();
    for connection in view.connections {
        *inputs.entry(connection.to.node.as_str()).or_default() += 1;
    }
    let is_mix =
        |node: &str| node == output.node || inputs.get(node).is_some_and(|count| *count >= 2);
    // Whether a mix point lies at or upstream of `node`.
    let fed_from_mix = |node: &str| {
        let mut seen = BTreeSet::from([node]);
        let mut pending = vec![node];
        while let Some(current) = pending.pop() {
            if current != output.node && is_mix(current) {
                return true;
            }
            for connection in view.connections {
                if connection.to.node == current && seen.insert(connection.from.node.as_str()) {
                    pending.push(connection.from.node.as_str());
                }
            }
        }
        false
    };
    // Breadth first downstream, in connection order.
    let mix_point = |node: &str| -> Option<String> {
        let mut seen = BTreeSet::from([node]);
        let mut pending = std::collections::VecDeque::from([node]);
        while let Some(current) = pending.pop_front() {
            for connection in view.connections {
                if connection.from.node == current && seen.insert(connection.to.node.as_str()) {
                    if is_mix(&connection.to.node) {
                        return Some(connection.to.node.clone());
                    }
                    pending.push_back(connection.to.node.as_str());
                }
            }
        }
        None
    };
    let targets: BTreeSet<&str> = view
        .events()
        .map(|event| event.target.node.as_str())
        .collect();
    let driven = |node: &str| {
        let mut seen = BTreeSet::from([node]);
        let mut pending = vec![node];
        while let Some(current) = pending.pop() {
            if targets.contains(current) {
                return true;
            }
            for connection in view.connections {
                if connection.to.node == current && seen.insert(connection.from.node.as_str()) {
                    pending.push(connection.from.node.as_str());
                }
            }
        }
        false
    };
    let routes = lead_routes(view, leads, &upstream, &is_mix)?;
    // The output port of a lead's mix point; the project output is always
    // analysed.
    let mix_port = |mix: &str| -> Option<PortRef> {
        view.connections
            .iter()
            .find(|connection| {
                connection.from.node == mix && upstream.contains(&connection.to.node)
            })
            .map(|connection| connection.from.clone())
    };
    let role = |port: &PortRef| -> &'static str {
        if fed_from_mix(&port.node) {
            "bus"
        } else if view
            .connections
            .iter()
            .any(|connection| &connection.from == port && is_mix(&connection.to.node))
        {
            "stem"
        } else {
            "chain"
        }
    };
    let candidates: BTreeSet<PortRef> = if requested.is_empty() {
        view.connections
            .iter()
            .filter(|connection| upstream.contains(&connection.to.node))
            .map(|connection| connection.from.clone())
            .filter(|port| port != output && !port.node.starts_with("__"))
            .collect()
    } else {
        requested
            .iter()
            .chain(leads)
            .filter(|port| *port != output)
            .cloned()
            .chain(routes.values().filter_map(|route| mix_port(&route.mix)))
            .chain(
                chain
                    .iter()
                    .filter_map(|node| PortRef::new(node, "out").ok()),
            )
            .filter(|port| port != output)
            .collect()
    };
    let mut routes = routes;
    let mut result = Vec::with_capacity(candidates.len() + 1);
    for (port, role) in
        std::iter::once((output.clone(), "output")).chain(candidates.into_iter().map(|port| {
            let role = role(&port);
            (port, role)
        }))
    {
        match view.audio_output_channels(&port) {
            Ok(channels @ 1..=2) => {
                let mixes = if role == "stem" {
                    view.connections
                        .iter()
                        .filter(|connection| connection.from == port && is_mix(&connection.to.node))
                        .map(|connection| connection.to.node.clone())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect()
                } else {
                    Vec::new()
                };
                let driven = driven(&port.node);
                let mix_point = mix_point(&port.node);
                let lead = routes.remove(&port);
                result.push(Source {
                    port,
                    channels,
                    role,
                    mixes,
                    driven,
                    mix_point,
                    lead,
                })
            }
            Ok(_) if requested.is_empty() && role != "output" => {}
            Err(_) if requested.is_empty() && role != "output" => {}
            Ok(channels) => {
                return Err(AnalyzeError::new(
                    "E_PORT_TYPE",
                    format!(
                        "`{}` has {channels} channels; analysis supports mono or stereo",
                        port_name(&port)
                    ),
                ))
            }
            Err(failure) => return Err(AnalyzeError::plan(failure)),
        }
    }
    Ok(result)
}

/// Checks each `--lead` port and finds its mix point and its notes. A lead is
/// a mono or stereo port that reaches the project output and is not the
/// output, and notes reach it; no two leads play the same notes. Its mix point
/// is the nearest one downstream and, of several at the same distance, the
/// one nearest the output, so a lead feeding a bus and a reverb send is read
/// at the bus.
fn lead_routes(
    view: &PlanView<'_>,
    leads: &[PortRef],
    upstream: &BTreeSet<String>,
    is_mix: &dyn Fn(&str) -> bool,
) -> Result<BTreeMap<PortRef, LeadRoute>, AnalyzeError> {
    let output = &view.output.output;
    let usage = |message: String| AnalyzeError::new("E_USAGE", message);
    let note_targets: BTreeSet<&str> = view
        .events()
        .filter(|event| matches!(event.kind, EventKind::Note { .. }))
        .map(|event| event.target.node.as_str())
        .collect();
    // Each downstream step from `node`, nearest first.
    let downstream = |node: &str| -> Vec<Vec<String>> {
        let mut seen = BTreeSet::from([node.to_owned()]);
        let mut levels = Vec::new();
        let mut level = vec![node.to_owned()];
        while !level.is_empty() {
            let mut next = Vec::new();
            for current in &level {
                for connection in view.connections {
                    if &connection.from.node == current && seen.insert(connection.to.node.clone()) {
                        next.push(connection.to.node.clone());
                    }
                }
            }
            if !next.is_empty() {
                levels.push(next.clone());
            }
            level = next;
        }
        levels
    };
    let hops_to_output = |node: &str| {
        if node == output.node {
            return 0;
        }
        downstream(node)
            .iter()
            .position(|level| level.contains(&output.node))
            .map_or(usize::MAX, |index| index + 1)
    };
    let mut routes: BTreeMap<PortRef, LeadRoute> = BTreeMap::new();
    for lead in leads {
        let name = port_name(lead);
        if lead == output {
            return Err(usage(format!(
                "`{name}` is the project output; a lead is one part of the mix"
            )));
        }
        match view.audio_output_channels(lead) {
            Ok(1..=2) => {}
            Ok(channels) => {
                return Err(AnalyzeError::new(
                    "E_PORT_TYPE",
                    format!("`{name}` has {channels} channels; analysis supports mono or stereo"),
                ))
            }
            Err(failure) => return Err(AnalyzeError::plan(failure)),
        }
        if !view
            .connections
            .iter()
            .any(|connection| &connection.from == lead && upstream.contains(&connection.to.node))
        {
            return Err(usage(format!("`{name}` does not reach the project output")));
        }
        let mut nodes = BTreeSet::from([lead.node.clone()]);
        let mut pending = vec![lead.node.clone()];
        while let Some(current) = pending.pop() {
            for connection in view.connections {
                if connection.to.node == current && nodes.insert(connection.from.node.clone()) {
                    pending.push(connection.from.node.clone());
                }
            }
        }
        nodes.retain(|node| note_targets.contains(node.as_str()));
        if nodes.is_empty() {
            return Err(usage(format!(
                "no notes reach `{name}`; a lead must play notes"
            )));
        }
        if let Some((other, _)) = routes
            .iter()
            .find(|(other, route)| *other != lead && !route.nodes.is_disjoint(&nodes))
        {
            return Err(usage(format!(
                "`{}` and `{name}` play the same notes; name one of them as the lead",
                port_name(other)
            )));
        }
        // Every port that reaches the output has one: the output at worst.
        let mix = downstream(&lead.node)
            .into_iter()
            .find_map(|level| {
                level
                    .into_iter()
                    .filter(|node| is_mix(node))
                    .min_by_key(|node| hops_to_output(node))
            })
            .expect("a port that reaches the output has a mix point");
        routes.insert(lead.clone(), LeadRoute { mix, nodes });
    }
    Ok(routes)
}

/// A compressor keyed through its `sidechain` input that takes from a section
/// whose output barely dips over the beat: the parts it ducks are covered by
/// parts it does not, or it ducks too little to be heard.
fn pump_findings(
    view: &PlanView<'_>,
    reports: &[SourceReport],
    sections: &[Section],
    positions: &PositionMap<'_>,
) -> Vec<Finding> {
    let keyed = |node: &str| {
        view.nodes.iter().any(|candidate| {
            *candidate.id == node
                && matches!(
                    candidate.processor,
                    ProcessorView::Core(Processor::Compressor { .. })
                )
        }) && view
            .connections
            .iter()
            .any(|connection| connection.to.node == node && connection.to.port == "sidechain")
    };
    let output = &reports[0];
    let mut found = Vec::new();
    for report in reports.iter().filter(|report| {
        report
            .port
            .split_once(':')
            .is_some_and(|(node, _)| keyed(node))
    }) {
        let spans: Vec<(Option<&Section>, &Measures, &Measures)> = if sections.is_empty() {
            vec![(None, &report.whole, &output.whole)]
        } else {
            sections
                .iter()
                .zip(&report.sections)
                .zip(&output.sections)
                .map(|((section, own), out)| (Some(section), &own.measures, &out.measures))
                .collect()
        };
        for (section, own, out) in spans {
            let Some(reduction) = own
                .dynamics
                .as_ref()
                .and_then(|dynamics| dynamics.reduction_db)
                .filter(|reduction| *reduction >= PUMP_MIN_REDUCTION_DB)
            else {
                continue;
            };
            let Some(dip) = out.beat_dip_db.filter(|dip| *dip < PUMP_HEARD_DB) else {
                continue;
            };
            let own_dip = own.beat_dip_db.map_or(String::new(), |own| {
                format!("; `{}` alone dips {own} dB", report.port)
            });
            found.push(Finding {
                kind: "pump_unheard",
                event: None,
                severity: "warning",
                source: report.port.clone(),
                section: section.map(|section| section.id.clone()),
                at: section.map(|section| positions.at(section.start_frame)),
                value: dip,
                threshold: PUMP_HEARD_DB,
                message: format!(
                    "the keyed compressor takes {reduction} dB, but the output's level above \
                     300 Hz dips only {dip} dB over the beat{own_dip}"
                ),
            });
        }
    }
    found
}

/// Gain-automation truncation thresholds for `automation_cuts_note`.
const AUTO_CUT_AUDIBLE_LINEAR: f64 = 0.05;
const AUTO_CUT_MUTE_LINEAR: f64 = 0.01;
const AUTO_CUT_SLOW_FADE_SECONDS: f64 = 1.5;
const AUTO_CUT_SUSTAINED_NOTE_SECONDS: f64 = 0.45;
const AUTO_CUT_DEFAULT_TAIL_SECONDS: f64 = 0.25;
const AUTO_CUT_MIN_TAIL_SECONDS: f64 = 0.15;
const AUTO_CUT_MAX_TAIL_SECONDS: f64 = 0.50;
const AUTO_CUT_REST_AFTER_SECONDS: f64 = 0.40;

#[derive(Clone, Copy, Debug)]
struct GainKnot {
    frame: u64,
    gain: f64,
    shape: Interpolation,
}

#[derive(Clone, Copy, Debug)]
struct FastMuteDrop {
    mute_frame: u64,
    ramp_seconds: f64,
}

fn eval_gain_knots(knots: &[GainKnot], frame: u64) -> f64 {
    if knots.is_empty() {
        return 1.0;
    }
    let idx = knots.partition_point(|k| k.frame <= frame);
    if idx == 0 {
        return knots[0].gain;
    }
    let left = knots[idx - 1];
    let Some(&right) = knots.get(idx) else {
        return left.gain;
    };
    if right.frame <= left.frame {
        return right.gain;
    }
    let u = ((frame - left.frame) as f64 / (right.frame - left.frame) as f64).clamp(0.0, 1.0);
    match left.shape {
        Interpolation::Step => left.gain,
        Interpolation::Linear => left.gain + (right.gain - left.gain) * u,
        Interpolation::Exponential => {
            if left.gain > 0.0 && right.gain > 0.0 {
                left.gain * (right.gain / left.gain).powf(u)
            } else {
                left.gain + (right.gain - left.gain) * u
            }
        }
    }
}

fn gain_node_is_dominator(
    adj: &BTreeMap<&str, Vec<&str>>,
    source: &str,
    gain_node: &str,
    output: &str,
) -> bool {
    let reachable = |from: &str, to: &str, skip: Option<&str>| -> bool {
        if skip == Some(from) || skip == Some(to) {
            return false;
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut stack = vec![from];
        seen.insert(from);
        while let Some(cur) = stack.pop() {
            if cur == to {
                return true;
            }
            if let Some(nexts) = adj.get(cur) {
                for &nxt in nexts {
                    if skip != Some(nxt) && seen.insert(nxt) {
                        stack.push(nxt);
                    }
                }
            }
        }
        false
    };
    reachable(source, gain_node, None)
        && reachable(gain_node, output, None)
        && !reachable(source, output, Some(gain_node))
}

fn automation_knot_frame(
    lane: &crate::plan::AutomationView<'_>,
    offset: &Rational,
    timing: &TimingContext,
    rate: u32,
) -> Option<u64> {
    let raw = match (lane.clock, lane.anchor) {
        (AutomationClock::Score, AutomationAnchorView::Score(q)) => timing
            .frame_at_score(&(q + offset), &Rational::zero(), u64::from(rate))
            .ok()?,
        (AutomationClock::Seconds, AutomationAnchorView::Score(q)) => {
            let coord = timing.relative_at_score(q, offset).ok()?;
            timing.ceil_time(&coord, u64::from(rate)).ok()?
        }
        (AutomationClock::Seconds, AutomationAnchorView::Seconds(s)) => {
            let coord = timing.relative_at_seconds(&(s + offset)).ok()?;
            timing.ceil_time(&coord, u64::from(rate)).ok()?
        }
        _ => return None,
    };
    Some(raw.to_u64().unwrap_or(0))
}

fn param_to_linear_gain(is_fader_db: bool, value: &Rational) -> Option<f64> {
    let raw = value.to_f64()?;
    if !raw.is_finite() {
        return None;
    }
    if is_fader_db {
        Some(10.0_f64.powf(raw / 20.0))
    } else {
        Some(raw.max(0.0))
    }
}

/// Detect downstream serial `core.gain/1` or `core.fader/1` automations that
/// rapidly drop to mute while an active note is still playing or before a
/// held phrase-ending note's release tail can decay.
fn automation_cut_findings(
    view: &PlanView<'_>,
    timing: &TimingContext,
    sections: &[Section],
    positions: &PositionMap<'_>,
    (win_start, win_end): (u64, u64),
) -> Vec<Finding> {
    let rate = view.output.sample_rate_hz;
    let rate_f = f64::from(rate.max(1));
    let output_node = view.output.output.node.as_str();

    // Map automated gain/fader nodes to their `(is_fader_db, base_gain, lanes)`.
    let mut gain_nodes: BTreeMap<&str, (bool, f64, Vec<crate::plan::AutomationView<'_>>)> =
        BTreeMap::new();
    for lane in view.automations() {
        let Some(node) = view
            .nodes
            .iter()
            .find(|n| n.id == lane.target.node.as_str())
        else {
            continue;
        };
        let is_fader_db = match (&node.processor, lane.target.port.as_str()) {
            (ProcessorView::Core(Processor::Gain { .. }), "gain") => false,
            (ProcessorView::Core(Processor::Fader { .. }), "level") => true,
            _ => continue,
        };
        let base_gain = node
            .params
            .get(&lane.target.port)
            .and_then(|v| param_to_linear_gain(is_fader_db, v))
            .unwrap_or(1.0);
        gain_nodes
            .entry(node.id)
            .or_insert_with(|| (is_fader_db, base_gain, Vec::new()))
            .2
            .push(lane);
    }
    if gain_nodes.is_empty() {
        return Vec::new();
    }

    // Build flat knot timelines and fast mute-drop events per automated gain node.
    let mut node_timelines: BTreeMap<&str, (Vec<GainKnot>, Vec<FastMuteDrop>)> = BTreeMap::new();
    for (node_id, (is_fader_db, base_gain, lanes)) in gain_nodes {
        let mut lane_knots: Vec<Vec<GainKnot>> = Vec::new();
        for lane in &lanes {
            let mut ks = Vec::new();
            for pt in lane.points {
                let Some(frame) = automation_knot_frame(lane, &pt.position, timing, rate) else {
                    continue;
                };
                let Some(gain) = param_to_linear_gain(is_fader_db, &pt.value) else {
                    continue;
                };
                ks.push(GainKnot {
                    frame,
                    gain,
                    shape: pt.shape,
                });
            }
            if !ks.is_empty() {
                lane_knots.push(ks);
            }
        }
        if lane_knots.is_empty() {
            continue;
        }
        lane_knots.sort_by_key(|ks| ks[0].frame);

        let mut merged: Vec<GainKnot> = Vec::new();
        if lane_knots[0][0].frame > 0 {
            merged.push(GainKnot {
                frame: 0,
                gain: base_gain,
                shape: Interpolation::Step,
            });
        }
        for ks in lane_knots {
            let start_f = ks[0].frame;
            // Truncate any previous lane segment that extends beyond the new lane's start.
            if let Some(prev) = merged.last().copied() {
                if prev.frame < start_f {
                    let pre_val = eval_gain_knots(&merged, start_f);
                    if (pre_val - ks[0].gain).abs() > 1e-9 {
                        merged.push(GainKnot {
                            frame: start_f,
                            gain: pre_val,
                            shape: Interpolation::Step,
                        });
                    }
                }
            }
            merged.extend(ks);
        }

        // Extract fast drops from audible (>= 0.05) down to mute (<= 0.01),
        // tracking multi-segment ramps so intermediate points (e.g. 0.03) are not missed
        // and smooth multi-segment fade-outs measure their full fade duration.
        let mut drops: Vec<FastMuteDrop> = Vec::new();
        let mut was_audible = merged
            .first()
            .is_some_and(|k| k.gain >= AUTO_CUT_AUDIBLE_LINEAR);
        let mut fade_start: Option<u64> = None;
        for i in 0..merged.len().saturating_sub(1) {
            let left = merged[i];
            let right = merged[i + 1];
            if left.gain >= AUTO_CUT_AUDIBLE_LINEAR {
                was_audible = true;
            }
            if left.shape == Interpolation::Step {
                fade_start = None;
            } else if right.gain < left.gain {
                if fade_start.is_none() {
                    fade_start = Some(left.frame);
                }
            } else {
                fade_start = None;
            }
            if was_audible && left.gain > AUTO_CUT_MUTE_LINEAR && right.gain <= AUTO_CUT_MUTE_LINEAR
            {
                let (drop_start, mute_frame) = match left.shape {
                    Interpolation::Step => (right.frame, right.frame),
                    Interpolation::Linear => {
                        let denom = (left.gain - right.gain).max(1e-12);
                        let u = ((left.gain - AUTO_CUT_MUTE_LINEAR) / denom).clamp(0.0, 1.0);
                        let mf = left.frame.saturating_add(
                            ((right.frame.saturating_sub(left.frame)) as f64 * u).round() as u64,
                        );
                        (fade_start.unwrap_or(left.frame), mf)
                    }
                    Interpolation::Exponential => {
                        let u = if left.gain > 0.0 && right.gain > 0.0 && right.gain < left.gain {
                            ((AUTO_CUT_MUTE_LINEAR / left.gain).ln()
                                / (right.gain / left.gain).ln())
                            .clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        let mf = left.frame.saturating_add(
                            ((right.frame.saturating_sub(left.frame)) as f64 * u).round() as u64,
                        );
                        (fade_start.unwrap_or(left.frame), mf)
                    }
                };
                let ramp_seconds = mute_frame.saturating_sub(drop_start) as f64 / rate_f;
                if ramp_seconds < AUTO_CUT_SLOW_FADE_SECONDS {
                    drops.push(FastMuteDrop {
                        mute_frame,
                        ramp_seconds,
                    });
                }
                was_audible = false;
                fade_start = None;
            } else if right.gain >= AUTO_CUT_AUDIBLE_LINEAR {
                was_audible = true;
                if right.gain > left.gain {
                    fade_start = None;
                }
            }
        }
        if !drops.is_empty() {
            node_timelines.insert(node_id, (merged, drops));
        }
    }
    if node_timelines.is_empty() {
        return Vec::new();
    }

    // Build signal graph (excluding sidechain detector feeds).
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for conn in view.connections {
        if conn.to.port == "sidechain" {
            continue;
        }
        adj.entry(conn.from.node.as_str())
            .or_default()
            .push(conn.to.node.as_str());
    }

    // Group active notes by source node.
    let mut notes_by_node: BTreeMap<&str, Vec<EventView<'_>>> = BTreeMap::new();
    for ev in view.events() {
        if !matches!(ev.kind, EventKind::Note { .. }) {
            continue;
        }
        let off = ev.off_frame.unwrap_or(ev.on_frame);
        if off <= ev.on_frame || off <= win_start || ev.on_frame >= win_end {
            continue;
        }
        notes_by_node
            .entry(ev.target.node.as_str())
            .or_default()
            .push(ev);
    }

    let rest_frames = (AUTO_CUT_REST_AFTER_SECONDS * rate_f).round() as u64;
    let mut found = Vec::new();

    for (src_id, mut notes) in notes_by_node {
        notes.sort_by_key(|n| (n.on_frame, n.off_frame.unwrap_or(n.on_frame)));
        let dominating: Vec<&str> = node_timelines
            .keys()
            .copied()
            .filter(|&gn| gain_node_is_dominator(&adj, src_id, gn, output_node))
            .collect();
        if dominating.is_empty() {
            continue;
        }
        let tail_guard_s = view
            .nodes
            .iter()
            .find(|n| n.id == src_id)
            .and_then(|n| n.params.get("release"))
            .and_then(|r| r.to_f64())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(AUTO_CUT_MIN_TAIL_SECONDS, AUTO_CUT_MAX_TAIL_SECONDS))
            .unwrap_or(AUTO_CUT_DEFAULT_TAIL_SECONDS);
        let tail_guard_frames = (tail_guard_s * rate_f).round() as u64;

        for (idx, ev) in notes.iter().enumerate() {
            let on = ev.on_frame;
            let off = ev.off_frame.unwrap_or(on);
            let gate_s = (off - on) as f64 / rate_f;
            let next_on = notes.get(idx + 1).map(|n| n.on_frame);
            let is_phrase_ending =
                next_on.is_none_or(|n_on| n_on >= off.saturating_add(rest_frames));

            'gain_loop: for &gain_id in &dominating {
                let (knots, drops) = &node_timelines[gain_id];
                if eval_gain_knots(knots, on) < AUTO_CUT_AUDIBLE_LINEAR {
                    continue;
                }
                let is_channel_dropout = next_on.is_some_and(|n_on| {
                    n_on < off.saturating_add(rest_frames)
                        && eval_gain_knots(knots, n_on) <= AUTO_CUT_MUTE_LINEAR
                });
                if is_channel_dropout {
                    continue;
                }
                for drop in drops {
                    if drop.mute_frame < win_start || drop.mute_frame >= win_end {
                        continue;
                    }
                    let mid_note_cut = drop.mute_frame > on && drop.mute_frame < off;
                    let tail_choke = is_phrase_ending
                        && gate_s >= AUTO_CUT_SUSTAINED_NOTE_SECONDS
                        && drop.mute_frame >= off
                        && drop.mute_frame < off.saturating_add(tail_guard_frames);
                    if !mid_note_cut && !tail_choke {
                        continue;
                    }
                    let tail_ms = (drop.mute_frame as i128 - off as i128) as f64 * 1000.0 / rate_f;
                    let section = sections
                        .iter()
                        .find(|s| s.start_frame <= drop.mute_frame && drop.mute_frame < s.end_frame)
                        .map(|s| s.id.clone());
                    let detail = if tail_ms < 0.0 {
                        format!(
                            "reaches mute {:.0} ms before note-off (fade {:.2}s)",
                            -tail_ms, drop.ramp_seconds
                        )
                    } else {
                        format!(
                            "reaches mute {:.0} ms after note-off, leaving less than {:.0} ms of release tail (fade {:.2}s)",
                            tail_ms,
                            tail_guard_s * 1000.0,
                            drop.ramp_seconds
                        )
                    };
                    found.push(Finding {
                        kind: "automation_cuts_note",
                        event: Some(ev.address.to_owned()),
                        severity: "warning",
                        source: format!("{gain_id}:out"),
                        section,
                        at: Some(positions.at(drop.mute_frame)),
                        value: round2(tail_ms),
                        threshold: round2(tail_guard_s * 1000.0),
                        message: format!(
                            "downstream gain automation on `{gain_id}` cuts `{}` on `{src_id}`: {detail}",
                            ev.address
                        ),
                    });
                    break 'gain_loop;
                }
            }
        }
    }
    found
}

/// Thresholds for `unison_stereo_clone` (fake double-tracking where two
/// opposite-panned tracks play identical notes at 0 ms timing spread).
const UNISON_CLONE_MIN_NOTES: usize = 8;
const UNISON_CLONE_MIN_BALANCE_DB: f64 = 2.0;
const UNISON_CLONE_MIN_RATIO: f64 = 0.85;
const UNISON_CLONE_MAX_VEL_DIFF: f64 = 0.01;
const UNISON_CLONE_MAX_PITCH_DIFF_CENTS: i64 = 2;

#[derive(Clone, Copy, Debug)]
struct CloneNote {
    on_frame: u64,
    pitch_cents: i64,
    velocity: f64,
}

/// Detect pairs of note-playing tracks panned to opposite stereo sides that
/// play essentially identical note timings, pitches, and velocities (0 ms
/// spread) — a common MIDI fake-double-tracking artifact that MaaC's `vary`
/// or alternate voicings resolve cleanly.
fn unison_stereo_clone_findings(
    view: &PlanView<'_>,
    reports: &[SourceReport],
    positions: &PositionMap<'_>,
    (win_start, win_end): (u64, u64),
) -> Vec<Finding> {
    let rate = view.output.sample_rate_hz.max(1);
    let frame_tol = (u64::from(rate) / 1000).max(1);

    // 1) Collect compiled notes per target node inside the analysed window.
    let mut notes_by_node: BTreeMap<&str, Vec<CloneNote>> = BTreeMap::new();
    for ev in view.events() {
        let EventKind::Note {
            pitch_hz, velocity, ..
        } = ev.kind
        else {
            continue;
        };
        let off = ev.off_frame.unwrap_or(ev.on_frame);
        if off <= ev.on_frame || ev.on_frame < win_start || ev.on_frame >= win_end {
            continue;
        }
        if !pitch_hz.is_finite() || *pitch_hz <= 0.0 {
            continue;
        }
        let pitch_cents = (1200.0 * (*pitch_hz / 440.0).log2()).round() as i64;
        let vel = velocity.to_f64().unwrap_or(0.0);
        notes_by_node
            .entry(ev.target.node.as_str())
            .or_default()
            .push(CloneNote {
                on_frame: ev.on_frame,
                pitch_cents,
                velocity: vel,
            });
    }
    notes_by_node.retain(|_, ns| ns.len() >= UNISON_CLONE_MIN_NOTES);
    if notes_by_node.len() < 2 {
        return Vec::new();
    }
    for ns in notes_by_node.values_mut() {
        ns.sort_by_key(|n| (n.on_frame, n.pitch_cents));
    }

    // 2) Propagate upstream note-playing sources through audio connections
    //    (excluding sidechain detector inputs) so we find each note source's
    //    exclusive stereo stem port and measured stereo balance.
    let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for conn in view.connections {
        if conn.to.port == "sidechain" {
            continue;
        }
        adj.entry(conn.from.node.as_str())
            .or_default()
            .push(conn.to.node.as_str());
    }
    let mut upstream_sources: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for &src in notes_by_node.keys() {
        let mut seen = BTreeSet::from([src]);
        let mut stack = vec![src];
        while let Some(cur) = stack.pop() {
            upstream_sources.entry(cur).or_default().insert(src);
            if let Some(nexts) = adj.get(cur) {
                for &nxt in nexts {
                    if seen.insert(nxt) {
                        stack.push(nxt);
                    }
                }
            }
        }
    }

    // Map each note source to its best exclusive stereo SourceReport `(port, balance_db)`.
    let mut stereo_by_src: BTreeMap<&str, (&str, f64, bool)> = BTreeMap::new();
    for rep in reports {
        if rep.channels != 2 || !rep.whole.is_active() {
            continue;
        }
        let Some((node_id, _)) = rep.port.split_once(':') else {
            continue;
        };
        let Some(bal) = rep.whole.stereo.as_ref().and_then(|s| s.balance_db) else {
            continue;
        };
        let Some(srcs) = upstream_sources.get(node_id) else {
            continue;
        };
        if srcs.len() != 1 {
            continue;
        }
        let src = *srcs.iter().next().expect("checked len == 1");
        let is_stem = rep.role == "stem";
        stereo_by_src
            .entry(src)
            .and_modify(|cur| {
                // Prefer `stem` role (post-panner), or larger |balance_db| within the same role.
                if (is_stem && !cur.2) || (is_stem == cur.2 && bal.abs() > cur.1.abs()) {
                    *cur = (rep.port.as_str(), bal, is_stem);
                }
            })
            .or_insert((rep.port.as_str(), bal, is_stem));
    }

    let candidates: Vec<(&str, &str, f64)> = stereo_by_src
        .into_iter()
        .filter_map(|(src, (port, bal, _))| {
            (bal.abs() >= UNISON_CLONE_MIN_BALANCE_DB).then_some((src, port, bal))
        })
        .collect();
    if candidates.len() < 2 {
        return Vec::new();
    }

    let mut found = Vec::new();
    for i in 0..candidates.len() {
        let (src_a, port_a, bal_a) = candidates[i];
        let notes_a = &notes_by_node[src_a];
        for &(src_b, port_b, bal_b) in &candidates[i + 1..] {
            // Require opposite stereo sides (one left-weighted, one right-weighted).
            if bal_a.signum() == bal_b.signum() {
                continue;
            }
            let notes_b = &notes_by_node[src_b];
            let mut matched = 0usize;
            let mut first_match_frame = None;
            let mut used_b = vec![false; notes_b.len()];
            let mut j_start = 0usize;
            for na in notes_a {
                while j_start < notes_b.len()
                    && notes_b[j_start].on_frame.saturating_add(frame_tol) < na.on_frame
                {
                    j_start += 1;
                }
                let mut j = j_start;
                while j < notes_b.len()
                    && notes_b[j].on_frame <= na.on_frame.saturating_add(frame_tol)
                {
                    if !used_b[j]
                        && (notes_b[j].pitch_cents - na.pitch_cents).abs()
                            <= UNISON_CLONE_MAX_PITCH_DIFF_CENTS
                        && (notes_b[j].velocity - na.velocity).abs() <= UNISON_CLONE_MAX_VEL_DIFF
                    {
                        used_b[j] = true;
                        matched += 1;
                        if first_match_frame.is_none() {
                            first_match_frame = Some(na.on_frame);
                        }
                        break;
                    }
                    j += 1;
                }
            }
            let denom = notes_a.len().min(notes_b.len());
            let ratio = matched as f64 / denom.max(1) as f64;
            if matched >= UNISON_CLONE_MIN_NOTES && ratio >= UNISON_CLONE_MIN_RATIO {
                let pct = round2(ratio * 100.0);
                let _ = port_b;
                found.push(Finding {
                    kind: "unison_stereo_clone",
                    event: None,
                    severity: "warning",
                    source: port_a.to_owned(),
                    section: None,
                    at: first_match_frame.map(|f| positions.at(f)),
                    value: pct,
                    threshold: round2(UNISON_CLONE_MIN_RATIO * 100.0),
                    message: format!(
                        "`{src_a}` ({bal_a:+.1} dB) and `{src_b}` ({bal_b:+.1} dB) play {matched} \
                         identical notes ({pct:.0}%) at 0 ms timing spread on opposite stereo sides; \
                         add distinct `vary` seeds (e.g. timing = 8-12ms) or alternate voicings for \
                         true double-tracking"
                    ),
                });
            }
        }
    }
    found
}

/// Parts that disagree about swing in one section: some play off-beat eighths
/// straight (x + 1/2q) while others swing them (x + 2/3q). At 90 bpm the two
/// positions are 111 ms apart.
fn groove_findings(
    view: &PlanView<'_>,
    sections: &[Section],
    positions: &PositionMap<'_>,
    (start, end): (u64, u64),
) -> Vec<Finding> {
    let half = Rational::new(1.into(), 2.into());
    let two_thirds = Rational::new(2.into(), 3.into());
    let whole = [(None, start, end)];
    let groups: Vec<(Option<&Section>, u64, u64)> = if sections.is_empty() {
        whole.to_vec()
    } else {
        sections
            .iter()
            .map(|s| (Some(s), s.start_frame, s.end_frame))
            .collect()
    };
    let mut found = Vec::new();
    for (section, start, end) in groups {
        // Per target node: (straight, swung) off-beat eighths.
        let mut parts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for event in view.events() {
            if matches!(event.kind, EventKind::Message { .. })
                || event.on_frame < start
                || event.on_frame >= end
            {
                continue;
            }
            let q = event.score_on_q;
            let fraction = q - Rational::from_integer(q.floor().to_integer());
            let counts = parts.entry(event.target.node.clone()).or_default();
            if fraction == half {
                counts.0 += 1;
            } else if fraction == two_thirds {
                counts.1 += 1;
            }
        }
        let straight: Vec<(&String, usize)> = parts
            .iter()
            .filter(|(_, c)| c.0 >= GROOVE_MIN_ONSETS)
            .map(|(p, c)| (p, c.0))
            .collect();
        let swung: Vec<(&String, usize)> = parts
            .iter()
            .filter(|(_, c)| c.1 >= GROOVE_MIN_ONSETS)
            .map(|(p, c)| (p, c.1))
            .collect();
        if straight.is_empty() || swung.is_empty() {
            continue;
        }
        let list = |parts: &[(&String, usize)]| {
            parts
                .iter()
                .map(|(part, count)| format!("`{part}` ({count})"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        // Name the part on the grid with fewer onsets.
        let total = |parts: &[(&String, usize)]| parts.iter().map(|(_, n)| n).sum::<usize>();
        let minority = if total(&straight) < total(&swung) {
            &straight
        } else {
            &swung
        };
        let (part, count) = minority
            .iter()
            .max_by_key(|(_, count)| *count)
            .expect("nonempty");
        found.push(Finding {
            kind: "groove_mismatch",
            event: None,
            severity: "warning",
            source: format!("{part}:events"),
            section: section.map(|s| s.id.clone()),
            at: section.map(|s| positions.at(s.start_frame)),
            value: *count as f64,
            threshold: GROOVE_MIN_ONSETS as f64,
            message: format!(
                "off-beat eighths are swung in {} but straight in {}",
                list(&swung),
                list(&straight)
            ),
        });
    }
    found
}

/// The most a note's pitch expression may move across its pitch estimate,
/// in cents, for the note to be checked.
const EXPRESSED_SPREAD_CENTS: f64 = 50.0;

/// A pitch expression's value in cents at `frame` of `event`'s gate.
fn expressed_cents(
    event: &EventView<'_>,
    expression: &PitchExpression,
    frame: u64,
    rate: u32,
) -> f64 {
    let coordinate = expression.clock.coordinate_for_view(event, frame, rate);
    expression.cents_at(&coordinate).to_f64().unwrap_or(0.0)
}

/// The mean of a pitch expression over frames `[from, to)`, and how far it
/// moves there, from 32 evenly spaced frames.
fn expression_span(
    event: &EventView<'_>,
    expression: &PitchExpression,
    from: u64,
    to: u64,
    rate: u32,
) -> (f64, f64) {
    const SAMPLES: u64 = 32;
    let last = to.saturating_sub(from).saturating_sub(1);
    let values: Vec<f64> = (0..SAMPLES)
        .map(|k| expressed_cents(event, expression, from + last * k / (SAMPLES - 1), rate))
        .collect();
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (mean, high - low)
}

/// A window for every note and hit whose onset lies in `[start, end)` and
/// whose target is an analysed source, in onset order.
fn note_windows(
    view: &PlanView<'_>,
    sources: &[Source],
    rate: u32,
    start: u64,
    end: u64,
) -> Vec<notes::Window> {
    let seconds = |s: f64| (s * f64::from(rate)).round() as u64;
    let (note_max, hit_length) = (seconds(notes::NOTE_MAX_S), seconds(notes::HIT_S));
    let tail = seconds(notes::TAIL_S);
    let events: Vec<_> = view
        .events()
        .filter(|event| !matches!(event.kind, EventKind::Message { .. }))
        .collect();
    // Each node's events, to find notes that no other note overlaps.
    let mut by_node: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, event) in events.iter().enumerate() {
        by_node
            .entry(event.target.node.as_str())
            .or_default()
            .push(index);
    }
    let sounding = |index: usize| {
        let event = &events[index];
        let off = event.off_frame.unwrap_or(event.on_frame + hit_length);
        (event.on_frame, off.max(event.on_frame + 1))
    };
    let mut windows = Vec::new();
    for (index, event) in events.iter().enumerate() {
        if event.on_frame < start || event.on_frame >= end {
            continue;
        }
        let hit_piece = match event.kind {
            EventKind::Hit { key, .. } => view
                .nodes
                .iter()
                .find(|node| node.id.as_str() == event.target.node.as_str())
                .and_then(|node| match node.processor {
                    ProcessorView::Core(Processor::KitInstrument { kit, .. }) => view
                        .kit_program(kit)
                        .and_then(|program| program.piece_for_key(key))
                        .map(|piece| piece.id.as_str()),
                    _ => None,
                }),
            _ => None,
        };
        let Some(target) = hit_piece
            .and_then(|piece_id| {
                sources.iter().position(|source| {
                    source.port.node == *event.target.node && source.port.port == piece_id
                })
            })
            .or_else(|| {
                sources.iter().position(|source| {
                    source.port.node == *event.target.node && source.port.port == "out"
                })
            })
            .or_else(|| {
                sources
                    .iter()
                    .position(|source| source.port.node == *event.target.node)
            })
        else {
            continue;
        };
        let mix = sources[target]
            .mix_point
            .as_ref()
            .and_then(|node| sources.iter().position(|source| &source.port.node == node));
        let window_end = match event.off_frame {
            Some(off) => off.min(event.on_frame + note_max),
            None => event.on_frame + hit_length,
        }
        .min(end);
        if window_end <= event.on_frame {
            continue;
        }
        let (written_hz, expression) = match event.kind {
            EventKind::Note {
                pitch_hz,
                pitch_expression,
                ..
            } => (Some(*pitch_hz), pitch_expression.as_ref()),
            _ => (None, None),
        };
        // A connected note that slides into its pitch is estimated once the
        // slide has landed (§8.3): a slurred slide ends at most 42 % of its
        // length after the onset, and the players' timing spreads it further.
        let skip = notes::pitch_skip(rate).max(
            event
                .join
                .and_then(|join| join.slide_seconds.as_ref())
                .and_then(|slide| slide.to_f64())
                .map_or(0, |slide| notes::slide_skip(slide, rate)),
        );
        // A note with a pitch expression is checked against its expressed
        // pitch: the written pitch moved by the expression's mean over the
        // estimate. One whose expression moves too far there is not checked.
        let mut checkable = true;
        let pitch_hz = written_hz.map(|hz| {
            let Some(expression) = expression else {
                return hz;
            };
            let from = event.on_frame + skip;
            let first = hz * 2f64.powf(expressed_cents(event, expression, from, rate) / 1200.0);
            let to = from + notes::pitch_samples(first, rate);
            let (mean, spread) = expression_span(event, expression, from, to, rate);
            checkable = spread <= EXPRESSED_SPREAD_CENTS;
            hz * 2f64.powf(mean / 1200.0)
        });
        // Lone while the pitch is measured: from the onset to the end of the
        // samples the estimate needs.
        let pitch_end = pitch_hz.map_or(event.on_frame, |hz| {
            event.on_frame + skip + notes::pitch_samples(hz, rate)
        });
        let lone = checkable
            && by_node[event.target.node.as_str()].iter().all(|&other| {
                let (on, off) = sounding(other);
                other == index || on >= pitch_end || off <= event.on_frame
            });
        // Earlier notes on the node whose release may ring under the
        // estimate, most recently released first.
        let mut released: Vec<(u64, f64)> = by_node[event.target.node.as_str()]
            .iter()
            .filter_map(|&other| match events[other].kind {
                EventKind::Note {
                    pitch_hz,
                    pitch_expression,
                    ..
                } => {
                    let off = events[other].off_frame?;
                    // A release holds the expression's value at the gate's end.
                    (other != index && off <= event.on_frame && off + tail >= pitch_end).then(
                        || {
                            let cents = pitch_expression.as_ref().map_or(0.0, |expression| {
                                expressed_cents(&events[other], expression, off, rate)
                            });
                            (off, pitch_hz * 2f64.powf(cents / 1200.0))
                        },
                    )
                }
                _ => None,
            })
            .collect();
        released.sort_by_key(|&(off, _)| std::cmp::Reverse(off));
        let mut ringing: Vec<f64> = Vec::new();
        if let Some(hz) = pitch_hz.filter(|_| lone) {
            for (_, earlier) in released {
                if ringing.len() < notes::MAX_TAILS
                    && !notes::is_harmonic_of(hz, earlier)
                    && !ringing
                        .iter()
                        .any(|&kept| notes::is_harmonic_of(earlier, kept))
                {
                    ringing.push(earlier);
                }
            }
        }
        windows.push(notes::Window::new(
            event.address.clone(),
            target,
            mix,
            event.on_frame,
            window_end,
            pitch_hz,
            lone,
            ringing,
            skip,
            rate,
        ));
    }
    windows.sort_by_key(|window| window.start);
    windows
}

fn flush_pitch_jobs(
    pending: &mut Vec<(usize, notes::PitchJob)>,
    windows: &mut [notes::Window],
    rate: u32,
) {
    if pending.is_empty() {
        return;
    }
    let workers = crate::export::parallel_cap().min(pending.len());
    if workers <= 1 {
        for (idx, job) in pending.drain(..) {
            let pitch = notes::estimate_pitch(job.samples, &job.ringing, rate, job.pitch_hz);
            windows[idx].set_pitch_result(pitch);
        }
        return;
    }
    let mut batch = std::mem::take(pending);
    let chunk_size = batch.len().div_ceil(workers);
    type PitchBatchJob = Box<dyn FnOnce() -> Vec<(usize, Option<notes::Pitch>)> + Send + 'static>;
    let mut jobs: Vec<PitchBatchJob> = Vec::with_capacity(workers);
    while !batch.is_empty() {
        let take = chunk_size.min(batch.len());
        let chunk: Vec<(usize, notes::PitchJob)> = batch.drain(..take).collect();
        jobs.push(Box::new(move || {
            chunk
                .into_iter()
                .map(|(idx, job)| {
                    let pitch =
                        notes::estimate_pitch(job.samples, &job.ringing, rate, job.pitch_hz);
                    (idx, pitch)
                })
                .collect()
        }));
    }
    for chunk_results in crate::dsp::pool::map(jobs).into_iter().flatten() {
        for (idx, pitch) in chunk_results {
            windows[idx].set_pitch_result(pitch);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn aggregate_metered_frame(
    frame_index: u64,
    values: &[notes::FrameValues],
    reductions: &[f64],
    in_sections: &[usize],
    taps: &mut [dynamics::Tap],
    fold: &mut beat::BeatFold,
    windows: &mut [notes::Window],
    next_window: &mut usize,
    active: &mut Vec<usize>,
    pending_pitch: &mut Vec<(usize, notes::PitchJob)>,
    pitch_batch_size: usize,
    lead_windows: &mut [lead::LeadWindow],
    next_lead: &mut usize,
    lead_active: &mut Vec<usize>,
    rate: u32,
) {
    for (tap, &reduction) in taps.iter_mut().zip(reductions) {
        tap.add(values[tap.source].k, reduction, in_sections);
    }
    fold.push(frame_index, values.iter().map(|value| value.mono));
    while *next_window < windows.len() && windows[*next_window].start <= frame_index {
        active.push(*next_window);
        *next_window += 1;
    }
    active.retain(|&index| {
        let window = &mut windows[index];
        if frame_index >= window.end {
            if let Some(job) = window.take_pitch_job(true) {
                pending_pitch.push((index, job));
            }
            return false;
        }
        window.add(frame_index, values);
        if let Some(job) = window.take_pitch_job(false) {
            pending_pitch.push((index, job));
        }
        true
    });
    if pending_pitch.len() >= pitch_batch_size {
        flush_pitch_jobs(pending_pitch, windows, rate);
    }
    while *next_lead < lead_windows.len() && lead_windows[*next_lead].start <= frame_index {
        lead_active.push(*next_lead);
        *next_lead += 1;
    }
    lead_active.retain(|&index| {
        let window = &mut lead_windows[index];
        if frame_index >= window.end {
            return false;
        }
        window.add(values);
        true
    });
}

#[allow(clippy::too_many_arguments)]
fn flush_parallel_meter_batch(
    meters: &mut Vec<SourceMeter>,
    batch_samples: &mut Vec<Vec<f64>>,
    batch_values: &mut Vec<Vec<notes::FrameValues>>,
    batch_reductions: &mut Vec<f64>,
    batch_start_frame: u64,
    batch_len: usize,
    section_bounds: &std::sync::Arc<Vec<(usize, u64, u64)>>,
    sections: &[Section],
    section_order: &[usize],
    next_section: &mut usize,
    in_sections: &mut Vec<usize>,
    values: &mut [notes::FrameValues],
    taps: &mut [dynamics::Tap],
    fold: &mut beat::BeatFold,
    windows: &mut [notes::Window],
    next_window: &mut usize,
    active: &mut Vec<usize>,
    pending_pitch: &mut Vec<(usize, notes::PitchJob)>,
    pitch_batch_size: usize,
    lead_windows: &mut [lead::LeadWindow],
    next_lead: &mut usize,
    lead_active: &mut Vec<usize>,
    rate: u32,
) -> bool {
    let owned_meters = std::mem::take(meters);
    let owned_samples = std::mem::take(batch_samples);
    let owned_values = std::mem::take(batch_values);
    let mut items: Vec<(SourceMeter, Vec<f64>, Vec<notes::FrameValues>)> = owned_meters
        .into_iter()
        .zip(owned_samples)
        .zip(owned_values)
        .map(|((meter, samples), port_values)| (meter, samples, port_values))
        .collect();
    let workers = crate::export::parallel_cap().min(items.len());
    let chunk_size = items.len().div_ceil(workers.max(1));
    type PortBatchChunk = Vec<(SourceMeter, Vec<f64>, Vec<notes::FrameValues>)>;
    let mut jobs: Vec<Box<dyn FnOnce() -> PortBatchChunk + Send + 'static>> =
        Vec::with_capacity(workers);
    while !items.is_empty() {
        let take = chunk_size.min(items.len());
        let mut chunk: PortBatchChunk = items.drain(..take).collect();
        let bounds = std::sync::Arc::clone(section_bounds);
        jobs.push(Box::new(move || {
            for (meter, samples, port_values) in &mut chunk {
                meter.push_batch(samples, batch_start_frame, &bounds, port_values);
                samples.clear();
            }
            chunk
        }));
    }
    let results = crate::dsp::pool::map(jobs);
    for res in results {
        let Some(chunk) = res else {
            return false;
        };
        for (meter, samples, port_values) in chunk {
            meters.push(meter);
            batch_samples.push(samples);
            batch_values.push(port_values);
        }
    }
    let tap_count = taps.len();
    for offset in 0..batch_len {
        let f = batch_start_frame + offset as u64;
        while *next_section < section_order.len()
            && sections[section_order[*next_section]].start_frame <= f
        {
            in_sections.push(section_order[*next_section]);
            *next_section += 1;
        }
        in_sections.retain(|&index| f < sections[index].end_frame);
        for (port_idx, slot) in values.iter_mut().enumerate() {
            *slot = batch_values[port_idx][offset];
        }
        let red_slice = if tap_count == 0 {
            &[][..]
        } else {
            &batch_reductions[offset * tap_count..(offset + 1) * tap_count]
        };
        aggregate_metered_frame(
            f,
            values,
            red_slice,
            in_sections,
            taps,
            fold,
            windows,
            next_window,
            active,
            pending_pitch,
            pitch_batch_size,
            lead_windows,
            next_lead,
            lead_active,
            rate,
        );
    }
    batch_reductions.clear();
    true
}

fn note_reports(
    windows: &[notes::Window],
    sources: &[Source],
    sections: &[Section],
    rate: u32,
) -> Vec<NoteReport> {
    let channels: Vec<u8> = sources.iter().map(|source| source.channels).collect();
    windows
        .iter()
        .map(|window| {
            let outcome = notes::outcome(window, &channels, rate);
            let periodic = outcome
                .pitch
                .as_ref()
                .filter(|pitch| pitch.aperiodicity <= notes::APERIODIC);
            let status = if outcome
                .level_lufs
                .is_none_or(|level| level <= SILENT_NOTE_LUFS)
            {
                "silent"
            } else if periodic.is_some_and(|pitch| pitch.cents.abs() > PITCH_LIMIT_CENTS) {
                "pitch_mismatch"
            } else if outcome
                .share_db
                .is_some_and(|share| share <= BURIED_NOTE_DB)
            {
                "buried"
            } else if outcome.pitch.is_some() && periodic.is_none() {
                "unpitched"
            } else {
                "ok"
            };
            NoteReport {
                event: window.address.clone(),
                source: port_name(&sources[window.target].port),
                start_frame: window.start,
                section: sections
                    .iter()
                    .find(|s| s.start_frame <= window.start && window.start < s.end_frame)
                    .map(|s| s.id.clone()),
                level_lufs: outcome.level_lufs.filter(|level| *level > SILENT_NOTE_LUFS),
                share_db: outcome.share_db,
                cents: outcome.pitch.as_ref().map(|pitch| pitch.cents),
                aperiodicity: outcome.pitch.as_ref().map(|pitch| pitch.aperiodicity),
                status,
            }
        })
        .collect()
}

fn is_silent(note: &NoteReport) -> bool {
    note.level_lufs.is_none()
}

fn is_buried(note: &NoteReport) -> bool {
    !is_silent(note) && note.share_db.is_some_and(|share| share <= BURIED_NOTE_DB)
}

fn pitched_cents(note: &NoteReport) -> Option<f64> {
    note.cents
        .filter(|_| note.aperiodicity.is_some_and(|a| a <= notes::APERIODIC) && !is_silent(note))
}

fn summary<'n>(notes: impl Iterator<Item = &'n NoteReport>) -> Option<NoteSummary> {
    let notes: Vec<&NoteReport> = notes.collect();
    if notes.is_empty() {
        return None;
    }
    let mut cents: Vec<f64> = notes
        .iter()
        .filter_map(|note| pitched_cents(note))
        .collect();
    cents.sort_by(f64::total_cmp);
    let median = (!cents.is_empty()).then(|| {
        let middle = cents.len() / 2;
        if cents.len() % 2 == 1 {
            cents[middle]
        } else {
            round2((cents[middle - 1] + cents[middle]) / 2.0)
        }
    });
    Some(NoteSummary {
        measured: notes.len(),
        silent: notes.iter().filter(|note| is_silent(note)).count(),
        buried: notes.iter().filter(|note| is_buried(note)).count(),
        pitched: cents.len(),
        unpitched: notes
            .iter()
            .filter(|note| note.aperiodicity.is_some() && pitched_cents(note).is_none())
            .count(),
        pitch_mismatches: cents.iter().filter(|c| c.abs() > PITCH_LIMIT_CENTS).count(),
        median_cents: median,
        max_abs_cents: cents.iter().map(|c| c.abs()).reduce(f64::max),
    })
}

fn attach_note_summaries(reports: &mut [SourceReport], notes: &[NoteReport]) {
    for report in reports.iter_mut() {
        report.whole.notes = summary(notes.iter().filter(|note| note.source == report.port));
        for section in &mut report.sections {
            section.measures.notes = summary(
                notes
                    .iter()
                    .filter(|note| note.source == report.port)
                    .filter(|note| note.section.as_deref() == Some(section.section.as_str())),
            );
        }
    }
}

/// One finding per kind, part and section, naming the worst note.
fn note_findings(notes: &[NoteReport], positions: &PositionMap<'_>) -> Vec<Finding> {
    // (kind, source, section) -> (count, worst note, its value, badness)
    type Group<'n> = (usize, &'n NoteReport, f64, f64);
    let mut groups: BTreeMap<(&'static str, &str, Option<&str>), Group<'_>> = BTreeMap::new();
    for note in notes {
        let mut push = |kind: &'static str, value: f64, badness: f64| {
            let entry = groups
                .entry((kind, note.source.as_str(), note.section.as_deref()))
                .or_insert((0, note, value, badness));
            entry.0 += 1;
            if badness > entry.3 {
                (entry.1, entry.2, entry.3) = (note, value, badness);
            }
        };
        if is_silent(note) {
            push("silent_note", -120.0, 120.0);
            continue;
        }
        if let Some(share) = note.share_db.filter(|share| *share <= BURIED_NOTE_DB) {
            push("buried_note", share, -share);
        }
        if let Some(cents) = pitched_cents(note).filter(|c| c.abs() > PITCH_LIMIT_CENTS) {
            push("pitch_mismatch", cents, cents.abs());
        }
    }
    groups
        .into_iter()
        .map(|((kind, source, section), (count, note, value, _))| {
            let (notes_text, verb) = if count == 1 {
                ("1 note".to_owned(), "s")
            } else {
                (format!("{count} notes"), "")
            };
            let (severity, threshold, message) = match kind {
                "silent_note" => (
                    "warning",
                    SILENT_NOTE_LUFS,
                    format!(
                        "{notes_text} on `{source}` produce{verb} no sound; the first is `{}`",
                        note.event
                    ),
                ),
                "buried_note" => (
                    "info",
                    BURIED_NOTE_DB,
                    format!(
                        "{notes_text} on `{source}` hold{verb} {BURIED_NOTE_DB} dB or less of the band at the mix point; `{}` holds {value} dB",
                        note.event
                    ),
                ),
                _ => (
                    "warning",
                    PITCH_LIMIT_CENTS,
                    format!(
                        "{notes_text} on `{source}` sound{verb} more than {PITCH_LIMIT_CENTS} cents off the written pitch; `{}` is {value:+} cents",
                        note.event
                    ),
                ),
            };
            Finding {
                kind,
                event: Some(note.event.clone()),
                severity,
                source: source.to_owned(),
                section: section.map(str::to_owned),
                at: Some(positions.at(note.start_frame)),
                value,
                threshold,
                message,
            }
        })
        .collect()
}

/// The named leads with their sources and mix points, in the order named.
fn resolve_leads(sources: &[Source], ports: &[PortRef]) -> Result<Vec<lead::Lead>, AnalyzeError> {
    let find = |port: &PortRef| {
        sources
            .iter()
            .position(|source| &source.port == port)
            .and_then(|index| sources[index].lead.as_ref().map(|route| (index, route)))
            .expect("every lead is an analysed source")
    };
    ports
        .iter()
        .map(|port| {
            let (source, route) = find(port);
            let mix = sources
                .iter()
                .position(|source| source.port.node == route.mix)
                .ok_or_else(|| {
                    AnalyzeError::new(
                        "E_USAGE",
                        format!(
                            "the mix point `{}` of lead `{}` is not a mono or stereo source",
                            route.mix,
                            port_name(port)
                        ),
                    )
                })?;
            let others = ports
                .iter()
                .filter(|other| *other != port)
                .map(find)
                .filter(|(_, other)| other.mix == route.mix)
                .map(|(index, _)| index)
                .collect();
            Ok(lead::Lead {
                port: port_name(port),
                source,
                mix_node: route.mix.clone(),
                mix,
                others,
                nodes: route.nodes.clone(),
            })
        })
        .collect()
}

/// A window for every note whose onset lies in `[start, end)` and that
/// reaches a lead, in onset order.
fn lead_windows(
    view: &PlanView<'_>,
    sources: &[Source],
    leads: &[lead::Lead],
    rate: u32,
    start: u64,
    end: u64,
) -> Vec<lead::LeadWindow> {
    let note_max = (notes::NOTE_MAX_S * f64::from(rate)).round() as u64;
    let channels: Vec<u8> = sources.iter().map(|source| source.channels).collect();
    let mut windows: Vec<lead::LeadWindow> = view
        .events()
        .filter(|event| matches!(event.kind, EventKind::Note { .. }))
        .filter(|event| start <= event.on_frame && event.on_frame < end)
        .filter_map(|event| {
            let index = leads
                .iter()
                .position(|lead| lead.nodes.contains(event.target.node.as_str()))?;
            let window_end = event
                .off_frame
                .map_or(event.on_frame + note_max, |off| {
                    off.min(event.on_frame + note_max)
                })
                .min(end);
            (window_end > event.on_frame).then(|| {
                lead::LeadWindow::new(
                    event.address.clone(),
                    index,
                    &leads[index],
                    &channels,
                    event.on_frame,
                    window_end,
                )
            })
        })
        .collect();
    windows.sort_by_key(|window| window.start);
    windows
}

fn lead_reports(
    windows: &[lead::LeadWindow],
    leads: &[lead::Lead],
    sections: &[Section],
) -> Vec<LeadNote> {
    windows
        .iter()
        .map(|window| {
            let (margin_db, status) = window.outcome(LEAD_UNDER_DB);
            LeadNote {
                event: window.address.clone(),
                lead: leads[window.lead].port.clone(),
                start_frame: window.start,
                section: sections
                    .iter()
                    .find(|s| s.start_frame <= window.start && window.start < s.end_frame)
                    .map(|s| s.id.clone()),
                margin_db,
                status,
            }
        })
        .collect()
}

fn attach_lead_summaries(reports: &mut [SourceReport], notes: &[LeadNote], leads: &[lead::Lead]) {
    for lead in leads {
        let report = &mut reports[lead.source];
        let of_lead = || notes.iter().filter(|note| note.lead == lead.port);
        report.whole.lead = lead::summary(&lead.mix_node, of_lead());
        for section in &mut report.sections {
            section.measures.lead = lead::summary(
                &lead.mix_node,
                of_lead().filter(|note| note.section.as_deref() == Some(section.section.as_str())),
            );
        }
    }
}

/// One `lead_under` per lead and section whose median note sits at or below
/// the limit under the rest of its mix point, naming the quietest note.
fn lead_findings(
    notes: &[LeadNote],
    leads: &[lead::Lead],
    positions: &PositionMap<'_>,
) -> Vec<Finding> {
    let mut groups: BTreeMap<(&str, Option<&str>), Vec<&LeadNote>> = BTreeMap::new();
    for note in notes {
        groups
            .entry((note.lead.as_str(), note.section.as_deref()))
            .or_default()
            .push(note);
    }
    groups
        .into_iter()
        .filter_map(|((port, section), group)| {
            let lead = leads.iter().find(|lead| lead.port == port)?;
            let summary = lead::summary(&lead.mix_node, group.iter().copied())?;
            let median = summary
                .median_db
                .filter(|median| summary.notes >= LEAD_MIN_NOTES && *median <= LEAD_UNDER_DB)?;
            let (quietest, lowest) = group
                .iter()
                .filter_map(|note| note.margin_db.map(|margin| (note, margin)))
                .min_by(|a, b| a.1.total_cmp(&b.1))?;
            Some(Finding {
                kind: "lead_under",
                event: Some(quietest.event.clone()),
                severity: "warning",
                source: port.to_owned(),
                section: section.map(str::to_owned),
                at: Some(positions.at(quietest.start_frame)),
                value: median,
                threshold: LEAD_UNDER_DB,
                message: format!(
                    "lead `{port}` sits {} dB under the rest of `{}` in its strongest band, the median of {} notes; the quietest is `{}` at {lowest} dB",
                    round2(-median),
                    lead.mix_node,
                    summary.notes,
                    quietest.event
                ),
            })
        })
        .collect()
}

/// Steady stems that no note drives and that fill a band in the quietest
/// passages (F13). The share is
/// read at the stem's mix point, a plain sum, where it is close to exact;
/// audibility is read at the output, after any compression has lifted the
/// quiet passages.
fn noise_findings(
    sources: &[Source],
    blocks: &[Vec<Block>],
    sections: &[Section],
    ranges: &[std::ops::Range<usize>],
    hop: u64,
    available: [bool; 10],
    positions: &PositionMap<'_>,
) -> Vec<Finding> {
    let whole = [(None, 0..blocks[0].len())];
    let groups: Vec<(Option<&Section>, std::ops::Range<usize>)> = if sections.is_empty() {
        whole.to_vec()
    } else {
        sections
            .iter()
            .map(Some)
            .zip(ranges.iter().cloned())
            .collect()
    };
    let mut found = Vec::new();
    for (section, range) in groups {
        let output = &blocks[0][range.clone()];
        let Some(floor) = floor_blocks(output, hop) else {
            continue;
        };
        let Some(output_floor) = floor_loudness(output, &floor) else {
            continue;
        };
        let output_energy = floor_energy(output, &floor, sources[0].channels);
        // Notes make music the author wrote, and its steadiness is a choice;
        // a stem that sounds without them is texture or noise.
        for (stem, stem_blocks) in sources
            .iter()
            .zip(blocks)
            .filter(|(s, _)| s.role == "stem" && !s.driven)
        {
            let stem_blocks = &stem_blocks[range.clone()];
            if presence(stem_blocks, hop) < NOISE_MIN_PRESENCE {
                continue;
            }
            let Some(spread) =
                block_range_lu(stem_blocks, hop).filter(|r| *r <= NOISE_MAX_RANGE_LU)
            else {
                continue;
            };
            let stem_bands = band_energy(stem_blocks, &floor, stem.channels);
            // The band where the stem holds the largest share of any mix point.
            let mut worst: Option<(f64, usize, &Source)> = None;
            for mix in sources.iter().filter(|s| stem.mixes.contains(&s.port.node)) {
                let index = sources
                    .iter()
                    .position(|s| s.port == mix.port)
                    .expect("listed");
                let mix_bands = band_energy(&blocks[index][range.clone()], &floor, mix.channels);
                let strongest = (0..10)
                    .filter(|&b| available[b])
                    .map(|b| mix_bands[b])
                    .fold(0.0, f64::max);
                for band in (0..10).filter(|&b| available[b] && mix_bands[b] > 0.0) {
                    if db_power(mix_bands[band] / strongest) < -NOISE_BAND_SPAN_DB {
                        continue;
                    }
                    let share = stem_bands[band] / mix_bands[band];
                    if worst.is_none_or(|(best, _, _)| share > best) {
                        worst = Some((share, band, mix));
                    }
                }
            }
            let Some((share, band, mix)) = worst.filter(|(share, _, _)| *share >= NOISE_MIN_SHARE)
            else {
                continue;
            };
            // The stem's K-weighted share of its mix point, carried to the
            // output: later gain and compression scale both alike.
            let index = sources
                .iter()
                .position(|s| s.port == mix.port)
                .expect("listed");
            let mix_energy = floor_energy(&blocks[index][range.clone()], &floor, mix.channels);
            let stem_energy = floor_energy(stem_blocks, &floor, stem.channels);
            if mix_energy <= 0.0 || stem_energy <= 0.0 {
                continue;
            }
            let Some(heard) = loudness_of(
                stem_energy / mix_energy * output_energy * f64::from(sources[0].channels),
            )
            .filter(|l| *l > NOISE_AUDIBLE_LUFS) else {
                continue;
            };
            let at = positions.at(output[floor[0]].start);
            found.push(Finding {
                kind: "exposed_noise",
                event: None,
                severity: "warning",
                source: port_name(&stem.port),
                section: section.map(|s| s.id.clone()),
                at: Some(at),
                value: round2(db_power(share)),
                threshold: round2(db_power(NOISE_MIN_SHARE)),
                message: format!(
                    "`{}` is steady (range {} LU), no note plays it, and it makes up {}% of the {} Hz band at `{}` in the quietest passages; there it reaches about {} LUFS at the output, whose floor is {} LUFS",
                    port_name(&stem.port),
                    round2(spread),
                    (share * 100.0).round(),
                    BAND_CENTERS_HZ[band],
                    port_name(&mix.port),
                    round2(heard),
                    round2(output_floor)
                ),
            });
        }
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatrixStereoRole {
    /// 2x2 involutive M/S transform (one row sums L+R, the other diffs L-R).
    MsInvolutive,
    /// 2x2 rank-1 anti-phase Side-to-L/R spreader (`[[s, 0], [-s, 0]]` or `[[0, s], [0, -s]]`).
    SideSpreader,
}

fn classify_2x2_ms_matrix(coefficients: &[Vec<Rational>]) -> Option<MatrixStereoRole> {
    if coefficients.len() != 2 || coefficients[0].len() != 2 || coefficients[1].len() != 2 {
        return None;
    }
    let a = coefficients[0][0].to_f64()?;
    let b = coefficients[0][1].to_f64()?;
    let c = coefficients[1][0].to_f64()?;
    let d = coefficients[1][1].to_f64()?;
    if ![a, b, c, d].iter().all(|v| v.is_finite()) {
        return None;
    }
    let r0_same = a * b > 0.0;
    let r0_opp = a * b < 0.0;
    let r1_same = c * d > 0.0;
    let r1_opp = c * d < 0.0;
    if (r0_same && r1_opp) || (r0_opp && r1_same) {
        return Some(MatrixStereoRole::MsInvolutive);
    }
    let col0_anti = a * c < 0.0 && b == 0.0 && d == 0.0;
    let col1_anti = b * d < 0.0 && a == 0.0 && c == 0.0;
    if col0_anti || col1_anti {
        return Some(MatrixStereoRole::SideSpreader);
    }
    None
}

/// Non-output nodes carrying intermediate Mid/Side encoded signals or anti-phase
/// Side-only branches that recombine downstream before the project output.
/// Checking these ports as L/R stereo buses produces structural false positives
/// (`stereo_imbalance` on `[Mid, Side]` and `-120 dB mono_cancellation` on `[+S, -S]`),
/// while downstream decoded buses and the project output remain fully checked.
fn ms_intermediate_nodes<'a>(view: &PlanView<'a>) -> BTreeSet<&'a str> {
    let output_node = view.output.output.node.as_str();
    let mut all_nodes: BTreeSet<&'a str> = BTreeSet::new();
    let mut matrix_role: BTreeMap<&'a str, MatrixStereoRole> = BTreeMap::new();
    for node in view.nodes.iter() {
        let id = node.id.as_str();
        all_nodes.insert(id);
        if let ProcessorView::Core(Processor::Matrix {
            inputs: 2,
            outputs: 2,
            coefficients,
        }) = &node.processor
        {
            if let Some(role) = classify_2x2_ms_matrix(coefficients) {
                matrix_role.insert(id, role);
            }
        }
    }

    let mut outgoing: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    let mut incoming: BTreeMap<&'a str, Vec<&'a str>> = BTreeMap::new();
    for conn in view.connections {
        if conn.to.port == "sidechain" {
            continue;
        }
        let from = conn.from.node.as_str();
        let to = conn.to.node.as_str();
        outgoing.entry(from).or_default().push(to);
        incoming.entry(to).or_default().push(from);
    }

    // Kahn topological order over audio edges.
    let mut indegree: BTreeMap<&'a str, usize> = all_nodes
        .iter()
        .map(|&id| (id, incoming.get(id).map_or(0, Vec::len)))
        .collect();
    let mut ready: Vec<&'a str> = indegree
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut topo: Vec<&'a str> = Vec::with_capacity(all_nodes.len());
    while let Some(cur) = ready.pop() {
        topo.push(cur);
        if let Some(nexts) = outgoing.get(cur) {
            for &nxt in nexts {
                if let Some(deg) = indegree.get_mut(nxt) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        ready.push(nxt);
                    }
                }
            }
        }
    }

    let recombines_downstream = |start: &'a str| -> bool {
        let mut seen = BTreeSet::from([start]);
        let mut stack = vec![start];
        while let Some(cur) = stack.pop() {
            if let Some(nexts) = outgoing.get(cur) {
                for &nxt in nexts {
                    if incoming.get(nxt).map_or(0, Vec::len) >= 2 {
                        return true;
                    }
                    if seen.insert(nxt) {
                        stack.push(nxt);
                    }
                }
            }
        }
        false
    };

    let mut in_ms_domain: BTreeMap<&'a str, bool> = BTreeMap::new();
    let mut intermediate: BTreeSet<&'a str> = BTreeSet::new();
    for id in topo {
        let srcs = incoming.get(id).map(Vec::as_slice).unwrap_or(&[]);
        let any_ms = srcs
            .iter()
            .any(|s| in_ms_domain.get(s).copied().unwrap_or(false));
        let all_ms = !srcs.is_empty()
            && srcs
                .iter()
                .all(|s| in_ms_domain.get(s).copied().unwrap_or(false));
        let role = matrix_role.get(id).copied();
        match role {
            Some(MatrixStereoRole::MsInvolutive) => {
                let next_ms = !any_ms;
                in_ms_domain.insert(id, next_ms);
                if next_ms && id != output_node {
                    intermediate.insert(id);
                }
            }
            Some(MatrixStereoRole::SideSpreader) => {
                in_ms_domain.insert(id, false);
                if id != output_node && recombines_downstream(id) {
                    intermediate.insert(id);
                }
            }
            None => {
                if all_ms && srcs.len() == 1 {
                    in_ms_domain.insert(id, true);
                    if id != output_node {
                        intermediate.insert(id);
                    }
                } else {
                    in_ms_domain.insert(id, false);
                }
            }
        }
    }
    intermediate
}

fn is_climax_section(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower == "climax"
        || lower == "finale"
        || lower.contains("final_chorus")
        || lower.contains("last_chorus")
        || lower.contains("chorus_final")
        || lower.contains("climax")
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

fn convolve_tail_findings(view: &PlanView<'_>) -> Vec<Finding> {
    let mut upstream = BTreeSet::from([view.output.output.node.as_str()]);
    loop {
        let before = upstream.len();
        for connection in view.connections {
            if upstream.contains(connection.to.node.as_str()) {
                upstream.insert(connection.from.node.as_str());
            }
        }
        if upstream.len() == before {
            break;
        }
    }
    let assets = view.audio_assets.unwrap_or(&[]);
    let asset_frames = |id: &str, slice: Option<[u64; 2]>| -> Option<u64> {
        match slice {
            Some([start, end]) if end > start => Some(end - start),
            Some(_) => None,
            None => assets.iter().find(|a| a.id == id).map(|a| a.frames),
        }
    };
    let rate = u64::from(view.output.sample_rate_hz);
    let tail_s = view.output.tail_seconds.to_f64().unwrap_or(0.0);
    let mut found = Vec::new();
    for node in view.nodes {
        if !upstream.contains(node.id.as_str()) {
            continue;
        }
        let crate::plan::ProcessorView::Convolve {
            ir,
            predelay_frames,
            ..
        } = node.processor
        else {
            continue;
        };
        let Some(ir_frames) = (match ir {
            crate::plan_v8::ConvolveIrRef::Single { asset, slice } => asset_frames(asset, *slice),
            crate::plan_v8::ConvolveIrRef::TrueStereo {
                left,
                right,
                slice_left,
                slice_right,
            } => Some(
                asset_frames(left, *slice_left)
                    .unwrap_or(0)
                    .max(asset_frames(right, *slice_right).unwrap_or(0)),
            ),
        }) else {
            continue;
        };
        let total_frames = ir_frames.saturating_add(u64::from(predelay_frames));
        let needed = Rational::new(
            num_bigint::BigInt::from(total_frames),
            num_bigint::BigInt::from(rate),
        );
        if needed > view.output.tail_seconds {
            let needed_s = total_frames as f64 / rate as f64;
            found.push(Finding {
                kind: "convolve_tail_clipped",
                event: None,
                severity: "warning",
                source: format!("{}:out", node.id),
                section: None,
                at: None,
                value: round3(needed_s),
                threshold: round3(tail_s),
                message: format!(
                    "fx.convolve/1 `{}` needs {needed_s:.3}s (IR + predelay) which exceeds project tail {tail_s:.3}s; raise `tail` to avoid clipping the reverb tail",
                    node.id
                ),
            });
        }
    }
    found
}

fn findings(
    extra: Vec<Finding>,
    reports: &[SourceReport],
    sections: &[Section],
    positions: &PositionMap<'_>,
    view: &PlanView<'_>,
    analysed: (u64, u64),
) -> (Vec<Finding>, usize) {
    let mut found = groove_findings(view, sections, positions, analysed);
    found.extend(extra);
    found.extend(convolve_tail_findings(view));
    found.extend(unison_stereo_clone_findings(
        view, reports, positions, analysed,
    ));
    let output = &reports[0];
    let section_start = |id: &str| {
        sections
            .iter()
            .find(|section| section.id == id)
            .map(|section| positions.at(section.start_frame))
    };
    if output.whole.clipped_samples > 0 {
        found.push(Finding {
            kind: "clipping",
            event: None,
            severity: "error",
            source: output.port.clone(),
            section: output.whole.first_clip.as_ref().and_then(|clip| {
                sections
                    .iter()
                    .find(|s| s.start_frame <= clip.frame && clip.frame < s.end_frame)
                    .map(|s| s.id.clone())
            }),
            at: output.whole.first_clip.clone(),
            value: output.whole.clipped_samples as f64,
            threshold: 0.0,
            message: format!(
                "{} samples reach full scale; the first is at {}s",
                output.whole.clipped_samples,
                output.whole.first_clip.as_ref().map_or(0.0, |p| p.seconds)
            ),
        });
    }
    if let Some(peak) = output
        .whole
        .true_peak_dbtp
        .filter(|p| *p > TRUE_PEAK_LIMIT_DBTP)
    {
        found.push(Finding {
            kind: "true_peak_over",
            event: None,
            severity: "warning",
            source: output.port.clone(),
            section: None,
            at: None,
            value: peak,
            threshold: TRUE_PEAK_LIMIT_DBTP,
            message: format!("true peak {peak} dBTP exceeds {TRUE_PEAK_LIMIT_DBTP} dBTP"),
        });
    }
    // Loudness jumps between consecutive non-overlapping sections.
    let mut ordered: Vec<&Section> = sections.iter().collect();
    ordered.sort_by_key(|section| (section.start_frame, section.end_frame));
    for pair in ordered.windows(2) {
        if pair[1].start_frame < pair[0].end_frame {
            continue;
        }
        let level = |id: &str| {
            output
                .sections
                .iter()
                .find(|s| s.section == id)
                .and_then(|s| {
                    s.measures
                        .max_short_term_lufs
                        .or(s.measures.max_momentary_lufs)
                })
        };
        if let (Some(a), Some(b)) = (level(&pair[0].id), level(&pair[1].id)) {
            let jump = round2(b - a);
            if jump.abs() > LOUDNESS_JUMP_LU {
                found.push(Finding {
                    kind: "loudness_jump",
                    event: None,
                    severity: "info",
                    source: output.port.clone(),
                    section: Some(pair[1].id.clone()),
                    at: section_start(&pair[1].id),
                    value: jump,
                    threshold: LOUDNESS_JUMP_LU,
                    message: format!(
                        "loudness changes by {jump} LU from section `{}` to `{}`",
                        pair[0].id, pair[1].id
                    ),
                });
            }
        }
    }
    // Climax energy dip: explicit climax section (`final_chorus`, `climax`, ...)
    // sitting below an earlier non-climax section's loudness.
    {
        let section_lufs = |id: &str| {
            output
                .sections
                .iter()
                .find(|s| s.section == id)
                .and_then(|s| {
                    s.measures
                        .integrated_lufs
                        .or(s.measures.max_short_term_lufs)
                })
        };
        let mut peak_prev: Option<(&str, f64)> = None;
        for sec in &ordered {
            let Some(lufs) = section_lufs(&sec.id) else {
                continue;
            };
            if is_climax_section(&sec.id) {
                if let Some((peak_id, peak_lufs)) = peak_prev {
                    let delta = round2(lufs - peak_lufs);
                    if delta <= -CLIMAX_DIP_LU {
                        found.push(Finding {
                            kind: "climax_below_peak",
                            event: None,
                            severity: "info",
                            source: output.port.clone(),
                            section: Some(sec.id.clone()),
                            at: section_start(&sec.id),
                            value: delta,
                            threshold: -CLIMAX_DIP_LU,
                            message: format!(
                                "climax section `{}` ({lufs} LUFS) sits {} LU below earlier section `{peak_id}` ({peak_lufs} LUFS)",
                                sec.id,
                                round2(peak_lufs - lufs)
                            ),
                        });
                    }
                }
            } else if peak_prev.is_none_or(|(_, best)| lufs > best) {
                peak_prev = Some((sec.id.as_str(), lufs));
            }
        }
    }
    // Low-end (<120 Hz) stereo spread on the stereo project output.
    if output.channels == 2 {
        let low_spans: Vec<(Option<&str>, &Measures)> = if output.sections.is_empty() {
            vec![(None, &output.whole)]
        } else {
            output
                .sections
                .iter()
                .filter(|s| {
                    s.measures
                        .rms_dbfs
                        .is_some_and(|rms| rms > AUDIBLE_RMS_DBFS)
                })
                .map(|s| (Some(s.section.as_str()), &s.measures))
                .collect()
        };
        struct WorstLowEnd<'a> {
            section: Option<&'a str>,
            score: f64,
            side_to_mid: Option<f64>,
            correlation: Option<f64>,
        }
        let mut worst_low: Option<WorstLowEnd<'_>> = None;
        for (sec_id, m) in low_spans {
            let Some(st) = &m.stereo else {
                continue;
            };
            let sm_over = st
                .low_side_to_mid_db
                .filter(|&sm| sm > LOW_END_SIDE_LIMIT_DB);
            let corr_under = st.low_correlation.filter(|&c| c < LOW_END_CORRELATION_MIN);
            if sm_over.is_none() && corr_under.is_none() {
                continue;
            }
            // Rank severity by excess side-to-mid ratio (or correlation deficit).
            let score = sm_over
                .map(|sm| sm - LOW_END_SIDE_LIMIT_DB)
                .unwrap_or(0.0)
                .max(
                    corr_under
                        .map(|c| (LOW_END_CORRELATION_MIN - c) * 20.0)
                        .unwrap_or(0.0),
                );
            if worst_low.as_ref().is_none_or(|best| score > best.score) {
                worst_low = Some(WorstLowEnd {
                    section: sec_id,
                    score,
                    side_to_mid: st.low_side_to_mid_db,
                    correlation: st.low_correlation,
                });
            }
        }
        if let Some(worst) = worst_low {
            let (sec_id, sm, corr) = (worst.section, worst.side_to_mid, worst.correlation);
            let (value, threshold) = match (sm, corr) {
                (Some(sm_val), _) if sm_val > LOW_END_SIDE_LIMIT_DB => {
                    (sm_val, LOW_END_SIDE_LIMIT_DB)
                }
                (_, Some(c_val)) => (c_val, LOW_END_CORRELATION_MIN),
                _ => (0.0, LOW_END_SIDE_LIMIT_DB),
            };
            let sm_str = sm.map_or_else(|| "n/a".into(), |v| format!("{v} dB"));
            let corr_str = corr.map_or_else(|| "n/a".into(), |v| format!("{v}"));
            found.push(Finding {
                kind: "low_end_stereo",
                event: None,
                severity: "warning",
                source: output.port.clone(),
                section: sec_id.map(str::to_owned),
                at: sec_id.and_then(section_start),
                value,
                threshold,
                message: format!(
                    "low end (<120 Hz) is overly wide or out of phase (S/M {sm_str}, correlation {corr_str}); tighten or mono-sum bass below 120 Hz"
                ),
            });
        }
    }
    // Stereo problems: the worst audible section of each stereo source.
    let ms_skip = ms_intermediate_nodes(view);
    for report in reports.iter().filter(|r| r.channels == 2) {
        if report.role != "output"
            && report
                .port
                .split_once(':')
                .is_some_and(|(node, _)| ms_skip.contains(node))
        {
            continue;
        }
        let audible = report.sections.iter().filter(|s| {
            s.measures
                .rms_dbfs
                .is_some_and(|rms| rms > AUDIBLE_RMS_DBFS)
        });
        let worst = |key: &dyn Fn(&Stereo) -> Option<f64>| {
            audible
                .clone()
                .filter_map(|s| s.measures.stereo.as_ref().and_then(key).map(|v| (s, v)))
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
        };
        // Panning a single stem is a choice; imbalance matters in a mix.
        if let Some((section, balance)) =
            worst(&|s: &Stereo| s.balance_db).filter(|_| matches!(report.role, "output" | "bus"))
        {
            if balance.abs() > BALANCE_LIMIT_DB {
                found.push(Finding {
                    kind: "stereo_imbalance",
                    event: None,
                    severity: "warning",
                    source: report.port.clone(),
                    section: Some(section.section.clone()),
                    at: section_start(&section.section),
                    value: balance,
                    threshold: BALANCE_LIMIT_DB,
                    message: if balance > 0.0 {
                        format!("left is {balance} dB above right")
                    } else {
                        format!("right is {} dB above left", -balance)
                    },
                });
            }
        }
        if let Some((section, loss)) = audible
            .clone()
            .filter_map(|s| {
                s.measures
                    .stereo
                    .as_ref()
                    .and_then(|stereo| stereo.mono_loss_db)
                    .map(|v| (s, v))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
        {
            if loss < MONO_LOSS_LIMIT_DB {
                found.push(Finding {
                    kind: "mono_cancellation",
                    event: None,
                    severity: "warning",
                    source: report.port.clone(),
                    section: Some(section.section.clone()),
                    at: section_start(&section.section),
                    value: loss,
                    threshold: MONO_LOSS_LIMIT_DB,
                    message: format!("summing to mono loses {} dB", -loss),
                });
            }
        }
    }
    // A stem that dominates another stem in a prominent mid band.
    let leaves: Vec<&SourceReport> = reports.iter().filter(|r| r.role == "stem").collect();
    for (index, section) in sections.iter().enumerate() {
        let Some(output_bands) = output.sections.get(index).map(|s| &s.measures.bands_db) else {
            continue;
        };
        let strongest = output_bands
            .iter()
            .flatten()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        for band in DOMINANCE_BANDS {
            if output_bands[band].is_none_or(|db| db < strongest + DOMINANCE_BAND_FLOOR_DB) {
                continue;
            }
            let mut shares: Vec<(&SourceReport, f64)> = leaves
                .iter()
                .filter_map(|leaf| {
                    leaf.sections[index]
                        .measures
                        .master_share
                        .as_ref()
                        .and_then(|shares| shares[band])
                        .map(|share| (*leaf, share))
                })
                .collect();
            shares.sort_by(|a, b| b.1.total_cmp(&a.1));
            if let [(top, first), (second, next), ..] = shares[..] {
                if next >= DOMINANCE_MIN_SHARE {
                    let difference = round2(10.0 * (first / next).log10());
                    if difference >= DOMINANCE_DB {
                        found.push(Finding {
                            kind: "band_dominance",
                            event: None,
                            severity: "info",
                            source: top.port.clone(),
                            section: Some(section.id.clone()),
                            at: Some(positions.at(section.start_frame)),
                            value: difference,
                            threshold: DOMINANCE_DB,
                            message: format!(
                                "`{}` is {difference} dB above `{}` in the {} Hz band",
                                top.port, second.port, BAND_CENTERS_HZ[band]
                            ),
                        });
                    }
                }
            }
        }
    }
    for report in reports.iter().filter(|r| r.role == "stem") {
        if !report.whole.is_active() {
            found.push(Finding {
                kind: "silent_source",
                event: None,
                severity: "warning",
                source: report.port.clone(),
                section: None,
                at: None,
                value: report.whole.rms_dbfs.unwrap_or(-120.0),
                threshold: -60.0,
                message: "this source never rises above -60 dBFS".into(),
            });
        }
    }
    found.sort_by(|a, b| {
        (
            severity_rank(a.severity),
            a.at.as_ref().map(|p| p.frame),
            &a.source,
        )
            .cmp(&(
                severity_rank(b.severity),
                b.at.as_ref().map(|p| p.frame),
                &b.source,
            ))
    });
    let omitted = found.len().saturating_sub(MAX_FINDINGS);
    found.truncate(MAX_FINDINGS);
    (found, omitted)
}

#[allow(clippy::too_many_arguments)]
fn write_images(
    directory: &Path,
    force: bool,
    view: &PlanView<'_>,
    reports: &[SourceReport],
    spectrograms: &[Option<Spectrogram>],
    sections: &[Section],
    origin: u64,
    frames: u64,
    hop: u64,
) -> Result<Vec<ImageFile>, AnalyzeError> {
    let io = |message: String| AnalyzeError::new("E_IO", message);
    std::fs::create_dir_all(directory)
        .map_err(|e| io(format!("cannot create `{}`: {e}", directory.display())))?;
    let width = image::columns(frames, hop) as usize;
    let image_sections: Vec<ImageSection> = sections
        .iter()
        .map(|section| ImageSection {
            id: section.id.clone(),
            x0: ((section.start_frame - origin) / hop) as usize,
            x1: ((section.end_frame - origin) / hop) as usize,
        })
        .collect();
    let boundaries: Vec<usize> = image_sections.iter().map(|s| s.x0).collect();
    let write = |name: &str, bytes: Vec<u8>| -> Result<(), AnalyzeError> {
        let path = directory.join(name);
        if path.exists() && !force {
            return Err(io(format!(
                "`{}` exists; pass --force to replace it",
                path.display()
            )));
        }
        std::fs::write(&path, bytes)
            .map_err(|e| io(format!("cannot write `{}`: {e}", path.display())))
    };
    let mut files = Vec::new();
    for (report, spectrogram) in reports.iter().zip(spectrograms) {
        let Some(spectrogram) = spectrogram else {
            continue;
        };
        let name = format!("spectrogram-{}.png", file_stem(&report.port));
        write(
            &name,
            image::png(width, image::ROWS, &spectrogram.image(width, &boundaries)),
        )?;
        files.push(ImageFile {
            file: name,
            kind: "spectrogram",
            source: Some(report.port.clone()),
            width,
            height: image::ROWS,
            frames_per_pixel: hop,
            min_hz: Some(image::MIN_HZ),
            max_hz: Some(round2(spectrogram.max_hz)),
            min_key: None,
            max_key: None,
            sections: image_sections.clone(),
            legend: Vec::new(),
        });
    }

    // Notes by pitch and hits in lanes, coloured by target node.
    let targets: BTreeMap<&str, usize> = view
        .events()
        .map(|event| event.target.node.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .enumerate()
        .map(|(index, node)| (node, index))
        .collect();
    let key_of = |pitch_hz: f64| (69.0 + 12.0 * (pitch_hz / 440.0).log2()).round() as i32;
    // A part that strikes one pitch at least four times (a synthesized drum)
    // gets its own lane instead of sharing that pitch's row.
    let mut pitches: BTreeMap<&str, (BTreeSet<i32>, usize)> = BTreeMap::new();
    for event in view.events() {
        if let &EventKind::Note { pitch_hz, .. } = event.kind {
            let entry = pitches.entry(event.target.node.as_str()).or_default();
            entry.0.insert(key_of(pitch_hz));
            entry.1 += 1;
        }
    }
    let drum = |node: &str| {
        pitches
            .get(node)
            .is_some_and(|(keys, n)| keys.len() == 1 && *n >= 4)
    };
    let mut lanes: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut marks = Vec::new();
    // Marks are relative to the window; events outside it are left out.
    let window_end = origin + frames;
    for event in view.events() {
        let color = targets[event.target.node.as_str()];
        let off = event.off_frame.unwrap_or(event.on_frame + hop);
        if off <= origin || event.on_frame >= window_end {
            continue;
        }
        let shift = |frame: u64| frame.clamp(origin, window_end) - origin;
        let (event_on, off) = (shift(event.on_frame), shift(off));
        let event_hit_off = shift(event.on_frame + hop);
        match event.kind {
            &EventKind::Note { .. } if drum(&event.target.node) => {
                let next = lanes.len();
                let lane = *lanes
                    .entry((event.target.node.clone(), String::new()))
                    .or_insert(next);
                marks.push(Mark {
                    on_frame: event_on,
                    off_frame: event_hit_off,
                    key: None,
                    lane,
                    color,
                });
            }
            &EventKind::Note { pitch_hz, .. } if pitch_hz > 0.0 => marks.push(Mark {
                on_frame: event_on,
                off_frame: off,
                key: Some(key_of(pitch_hz)),
                lane: 0,
                color,
            }),
            EventKind::Hit { key, .. } => {
                let next = lanes.len();
                let lane = *lanes
                    .entry((event.target.node.clone(), key.clone()))
                    .or_insert(next);
                marks.push(Mark {
                    on_frame: event_on,
                    off_frame: event_hit_off,
                    key: None,
                    lane,
                    color,
                });
            }
            _ => {}
        }
    }
    let (rgb, height, keys) = image::piano_roll(&marks, lanes.len(), width, hop, &boundaries);
    write("piano-roll.png", image::png(width, height, &rgb))?;
    files.push(ImageFile {
        file: "piano-roll.png".into(),
        kind: "piano_roll",
        source: None,
        width,
        height,
        frames_per_pixel: hop,
        min_hz: None,
        max_hz: None,
        min_key: keys.map(|(low, _)| low),
        max_key: keys.map(|(_, high)| high),
        sections: image_sections,
        legend: targets
            .iter()
            .map(|(target, &index)| LegendEntry {
                target: (*target).to_owned(),
                color: image::color_hex(index),
            })
            .collect(),
    });
    Ok(files)
}

fn file_stem(port: &str) -> String {
    port.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_port_metering_and_early_pitch_finalization_match_single_port_values() {
        let src = r#"
maac 1;
project p {
  score = [0q, 4q]; rate = 48000Hz; tail = 0.2s;
  tempo = &t; meter = &m; output = &mix:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node lead { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node silent_pad { type = "core.sine/1"; params = { level = 0; }; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }
connect c1 { from = &lead:out; to = &mix:in; }
connect c2 { from = &silent_pad:out; to = &mix:in; }
pattern melody {
  length = 4q;
  note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.8; }
  note n2 { at = 1q; dur = 1q; pitch = C5; velocity = 0.8; }
  note n3 { at = 2q; dur = 1q; pitch = E5; velocity = 0.8; }
}
track tr { target = &lead:events; }
place pl { pattern = &melody; track = &tr; at = 0q; count = 1; }
"#;
        let bundle = crate::SourceBundle::new("analyze_parity.maac", src);
        let limits = PlanLimits::default();
        let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        let meter = crate::syntax::parse(src)
            .ok()
            .and_then(|doc| meter_of(&doc));

        let multi_opts = AnalyzeOptions {
            sections: SectionMode::Auto,
            window: None,
            preroll_seconds: None,
            sources: Vec::new(),
            images: None,
            force: true,
            notes: true,
            leads: Vec::new(),
        };
        let multi = analyze_artifact(&plan, meter.as_ref(), &multi_opts, &limits).unwrap();
        assert!(
            multi.sources.len() >= 3,
            "expected multi-port parallel metering"
        );
        // Output source in multi-port parallel mode must exactly match single-port mode.
        let single_opts = AnalyzeOptions {
            sources: vec![PortRef::new("mix", "out").unwrap()],
            ..multi_opts.clone()
        };
        let single = analyze_artifact(&plan, meter.as_ref(), &single_opts, &limits).unwrap();
        assert_eq!(single.sources.len(), 1);
        assert_eq!(
            serde_json::to_value(&multi.sources[0].whole).unwrap(),
            serde_json::to_value(&single.sources[0].whole).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&multi.sources[0].sections).unwrap(),
            serde_json::to_value(&single.sources[0].sections).unwrap()
        );
        // Silent pad port should remain completely silent and active_fraction == 0.
        let pad = multi
            .sources
            .iter()
            .find(|s| s.port == "silent_pad:out")
            .unwrap();
        assert_eq!(pad.whole.active_fraction, 0.0);
        assert_eq!(pad.whole.sample_peak_dbfs, None);
        // Lone notes on `lead:out` must have resolved pitch estimates with near-zero cents error.
        assert_eq!(multi.notes.len(), 3);
        for note in &multi.notes {
            assert_eq!(note.status, "ok", "note={note:?}");
            assert!(
                note.cents.is_some_and(|c| c.abs() < 2.0),
                "unexpected cents: {:?}",
                note.cents
            );
        }
    }

    #[test]
    fn analyze_artifact_with_pcm_progress_is_monotonic_and_bit_identical() {
        let src = include_str!("../../examples/hello.maac");
        let bundle = crate::SourceBundle::new("hello.maac", src);
        let limits = PlanLimits::default();
        let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        let meter = crate::syntax::parse(src)
            .ok()
            .and_then(|doc| meter_of(&doc));
        let opts = AnalyzeOptions {
            sections: SectionMode::Auto,
            ..AnalyzeOptions::default()
        };

        let (base_report, base_pcm) =
            analyze_artifact_with_pcm(&plan, meter.as_ref(), &opts, true, &limits).unwrap();

        let mut events: Vec<(u64, u64)> = Vec::new();
        let (prog_report, prog_pcm) = analyze_artifact_with_pcm_progress(
            &plan,
            meter.as_ref(),
            &opts,
            true,
            &limits,
            |done, total| events.push((done, total)),
        )
        .unwrap();

        let total = plan.output().total_frames;
        assert!(events.len() >= 3, "expected multiple progress updates");
        assert_eq!(events.first().copied(), Some((0, total)));
        assert_eq!(events.last().copied(), Some((total, total)));
        for pair in events.windows(2) {
            assert!(pair[0].0 <= pair[1].0, "progress went backwards: {pair:?}");
            assert_eq!(pair[0].1, total);
        }
        assert_eq!(base_pcm.len(), prog_pcm.len());
        for (a, b) in base_pcm.iter().zip(prog_pcm.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
        assert_eq!(
            serde_json::to_value(&base_report).unwrap(),
            serde_json::to_value(&prog_report).unwrap()
        );
    }

    #[test]
    fn infer_lead_ports_walks_lead_submix_and_fx_to_accompaniment_mix() {
        let src = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &t; meter = &m; output = &master:out; tail = 0s; requires = ["maac.production/1"]; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node melody_lead { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.25; }; }
node melody_overlap { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.25; }; }
node backing { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.25; }; }
node mel_sum { type = "core.sum/1"; config = { channels = 1; }; }
node mel_pres { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
node mix_bus { type = "core.sum/1"; config = { channels = 1; }; }
node master { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
connect c1 { from = &melody_lead:out; to = &mel_sum:in; }
connect c2 { from = &melody_overlap:out; to = &mel_sum:in; }
connect c3 { from = &mel_sum:out; to = &mel_pres:in; }
connect c4 { from = &mel_pres:out; to = &mix_bus:in; }
connect c5 { from = &backing:out; to = &mix_bus:in; }
connect c6 { from = &mix_bus:out; to = &master:in; }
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
pattern p_back {
  length = 4q;
  note b1 { at = 0q; dur = 4q; pitch = A4; velocity = 0.9; }
}
track t_mel { target = &melody_lead:events; }
track t_ov  { target = &melody_overlap:events; }
track t_bak { target = &backing:events; }
place pl1 { pattern = &p_mel; track = &t_mel; at = 0q; }
place pl2 { pattern = &p_ov;  track = &t_ov;  at = 0q; }
place pl3 { pattern = &p_back; track = &t_bak; at = 0q; }
"#;
        let bundle = crate::SourceBundle::new("lead_submix.maac", src);
        let limits = PlanLimits::default();
        let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        let inferred = infer_lead_ports(&plan);
        assert_eq!(inferred, vec![PortRef::new("mel_pres", "out").unwrap()]);
        assert_eq!(
            resolve_lead_stem_port(&plan, "melody_lead", &[]),
            Some(PortRef::new("mel_pres", "out").unwrap())
        );
    }

    #[test]
    fn analyze_artifact_with_pcm_and_node_replacements_detects_buried_external_lead() {
        let src = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &t; meter = &m; output = &master:out; tail = 0s; requires = ["maac.production/1"]; }
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
region chorus { span = [0q, 4q]; }
node melody_lead { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.5; }; }
node backing { type = "core.sine/1"; params = { attack = 5ms; release = 20ms; level = 0.5; }; }
node mix_bus { type = "core.sum/1"; config = { channels = 1; }; }
node master { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 1; }; }
connect c1 { from = &melody_lead:out; to = &mix_bus:in; }
connect c2 { from = &backing:out; to = &mix_bus:in; }
connect c3 { from = &mix_bus:out; to = &master:in; }
pattern p_mel {
  length = 4q;
  note n1 { at = 0q; dur = 3/4q; pitch = A4; velocity = 0.9; }
  note n2 { at = 1q; dur = 3/4q; pitch = A4; velocity = 0.9; }
  note n3 { at = 2q; dur = 3/4q; pitch = A4; velocity = 0.9; }
  note n4 { at = 3q; dur = 3/4q; pitch = A4; velocity = 0.9; }
}
pattern p_back {
  length = 4q;
  note b1 { at = 0q; dur = 4q; pitch = A4; velocity = 0.9; }
}
track t_mel { target = &melody_lead:events; }
track t_bak { target = &backing:events; }
place pl1 { pattern = &p_mel; track = &t_mel; at = 0q; }
place pl2 { pattern = &p_back; track = &t_bak; at = 0q; }
"#;
        let bundle = crate::SourceBundle::new("ext_lead.maac", src);
        let limits = PlanLimits::default();
        let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        let meter = crate::syntax::parse(src)
            .ok()
            .and_then(|doc| meter_of(&doc));
        let leads = infer_lead_ports(&plan);
        assert_eq!(leads, vec![PortRef::new("melody_lead", "out").unwrap()]);
        let opts = AnalyzeOptions {
            sections: SectionMode::Auto,
            leads,
            ..AnalyzeOptions::default()
        };
        let replaced = vec!["melody_lead".to_owned()];

        // 1) Quiet external lead replacement (-20 dB below backing) triggers `lead_under`.
        let (buried_report, buried_pcm) = analyze_artifact_with_pcm_and_node_replacements(
            &plan,
            meter.as_ref(),
            &opts,
            false,
            &limits,
            &replaced,
            |_pos, frame, dst| {
                let s = 0.04 * (2.0 * std::f64::consts::PI * 440.0 * frame as f64 / 48000.0).sin();
                dst.fill(s);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(buried_pcm.len(), plan.output().total_frames as usize);
        assert!(
            buried_report
                .findings
                .iter()
                .any(|f| f.kind == "lead_under" && f.source == "melody_lead:out"),
            "expected lead_under finding for buried external lead, got: {:?}",
            buried_report.findings
        );

        // 2) Prominent external lead replacement (+6 dB above backing) clears `lead_under`.
        let (clear_report, _) = analyze_artifact_with_pcm_and_node_replacements(
            &plan,
            meter.as_ref(),
            &opts,
            false,
            &limits,
            &replaced,
            |_pos, frame, dst| {
                let s = 0.8 * (2.0 * std::f64::consts::PI * 440.0 * frame as f64 / 48000.0).sin();
                dst.fill(s);
                Ok(())
            },
        )
        .unwrap();
        assert!(
            !clear_report.findings.iter().any(|f| f.kind == "lead_under"),
            "expected no lead_under finding when external lead leads, got: {:?}",
            clear_report.findings
        );
    }

    #[test]
    fn automation_cuts_note_detects_abrupt_mute_and_ignores_slow_fade_and_parallel_sends() {
        let base_score = |automation: &str, routing: &str| {
            format!(
                r#"maac 1;
project cut_check {{
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
  requires = ["maac.production/1"];
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
node lead {{ type = "core.sine/1"; config = {{ voices = 4; }}; params = {{ release = 240ms; }}; }}
node lead_gain {{ type = "core.gain/1"; config = {{ channels = 1; }}; params = {{ gain = 0.7; }}; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 1; }}; }}
{routing}
pattern p {{
  length = 4q;
  note landing {{ at = 0q; dur = 3q; pitch = D4; velocity = 0.8; }}
}}
track t {{ target = &lead:events; }}
place pl {{ pattern = &p; track = &t; at = 0q; }}
{automation}
"#
            )
        };
        let serial_route = r#"
connect c1 { from = &lead:out; to = &lead_gain:in; }
connect c2 { from = &lead_gain:out; to = &mix:in; }
"#;
        let run = |src: &str| {
            let bundle = crate::SourceBundle::new("cut_check.maac", src);
            let limits = PlanLimits::default();
            let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
            let meter = crate::syntax::parse(src).ok().and_then(|d| meter_of(&d));
            analyze_artifact(&plan, meter.as_ref(), &AnalyzeOptions::default(), &limits).unwrap()
        };

        // 1) Abrupt ramp to 0.0 right at note-off (3q) cuts the ringing landing note.
        let abrupt = base_score(
            r#"curve c_cut { clock = score; points = [(0q, 0.7, step), (1q, 0.7, linear), (3q, 0.0, step)]; }
automation a_cut { target = &lead_gain.params.gain; curve = &c_cut; at = 0q; }"#,
            serial_route,
        );
        let rep_abrupt = run(&abrupt);
        let cut_findings: Vec<_> = rep_abrupt
            .findings
            .iter()
            .filter(|f| f.kind == "automation_cuts_note")
            .collect();
        assert_eq!(
            cut_findings.len(),
            1,
            "expected 1 automation_cuts_note warning, got: {:?}",
            rep_abrupt.findings
        );
        assert_eq!(cut_findings[0].source, "lead_gain:out");
        assert_eq!(cut_findings[0].event.as_deref(), Some("pl/0/landing"));

        // 2) Graceful slow fade (>= 1.5s, ending well after note-off) produces zero warnings.
        let smooth = base_score(
            r#"curve c_smooth { clock = score; points = [(0q, 0.7, step), (2q, 0.7, linear), (4q, 0.35, linear), (6q, 0.12, linear), (8q, 0.0, step)]; }
automation a_smooth { target = &lead_gain.params.gain; curve = &c_smooth; at = 0q; }"#,
            serial_route,
        );
        let rep_smooth = run(&smooth);
        assert!(
            !rep_smooth
                .findings
                .iter()
                .any(|f| f.kind == "automation_cuts_note"),
            "expected no warning on slow graceful fade, got: {:?}",
            rep_smooth.findings
        );

        // 3) Parallel FX send throw dropping to 0.0 while dry path stays open produces zero warnings.
        let parallel_route = r#"
node fx_send { type = "core.gain/1"; config = { channels = 1; }; params = { gain = 0.5; }; }
connect c1 { from = &lead:out; to = &lead_gain:in; }
connect c2 { from = &lead_gain:out; to = &mix:in; }
connect c3 { from = &lead:out; to = &fx_send:in; }
connect c4 { from = &fx_send:out; to = &mix:in; }
"#;
        let send_throw = base_score(
            r#"curve c_throw { clock = score; points = [(0q, 0.5, step), (1q, 0.0, step)]; }
automation a_throw { target = &fx_send.params.gain; curve = &c_throw; at = 0q; }"#,
            parallel_route,
        );
        let rep_send = run(&send_throw);
        assert!(
            !rep_send
                .findings
                .iter()
                .any(|f| f.kind == "automation_cuts_note"),
            "expected no warning on parallel FX send throw, got: {:?}",
            rep_send.findings
        );

        // 4) Serial `core.fader/1` stepping to -60 dB mid-note also triggers `automation_cuts_note`.
        let fader_src = r#"maac 1;
project fader_cut {
  score = [0q, 8q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &clock;
  meter = &metre;
  output = &lead_fader:out;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node lead { type = "core.sine/1"; config = { voices = 4; }; }
node lead_fader { type = "core.fader/1"; config = { channels = 1; }; params = { level = 0dB; }; }
connect c1 { from = &lead:out; to = &lead_fader:in; }
pattern p { length = 4q; note held { at = 0q; dur = 4q; pitch = A4; velocity = 0.8; } }
track t { target = &lead:events; }
place pl { pattern = &p; track = &t; at = 0q; }
curve c_drop { clock = score; points = [(0q, 0dB, step), (2q, -60dB, step)]; }
automation a_drop { target = &lead_fader.params.level; curve = &c_drop; at = 0q; }
"#;
        let rep_fader = run(fader_src);
        assert!(
            rep_fader
                .findings
                .iter()
                .any(|f| f.kind == "automation_cuts_note" && f.source == "lead_fader:out"),
            "expected automation_cuts_note for mid-note fader mute, got: {:?}",
            rep_fader.findings
        );
    }

    #[test]
    fn unison_stereo_clone_flags_identical_opposite_panned_tracks_and_clears_with_vary() {
        let build = |extra_decls: &str,
                     pl_r_extra: &str,
                     r_pan_coeffs: &str,
                     r_pitch_shift: &str| {
            format!(
                r#"maac 1;
project dbl {{
  score = [0q, 8q];
  rate = 48000Hz;
  tail = 1/4s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
  requires = ["maac.production/1"];
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
node gtr_l {{ type = "core.sine/1"; config = {{ voices = 4; }}; }}
node gtr_r {{ type = "core.sine/1"; config = {{ voices = 4; }}; }}
node pan_l {{ type = "core.matrix/1"; config = {{ inputs = 1; outputs = 2; coefficients = [[9/10], [1/10]]; }}; }}
node pan_r {{ type = "core.matrix/1"; config = {{ inputs = 1; outputs = 2; coefficients = {r_pan_coeffs}; }}; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}
connect c1 {{ from = &gtr_l:out; to = &pan_l:in; }}
connect c2 {{ from = &pan_l:out; to = &mix:in; }}
connect c3 {{ from = &gtr_r:out; to = &pan_r:in; }}
connect c4 {{ from = &pan_r:out; to = &mix:in; }}
pattern riff {{
  length = 4q;
  note n1 {{ at = 0q;   dur = 1/2q; pitch = A3; velocity = 0.8; }}
  note n2 {{ at = 1/2q; dur = 1/2q; pitch = A3; velocity = 0.7; }}
  note n3 {{ at = 1q;   dur = 1/2q; pitch = C4; velocity = 0.8; }}
  note n4 {{ at = 3/2q; dur = 1/2q; pitch = D4; velocity = 0.75; }}
  note n5 {{ at = 2q;   dur = 1/2q; pitch = E4; velocity = 0.8; }}
  note n6 {{ at = 5/2q; dur = 1/2q; pitch = D4; velocity = 0.7; }}
  note n7 {{ at = 3q;   dur = 1/2q; pitch = C4; velocity = 0.8; }}
  note n8 {{ at = 7/2q; dur = 1/2q; pitch = A3; velocity = 0.75; }}
}}
{extra_decls}
track tl {{ target = &gtr_l:events; }}
track tr {{ target = &gtr_r:events; }}
place pl_l {{ pattern = &riff; track = &tl; at = 0q; }}
place pl_r {{ pattern = &riff; track = &tr; at = 0q; {r_pitch_shift} {pl_r_extra} }}
"#
            )
        };
        let run = |src: &str| {
            let bundle = crate::SourceBundle::new("dbl.maac", src);
            let limits = PlanLimits::default();
            let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
            let meter = crate::syntax::parse(src).ok().and_then(|d| meter_of(&d));
            analyze_artifact(&plan, meter.as_ref(), &AnalyzeOptions::default(), &limits).unwrap()
        };

        // 1) Identical 0ms notes panned L and R trigger `unison_stereo_clone`.
        let cloned = build("", "", "[[1/10], [9/10]]", "");
        let rep_cloned = run(&cloned);
        let hits: Vec<_> = rep_cloned
            .findings
            .iter()
            .filter(|f| f.kind == "unison_stereo_clone")
            .collect();
        assert_eq!(
            hits.len(),
            1,
            "expected 1 unison_stereo_clone finding, got: {:?}",
            rep_cloned.findings
        );
        assert_eq!(hits[0].source, "pan_l:out");

        // 2) Adding `vary` on the right guitar clears `unison_stereo_clone`.
        let varied = build(
            "vary v_r { seed = 202; velocity = 1/20; timing = 10ms; }",
            "vary = &v_r;",
            "[[1/10], [9/10]]",
            "",
        );
        let rep_varied = run(&varied);
        assert!(
            !rep_varied
                .findings
                .iter()
                .any(|f| f.kind == "unison_stereo_clone"),
            "expected no unison_stereo_clone when varied, got: {:?}",
            rep_varied.findings
        );

        // 3) Opposite-panned harmony (transposed a 3rd) produces zero warnings.
        let harmony = build("", "", "[[1/10], [9/10]]", "transpose = 300ct;");
        let rep_harm = run(&harmony);
        assert!(
            !rep_harm
                .findings
                .iter()
                .any(|f| f.kind == "unison_stereo_clone"),
            "expected no unison_stereo_clone for harmony parts, got: {:?}",
            rep_harm.findings
        );

        // 4) Same-side/centered unison layering produces zero warnings.
        let same_side = build("", "", "[[9/10], [1/10]]", "");
        let rep_same = run(&same_side);
        assert!(
            !rep_same
                .findings
                .iter()
                .any(|f| f.kind == "unison_stereo_clone"),
            "expected no unison_stereo_clone when both tracks sit on the same side, got: {:?}",
            rep_same.findings
        );
    }

    #[test]
    fn ms_matrix_intermediate_nodes_do_not_trigger_stereo_false_positives_while_broken_output_still_does(
    ) {
        let run = |src: &str| {
            let bundle = crate::SourceBundle::new("ms.maac", src);
            let limits = PlanLimits::default();
            let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
            let meter = crate::syntax::parse(src).ok().and_then(|d| meter_of(&d));
            analyze_artifact(&plan, meter.as_ref(), &AnalyzeOptions::default(), &limits).unwrap()
        };

        // 1) Proper M/S chain: ms_enc -> ms_side_hpf -> ms_side_to_lr + ms_mid_to_lr -> ms_dec.
        //    No stereo_imbalance or mono_cancellation warnings on intermediate M/S nodes!
        let valid_ms = r#"maac 1;
project ms_ok {
  score = [0q, 4q];
  rate = 48000Hz;
  tail = 1/4s;
  tempo = &clock;
  meter = &metre;
  output = &ms_dec:out;
  requires = ["maac.production/1"];
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node src_l { type = "core.sine/1"; config = { voices = 4; }; }
node src_r { type = "core.sine/1"; config = { voices = 4; }; }
node pan_l { type = "core.matrix/1"; config = { inputs = 1; outputs = 2; coefficients = [[3/4], [1/4]]; }; }
node pan_r { type = "core.matrix/1"; config = { inputs = 1; outputs = 2; coefficients = [[1/4], [3/4]]; }; }
node pre_mix { type = "core.sum/1"; config = { channels = 2; }; }
node ms_enc { type = "core.matrix/1"; config = { inputs = 2; outputs = 2; coefficients = [[1/2, 1/2], [1/2, -1/2]]; }; }
node ms_side_hpf { type = "fx.eq/1"; config = { channels = 2; mode = high_pass; }; params = { frequency = 135Hz; q = 707/1000; }; }
node ms_mid_to_lr { type = "core.matrix/1"; config = { inputs = 2; outputs = 2; coefficients = [[1, 0], [1, 0]]; }; }
node ms_side_to_lr { type = "core.matrix/1"; config = { inputs = 2; outputs = 2; coefficients = [[0, 1], [0, -1]]; }; }
node ms_dec { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &src_l:out; to = &pan_l:in; }
connect c2 { from = &src_r:out; to = &pan_r:in; }
connect c3 { from = &pan_l:out; to = &pre_mix:in; }
connect c4 { from = &pan_r:out; to = &pre_mix:in; }
connect c5 { from = &pre_mix:out; to = &ms_enc:in; }
connect c6 { from = &ms_enc:out; to = &ms_mid_to_lr:in; }
connect c7 { from = &ms_enc:out; to = &ms_side_hpf:in; }
connect c8 { from = &ms_side_hpf:out; to = &ms_side_to_lr:in; }
connect c9 { from = &ms_mid_to_lr:out; to = &ms_dec:in; }
connect c10 { from = &ms_side_to_lr:out; to = &ms_dec:in; }
pattern p_l { length = 4q; note n { at = 0q; dur = 4q; pitch = A4; velocity = 0.6; } }
pattern p_r { length = 4q; note n { at = 0q; dur = 4q; pitch = C5; velocity = 0.6; } }
track tl { target = &src_l:events; }
track tr { target = &src_r:events; }
place pl_l { pattern = &p_l; track = &tl; at = 0q; }
place pl_r { pattern = &p_r; track = &tr; at = 0q; }
"#;
        let rep_ok = run(valid_ms);
        let bad: Vec<_> = rep_ok
            .findings
            .iter()
            .filter(|f| matches!(f.kind, "stereo_imbalance" | "mono_cancellation"))
            .collect();
        assert!(
            bad.is_empty(),
            "expected no stereo false positives on intermediate M/S nodes, got: {bad:?}"
        );

        // 2) Broken output directly exposing anti-phase Side still triggers `mono_cancellation`.
        let broken_ms = valid_ms.replace("output = &ms_dec:out;", "output = &ms_side_to_lr:out;");
        let rep_broken = run(&broken_ms);
        assert!(
            rep_broken
                .findings
                .iter()
                .any(|f| f.kind == "mono_cancellation" && f.source == "ms_side_to_lr:out"),
            "expected mono_cancellation on anti-phase output, got: {:?}",
            rep_broken.findings
        );
    }

    #[test]
    fn low_end_stereo_flags_inverted_or_wide_sub_and_ignores_mono_bass_and_high_only_mix() {
        let make = |pitch: &str, matrix: &str| {
            format!(
                r#"maac 1;
project low_check {{
  score = [0q, 4q];
  rate = 48000Hz;
  tail = 1/4s;
  tempo = &clock;
  meter = &metre;
  output = &out_mat:out;
  requires = ["maac.production/1"];
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
node sub {{ type = "core.sine/1"; config = {{ voices = 2; }}; }}
node out_mat {{ type = "core.matrix/1"; config = {{ inputs = 1; outputs = 2; coefficients = {matrix}; }}; }}
connect c1 {{ from = &sub:out; to = &out_mat:in; }}
pattern p {{ length = 4q; note n {{ at = 0q; dur = 4q; pitch = {pitch}; velocity = 0.6; }} }}
track t {{ target = &sub:events; }}
place pl {{ pattern = &p; track = &t; at = 0q; }}
"#
            )
        };
        let run = |src: &str| {
            let bundle = crate::SourceBundle::new("low.maac", src);
            let limits = PlanLimits::default();
            let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
            let meter = crate::syntax::parse(src).ok().and_then(|d| meter_of(&d));
            analyze_artifact(&plan, meter.as_ref(), &AnalyzeOptions::default(), &limits).unwrap()
        };

        // 1) Mono sub (E2 = 82.4 Hz) -> low_correlation ~ 1.0, no low_end_stereo warning.
        let rep_mono = run(&make("E2", "[[1/2], [1/2]]"));
        let st_mono = rep_mono.sources[0].whole.stereo.as_ref().unwrap();
        assert!(
            st_mono.low_correlation.is_some_and(|c| c > 0.99),
            "expected high low-end correlation for mono bass, got: {st_mono:?}"
        );
        assert!(
            !rep_mono.findings.iter().any(|f| f.kind == "low_end_stereo"),
            "unexpected low_end_stereo on mono bass: {:?}",
            rep_mono.findings
        );

        // 2) Anti-phase sub (E2, [[1/2], [-1/2]]) -> triggers low_end_stereo.
        let rep_inv = run(&make("E2", "[[1/2], [-1/2]]"));
        assert!(
            rep_inv.findings.iter().any(|f| f.kind == "low_end_stereo"),
            "expected low_end_stereo on inverted sub, got: {:?}",
            rep_inv.findings
        );

        // 3) Hard-panned sub (E2, [[1/2], [0]]) -> S/M = 0 dB > -6 dB, triggers low_end_stereo.
        let rep_pan = run(&make("E2", "[[1/2], [0]]"));
        assert!(
            rep_pan.findings.iter().any(|f| f.kind == "low_end_stereo"),
            "expected low_end_stereo on hard-panned sub, got: {:?}",
            rep_pan.findings
        );

        // 4) High-only wide note (A5 = 880 Hz, anti-phase) -> 4th-order 120 Hz LPF blocks bleed,
        //    so low_end_stereo does NOT falsely fire.
        let rep_high = run(&make("A5", "[[1/2], [-1/2]]"));
        assert!(
            !rep_high.findings.iter().any(|f| f.kind == "low_end_stereo"),
            "expected no low_end_stereo on high-only audio, got: {:?}",
            rep_high.findings
        );
    }

    #[test]
    fn climax_below_peak_flags_dipped_final_chorus_and_clears_when_final_chorus_peaks() {
        let make = |solo_vel: &str, final_vel: &str| {
            format!(
                r#"maac 1;
project arc {{
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 1/4s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
  requires = ["maac.production/1"];
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
region solo {{ span = [0q, 8q]; }}
region final_chorus {{ span = [8q, 16q]; }}
node lead {{ type = "core.sine/1"; config = {{ voices = 2; }}; }}
node mix {{ type = "core.matrix/1"; config = {{ inputs = 1; outputs = 2; coefficients = [[1/2], [1/2]]; }}; }}
connect c1 {{ from = &lead:out; to = &mix:in; }}
pattern p_solo {{ length = 8q; note n {{ at = 0q; dur = 8q; pitch = A4; velocity = {solo_vel}; }} }}
pattern p_final {{ length = 8q; note n {{ at = 0q; dur = 8q; pitch = A4; velocity = {final_vel}; }} }}
track t {{ target = &lead:events; }}
place pl1 {{ pattern = &p_solo; track = &t; at = 0q; }}
place pl2 {{ pattern = &p_final; track = &t; at = 8q; }}
"#
            )
        };
        let run = |src: &str| {
            let bundle = crate::SourceBundle::new("arc.maac", src);
            let limits = PlanLimits::default();
            let plan = crate::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
            let meter = crate::syntax::parse(src).ok().and_then(|d| meter_of(&d));
            analyze_artifact(&plan, meter.as_ref(), &AnalyzeOptions::default(), &limits).unwrap()
        };

        // Solo louder than final_chorus -> triggers informational `climax_below_peak`.
        let rep_dip = run(&make("0.8", "0.4"));
        assert!(
            rep_dip
                .findings
                .iter()
                .any(|f| f.kind == "climax_below_peak"
                    && f.severity == "info"
                    && f.section.as_deref() == Some("final_chorus")),
            "expected climax_below_peak when final_chorus is quieter than solo, got: {:?}",
            rep_dip.findings
        );

        // Final chorus louder than solo -> clears cleanly.
        let rep_peak = run(&make("0.4", "0.8"));
        assert!(
            !rep_peak
                .findings
                .iter()
                .any(|f| f.kind == "climax_below_peak"),
            "unexpected climax_below_peak when final_chorus peaks: {:?}",
            rep_peak.findings
        );
    }
}
