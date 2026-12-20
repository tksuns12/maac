//! Pure-Rust `.maac` score compilation with host BPM / sample-rate overrides,
//! exact quarter-note MIDI timeline extraction, Protocol-2 MIDI capture & BPM
//! sync, single-track/full-song SMF export, and AI melody-preservation guard.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use maac::analyze::{analyze_artifact, meter_of, AnalyzeOptions};
use maac::articulation::{
    resolve_articulation_switches, ArticulationMap, ArticulationNoteInput, ArticulationTrigger,
    SourceLabelIndex, TrackArticulationBinding,
};
use maac::bundle::SourceBundle;
use maac::bundle_fs::load_bundle;
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::editing::{BundleEditContext, Operation, SourceDocument, Transaction};
use maac::interchange::{export_midi1_smf, AdapterPolicy};
use maac::plan::{EventKind, ExpressionClock, Interpolation, PlanLimits};
use maac::syntax::{Document as SyntaxDocument, Object as SyntaxObject, Unit, ValueKind};
use maac::PlanArtifact;
use num_traits::ToPrimitive;
use serde_json::{json, Value};

use crate::midi::{
    export_smf_format1, midi_to_pitch_symbol, reduce_frac, slugify_ident,
    studio_drum_key_to_gm_note, MidiExportControl, MidiExportControlKind, MidiExportHit,
    MidiExportNote, MidiExportRequest, MidiExportSummary, MidiExportTrack,
};

#[derive(Clone, Debug)]
pub struct ScoreTrackInfo {
    pub name: String,
    pub note_count: usize,
    pub hit_count: usize,
    pub is_drum: bool,
    /// Default 0-based MIDI channel (`9` for drums, `0..15` skipping `9` for melodic).
    pub default_channel: u8,
}

/// One resolved melodic note or drum hit in exact quarter-note beats AND frames.
#[derive(Clone, Debug)]
pub struct ScoreMidiEvent {
    pub track_idx: usize,
    pub track_name: String,
    pub source_pattern: Option<String>,
    pub address: String,
    pub source_object: String,
    pub source_path: Vec<String>,
    pub is_slurred: bool,
    pub start_q: f64,
    pub end_q: f64,
    pub on_frame: u64,
    pub off_frame: u64,
    pub midi_note: u8,
    pub velocity: f32,
    pub is_hit: bool,
    pub hit_key: Option<String>,
}

/// One resolved MIDI CC or 14-bit Pitch Bend event in exact quarter-note beats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScoreMidiControlEvent {
    pub track_idx: usize,
    pub at_q: f64,
    pub kind: MidiExportControlKind,
}

/// Lightweight compiled `.maac` score ready for DAW playback, MIDI Out,
/// drag-and-drop SMF export, and AI collaboration.
#[derive(Clone, Debug)]
pub struct CompiledScore {
    pub entry_path: PathBuf,
    pub project_root: PathBuf,
    pub title: String,
    /// Original disk/authored source bundle (before any transient host BPM/rate override).
    pub authored_bundle: SourceBundle,
    pub plan: PlanArtifact,
    pub limits: PlanLimits,
    pub sample_rate_hz: u32,
    pub channels: usize,
    pub authored_bpm: f64,
    pub effective_bpm: f64,
    pub meter_num: u32,
    pub meter_den: u32,
    pub total_frames: u64,
    pub score_start_q: f64,
    pub score_end_q: f64,
    /// Resolved `(at_q, bpm)` tempo points (with linear ramps sampled smoothly).
    pub tempo_points: Vec<(f64, f64)>,
    pub tracks: Vec<ScoreTrackInfo>,
    pub events: Vec<ScoreMidiEvent>,
    /// Resolved CC1 (Dynamics), CC11 (Expression), CC74 (Timbre), and 14-bit Pitch Bend curves.
    pub controls: Vec<ScoreMidiControlEvent>,
    /// Optional authored `label = "..."` strings indexed from the entry `.maac` source.
    pub source_labels: SourceLabelIndex,
}

impl CompiledScore {
    pub fn authored_source(&self) -> &str {
        self.authored_bundle
            .sources
            .get(&self.authored_bundle.entry)
            .map(String::as_str)
            .unwrap_or("")
    }

    /// True if ANY authored source file (including imported local `.maac` modules)
    /// or local binary asset differs between two compiled scores.
    pub fn authored_bundle_differs_from(&self, other: &Self) -> bool {
        self.authored_bundle != other.authored_bundle
    }

    /// Return all local filesystem paths belonging to this score: the entry
    /// `.maac`, every imported local `.maac` module and binary asset in
    /// `authored_bundle`, plus the `<stem>.maac-artic.json` sidecar candidate.
    pub fn watched_local_paths(&self) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !paths.contains(&p) {
                paths.push(p);
            }
        };
        push_unique(self.entry_path.clone());
        for rel in self
            .authored_bundle
            .sources
            .keys()
            .chain(self.authored_bundle.assets.keys())
        {
            push_unique(self.project_root.join(rel));
        }
        if let (Some(parent), Some(stem)) = (
            self.entry_path.parent(),
            self.entry_path.file_stem().and_then(|s| s.to_str()),
        ) {
            push_unique(parent.join(format!("{stem}.maac-artic.json")));
        }
        paths
    }

    pub fn total_bars(&self) -> u32 {
        let bar_q = (self.meter_num.max(1) as f64) * (4.0 / self.meter_den.max(1) as f64);
        ((self.score_end_q - self.score_start_q) / bar_q)
            .ceil()
            .max(1.0) as u32
    }

    /// Exact piecewise beat <-> seconds <-> frame tempo curve from the compiled plan.
    pub fn tempo_curve(&self) -> ScoreTempoCurve {
        ScoreTempoCurve::from_plan(&self.plan)
    }
}

#[derive(Clone, Copy, Debug)]
struct TempoCurveSegment {
    q: f64,
    time_s: f64,
    bpm: f64,
    /// BPM per quarter note over `[q, next_q)` (0.0 for step or final segment).
    slope: f64,
}

/// Exact piecewise beat <-> physical seconds <-> score-frame map matching MaaC's
/// `TempoMap` (supporting both `step` jumps and `linear` ramps), anchored at
/// `score_start_q` (frame 0 of rendered audio).
#[derive(Clone, Debug)]
pub struct ScoreTempoCurve {
    segments: Vec<TempoCurveSegment>,
    origin_time_s: f64,
    score_start_q: f64,
    sample_rate_hz: f64,
}

impl Default for ScoreTempoCurve {
    fn default() -> Self {
        Self::constant(120.0, 48_000.0)
    }
}

impl ScoreTempoCurve {
    /// Constant-tempo curve anchored at beat 0.
    pub fn constant(bpm: f64, sample_rate_hz: f64) -> Self {
        let safe_bpm = if bpm.is_finite() && bpm > 1.0 {
            bpm
        } else {
            120.0
        };
        let safe_sr = if sample_rate_hz.is_finite() && sample_rate_hz >= 1.0 {
            sample_rate_hz
        } else {
            48_000.0
        };
        Self {
            segments: vec![TempoCurveSegment {
                q: 0.0,
                time_s: 0.0,
                bpm: safe_bpm,
                slope: 0.0,
            }],
            origin_time_s: 0.0,
            score_start_q: 0.0,
            sample_rate_hz: safe_sr,
        }
    }

    /// Build from explicit `(beat_q, bpm, interpolation)` points, matching MaaC's
    /// tempo integration (`step` constant and `linear` logarithmic integral).
    pub fn from_points(
        points: &[(f64, f64, Interpolation)],
        score_start_q: f64,
        sample_rate_hz: f64,
    ) -> Self {
        let safe_sr = if sample_rate_hz.is_finite() && sample_rate_hz >= 1.0 {
            sample_rate_hz
        } else {
            48_000.0
        };
        let safe_origin_q = if score_start_q.is_finite() {
            score_start_q
        } else {
            0.0
        };
        let raw: Vec<(f64, f64, Interpolation)> = points
            .iter()
            .copied()
            .filter(|&(q, bpm, _)| q.is_finite() && bpm.is_finite() && bpm > 0.0)
            .collect();
        if raw.is_empty() {
            return Self::constant(120.0, safe_sr);
        }

        let mut segments = Vec::with_capacity(raw.len());
        let mut time_s = 0.0;
        for (idx, &(q, bpm, shape)) in raw.iter().enumerate() {
            let slope = match (shape, raw.get(idx + 1)) {
                (Interpolation::Linear, Some(&(next_q, next_bpm, _))) if next_q > q => {
                    (next_bpm - bpm) / (next_q - q)
                }
                _ => 0.0,
            };
            segments.push(TempoCurveSegment {
                q,
                time_s,
                bpm,
                slope,
            });
            if let Some(&(next_q, _, _)) = raw.get(idx + 1) {
                if next_q > q {
                    time_s += tempo_segment_elapsed_s(next_q - q, bpm, slope);
                }
            }
        }

        let mut curve = Self {
            segments,
            origin_time_s: 0.0,
            score_start_q: safe_origin_q,
            sample_rate_hz: safe_sr,
        };
        curve.origin_time_s = curve.relative_time_s(safe_origin_q);
        curve
    }

    /// Build directly from a compiled [`PlanArtifact`].
    pub fn from_plan(plan: &PlanArtifact) -> Self {
        let output = plan.output();
        let score_start_q = output.score_start_q.to_f64().unwrap_or(0.0);
        let sample_rate_hz = f64::from(output.sample_rate_hz.max(1));
        let raw: Vec<(f64, f64, Interpolation)> = plan
            .tempo()
            .points
            .iter()
            .filter_map(|pt| {
                let q = pt.q.to_f64()?;
                let bpm = pt.bpm.to_f64()?;
                (q.is_finite() && bpm.is_finite() && bpm > 0.0).then_some((q, bpm, pt.shape))
            })
            .collect();
        Self::from_points(&raw, score_start_q, sample_rate_hz)
    }

    fn relative_time_s(&self, beat_q: f64) -> f64 {
        let first = self.segments[0];
        if beat_q < first.q {
            return first.time_s + 60.0 * (beat_q - first.q) / first.bpm;
        }
        let idx = self
            .segments
            .partition_point(|s| s.q <= beat_q)
            .saturating_sub(1);
        let seg = self.segments[idx];
        seg.time_s + tempo_segment_elapsed_s(beat_q - seg.q, seg.bpm, seg.slope)
    }

    /// Physical seconds from `score_start_q` (frame 0) to `beat_q`.
    pub fn seconds_at_beat(&self, beat_q: f64) -> f64 {
        self.relative_time_s(beat_q) - self.origin_time_s
    }

    /// Score audio frame index at `beat_q` using the plan's sample rate.
    pub fn frame_at_beat(&self, beat_q: f64) -> f64 {
        self.seconds_at_beat(beat_q) * self.sample_rate_hz
    }

    /// Score audio frame index at `beat_q` for an explicit `score_rate_hz`.
    pub fn frame_at_beat_for_rate(&self, beat_q: f64, score_rate_hz: f64) -> f64 {
        self.seconds_at_beat(beat_q) * score_rate_hz
    }

    /// Exact inverse of [`Self::seconds_at_beat`]: score beat at `seconds` after `score_start_q`.
    pub fn beat_at_seconds(&self, seconds: f64) -> f64 {
        let rel = seconds + self.origin_time_s;
        let first = self.segments[0];
        if rel < first.time_s {
            return first.q + (rel - first.time_s) * first.bpm / 60.0;
        }
        let idx = self
            .segments
            .partition_point(|s| s.time_s <= rel)
            .saturating_sub(1);
        let seg = self.segments[idx];
        let dt = rel - seg.time_s;
        if seg.slope.abs() < 1e-12 {
            seg.q + dt * seg.bpm / 60.0
        } else {
            seg.q + seg.bpm * (seg.slope * dt / 60.0).exp_m1() / seg.slope
        }
    }

    /// Instantaneous tempo in BPM at `beat_q`.
    pub fn bpm_at_beat(&self, beat_q: f64) -> f64 {
        let first = self.segments[0];
        if beat_q < first.q {
            return first.bpm;
        }
        let idx = self
            .segments
            .partition_point(|s| s.q <= beat_q)
            .saturating_sub(1);
        let seg = self.segments[idx];
        (seg.bpm + seg.slope * (beat_q - seg.q)).max(1.0)
    }

    pub fn score_start_q(&self) -> f64 {
        self.score_start_q
    }

    pub fn sample_rate_hz(&self) -> f64 {
        self.sample_rate_hz
    }
}

fn tempo_segment_elapsed_s(dq: f64, bpm: f64, slope: f64) -> f64 {
    if dq == 0.0 {
        return 0.0;
    }
    let ratio = slope * dq / bpm;
    if slope.abs() < 1e-12 || ratio.abs() < 1e-9 || 1.0 + ratio <= 1e-9 {
        60.0 * dq / (bpm + 0.5 * slope * dq).max(1e-6)
    } else {
        (60.0 / slope) * ratio.ln_1p()
    }
}

/// Generate a clean 4-bar starter `.maac` project template.
pub fn create_starter_project_source(project_name: &str, bpm: f64) -> String {
    let id = slugify_ident(project_name, "song");
    let bpm_i = (bpm.round() as i64).clamp(40, 240);
    format!(
        r#"maac 1;

project {id} {{
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
}}

tempo clock {{ points = [(0q, {bpm_i}bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}

import studio {{ builtin = "std/studio/1.2.0"; }}

node piano {{ instrument = &studio.piano; config = {{ voices = 16; }}; }}
node drums {{ instrument = &studio.drums; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}

connect piano_mix {{ from = &piano:out; to = &mix:in; }}
connect drums_mix {{ from = &drums:out; to = &mix:in; }}

region loop_a {{ span = [0q, 16q]; label = "Main Loop"; }}

pattern keys_part {{ length = 16q;
  note n1 {{ at = 0q; dur = 2q; pitch = C4; velocity = 72/100; }}
  note n2 {{ at = 2q; dur = 2q; pitch = E4; velocity = 68/100; }}
  note n3 {{ at = 4q; dur = 2q; pitch = G4; velocity = 74/100; }}
  note n4 {{ at = 6q; dur = 2q; pitch = B4; velocity = 66/100; }}
  note n5 {{ at = 8q; dur = 2q; pitch = A4; velocity = 72/100; }}
  note n6 {{ at = 10q; dur = 2q; pitch = G4; velocity = 68/100; }}
  note n7 {{ at = 12q; dur = 2q; pitch = E4; velocity = 70/100; }}
  note n8 {{ at = 14q; dur = 2q; pitch = D4; velocity = 65/100; }}
}}

pattern beat {{ length = 4q;
  hit kick1  {{ at = 0q;   key = "kick";  velocity = 78/100; }}
  hit hat1   {{ at = 1/2q; key = "hat";   velocity = 40/100; }}
  hit snare1 {{ at = 1q;   key = "snare"; velocity = 66/100; }}
  hit hat2   {{ at = 3/2q; key = "hat";   velocity = 42/100; }}
  hit kick2  {{ at = 2q;   key = "kick";  velocity = 75/100; }}
  hit hat3   {{ at = 5/2q; key = "hat";   velocity = 40/100; }}
  hit snare2 {{ at = 3q;   key = "snare"; velocity = 68/100; }}
  hit hat4   {{ at = 7/2q; key = "hat";   velocity = 44/100; }}
}}

track keys {{ target = &piano:events; }}
track kit {{ target = &drums:events; }}

place main_keys {{ pattern = &keys_part; track = &keys; at = 0q; count = 1; }}
place main_kit  {{ pattern = &beat;      track = &kit;  at = 0q; count = 4; }}
"#
    )
}

/// Load a `.maac` file from disk and compile it with an optional host DAW BPM
/// override (applied in memory without modifying the file on disk).
///
/// Note: MaaC standalone plans compile at the 48 kHz foundation profile; DAW
/// hosts running at 44.1 kHz / 96 kHz resample the 48 kHz audio preview stream
/// in real time while MIDI Out schedules exact quarter-note beats directly.
pub fn load_and_compile_score(
    entry_path: &Path,
    host_bpm_override: Option<f64>,
) -> Result<CompiledScore, String> {
    let canonical_entry =
        std::fs::canonicalize(entry_path).unwrap_or_else(|_| entry_path.to_path_buf());
    let project_root = canonical_entry
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let bundle = load_bundle(&canonical_entry, &project_root).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    compile_score_from_bundle(canonical_entry, project_root, bundle, host_bpm_override)
}

/// Compile an in-memory `SourceBundle` into a `CompiledScore`, applying an
/// optional in-memory host BPM override.
pub fn compile_score_from_bundle(
    entry_path: PathBuf,
    project_root: PathBuf,
    authored_bundle: SourceBundle,
    host_bpm_override: Option<f64>,
) -> Result<CompiledScore, String> {
    let limits = PlanLimits::song();
    let authored_src = authored_bundle
        .sources
        .get(&authored_bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;

    // Parse the entry `.maac` source once and reuse the AST for BPM, meter,
    // in-memory host tempo override, and annotation detection.
    let parsed_doc = maac::parse(authored_src).ok();
    let authored_bpm_parsed = parsed_doc.as_ref().and_then(read_initial_bpm_from_doc);
    let (meter_num, meter_den) = parsed_doc
        .as_ref()
        .and_then(read_initial_meter_from_doc)
        .unwrap_or((4, 4));
    let title = entry_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "untitled".into());

    let overridden_bundle = match (host_bpm_override, parsed_doc.as_ref()) {
        (Some(bpm), Some(doc)) => override_bundle_bpm_with_doc(&authored_bundle, doc, bpm).ok(),
        (Some(bpm), None) => override_bundle_bpm(&authored_bundle, bpm).ok(),
        (None, _) => None,
    };
    let compile_bundle = overridden_bundle.as_ref().unwrap_or(&authored_bundle);

    let plan = compile_bundle_artifact_with_limits(compile_bundle, &limits).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;

    let output = plan.output();
    let total_frames = output.total_frames;
    let sample_rate_hz = output.sample_rate_hz;
    let channels = usize::from(output.channels);
    let score_start_q = output.score_start_q.to_f64().unwrap_or(0.0);
    let score_end_q = output.score_end_q.to_f64().unwrap_or(16.0);
    // Derive effective BPM from the actual compiled plan so rounding or fallback
    // (e.g., when no editable tempo object exists in the entry file) never
    // desynchronizes audio preview framing from the rendered plan.
    let raw_tempo_points = extract_raw_tempo_points(&plan);
    let effective_bpm = eval_tempo_at_q(&raw_tempo_points, score_start_q);
    let authored_bpm = authored_bpm_parsed.unwrap_or(if host_bpm_override.is_none() {
        effective_bpm
    } else {
        120.0
    });

    let source_labels = if parsed_doc.as_ref().is_none_or(doc_has_source_annotations) {
        SourceLabelIndex::from_source(authored_src)
    } else {
        SourceLabelIndex::default()
    };
    let (tracks, events, controls, tempo_points) = extract_score_midi_data(&plan, &limits)?;

    Ok(CompiledScore {
        entry_path,
        project_root,
        title,
        authored_bundle,
        plan,
        limits,
        sample_rate_hz,
        channels,
        authored_bpm,
        effective_bpm,
        meter_num,
        meter_den,
        total_frames,
        score_start_q,
        score_end_q,
        tempo_points,
        tracks,
        events,
        controls,
        source_labels,
    })
}

/// Apply an in-memory override of `tempo.points` on a cloned bundle so
/// audio preview renders at the host DAW's exact BPM while the authored `.maac`
/// on disk remains untouched.
pub fn override_bundle_bpm(bundle: &SourceBundle, host_bpm: f64) -> Result<SourceBundle, String> {
    if !host_bpm.is_finite() || !(20.0..=360.0).contains(&host_bpm) {
        return Ok(bundle.clone());
    }
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let doc = maac::parse(entry_src).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    override_bundle_bpm_with_doc(bundle, &doc, host_bpm)
}

fn override_bundle_bpm_with_doc(
    bundle: &SourceBundle,
    doc: &SyntaxDocument,
    host_bpm: f64,
) -> Result<SourceBundle, String> {
    if !host_bpm.is_finite() || !(20.0..=360.0).contains(&host_bpm) {
        return Ok(bundle.clone());
    }
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let Some(tempo_obj) = find_tempo_object_in_doc(doc) else {
        return Ok(bundle.clone());
    };
    let Some(points_field) = tempo_obj.field("points") else {
        return override_bundle_bpm_protocol2(bundle, host_bpm);
    };
    let span = points_field.value.span;
    if span.start > span.end || span.end > entry_src.len() {
        return override_bundle_bpm_protocol2(bundle, host_bpm);
    }

    // Preserve milli-BPM precision (`1/1000` BPM reduced rational) so fractional DAW
    // tempos like `128.45` or `128.125` compile without audible tempo drift.
    let bpm_milli = (host_bpm * 1000.0).round() as i64;
    let (bn, bd) = reduce_frac(bpm_milli.max(20_000), 1000);
    let replacement = if bd == 1 {
        format!("[(0q, {bn}bpm, step)]")
    } else {
        format!("[(0q, {bn}/{bd}bpm, step)]")
    };
    let mut overridden = String::with_capacity(entry_src.len() + replacement.len());
    overridden.push_str(&entry_src[..span.start]);
    overridden.push_str(&replacement);
    overridden.push_str(&entry_src[span.end..]);

    let mut updated = bundle.clone();
    updated.sources.insert(updated.entry.clone(), overridden);
    Ok(updated)
}

fn override_bundle_bpm_protocol2(
    bundle: &SourceBundle,
    host_bpm: f64,
) -> Result<SourceBundle, String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let tree = doc.authored().tree().clone();
    let objects = tree
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects map".to_string())?;

    let Some((tempo_id, _)) = find_tempo_object(objects) else {
        return Ok(bundle.clone());
    };
    // Preserve milli-BPM precision (`1/1000` BPM reduced rational) so fractional DAW
    // tempos like `128.45` or `128.125` compile without audible tempo drift.
    let bpm_milli = (host_bpm * 1000.0).round() as i64;
    let (bn, bd) = reduce_frac(bpm_milli.max(20_000), 1000);
    let ops = vec![Operation::Set {
        object: vec![tempo_id],
        field: vec!["points".into()],
        value: json!({
            "t": "list",
            "items": [{
                "t": "tuple",
                "items": [
                    { "t": "quantity", "n": "0", "d": "1", "u": "q" },
                    { "t": "quantity", "n": bn.to_string(), "d": bd.to_string(), "u": "bpm" },
                    { "t": "symbol", "v": "step" }
                ]
            }]
        }),
        expect: None,
        expect_absent: false,
    }];

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx =
        BundleEditContext::new(bundle).map_err(|err| format!("{}: {}", err.code, err.message))?;
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok(updated)
}

/// Write a new constant or proportionally scaled BPM directly into the authored
/// `.maac` source via Protocol-2 (used for the explicit `Sync BPM -> .maac` button).
pub fn sync_bpm_to_source(
    bundle: &SourceBundle,
    new_bpm: f64,
    limits: &PlanLimits,
) -> Result<String, String> {
    let clamped = new_bpm.clamp(30.0, 280.0);
    let rounded_half = (clamped * 2.0).round() as i64;
    let (target_n, target_d) = reduce_frac(rounded_half, 2);
    let target_f = target_n as f64 / target_d as f64;

    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let tree = doc.authored().tree().clone();
    let objects = tree
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects map".to_string())?;

    let (tempo_id, tempo_obj) = find_tempo_object(objects)
        .ok_or_else(|| "no editable `tempo` object found in entry document".to_string())?;
    let mut points = tempo_obj
        .pointer("/fields/points")
        .cloned()
        .ok_or_else(|| format!("tempo `{tempo_id}` has no `points` field"))?;

    let items = points
        .get_mut("items")
        .and_then(|v| v.as_array_mut())
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| format!("tempo `{tempo_id}` has empty `points`"))?;

    let base_bpm = items
        .first()
        .and_then(|pt| pt.pointer("/items/1"))
        .and_then(read_quantity_bpm)
        .filter(|b| *b > 1.0)
        .unwrap_or(120.0);
    let scale = target_f / base_bpm;

    for (idx, pt) in items.iter_mut().enumerate() {
        let Some(bpm_slot) = pt.pointer_mut("/items/1") else {
            continue;
        };
        let (n, d) = if idx == 0 {
            (target_n, target_d)
        } else {
            let cur = read_quantity_bpm(bpm_slot).unwrap_or(base_bpm);
            let scaled = (cur * scale).clamp(30.0, 280.0);
            reduce_frac((scaled * 2.0).round() as i64, 2)
        };
        *bpm_slot = json!({
            "t": "quantity",
            "n": n.to_string(),
            "d": d.to_string(),
            "u": "bpm"
        });
    }

    let op = Operation::Set {
        object: vec![tempo_id],
        field: vec!["points".into()],
        value: points,
        expect: None,
        expect_absent: false,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = BundleEditContext::new(bundle)
        .map_err(|err| format!("{}: {}", err.code, err.message))?
        .checking_compile(*limits);
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    Ok(doc.source().to_owned())
}

const CC_DYNAMICS: u8 = 1;
const CC_EXPRESSION: u8 = 11;
const CC_TIMBRE: u8 = 74;
const EXPR_STEP_Q: f64 = 1.0 / 16.0;
const REARTIC_GAP_Q: f64 = 1.0 / 32.0;
const SLUR_OVERLAP_Q: f64 = 0.015;
const PITCH_BEND_RANGE_CENTS: f64 = 200.0;

fn eval_piecewise_f64(points: &[(f64, f64, Interpolation)], coord: f64) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    if coord <= points[0].0 {
        return points[0].1;
    }
    for pair in points.windows(2) {
        let (x0, y0, shape) = pair[0];
        let (x1, y1, _) = pair[1];
        if coord <= x1 {
            if shape == Interpolation::Step || x1 <= x0 {
                return y0;
            }
            let t = ((coord - x0) / (x1 - x0)).clamp(0.0, 1.0);
            if shape == Interpolation::Exponential && y0 > 1e-6 && y1 > 1e-6 {
                return y0 * (y1 / y0).powf(t);
            }
            return y0 + t * (y1 - y0);
        }
    }
    points.last().map(|p| p.1).unwrap_or(0.0)
}

fn expression_coord(clock: ExpressionClock, frac: f64, dur_q: f64, dur_seconds: f64) -> f64 {
    match clock {
        ExpressionClock::Normalized => frac.clamp(0.0, 1.0),
        ExpressionClock::Score => frac.clamp(0.0, 1.0) * dur_q.max(0.0),
        ExpressionClock::Seconds => frac.clamp(0.0, 1.0) * dur_seconds.max(0.0),
    }
}

fn extract_raw_tempo_points(plan: &PlanArtifact) -> Vec<(f64, f64, Interpolation)> {
    plan.tempo()
        .points
        .iter()
        .filter_map(|pt| {
            let q = pt.q.to_f64()?.max(0.0);
            let bpm = pt.bpm.to_f64()?;
            (bpm.is_finite() && bpm > 1.0).then_some((q, bpm, pt.shape))
        })
        .collect()
}

fn extract_sampled_tempo_points(
    raw: &[(f64, f64, Interpolation)],
    score_end_q: f64,
) -> Vec<(f64, f64)> {
    if raw.is_empty() {
        return vec![(0.0, 120.0)];
    }

    let mut out: Vec<(f64, f64)> = Vec::new();
    for (idx, &(q0, bpm0, shape)) in raw.iter().enumerate() {
        out.push((q0, bpm0));
        if shape != Interpolation::Step {
            if let Some(&(q1, bpm1, _)) = raw.get(idx + 1) {
                let end_q = q1.min(score_end_q.max(q0));
                if end_q > q0 + 0.5 && (bpm1 - bpm0).abs() > 0.05 {
                    let steps = ((end_q - q0) / 0.5).floor() as usize;
                    for s in 1..steps {
                        let q = q0 + (s as f64) * 0.5;
                        let t = ((q - q0) / (q1 - q0)).clamp(0.0, 1.0);
                        let bpm = bpm0 + t * (bpm1 - bpm0);
                        out.push((q, bpm));
                    }
                }
            }
        }
    }
    out
}

fn eval_tempo_at_q(raw_tempo_points: &[(f64, f64, Interpolation)], q: f64) -> f64 {
    if raw_tempo_points.is_empty() {
        120.0
    } else {
        eval_piecewise_f64(raw_tempo_points, q).clamp(20.0, 360.0)
    }
}

/// Extract all resolved note and hit events from a `PlanArtifact` with exact
/// rational beat positions (`score_on_q` / `score_off_q`).
pub fn extract_score_midi_events(
    plan: &PlanArtifact,
    limits: &PlanLimits,
) -> Result<(Vec<ScoreTrackInfo>, Vec<ScoreMidiEvent>), String> {
    let (tracks, events, _, _) = extract_score_midi_data(plan, limits)?;
    Ok((tracks, events))
}

/// Extract tracks, notes/hits (with same-pitch re-articulation and slur shaping),
/// MIDI CC1/CC11/CC74 + 14-bit Pitch Bend expression curves, and sampled tempo map.
#[allow(clippy::type_complexity)]
pub fn extract_score_midi_data(
    plan: &PlanArtifact,
    limits: &PlanLimits,
) -> Result<
    (
        Vec<ScoreTrackInfo>,
        Vec<ScoreMidiEvent>,
        Vec<ScoreMidiControlEvent>,
        Vec<(f64, f64)>,
    ),
    String,
> {
    let output = plan.output();
    let sample_rate_hz = output.sample_rate_hz.max(1);
    let total_frames = output.total_frames;
    let score_end_q = output.score_end_q.to_f64().unwrap_or(16.0).max(0.0);
    let raw_tempo_points = extract_raw_tempo_points(plan);
    let tempo_points = extract_sampled_tempo_points(&raw_tempo_points, score_end_q);
    let joins = plan.note_joins();

    let raw_events = plan
        .query_events_score_window_with_limits(&output.score_start_q, &output.score_end_q, limits)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut track_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut tracks: Vec<ScoreTrackInfo> = Vec::new();
    let mut events: Vec<ScoreMidiEvent> = Vec::new();

    struct NoteExprMeta {
        address: String,
        track_idx: usize,
        midi_note: u8,
        start_q: f64,
        end_q: f64,
        dur_seconds: f64,
        velocity: f32,
        pressure: Option<(ExpressionClock, Vec<(f64, f64, Interpolation)>)>,
        gain: Option<(ExpressionClock, Vec<(f64, f64, Interpolation)>)>,
        timbre: Option<(ExpressionClock, Vec<(f64, f64, Interpolation)>)>,
        pitch: Option<(ExpressionClock, Vec<(f64, f64, Interpolation)>)>,
    }

    let mut note_meta: Vec<NoteExprMeta> = Vec::new();
    let mut addr_to_pitch: BTreeMap<String, (usize, u8, usize)> = BTreeMap::new();

    for ev in raw_events {
        let name = ev.target.node.clone();
        let track_idx = match track_map.get(&name) {
            Some(&idx) => idx,
            None => {
                let idx = tracks.len();
                track_map.insert(name.clone(), idx);
                tracks.push(ScoreTrackInfo {
                    name: name.clone(),
                    note_count: 0,
                    hit_count: 0,
                    is_drum: false,
                    default_channel: 0,
                });
                idx
            }
        };

        let start_q = ev.score_on_q.to_f64().unwrap_or(0.0).max(0.0);
        let source_pattern = ev.source.path.first().cloned();

        match ev.kind {
            EventKind::Note {
                pitch_hz,
                pitch_expression,
                gain_expression,
                timbre_expression,
                pressure_expression,
                velocity,
            } => {
                let midi = if pitch_hz > 0.0 {
                    (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                        .round()
                        .clamp(0.0, 127.0) as u8
                } else {
                    60
                };
                let end_q = ev
                    .score_off_q
                    .and_then(|r| r.to_f64())
                    .unwrap_or(start_q + 0.5)
                    .max(start_q + 1.0 / 48.0);
                let off_frame = ev
                    .off_frame
                    .unwrap_or_else(|| ev.on_frame.saturating_add(u64::from(sample_rate_hz) / 8))
                    .min(total_frames)
                    .max(ev.on_frame + 1);
                let dur_seconds =
                    (off_frame.saturating_sub(ev.on_frame) as f64) / f64::from(sample_rate_hz);
                let vel = velocity.to_f32().unwrap_or(0.72).clamp(0.05, 1.0);
                tracks[track_idx].note_count += 1;
                let event_idx = events.len();
                events.push(ScoreMidiEvent {
                    track_idx,
                    track_name: name,
                    source_pattern,
                    address: ev.address.clone(),
                    source_object: ev.source.object.clone(),
                    source_path: ev.source.path.clone(),
                    is_slurred: false,
                    start_q,
                    end_q,
                    on_frame: ev.on_frame,
                    off_frame,
                    midi_note: midi,
                    velocity: vel,
                    is_hit: false,
                    hit_key: None,
                });
                addr_to_pitch.insert(ev.address.clone(), (track_idx, midi, event_idx));

                let pressure = pressure_expression.map(|pe| {
                    let pts = pe
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.value.to_f64()?, p.shape)))
                        .collect();
                    (pe.clock, pts)
                });
                let gain = gain_expression.map(|ge| {
                    let pts = ge
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.gain.to_f64()?, p.shape)))
                        .collect();
                    (ge.clock, pts)
                });
                let timbre = timbre_expression.map(|te| {
                    let pts = te
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.value.to_f64()?, p.shape)))
                        .collect();
                    (te.clock, pts)
                });
                let pitch = pitch_expression.map(|pe| {
                    let pts = pe
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.cents.to_f64()?, p.shape)))
                        .collect();
                    (pe.clock, pts)
                });
                note_meta.push(NoteExprMeta {
                    address: ev.address,
                    track_idx,
                    midi_note: midi,
                    start_q,
                    end_q,
                    dur_seconds,
                    velocity: vel,
                    pressure,
                    gain,
                    timbre,
                    pitch,
                });
            }
            EventKind::Hit { key, velocity } => {
                let midi = studio_drum_key_to_gm_note(&key);
                let end_q = start_q + 0.25;
                let off_frame = ev
                    .on_frame
                    .saturating_add(u64::from(sample_rate_hz) / 16)
                    .min(total_frames)
                    .max(ev.on_frame + 1);
                let vel = velocity.to_f32().unwrap_or(0.75).clamp(0.05, 1.0);
                tracks[track_idx].hit_count += 1;
                events.push(ScoreMidiEvent {
                    track_idx,
                    track_name: name,
                    source_pattern,
                    address: ev.address,
                    source_object: ev.source.object,
                    source_path: ev.source.path,
                    is_slurred: false,
                    start_q,
                    end_q,
                    on_frame: ev.on_frame,
                    off_frame,
                    midi_note: midi,
                    velocity: vel,
                    is_hit: true,
                    hit_key: Some(key),
                });
            }
            EventKind::Message { .. } => {}
        }
    }

    // Apply slur legato handoff (different pitch) and tag slurred notes for articulation maps.
    for meta in &note_meta {
        if let Some(join) = joins.get(&meta.address) {
            if join.slur {
                if let Some(&(_, _, cur_ev_idx)) = addr_to_pitch.get(&meta.address) {
                    events[cur_ev_idx].is_slurred = true;
                }
                if let Some(&(prev_tr, prev_midi, prev_ev_idx)) = addr_to_pitch.get(&join.from) {
                    events[prev_ev_idx].is_slurred = true;
                    if prev_tr == meta.track_idx && prev_midi != meta.midi_note {
                        let prev = &mut events[prev_ev_idx];
                        if (meta.start_q - prev.end_q).abs() < 0.025 {
                            prev.end_q = (meta.start_q + SLUR_OVERLAP_Q)
                                .min(meta.end_q - 0.02)
                                .max(prev.end_q);
                        }
                    }
                }
            }
        }
    }

    // Same-pitch re-articulation guard: ensure NoteOff fires cleanly before retriggering
    // the exact same key on the same track so orchestral/synth VSTs never swallow NoteOn.
    let mut note_indices_by_track: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, ev) in events.iter().enumerate() {
        if !ev.is_hit {
            note_indices_by_track
                .entry(ev.track_idx)
                .or_default()
                .push(idx);
        }
    }
    for indices in note_indices_by_track.values_mut() {
        indices.sort_by(|&a, &b| {
            events[a]
                .start_q
                .total_cmp(&events[b].start_q)
                .then_with(|| events[a].midi_note.cmp(&events[b].midi_note))
        });
        let mut last_by_pitch: BTreeMap<u8, usize> = BTreeMap::new();
        for &cur_idx in indices.iter() {
            let pitch = events[cur_idx].midi_note;
            let cur_start = events[cur_idx].start_q;
            if let Some(&prev_idx) = last_by_pitch.get(&pitch) {
                let prev = &mut events[prev_idx];
                if prev.end_q > cur_start - REARTIC_GAP_Q {
                    prev.end_q = (cur_start - REARTIC_GAP_Q).max(prev.start_q + 0.02);
                }
            }
            last_by_pitch.insert(pitch, cur_idx);
        }
    }

    // Build per-track MIDI expression control events:
    //   - CC1  (Dynamics) & CC11 (Expression) from `pressure_expression`
    //   - CC11 (Expression) from `gain_expression` and track `level`/`gain` score automations
    //   - CC74 (Brightness) from `timbre_expression`
    //   - 14-bit Pitch Bend (±200ct) from `pitch_expression` and `NoteJoin::slide_seconds`
    let mut tracks_with_pressure: BTreeSet<usize> = BTreeSet::new();
    for m in &note_meta {
        if m.pressure.is_some() {
            tracks_with_pressure.insert(m.track_idx);
        }
    }

    // Bucketed per-track CC maps: (track_idx, bucket_16th) -> max value
    let mut cc1_grid: BTreeMap<(usize, i64), f32> = BTreeMap::new();
    let mut cc11_grid: BTreeMap<(usize, i64), f32> = BTreeMap::new();
    let mut cc74_grid: BTreeMap<(usize, i64), f32> = BTreeMap::new();
    let mut raw_pitch_bends: Vec<(usize, f64, f32)> = Vec::new();

    for m in &note_meta {
        let dur_q = (m.end_q - m.start_q).max(0.02);
        let n_steps = ((dur_q / EXPR_STEP_Q).ceil() as usize).clamp(1, 2048);

        if let Some((clock, ref pts)) = m.pressure {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let p_val = eval_piecewise_f64(pts, coord).clamp(0.0, 1.0) as f32;
                    let cc1 = (0.14 + 0.86 * (0.25 * m.velocity + 0.75 * p_val)).clamp(0.10, 1.0);
                    let cc11 = (0.38 + 0.62 * (0.35 * m.velocity + 0.65 * p_val)).clamp(0.25, 1.0);
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    cc1_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = v.max(cc1))
                        .or_insert(cc1);
                    cc11_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = v.max(cc11))
                        .or_insert(cc11);
                }
            }
        } else if tracks_with_pressure.contains(&m.track_idx) {
            // Reset/update CC1 & CC11 from velocity on non-pressure notes of pressure-bearing
            // tracks so a quiet `breath` phrase never leaves subsequent loud notes stuck soft.
            let cc1 = (0.15 + 0.85 * m.velocity).clamp(0.15, 1.0);
            let cc11 = (0.35 + 0.65 * m.velocity).clamp(0.35, 1.0);
            let bucket = (m.start_q / EXPR_STEP_Q).round() as i64;
            cc1_grid
                .entry((m.track_idx, bucket))
                .and_modify(|v| *v = v.max(cc1))
                .or_insert(cc1);
            cc11_grid
                .entry((m.track_idx, bucket))
                .and_modify(|v| *v = v.max(cc11))
                .or_insert(cc11);
        }

        if let Some((clock, ref pts)) = m.gain {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let g_val = eval_piecewise_f64(pts, coord).clamp(0.0, 1.0) as f32;
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    cc11_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = (*v * g_val).clamp(0.0, 1.0))
                        .or_insert(g_val);
                }
            }
        }

        if let Some((clock, ref pts)) = m.timbre {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let t_val = eval_piecewise_f64(pts, coord).clamp(0.0, 1.0) as f32;
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    cc74_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = v.max(t_val))
                        .or_insert(t_val);
                }
            }
        }

        if let Some((clock, ref pts)) = m.pitch {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let cents = eval_piecewise_f64(pts, coord);
                    let bend =
                        (0.5 + cents / (2.0 * PITCH_BEND_RANGE_CENTS)).clamp(0.0, 1.0) as f32;
                    raw_pitch_bends.push((m.track_idx, at_q, bend));
                }
                // Always return cleanly to center at note end.
                raw_pitch_bends.push((m.track_idx, m.end_q, 0.5));
            }
        } else if let Some(join) = joins.get(&m.address) {
            if let Some(slide_s_rat) = &join.slide_seconds {
                let slide_s = slide_s_rat.to_f64().unwrap_or(0.0);
                if slide_s > 1e-4 {
                    if let Some(&(prev_tr, prev_midi, _)) = addr_to_pitch.get(&join.from) {
                        if prev_tr == m.track_idx && prev_midi != m.midi_note {
                            let delta_cents =
                                (f64::from(prev_midi) - f64::from(m.midi_note)) * 100.0;
                            let clamped_cents =
                                delta_cents.clamp(-PITCH_BEND_RANGE_CENTS, PITCH_BEND_RANGE_CENTS);
                            let local_bpm = eval_tempo_at_q(&raw_tempo_points, m.start_q);
                            let slide_q = (slide_s * local_bpm / 60.0).min(dur_q * 0.85).max(0.02);
                            let glide_steps =
                                ((slide_q / (EXPR_STEP_Q * 0.5)).ceil() as usize).clamp(4, 16);
                            for s in 0..=glide_steps {
                                let u = s as f64 / glide_steps as f64;
                                let cents = clamped_cents * (1.0 - u);
                                let bend = (0.5 + cents / (2.0 * PITCH_BEND_RANGE_CENTS))
                                    .clamp(0.0, 1.0)
                                    as f32;
                                raw_pitch_bends.push((m.track_idx, m.start_q + u * slide_q, bend));
                            }
                        }
                    }
                }
            }
        }
    }

    // Map score-clock node `level` / `gain` automations (e.g. `roll_dynamics` on `timpani_roll`)
    // onto CC11 Expression along active note regions of that track.
    for lane in plan.score_automations() {
        let port = lane.target.port.as_str();
        if port != "level" && port != "gain" {
            continue;
        }
        let Some(&track_idx) = track_map.get(&lane.target.node) else {
            continue;
        };
        let anchor_q = lane.anchor_q.to_f64().unwrap_or(0.0);
        let pts: Vec<(f64, f64, Interpolation)> = lane
            .points
            .iter()
            .filter_map(|p| Some((anchor_q + p.position.to_f64()?, p.value.to_f64()?, p.shape)))
            .collect();
        if pts.is_empty() {
            continue;
        }
        let max_val = pts
            .iter()
            .map(|p| p.1.abs())
            .fold(0.0_f64, f64::max)
            .max(1e-6);
        let Some(track_note_idxs) = note_indices_by_track.get(&track_idx) else {
            continue;
        };
        for &ev_idx in track_note_idxs {
            let ev = &events[ev_idx];
            let dur_q = (ev.end_q - ev.start_q).max(0.02);
            let n_steps = ((dur_q / EXPR_STEP_Q).ceil() as usize).clamp(1, 256);
            for step in 0..=n_steps {
                let frac = (step as f64 / n_steps as f64).min(1.0);
                let at_q = ev.start_q + frac * dur_q;
                let val = eval_piecewise_f64(&pts, at_q).max(0.0);
                let norm = (val / max_val).clamp(0.0, 1.0) as f32;
                let cc11 = (0.08 + 0.92 * norm).clamp(0.08, 1.0);
                let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                cc11_grid.insert((track_idx, bucket), cc11);
            }
        }
    }

    // Emit deduplicated CC1, CC11, CC74 streams per track.
    let mut controls: Vec<ScoreMidiControlEvent> = Vec::new();
    let emit_dedup_cc =
        |grid: &BTreeMap<(usize, i64), f32>, cc: u8, out: &mut Vec<ScoreMidiControlEvent>| {
            let mut last_byte_by_track: BTreeMap<usize, u8> = BTreeMap::new();
            for (&(track_idx, bucket), &val) in grid {
                let byte = ((val.clamp(0.0, 1.0) * 127.0).round() as u8).min(127);
                if last_byte_by_track.get(&track_idx).copied() == Some(byte) {
                    continue;
                }
                last_byte_by_track.insert(track_idx, byte);
                out.push(ScoreMidiControlEvent {
                    track_idx,
                    at_q: (bucket as f64 * EXPR_STEP_Q).max(0.0),
                    kind: MidiExportControlKind::Cc {
                        cc,
                        value: f32::from(byte) / 127.0,
                    },
                });
            }
        };
    emit_dedup_cc(&cc1_grid, CC_DYNAMICS, &mut controls);
    emit_dedup_cc(&cc11_grid, CC_EXPRESSION, &mut controls);
    emit_dedup_cc(&cc74_grid, CC_TIMBRE, &mut controls);

    // Emit deduplicated 14-bit Pitch Bend stream per track.
    raw_pitch_bends.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut last_pb_by_track: BTreeMap<usize, u16> = BTreeMap::new();
    for (track_idx, at_q, val) in raw_pitch_bends {
        let bend14 = ((val.clamp(0.0, 1.0) * 16_383.0).round() as u16).min(16_383);
        let is_center = bend14.abs_diff(8_192) <= 1;
        if let Some(&prev) = last_pb_by_track.get(&track_idx) {
            if prev == bend14 || (!is_center && prev.abs_diff(bend14) < 8) {
                continue;
            }
        }
        let snapped = if is_center { 8_192 } else { bend14 };
        last_pb_by_track.insert(track_idx, snapped);
        controls.push(ScoreMidiControlEvent {
            track_idx,
            at_q: at_q.max(0.0),
            kind: MidiExportControlKind::PitchBend {
                value: if is_center {
                    0.5
                } else {
                    f32::from(snapped) / 16_383.0
                },
            },
        });
    }

    // Assign default MIDI channels (GM Ch 10 / index 9 for drum kits, sequential 0..15 skipping 9 otherwise).
    let mut next_melodic: u8 = 0;
    for tr in &mut tracks {
        tr.is_drum = tr.hit_count > 0 && tr.note_count == 0;
        if tr.is_drum {
            tr.default_channel = 9;
        } else {
            tr.default_channel = next_melodic;
            next_melodic = (next_melodic + 1) % 16;
            if next_melodic == 9 {
                next_melodic = 10;
            }
        }
    }

    events.sort_by(|a, b| {
        a.start_q
            .total_cmp(&b.start_q)
            .then_with(|| a.track_idx.cmp(&b.track_idx))
            .then_with(|| a.midi_note.cmp(&b.midi_note))
    });

    controls.sort_by(|a, b| {
        a.at_q
            .total_cmp(&b.at_q)
            .then_with(|| a.track_idx.cmp(&b.track_idx))
            .then_with(|| {
                let ord = |k: MidiExportControlKind| match k {
                    MidiExportControlKind::Cc { cc, .. } => (0u8, cc),
                    MidiExportControlKind::PitchBend { .. } => (1u8, 0),
                };
                ord(a.kind).cmp(&ord(b.kind))
            })
    });

    Ok((tracks, events, controls, tempo_points))
}

/// Export either the full `CompiledScore` (`track_filter == None`) or one single
/// track (`track_filter == Some(track_name)`) as a Format 1 `.mid` file for OS
/// drag-and-drop into a host DAW (including MIDI CC1/CC11/CC74 & Pitch Bend).
///
/// In `channel_overrides`, an entry `Some(ch)` overrides the track's 0-based MIDI
/// channel, `None` explicitly marks the track as `OFF` (excluding it from export),
/// and an absent key falls back to `ScoreTrackInfo::default_channel`.
pub fn export_score_to_midi(
    score: &CompiledScore,
    track_filter: Option<&str>,
    channel_overrides: Option<&BTreeMap<String, Option<u8>>>,
) -> Result<MidiExportSummary, String> {
    export_score_to_midi_with_options(score, track_filter, channel_overrides, true)
}

/// Same as [`export_score_to_midi`] with explicit toggle for MIDI expression
/// controls (CC1/CC11/CC74 and 14-bit Pitch Bend).
pub fn export_score_to_midi_with_options(
    score: &CompiledScore,
    track_filter: Option<&str>,
    channel_overrides: Option<&BTreeMap<String, Option<u8>>>,
    include_expression: bool,
) -> Result<MidiExportSummary, String> {
    export_score_to_midi_full(
        score,
        track_filter,
        channel_overrides,
        include_expression,
        None,
        &[],
    )
}

/// Full Format 1 `.mid` export supporting expression curves AND per-track
/// articulation / keyswitch maps (shared by `MaaC Arranger` drag-out and `Export .mid`).
///
/// In `channel_overrides`, `Some(ch)` assigns explicit channel `ch`, `None` marks
/// the track as `OFF` (excluded from export), and absent keys use `tr.default_channel`.
pub fn export_score_to_midi_full(
    score: &CompiledScore,
    track_filter: Option<&str>,
    channel_overrides: Option<&BTreeMap<String, Option<u8>>>,
    include_expression: bool,
    articulation_bindings: Option<&BTreeMap<String, TrackArticulationBinding>>,
    custom_articulation_maps: &[ArticulationMap],
) -> Result<MidiExportSummary, String> {
    export_score_to_midi_full_with_options(
        score,
        track_filter,
        channel_overrides,
        include_expression,
        articulation_bindings,
        custom_articulation_maps,
        true,
    )
}

/// Same as [`export_score_to_midi_full`], allowing callers that do not display
/// `interchange_losses` (such as OS drag-and-drop temp export) to skip the
/// redundant second `export_midi1_smf` pass.
pub fn export_score_to_midi_full_with_options(
    score: &CompiledScore,
    track_filter: Option<&str>,
    channel_overrides: Option<&BTreeMap<String, Option<u8>>>,
    include_expression: bool,
    articulation_bindings: Option<&BTreeMap<String, TrackArticulationBinding>>,
    custom_articulation_maps: &[ArticulationMap],
    compute_interchange_losses: bool,
) -> Result<MidiExportSummary, String> {
    let resolved_channel = |tr: &ScoreTrackInfo| -> Option<u8> {
        match channel_overrides.and_then(|m| m.get(&tr.name)) {
            Some(explicit) => explicit.map(|ch| ch.min(15)),
            None => Some(tr.default_channel.min(15)),
        }
    };

    let interchange_losses = if compute_interchange_losses && track_filter.is_none() {
        export_midi1_smf(&score.plan, &AdapterPolicy::default())
            .map(|ex| ex.loss_report.losses.len())
            .unwrap_or(0)
    } else {
        0
    };

    let wanted_track_idx = match track_filter {
        Some(wanted) => match score.tracks.iter().position(|t| t.name == wanted) {
            Some(idx) => Some(idx),
            None => return Err("no MIDI notes or drum hits found for export".into()),
        },
        None => None,
    };

    let artic_switches = if let Some(bindings) = articulation_bindings {
        if bindings.is_empty() {
            Vec::new()
        } else {
            let note_inputs: Vec<ArticulationNoteInput<'_>> = score
                .events
                .iter()
                .filter(|ev| !ev.is_hit)
                .filter(|ev| wanted_track_idx.is_none_or(|w| ev.track_idx == w))
                .filter_map(|ev| {
                    let tr = score.tracks.get(ev.track_idx)?;
                    let ch = resolved_channel(tr)?;
                    Some(ArticulationNoteInput {
                        track_idx: ev.track_idx,
                        track_name: tr.name.as_str(),
                        channel: ch,
                        start_q: ev.start_q,
                        end_q: ev.end_q,
                        address: ev.address.as_str(),
                        source_object: ev.source_object.as_str(),
                        source_path: &ev.source_path,
                        is_slurred: ev.is_slurred,
                    })
                })
                .collect();
            resolve_articulation_switches(
                &note_inputs,
                bindings,
                custom_articulation_maps,
                &score.source_labels,
            )
        }
    } else {
        Vec::new()
    };

    // Single-pass O(E + C + S) grouping by track index.
    let n_tracks = score.tracks.len();
    let mut notes_by_track: Vec<Vec<MidiExportNote>> = vec![Vec::new(); n_tracks];
    let mut hits_by_track: Vec<Vec<MidiExportHit>> = vec![Vec::new(); n_tracks];
    let mut controls_by_track: Vec<Vec<MidiExportControl>> = vec![Vec::new(); n_tracks];
    let mut keyswitches_by_track: Vec<Vec<MidiExportNote>> = vec![Vec::new(); n_tracks];

    for ev in &score.events {
        if ev.track_idx >= n_tracks || wanted_track_idx.is_some_and(|wanted| ev.track_idx != wanted)
        {
            continue;
        }
        if ev.is_hit {
            hits_by_track[ev.track_idx].push(MidiExportHit {
                start_q: ev.start_q,
                key: ev.hit_key.clone().unwrap_or_else(|| "snare".into()),
                velocity: ev.velocity,
            });
        } else {
            notes_by_track[ev.track_idx].push(MidiExportNote {
                start_q: ev.start_q,
                end_q: ev.end_q,
                midi_pitch: ev.midi_note,
                velocity: ev.velocity,
            });
        }
    }

    if include_expression {
        for c in &score.controls {
            if c.track_idx >= n_tracks
                || wanted_track_idx.is_some_and(|wanted| c.track_idx != wanted)
            {
                continue;
            }
            controls_by_track[c.track_idx].push(MidiExportControl {
                at_q: c.at_q,
                kind: c.kind,
            });
        }
    }

    for sw in &artic_switches {
        if sw.track_idx >= n_tracks || wanted_track_idx.is_some_and(|wanted| sw.track_idx != wanted)
        {
            continue;
        }
        match sw.trigger {
            ArticulationTrigger::Keyswitch { note, velocity } => {
                keyswitches_by_track[sw.track_idx].push(MidiExportNote {
                    start_q: sw.at_q,
                    end_q: sw.end_q,
                    midi_pitch: note,
                    velocity: f32::from(velocity) / 127.0,
                });
            }
            ArticulationTrigger::Cc { cc, value } => {
                controls_by_track[sw.track_idx].push(MidiExportControl {
                    at_q: sw.at_q,
                    kind: MidiExportControlKind::Cc {
                        cc,
                        value: f32::from(value) / 127.0,
                    },
                });
            }
        }
    }

    let mut tracks = Vec::with_capacity(if wanted_track_idx.is_some() {
        1
    } else {
        n_tracks
    });
    for (idx, tr) in score.tracks.iter().enumerate() {
        if wanted_track_idx.is_some_and(|wanted| idx != wanted) {
            continue;
        }
        let notes = std::mem::take(&mut notes_by_track[idx]);
        let hits = std::mem::take(&mut hits_by_track[idx]);
        if notes.is_empty() && hits.is_empty() {
            continue;
        }
        let Some(ch) = resolved_channel(tr) else {
            continue;
        };
        let controls = std::mem::take(&mut controls_by_track[idx]);
        let keyswitches = std::mem::take(&mut keyswitches_by_track[idx]);
        tracks.push(MidiExportTrack {
            name: tr.name.clone(),
            channel: Some(ch),
            notes,
            keyswitches,
            hits,
            controls,
        });
    }

    if tracks.is_empty() {
        return Err("no MIDI notes or drum hits found for export".into());
    }

    let meter_den_exp = match score.meter_den {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        16 => 4,
        _ => 2,
    };

    let title = match track_filter {
        Some(t) => format!("{} - {t}", score.title),
        None => score.title.clone(),
    };

    let tempo_points = if score.tempo_points.is_empty() {
        vec![(0.0, score.effective_bpm)]
    } else {
        score.tempo_points.clone()
    };

    export_smf_format1(&MidiExportRequest {
        title,
        initial_bpm: score.effective_bpm,
        tempo_points,
        meter_num: score.meter_num.clamp(1, 16) as u8,
        meter_den_exp,
        tracks,
        interchange_losses,
    })
}

/// One MIDI note captured live from the host DAW's incoming MIDI stream.
#[derive(Clone, Copy, Debug)]
pub struct CapturedMidiNote {
    pub start_q: f64,
    pub dur_q: f64,
    pub midi: u8,
    pub velocity: f32,
}

/// Atomically write captured DAW MIDI notes into `bundle` via Protocol-2
/// `Transaction`, inserting a new `melody` instrument + `melody_part` pattern
/// (or replacing an existing `melody_part` if already present), extending
/// `project.score` if needed.
///
/// Returns `(updated_source, melody_node_id, melody_pattern_id, note_count)`.
pub fn insert_captured_melody_into_source(
    bundle: &SourceBundle,
    captured: &[CapturedMidiNote],
    quantize_subdiv_per_q: i64,
    meter_num: u32,
    meter_den: u32,
    limits: &PlanLimits,
) -> Result<(String, String, String, usize), String> {
    if captured.is_empty() {
        return Err("no captured MIDI notes to write".into());
    }

    let subdiv = quantize_subdiv_per_q.clamp(1, 48);
    // Align earliest captured note to the start of its bar if the user started
    // recording mid-song (bar > 1) so patterns stay clean, OR keep relative to 0q
    // when starting within the first bar.
    let bar_q = (meter_num.max(1) as f64) * (4.0 / meter_den.max(1) as f64);
    let min_q = captured
        .iter()
        .map(|n| n.start_q)
        .fold(f64::INFINITY, f64::min)
        .max(0.0);
    let bar_offset_q = (min_q / bar_q).floor() * bar_q;

    let mut normalized: Vec<(i64, i64, u8, i64)> = Vec::with_capacity(captured.len());
    let mut max_end_ticks: i64 = (bar_q * subdiv as f64).round() as i64;
    for n in captured {
        let rel_start = (n.start_q - bar_offset_q).max(0.0);
        let start_ticks = (rel_start * subdiv as f64).round().max(0.0) as i64;
        let dur_ticks = (n.dur_q * subdiv as f64).round().max(1.0) as i64;
        let vel_pct = ((n.velocity.clamp(0.05, 1.0) * 100.0).round() as i64).clamp(10, 100);
        max_end_ticks = max_end_ticks.max(start_ticks + dur_ticks);
        normalized.push((start_ticks, dur_ticks, n.midi.min(127), vel_pct));
    }
    normalized.sort_by_key(|&(st, _, midi, _)| (st, midi));

    let bar_ticks = (bar_q * subdiv as f64).round().max(1.0) as i64;
    let total_bars = ((max_end_ticks + bar_ticks - 1) / bar_ticks).max(1);
    let pat_len_ticks = total_bars * bar_ticks;
    let (pat_len_n, pat_len_d) = reduce_frac(pat_len_ticks, subdiv);

    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let tree = doc.authored().tree().clone();
    let objects = tree
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects map in entry document".to_string())?;

    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let mut ops: Vec<Operation> = Vec::new();

    let mut note_children = serde_json::Map::new();
    for (idx, &(st, dur, midi, vel_pct)) in normalized.iter().enumerate() {
        let (sn, sd) = reduce_frac(st, subdiv);
        let (dn, dd) = reduce_frac(dur, subdiv);
        let (vn, vd) = reduce_frac(vel_pct, 100);
        note_children.insert(
            format!("n{}", idx + 1),
            json!({
                "kind": "note",
                "fields": {
                    "at": quantity_q_json(sn, sd),
                    "dur": quantity_q_json(dn, dd),
                    "pitch": { "t": "symbol", "v": midi_to_pitch_symbol(i32::from(midi)) },
                    "velocity": { "t": "number", "n": vn.to_string(), "d": vd.to_string() }
                },
                "children": {}
            }),
        );
    }

    // Check if a previously captured melody node + pattern pair already exists
    // (including `melody_2` / `melody_2_part` when the project already had an
    // authored `melody` node) so repeated takes replace it cleanly.
    let (node_id, pat_id) =
        if let Some((existing_node, existing_pat)) = find_existing_captured_melody(objects) {
            // Atomically replace the captured pattern contents while preserving wiring.
            ops.push(Operation::DeleteObject {
                object: vec![existing_pat.clone()],
                expect_object: None,
            });
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: existing_pat.clone(),
                object_value: json!({
                    "kind": "pattern",
                    "fields": {
                        "length": quantity_q_json(pat_len_n, pat_len_d)
                    },
                    "children": Value::Object(note_children)
                }),
            });
            (existing_node, existing_pat)
        } else {
            let (bus_id, bus_port) = find_sum_bus_target(objects).ok_or_else(|| {
                "project has no `core.sum/1` mix bus to connect captured melody into".to_string()
            })?;
            let studio_alias = objects
                .iter()
                .find_map(|(id, o)| {
                    (o.get("kind").and_then(|k| k.as_str()) == Some("import")
                        && o.pointer("/fields/builtin/v").and_then(|v| v.as_str())
                            == Some("std/studio/1.2.0"))
                    .then(|| id.clone())
                })
                .unwrap_or_else(|| {
                    let a = reserve_unique(&mut reserved, "studio");
                    ops.push(Operation::InsertObject {
                        parent: Vec::new(),
                        id: a.clone(),
                        object_value: json!({
                            "kind": "import",
                            "fields": {
                                "builtin": { "t": "string", "v": "std/studio/1.2.0" }
                            },
                            "children": {}
                        }),
                    });
                    a
                });

            let node_id = reserve_unique(&mut reserved, "melody");
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: node_id.clone(),
                object_value: json!({
                    "kind": "node",
                    "fields": {
                        "instrument": { "t": "ref", "path": [studio_alias, "piano"], "port": null },
                        "config": {
                            "t": "record",
                            "fields": {
                                "voices": { "t": "number", "n": "12", "d": "1" }
                            }
                        }
                    },
                    "children": {}
                }),
            });

            let conn_id = reserve_unique(&mut reserved, &format!("{node_id}_mix"));
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: conn_id,
                object_value: json!({
                    "kind": "connect",
                    "fields": {
                        "from": { "t": "ref", "path": [node_id], "port": "out" },
                        "to": { "t": "ref", "path": [bus_id], "port": bus_port }
                    },
                    "children": {}
                }),
            });

            let pat_id = reserve_unique(&mut reserved, &format!("{node_id}_part"));
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: pat_id.clone(),
                object_value: json!({
                    "kind": "pattern",
                    "fields": {
                        "length": quantity_q_json(pat_len_n, pat_len_d)
                    },
                    "children": Value::Object(note_children)
                }),
            });

            let trk_id = reserve_unique(&mut reserved, &format!("{node_id}_trk"));
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: trk_id.clone(),
                object_value: json!({
                    "kind": "track",
                    "fields": {
                        "target": { "t": "ref", "path": [node_id], "port": "events" }
                    },
                    "children": {}
                }),
            });

            let place_id = reserve_unique(&mut reserved, &format!("{node_id}_place"));
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: place_id,
                object_value: json!({
                    "kind": "place",
                    "fields": {
                        "pattern": { "t": "ref", "path": [pat_id], "port": null },
                        "track": { "t": "ref", "path": [trk_id], "port": null },
                        "at": quantity_q_json(0, 1),
                        "count": { "t": "number", "n": "1", "d": "1" }
                    },
                    "children": {}
                }),
            });
            (node_id, pat_id)
        };

    // Extend `project.score` end if captured melody exceeds current score end.
    if let Some(op) = extend_score_end_if_needed(objects, (pat_len_n, pat_len_d)) {
        ops.push(op);
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = BundleEditContext::new(bundle)
        .map_err(|err| format!("{}: {}", err.code, err.message))?
        .checking_compile(*limits);
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    Ok((doc.source().to_owned(), node_id, pat_id, normalized.len()))
}

/// Result of verifying whether an AI edit respected a protected user melody.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MelodyGuardStatus {
    Intact,
    Modified {
        track_name: String,
        added: usize,
        removed: usize,
        changed: usize,
    },
}

impl MelodyGuardStatus {
    pub fn warning_badge(&self) -> Option<String> {
        match self {
            Self::Intact => None,
            Self::Modified {
                track_name,
                added,
                removed,
                changed,
            } => {
                let mut parts = Vec::new();
                if *changed > 0 {
                    parts.push(format!("{changed} changed"));
                }
                if *added > 0 {
                    parts.push(format!("+{added}"));
                }
                if *removed > 0 {
                    parts.push(format!("-{removed}"));
                }
                if parts.is_empty() {
                    Some(format!("⚠ Melody `{track_name}` modified"))
                } else {
                    Some(format!(
                        "⚠ Melody `{track_name}` modified ({})",
                        parts.join(" / ")
                    ))
                }
            }
        }
    }
}

/// Compare protected melody notes between `before` and `after` compiled scores
/// using tempo-independent rational quarter-note positions (`1/48q` precision).
pub fn check_melody_guard(
    before: &CompiledScore,
    after: &CompiledScore,
    protected_node: &str,
    protected_pattern: &str,
) -> MelodyGuardStatus {
    let before_sig = collect_melody_signature(before, protected_node, protected_pattern);
    if before_sig.is_empty() {
        return MelodyGuardStatus::Intact;
    }
    let after_sig = collect_melody_signature(after, protected_node, protected_pattern);
    if before_sig == after_sig {
        return MelodyGuardStatus::Intact;
    }

    let mut b_counts: BTreeMap<(i64, i64, u8), usize> = BTreeMap::new();
    for s in &before_sig {
        *b_counts.entry(*s).or_default() += 1;
    }
    let mut a_counts: BTreeMap<(i64, i64, u8), usize> = BTreeMap::new();
    for s in &after_sig {
        *a_counts.entry(*s).or_default() += 1;
    }

    let mut only_before = 0usize;
    let mut only_after = 0usize;
    for (k, &bc) in &b_counts {
        let ac = a_counts.get(k).copied().unwrap_or(0);
        if bc > ac {
            only_before += bc - ac;
        }
    }
    for (k, &ac) in &a_counts {
        let bc = b_counts.get(k).copied().unwrap_or(0);
        if ac > bc {
            only_after += ac - bc;
        }
    }
    let changed = only_before.min(only_after);
    let added = only_after.saturating_sub(changed);
    let removed = only_before.saturating_sub(changed);

    MelodyGuardStatus::Modified {
        track_name: protected_node.to_owned(),
        added,
        removed,
        changed,
    }
}

fn collect_melody_signature(
    score: &CompiledScore,
    protected_node: &str,
    protected_pattern: &str,
) -> Vec<(i64, i64, u8)> {
    let mut sigs: Vec<(i64, i64, u8)> = score
        .events
        .iter()
        .filter(|e| {
            !e.is_hit
                && (e.track_name == protected_node
                    || (!protected_pattern.is_empty()
                        && e.source_pattern.as_deref() == Some(protected_pattern)))
        })
        .map(|e| {
            let s48 = (e.start_q * 48.0).round() as i64;
            let d48 = ((e.end_q - e.start_q) * 48.0).round().max(1.0) as i64;
            (s48, d48, e.midi_note)
        })
        .collect();
    sigs.sort_unstable();
    sigs
}

/// Produce a short `maac analyze` telemetry block for an AI arrangement prompt.
pub fn summarize_analysis_for_prompt(score: &CompiledScore) -> Option<String> {
    let opts = AnalyzeOptions::default();
    let meter = maac::parse(score.authored_source())
        .ok()
        .and_then(|d| meter_of(&d));
    let report = analyze_artifact(&score.plan, meter.as_ref(), &opts, &score.limits).ok()?;
    let mut out = String::new();
    if let Some(output_src) = report.sources.iter().find(|s| s.role == "output") {
        if let Some(lufs) = output_src.whole.integrated_lufs {
            out.push_str(&format!("- Integrated Loudness: {lufs:.1} LUFS"));
            if let Some(tp) = output_src.whole.true_peak_dbtp {
                out.push_str(&format!(" | True Peak: {tp:.1} dBTP"));
            }
            if let Some(crest) = output_src.whole.crest_db {
                out.push_str(&format!(" | Crest: {crest:.1} dB"));
            }
            out.push('\n');
        }
    }
    if !report.findings.is_empty() {
        out.push_str("- Mix Findings:\n");
        for f in report.findings.iter().take(5) {
            out.push_str(&format!(
                "  - [{}] {}: {}\n",
                f.severity, f.source, f.message
            ));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Build a focused AI co-producer prompt for the `MaaC Arranger` DAW plugin.
pub fn build_plugin_agent_prompt(
    score: &CompiledScore,
    user_instruction: &str,
    protected_melody: Option<(&str, &str)>,
    host_bpm: f64,
    analysis_summary: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(
        "You are co-producing a MaaC (Music as a Code) score live inside the user's DAW via the MaaC Arranger plugin.\n",
    );
    out.push_str(&format!(
        "Project file: {}\nProject dir: {}\nTitle: {} | Host DAW BPM: {:.1} | Meter: {}/{} | Length: {} bars\n",
        score.entry_path.display(),
        score.project_root.display(),
        score.title,
        host_bpm,
        score.meter_num,
        score.meter_den,
        score.total_bars(),
    ));

    if !score.tracks.is_empty() {
        let track_desc: Vec<String> = score
            .tracks
            .iter()
            .map(|t| {
                if t.is_drum {
                    format!("{} ({} hits, Ch 10)", t.name, t.hit_count)
                } else {
                    format!(
                        "{} ({} notes, Ch {})",
                        t.name,
                        t.note_count,
                        t.default_channel + 1
                    )
                }
            })
            .collect();
        out.push_str(&format!("- Current Tracks: {}\n", track_desc.join(", ")));
    }

    if let Some(summary) = analysis_summary {
        out.push_str("\n## Current `maac analyze` Telemetry\n");
        out.push_str(summary);
    }

    if let Some((node_id, pat_id)) = protected_melody {
        out.push_str(&format!(
            "\n## MELODY PRESERVATION RULE (MANDATORY)\n\
             - Track `{node_id}` (pattern `{pat_id}`) contains the user's locked melody.\n\
             - Do NOT add, delete, transpose, re-time, or alter ANY notes in `{pat_id}` / `{node_id}`.\n\
             - Arrange drums, bass, harmony/chords, counter-melodies, and mix balance around it.\n"
        ));
    }

    out.push_str(&format!(
        "\n## Editing Guidelines\n\
         - Edit `{}` directly on disk using valid MaaC v1 syntax (`std/studio/1.2.0`, `std/orchestra/1.0.0`, `std/acoustic/1.0.0`).\n\
         - Keep tracks cleanly separated (e.g., `drums`, `bass`, `chords`/`piano`, `pad`) so each track maps cleanly to its own MIDI Out channel and Drag-to-DAW clip.\n\
         - Reply concisely (2–4 bullet points) describing what changed.\n\n\
         ## User Request\n{}\n",
        score.entry_path.display(),
        user_instruction.trim()
    ));
    out
}

fn find_tempo_object_in_doc(doc: &SyntaxDocument) -> Option<&SyntaxObject> {
    let tempo_id = doc
        .objects
        .values()
        .find(|o| o.kind == "project")
        .and_then(|p| p.field("tempo"))
        .and_then(|f| f.value.reference())
        .and_then(|r| r.path.first())
        .map(String::as_str)
        .or_else(|| {
            doc.objects
                .iter()
                .find(|(_, o)| o.kind == "tempo")
                .map(|(id, _)| id.as_str())
        })?;
    doc.objects.get(tempo_id)
}

fn read_initial_bpm_from_doc(doc: &SyntaxDocument) -> Option<f64> {
    let tempo_obj = find_tempo_object_in_doc(doc)?;
    let ValueKind::List(items) = &tempo_obj.field("points")?.value.kind else {
        return None;
    };
    let ValueKind::Tuple(tuple) = &items.first()?.kind else {
        return None;
    };
    let ValueKind::Quantity {
        value,
        unit: Unit::Bpm,
    } = &tuple.get(1)?.kind
    else {
        return None;
    };
    let bpm = value.to_f64()?;
    (bpm > 1.0).then_some(bpm)
}

fn read_initial_meter_from_doc(doc: &SyntaxDocument) -> Option<(u32, u32)> {
    let meter_id = doc
        .objects
        .values()
        .find(|o| o.kind == "project")
        .and_then(|p| p.field("meter"))
        .and_then(|f| f.value.reference())
        .and_then(|r| r.path.first())
        .map(String::as_str)
        .or_else(|| {
            doc.objects
                .iter()
                .find(|(_, o)| o.kind == "meter")
                .map(|(id, _)| id.as_str())
        })?;
    let meter_obj = doc.objects.get(meter_id)?;
    let ValueKind::List(items) = &meter_obj.field("points")?.value.kind else {
        return None;
    };
    let ValueKind::Tuple(tuple) = &items.first()?.kind else {
        return None;
    };
    let ValueKind::Number(num_r) = &tuple.get(1)?.kind else {
        return None;
    };
    let ValueKind::Number(den_r) = &tuple.get(2)?.kind else {
        return None;
    };
    let num = num_r.to_f64()?.round() as u32;
    let den = den_r.to_f64()?.round() as u32;
    (num >= 1 && den >= 1).then_some((num, den))
}

fn object_has_source_annotations(obj: &SyntaxObject) -> bool {
    if let Some(field) = obj.field("label") {
        if let ValueKind::String(label) = &field.value.kind {
            if !label.trim().is_empty() {
                return true;
            }
        }
    }
    if matches!(obj.kind.as_str(), "place" | "use") {
        if let Some(field) = obj.field("articulation") {
            if let ValueKind::String(art) = &field.value.kind {
                if !art.trim().is_empty() {
                    return true;
                }
            }
        }
    }
    obj.children.values().any(object_has_source_annotations)
}

fn doc_has_source_annotations(doc: &SyntaxDocument) -> bool {
    doc.objects.values().any(object_has_source_annotations)
}

fn find_tempo_object(objects: &serde_json::Map<String, Value>) -> Option<(String, &Value)> {
    let tempo_id = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/tempo/path/0"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            objects
                .iter()
                .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("tempo"))
                .map(|(id, _)| id.as_str())
        })?;
    objects.get(tempo_id).map(|o| (tempo_id.to_owned(), o))
}

fn read_quantity_bpm(value: &Value) -> Option<f64> {
    if value.get("t")?.as_str()? != "quantity" || value.get("u")?.as_str()? != "bpm" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn read_quantity_q(value: &Value) -> Option<(i64, i64)> {
    if value.get("t")?.as_str()? != "quantity" || value.get("u")?.as_str()? != "q" {
        return None;
    }
    let n: i64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: i64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0).then(|| reduce_frac(n, d))
}

fn quantity_q_json(num: i64, den: i64) -> Value {
    let (n, d) = reduce_frac(num, den);
    json!({
        "t": "quantity",
        "n": n.to_string(),
        "d": d.to_string(),
        "u": "q",
    })
}

fn extend_score_end_if_needed(
    objects: &serde_json::Map<String, Value>,
    required_end_q: (i64, i64),
) -> Option<Operation> {
    let (proj_id, proj) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let items = proj.pointer("/fields/score/items")?.as_array()?;
    let start_q = read_quantity_q(items.first()?)?;
    let cur_end_q = read_quantity_q(items.get(1)?)?;
    let lhs = (required_end_q.0 as i128) * (cur_end_q.1 as i128);
    let rhs = (cur_end_q.0 as i128) * (required_end_q.1 as i128);
    if lhs <= rhs {
        return None;
    }
    Some(Operation::Set {
        object: vec![proj_id.clone()],
        field: vec!["score".into()],
        value: json!({
            "t": "list",
            "items": [
                quantity_q_json(start_q.0, start_q.1),
                quantity_q_json(required_end_q.0, required_end_q.1),
            ]
        }),
        expect: None,
        expect_absent: false,
    })
}

fn find_sum_bus_target(objects: &serde_json::Map<String, Value>) -> Option<(String, String)> {
    let is_sum = |id: &str| {
        objects.get(id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.sum/1")
        })
    };
    if let Some(out_node) = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/output/path/0"))
        .and_then(|v| v.as_str())
    {
        let mut queue = VecDeque::from([out_node.to_owned()]);
        let mut seen = BTreeSet::new();
        while let Some(cur) = queue.pop_front() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if is_sum(&cur) {
                return Some((cur, "in".to_owned()));
            }
            for obj in objects.values() {
                if obj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
                    continue;
                }
                if obj.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(cur.as_str()) {
                    if let Some(from_id) =
                        obj.pointer("/fields/from/path/0").and_then(|v| v.as_str())
                    {
                        queue.push_back(from_id.to_owned());
                    }
                }
            }
        }
    }
    objects
        .keys()
        .find(|id| is_sum(id))
        .map(|id| (id.clone(), "in".to_owned()))
}

fn is_object_kind(objects: &serde_json::Map<String, Value>, id: &str, kind: &str) -> bool {
    objects
        .get(id)
        .is_some_and(|o| o.get("kind").and_then(|k| k.as_str()) == Some(kind))
}

fn captured_melody_node_rank(name: &str) -> Option<u32> {
    if name == "melody" {
        return Some(1);
    }
    name.strip_prefix("melody_")
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n >= 2)
}

fn is_captured_melody_pattern_for(pat_id: &str, node_id: &str) -> bool {
    let base = format!("{node_id}_part");
    if pat_id == base {
        return true;
    }
    pat_id
        .strip_prefix(&format!("{base}_"))
        .is_some_and(|s| s.parse::<u32>().is_ok_and(|n| n >= 2))
}

fn find_existing_captured_melody(
    objects: &serde_json::Map<String, Value>,
) -> Option<(String, String)> {
    // 1. Prefer an explicitly wired `place -> track -> node` whose node is
    //    `melody` / `melody_<n>` and whose pattern is `{node}_part` (or `{node}_part_<k>`).
    let mut wired: Vec<(u32, String, String)> = Vec::new();
    for obj in objects.values() {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
            continue;
        }
        let Some(pat_id) = obj
            .pointer("/fields/pattern/path/0")
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(trk_id) = obj.pointer("/fields/track/path/0").and_then(|v| v.as_str()) else {
            continue;
        };
        if !is_object_kind(objects, pat_id, "pattern") {
            continue;
        }
        let Some(trk_obj) = objects.get(trk_id) else {
            continue;
        };
        if trk_obj.get("kind").and_then(|k| k.as_str()) != Some("track") {
            continue;
        }
        let Some(node_id) = trk_obj
            .pointer("/fields/target/path/0")
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(rank) = captured_melody_node_rank(node_id) else {
            continue;
        };
        if is_object_kind(objects, node_id, "node")
            && is_captured_melody_pattern_for(pat_id, node_id)
        {
            wired.push((rank, node_id.to_owned(), pat_id.to_owned()));
        }
    }
    wired.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    if let Some((_, node_id, pat_id)) = wired.into_iter().next() {
        return Some((node_id, pat_id));
    }

    // 2. Fallback: paired `melody` / `melody_part` or `melody_<n>` / `melody_<n>_part`.
    let mut paired: Vec<(u32, String, String)> = Vec::new();
    for (id, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("node") {
            continue;
        }
        let Some(rank) = captured_melody_node_rank(id) else {
            continue;
        };
        let pat_id = format!("{id}_part");
        if is_object_kind(objects, &pat_id, "pattern") {
            paired.push((rank, id.clone(), pat_id));
        }
    }
    paired.sort_by_key(|(rank, _, _)| *rank);
    paired
        .into_iter()
        .next()
        .map(|(_, node_id, pat_id)| (node_id, pat_id))
}

fn reserve_unique(reserved: &mut BTreeSet<String>, base: &str) -> String {
    if reserved.insert(base.to_owned()) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if reserved.insert(cand.clone()) {
            return cand;
        }
    }
    let cand = format!("{base}_new");
    reserved.insert(cand.clone());
    cand
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_with_host_bpm_override_without_mutating_authored_source() {
        let src = create_starter_project_source("plugin_demo", 110.0);
        let bundle = SourceBundle::new("plugin_demo.maac", src.clone());
        let score = compile_score_from_bundle(
            PathBuf::from("plugin_demo.maac"),
            PathBuf::from("."),
            bundle,
            Some(128.0),
        )
        .expect("compile with host overrides");

        assert_eq!(score.sample_rate_hz, 48_000);
        assert!((score.authored_bpm - 110.0).abs() < 0.01);
        assert!((score.effective_bpm - 128.0).abs() < 0.01);
        // 16q at 128 BPM + 2s tail = 7.5s + 2s = 9.5s = 456_000 frames (faster than 110 BPM's ~514k frames).
        assert!(score.total_frames < 470_000);
        // Authored source stays completely untouched at 110bpm.
        assert_eq!(score.authored_source(), src);
        assert!(score.tracks.len() >= 2);
        assert!(!score.events.is_empty());

        // Single-track and full-song MIDI export both produce valid Format 1 SMF.
        let all_mid = export_score_to_midi(&score, None, None).expect("export all");
        assert!(all_mid.bytes.starts_with(b"MThd"));
        assert_eq!(all_mid.track_count, 2);
        let piano_mid = export_score_to_midi(&score, Some("piano"), None).expect("export piano");
        assert_eq!(piano_mid.track_count, 1);
        assert_eq!(piano_mid.note_count, 8);
    }

    #[test]
    fn captures_midi_notes_into_melody_track_and_guard_detects_modifications() {
        let src = create_starter_project_source("capture_test", 120.0);
        let bundle = SourceBundle::new("capture_test.maac", src);
        let captured = vec![
            CapturedMidiNote {
                start_q: 0.0,
                dur_q: 1.0,
                midi: 60,
                velocity: 0.85,
            },
            CapturedMidiNote {
                start_q: 1.0,
                dur_q: 1.0,
                midi: 64,
                velocity: 0.80,
            },
            CapturedMidiNote {
                start_q: 2.0,
                dur_q: 2.0,
                midi: 67,
                velocity: 0.90,
            },
        ];

        let (updated_src, node_id, pat_id, count) =
            insert_captured_melody_into_source(&bundle, &captured, 4, 4, 4, &PlanLimits::song())
                .expect("insert captured melody");
        assert_eq!(count, 3);
        assert_eq!(node_id, "melody");

        let before_score = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", updated_src.clone()),
            None,
        )
        .expect("compile with captured melody");

        // Syncing BPM doesn't touch melody notes -> guard stays Intact!
        let synced_src =
            sync_bpm_to_source(&before_score.authored_bundle, 132.0, &PlanLimits::song())
                .expect("sync bpm");
        let after_bpm = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", synced_src.clone()),
            None,
        )
        .expect("compile after bpm sync");
        assert!((after_bpm.authored_bpm - 132.0).abs() < 0.01);
        assert_eq!(
            check_melody_guard(&before_score, &after_bpm, &node_id, &pat_id),
            MelodyGuardStatus::Intact
        );

        // Altering a note on an unrelated track (`piano` / `keys_part`) stays Intact!
        let other_track_src = updated_src.replacen("pitch = E4;", "pitch = F4;", 1);
        let after_other = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", other_track_src),
            None,
        )
        .expect("compile unrelated track edit");
        assert_eq!(
            check_melody_guard(&before_score, &after_other, &node_id, &pat_id),
            MelodyGuardStatus::Intact
        );

        // Altering a note inside `melody_part` triggers the MelodyGuard!
        let idx = updated_src
            .rfind("pitch = E4;")
            .expect("captured E4 inside melody_part");
        let mut mutated_src = updated_src.clone();
        mutated_src.replace_range(idx..idx + "pitch = E4;".len(), "pitch = F4;");
        let after_mut = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", mutated_src),
            None,
        )
        .expect("compile mutated melody");
        let status = check_melody_guard(&before_score, &after_mut, &node_id, &pat_id);
        assert!(
            matches!(status, MelodyGuardStatus::Modified { changed: 1, .. }),
            "expected Modified(changed: 1), got {status:?}"
        );
        assert!(status.warning_badge().is_some());
    }

    #[test]
    fn extracts_homeward_midi_expression_curves_pitch_slides_automations_and_smf_bytes() {
        let homeward_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/homeward/homeward.maac");
        assert!(
            homeward_path.is_file(),
            "expected homeward.maac at {}",
            homeward_path.display()
        );
        let score = load_and_compile_score(&homeward_path, None).expect("compile homeward");

        // 1. Authored tempo ramps (76 -> 84 -> 72 bpm) must be sampled into tempo_points.
        assert!(
            score.tempo_points.len() > 10,
            "expected sampled tempo ramp points, got {}",
            score.tempo_points.len()
        );
        assert!(score
            .tempo_points
            .iter()
            .any(|&(_, b)| (b - 84.0).abs() < 0.2));
        assert!(score
            .tempo_points
            .iter()
            .any(|&(_, b)| (b - 72.0).abs() < 0.2));

        let track_idx_of = |name: &str| {
            score
                .tracks
                .iter()
                .position(|t| t.name == name)
                .unwrap_or_else(|| panic!("missing track {name}"))
        };

        // 2. Violins must emit CC1/CC11 pressure curves AND 14-bit Pitch Bend from `slide = ...ms`.
        let vln_idx = track_idx_of("violins");
        let vln_cc1: Vec<_> = score
            .controls
            .iter()
            .filter(|c| {
                c.track_idx == vln_idx && matches!(c.kind, MidiExportControlKind::Cc { cc: 1, .. })
            })
            .collect();
        let vln_pb: Vec<_> = score
            .controls
            .iter()
            .filter(|c| {
                c.track_idx == vln_idx && matches!(c.kind, MidiExportControlKind::PitchBend { .. })
            })
            .collect();
        assert!(!vln_cc1.is_empty(), "violins should emit CC1 dynamics");
        assert!(
            vln_pb.iter().any(|c| match c.kind {
                MidiExportControlKind::PitchBend { value } => (value - 0.5).abs() > 0.05,
                _ => false,
            }),
            "violins should emit non-center PitchBend glides from slide="
        );
        // Final pitch bend on violins must return cleanly to center (0.5).
        assert!(matches!(
            vln_pb.last().map(|c| c.kind),
            Some(MidiExportControlKind::PitchBend { value }) if (value - 0.5).abs() < 1e-4
        ));

        // 3. Horns have pressure crescendo in build (92q..96q) AND non-pressure climax melody (>=96q):
        //    climax CC1 must rise high instead of getting stuck at soft earlier values.
        let horn_idx = track_idx_of("horns");
        let climax_horn_cc1 = score
            .controls
            .iter()
            .filter(|c| c.track_idx == horn_idx && c.at_q >= 95.5)
            .filter_map(|c| match c.kind {
                MidiExportControlKind::Cc { cc: 1, value } => Some(value),
                _ => None,
            })
            .fold(0.0_f32, f32::max);
        assert!(
            climax_horn_cc1 > 0.85,
            "climax horns CC1 should reach forte (>0.85), got {climax_horn_cc1}"
        );

        // 4. Timpani roll automation (`roll_dynamics` on `timpani_roll.level`) must drive CC11 swell.
        let roll_idx = track_idx_of("timpani_roll");
        let roll_cc11: Vec<f32> = score
            .controls
            .iter()
            .filter(|c| c.track_idx == roll_idx && c.at_q >= 88.0 && c.at_q <= 96.5)
            .filter_map(|c| match c.kind {
                MidiExportControlKind::Cc { cc: 11, value } => Some(value),
                _ => None,
            })
            .collect();
        assert!(
            roll_cc11.len() >= 5,
            "timpani_roll should emit CC11 automation curve across bar 23-24 roll"
        );
        let first_cc11 = *roll_cc11.first().unwrap();
        let max_cc11 = roll_cc11.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            max_cc11 - first_cc11 > 0.4,
            "timpani_roll CC11 should crescendo sharply ({first_cc11} -> {max_cc11})"
        );

        // 5. Same-pitch consecutive notes on `timpani_roll` must have a clean re-articulation gap.
        let roll_notes: Vec<_> = score
            .events
            .iter()
            .filter(|e| e.track_idx == roll_idx && e.start_q >= 88.0)
            .collect();
        for pair in roll_notes.windows(2) {
            if pair[0].midi_note == pair[1].midi_note {
                assert!(
                    pair[0].end_q < pair[1].start_q,
                    "consecutive same-pitch notes must leave re-articulation gap: {:?} vs {:?}",
                    pair[0].end_q,
                    pair[1].start_q
                );
            }
        }

        // 6. Expressive Format-1 SMF export includes CC/PitchBend events; toggled off omits them.
        let with_expr =
            export_score_to_midi_with_options(&score, None, None, true).expect("export with expr");
        let no_expr =
            export_score_to_midi_with_options(&score, None, None, false).expect("export no expr");
        assert!(with_expr.control_count > 100);
        assert_eq!(no_expr.control_count, 0);
        assert!(with_expr.bytes.len() > no_expr.bytes.len());

        // 7. Core `maac::midi_export` CLI engine matches workbench SMF export byte-for-byte.
        let core_with_expr = maac::midi_export::export_plan_to_midi(
            &score.plan,
            &score.limits,
            &maac::midi_export::MidiExportOptions {
                title: score.title.clone(),
                meter_num: score.meter_num,
                meter_den: score.meter_den,
                include_expression: true,
                tracks: None,
                channel_overrides: BTreeMap::new(),
                ..Default::default()
            },
        )
        .expect("core export with expr");
        assert_eq!(core_with_expr.bytes, with_expr.bytes);
        let core_no_expr = maac::midi_export::export_plan_to_midi(
            &score.plan,
            &score.limits,
            &maac::midi_export::MidiExportOptions {
                title: score.title.clone(),
                meter_num: score.meter_num,
                meter_den: score.meter_den,
                include_expression: false,
                tracks: None,
                channel_overrides: BTreeMap::new(),
                ..Default::default()
            },
        )
        .expect("core export no expr");
        assert_eq!(core_no_expr.bytes, no_expr.bytes);
    }

    #[test]
    fn override_bundle_bpm_preserves_fractional_precision_and_matches_compiled_plan() {
        let src = create_starter_project_source("frac_bpm", 110.0);
        let bundle = SourceBundle::new("frac_bpm.maac", src);
        let score = compile_score_from_bundle(
            PathBuf::from("frac_bpm.maac"),
            PathBuf::from("."),
            bundle,
            Some(128.45),
        )
        .expect("compile fractional host BPM");

        assert!(
            (score.effective_bpm - 128.45).abs() < 1e-6,
            "expected exact 128.45 effective_bpm, got {}",
            score.effective_bpm
        );
        let plan_bpm = score
            .plan
            .tempo()
            .points
            .first()
            .and_then(|pt| pt.bpm.to_f64())
            .expect("plan tempo point");
        assert!(
            (plan_bpm - score.effective_bpm).abs() < 1e-9,
            "effective_bpm ({}) must match compiled plan BPM ({})",
            score.effective_bpm,
            plan_bpm
        );

        // Sub-milli fractional host BPM rounds to milli-BPM (`1/1000`); `effective_bpm`
        // must store the exact rounded BPM from the compiled plan, never the mismatched input.
        let src_round = create_starter_project_source("submilli_bpm", 110.0);
        let rounded_score = compile_score_from_bundle(
            PathBuf::from("submilli_bpm.maac"),
            PathBuf::from("."),
            SourceBundle::new("submilli_bpm.maac", src_round),
            Some(128.4567),
        )
        .expect("compile sub-milli host BPM");
        let rounded_plan_bpm = rounded_score
            .plan
            .tempo()
            .points
            .first()
            .and_then(|pt| pt.bpm.to_f64())
            .expect("plan tempo point");
        assert!((rounded_plan_bpm - 128.457).abs() < 1e-9);
        assert!(
            (rounded_score.effective_bpm - rounded_plan_bpm).abs() < 1e-12,
            "effective_bpm ({}) must match compiled plan BPM ({})",
            rounded_score.effective_bpm,
            rounded_plan_bpm
        );

        // When `override_bundle_bpm` cannot apply (e.g. out-of-range host BPM), the compiled
        // plan keeps authored tempo and `effective_bpm` matches the compiled plan (110.0).
        let src_fallback = create_starter_project_source("fallback_bpm", 110.0);
        let fallback_score = compile_score_from_bundle(
            PathBuf::from("fallback_bpm.maac"),
            PathBuf::from("."),
            SourceBundle::new("fallback_bpm.maac", src_fallback),
            Some(400.0),
        )
        .expect("compile with out-of-range host BPM");
        assert!(
            (fallback_score.effective_bpm - 110.0).abs() < 1e-9,
            "unapplied host BPM must keep effective_bpm at compiled plan's 110.0, got {}",
            fallback_score.effective_bpm
        );
    }

    #[test]
    fn tempo_curve_beat_to_frame_accuracy_matches_analytic_integral_and_homeward_plan() {
        // 1. Analytic check on piecewise constant + linear ramp + ritardando:
        //    [0q, 4q): constant 80 BPM -> 4 * 60 / 80 = 3.0s
        //    [4q, 12q): linear 80 -> 120 BPM (slope = +5 bpm/q) -> (60/5) * ln(120/80) = 12 * ln(1.5)
        //    [12q, 16q): linear 120 -> 60 BPM (slope = -15 bpm/q) -> (60/-15) * ln(60/120) = 4 * ln(2)
        //    [16q, ..): constant 60 BPM -> 1s per beat
        let curve = ScoreTempoCurve::from_points(
            &[
                (0.0, 80.0, Interpolation::Step),
                (4.0, 80.0, Interpolation::Linear),
                (12.0, 120.0, Interpolation::Linear),
                (16.0, 60.0, Interpolation::Step),
            ],
            0.0,
            48_000.0,
        );
        let t4 = 3.0;
        let t12 = t4 + 12.0 * (1.5_f64).ln();
        let t16 = t12 + 4.0 * (2.0_f64).ln();
        let t20 = t16 + 4.0;

        assert!((curve.seconds_at_beat(0.0)).abs() < 1e-12);
        assert!((curve.seconds_at_beat(4.0) - t4).abs() < 1e-12);
        assert!((curve.seconds_at_beat(12.0) - t12).abs() < 1e-12);
        assert!((curve.seconds_at_beat(16.0) - t16).abs() < 1e-12);
        assert!((curve.seconds_at_beat(20.0) - t20).abs() < 1e-12);

        // Mid-ramp exact check at q = 8 (bpm = 100): t4 + 12 * ln(100/80)
        let t8 = t4 + 12.0 * (1.25_f64).ln();
        assert!((curve.seconds_at_beat(8.0) - t8).abs() < 1e-12);
        assert!((curve.frame_at_beat(8.0) - t8 * 48_000.0).abs() < 1e-6);

        // Exact inverse roundtrip across all segments.
        for &q in &[0.0, 1.5, 4.0, 6.25, 8.0, 11.75, 12.0, 14.3, 16.0, 22.5] {
            let s = curve.seconds_at_beat(q);
            let q_back = curve.beat_at_seconds(s);
            assert!(
                (q_back - q).abs() < 1e-9,
                "roundtrip mismatch at q={q}: s={s}, q_back={q_back}"
            );
        }

        // 2. Verify against real compiled `homeward.maac` (76 -> 84 -> 72 BPM ramps):
        //    every note's `tempo_curve.frame_at_beat(start_q)` must match the compiler's `on_frame`.
        let homeward_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/homeward/homeward.maac");
        let score = load_and_compile_score(&homeward_path, None).expect("compile homeward");
        let plan_curve = score.tempo_curve();
        assert!(!score.events.is_empty());
        for ev in &score.events {
            let computed = plan_curve.frame_at_beat(ev.start_q);
            let err = (computed - ev.on_frame as f64).abs();
            assert!(
                err <= 1.5,
                "tempo ramp frame mismatch at beat {}: computed={computed}, plan on_frame={} (err={err})",
                ev.start_q,
                ev.on_frame
            );
        }
    }

    #[test]
    fn export_score_to_midi_excludes_off_channel_tracks() {
        let src = create_starter_project_source("channel_off_test", 120.0);
        let bundle = SourceBundle::new("channel_off_test.maac", src);
        let score = compile_score_from_bundle(
            PathBuf::from("channel_off_test.maac"),
            PathBuf::from("."),
            bundle,
            None,
        )
        .expect("compile starter");
        assert_eq!(score.tracks.len(), 2);

        // Set `drums` to OFF (`None`), override `piano` to Ch 4 (`Some(3)`).
        let mut overrides: BTreeMap<String, Option<u8>> = BTreeMap::new();
        overrides.insert("drums".into(), None);
        overrides.insert("piano".into(), Some(3));

        let exported = export_score_to_midi_full(&score, None, Some(&overrides), true, None, &[])
            .expect("export with drums OFF");
        assert_eq!(exported.track_count, 1);
        assert_eq!(exported.hit_count, 0);
        assert_eq!(exported.note_count, 8);
        let parsed = crate::midi::parse_smf(&exported.bytes).expect("parse exported smf");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].channel, 3);

        // Explicitly exporting a track set to OFF fails cleanly instead of falling back.
        let err =
            export_score_to_midi_full(&score, Some("drums"), Some(&overrides), true, None, &[])
                .unwrap_err();
        assert!(err.contains("no MIDI notes"));
    }

    #[test]
    fn authored_bundle_differs_detects_imported_module_edits_with_unchanged_entry() {
        let src = create_starter_project_source("multi_diff_test", 120.0);
        let mut b1 = SourceBundle::new("main.maac", src.clone());
        b1.sources
            .insert("parts/harmony.maac".into(), "maac 1;\n// v1\n".into());
        let mut b2 = SourceBundle::new("main.maac", src);
        b2.sources
            .insert("parts/harmony.maac".into(), "maac 1;\n// v2\n".into());

        let s1 = compile_score_from_bundle(
            PathBuf::from("/tmp/proj/main.maac"),
            PathBuf::from("/tmp/proj"),
            b1,
            None,
        )
        .expect("compile s1");
        let s2 = compile_score_from_bundle(
            PathBuf::from("/tmp/proj/main.maac"),
            PathBuf::from("/tmp/proj"),
            b2,
            None,
        )
        .expect("compile s2");

        // Entry source is identical, yet full bundle diff MUST detect the imported file edit!
        assert_eq!(s1.authored_source(), s2.authored_source());
        assert!(s1.authored_bundle_differs_from(&s2));
        assert!(!s1.authored_bundle_differs_from(&s1));
        let watched = s1.watched_local_paths();
        assert!(watched.contains(&PathBuf::from("/tmp/proj/main.maac")));
        assert!(watched.contains(&PathBuf::from("/tmp/proj/parts/harmony.maac")));
        assert!(watched.contains(&PathBuf::from("/tmp/proj/main.maac-artic.json")));
    }

    #[test]
    fn repeated_capture_replaces_melody_2_cleanly_when_authored_melody_exists() {
        let authored = create_starter_project_source("existing_melody", 120.0)
            .replace("node piano", "node melody")
            .replace("&piano:out", "&melody:out")
            .replace("&piano:events", "&melody:events");
        let take1_notes = vec![CapturedMidiNote {
            start_q: 0.0,
            dur_q: 1.0,
            midi: 60, // C4
            velocity: 0.8,
        }];
        let take2_notes = vec![
            CapturedMidiNote {
                start_q: 0.0,
                dur_q: 1.0,
                midi: 67, // G4
                velocity: 0.85,
            },
            CapturedMidiNote {
                start_q: 1.0,
                dur_q: 1.0,
                midi: 72, // C5
                velocity: 0.9,
            },
        ];

        // Take 1: project already has authored `node melody`, so capture creates `melody_2`/`melody_2_part`.
        let b0 = SourceBundle::new("existing_melody.maac", authored);
        let (src1, node1, pat1, count1) =
            insert_captured_melody_into_source(&b0, &take1_notes, 4, 4, 4, &PlanLimits::song())
                .expect("take 1");
        assert_eq!(node1, "melody_2");
        assert_eq!(pat1, "melody_2_part");
        assert_eq!(count1, 1);

        // Take 2: must replace `melody_2_part` in place instead of spawning `melody_3`!
        let b1 = SourceBundle::new("existing_melody.maac", src1);
        let (src2, node2, pat2, count2) =
            insert_captured_melody_into_source(&b1, &take2_notes, 4, 4, 4, &PlanLimits::song())
                .expect("take 2");
        assert_eq!(node2, "melody_2");
        assert_eq!(pat2, "melody_2_part");
        assert_eq!(count2, 2);
        assert!(
            !src2.contains("melody_3"),
            "repeated capture must not spawn melody_3:\n{src2}"
        );
        assert!(src2.contains("pitch = G4;") && src2.contains("pitch = C5;"));

        // Verify Take 2 result compiles cleanly with authored `melody` + replaced `melody_2`.
        let compiled = compile_score_from_bundle(
            PathBuf::from("existing_melody.maac"),
            PathBuf::from("."),
            SourceBundle::new("existing_melody.maac", src2),
            None,
        )
        .expect("compile after take 2");
        let track_names: Vec<&str> = compiled.tracks.iter().map(|t| t.name.as_str()).collect();
        assert!(track_names.contains(&"melody"));
        assert!(track_names.contains(&"melody_2"));
        assert!(!track_names.contains(&"melody_3"));
        let m2 = compiled
            .tracks
            .iter()
            .find(|t| t.name == "melody_2")
            .unwrap();
        assert_eq!(m2.note_count, 2);
    }

    #[test]
    fn single_parse_compile_and_single_pass_export_match_reference_equivalently() {
        // Fast span-splice BPM override must compile identically to Protocol-2 override
        // including fractional BPMs like 128.5 BPM.
        let starter_src = create_starter_project_source("bpm_equiv", 110.0);
        let starter_bundle = SourceBundle::new("bpm_equiv.maac", starter_src);
        let fast_score = compile_score_from_bundle(
            PathBuf::from("bpm_equiv.maac"),
            PathBuf::from("."),
            starter_bundle.clone(),
            Some(128.5),
        )
        .expect("compile starter with fast override");
        let p2_bundle = override_bundle_bpm_protocol2(&starter_bundle, 128.5).expect("p2 override");
        let p2_plan = compile_bundle_artifact_with_limits(&p2_bundle, &fast_score.limits)
            .expect("compile p2 bundle");
        assert_eq!(fast_score.total_frames, p2_plan.output().total_frames);
        assert_eq!(fast_score.sample_rate_hz, p2_plan.output().sample_rate_hz);
        assert!((fast_score.effective_bpm - 128.5).abs() < 0.01);
        assert!((fast_score.authored_bpm - 110.0).abs() < 0.01);

        let homeward_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/homeward/homeward.maac");
        let score = load_and_compile_score(&homeward_path, Some(92.5)).expect("compile homeward");
        assert!((score.effective_bpm - 92.5).abs() < 0.01);
        assert!(
            score
                .tempo_points
                .iter()
                .all(|&(_, b)| (b - 92.5).abs() < 0.05),
            "expected span-spliced host BPM override on homeward, got {:?}",
            score.tempo_points
        );

        // Score without any `label` or `articulation` annotations skips SourceLabelIndex re-parse cleanly.
        let plain_src = create_starter_project_source("plain_song", 118.0).replace(
            "region loop_a { span = [0q, 16q]; label = \"Main Loop\"; }\n",
            "",
        );
        let plain_score = compile_score_from_bundle(
            PathBuf::from("plain_song.maac"),
            PathBuf::from("."),
            SourceBundle::new("plain_song.maac", plain_src),
            None,
        )
        .expect("compile plain score");
        assert!(plain_score.source_labels.is_empty());
        assert!((plain_score.authored_bpm - 118.0).abs() < 0.01);
        assert_eq!((plain_score.meter_num, plain_score.meter_den), (4, 4));

        // Single-pass track grouping with articulation bindings + expression:
        // skipping `interchange_losses` must yield byte-for-byte identical SMF bytes.
        let mut bindings = BTreeMap::new();
        bindings.insert(
            "violins".to_owned(),
            TrackArticulationBinding::auto("bbcso_strings"),
        );
        bindings.insert(
            "horns".to_owned(),
            TrackArticulationBinding::auto("uacc_winds"),
        );

        let full_with_loss =
            export_score_to_midi_full(&score, None, None, true, Some(&bindings), &[])
                .expect("full export with loss report");
        let full_fast = export_score_to_midi_full_with_options(
            &score,
            None,
            None,
            true,
            Some(&bindings),
            &[],
            false,
        )
        .expect("fast export without loss report");
        assert_eq!(full_fast.interchange_losses, 0);
        assert_eq!(full_fast.bytes, full_with_loss.bytes);
        assert_eq!(full_fast.track_count, full_with_loss.track_count);
        assert_eq!(full_fast.note_count, full_with_loss.note_count);
        assert_eq!(full_fast.control_count, full_with_loss.control_count);

        // Single-track filter returns only the requested track with its notes & controls.
        let violins_only = export_score_to_midi_full_with_options(
            &score,
            Some("violins"),
            None,
            true,
            Some(&bindings),
            &[],
            false,
        )
        .expect("single-track export");
        assert_eq!(violins_only.track_count, 1);
        assert!(violins_only.note_count > 0);
        assert!(violins_only.control_count > 0);
        assert!(export_score_to_midi_full_with_options(
            &score,
            Some("nonexistent_track"),
            None,
            true,
            None,
            &[],
            false,
        )
        .is_err());
    }
}
