//! Loading, compiling, and extracting timeline data from a `.maac` project.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use maac::analyze::meter_of;
use maac::bundle::SourceBundle;
use maac::bundle_fs::load_bundle;
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::dsp::RenderSpan;
use maac::export::{
    render_wav_to_path_artifact_range_with_limits, render_wav_to_path_artifact_with_limits,
    FrameRange, WavFormat,
};
use maac::music::MeterMap;
use maac::plan::{EventKind, PlanLimits, Region};
use maac::{parse_rational, PlanArtifact};
use num_traits::ToPrimitive;

use crate::audio_clips::{extract_audio_clips_with_tree, AudioClipVisual};
use crate::automation::{extract_automations_with_tree, AutomationLane};
use crate::editor::{extract_placements_by_node_from_tree, PlacementInfo};
use crate::harmony::{extract_harmony_summary_with_tree, HarmonySummary};
use crate::mixer::{extract_mixer_nodes_with_tree, MixerNodeInfo};
use crate::routing::{extract_routing_summary_from_tree, RoutingSummary};
use crate::takes::{extract_takes_summary_from_tree, TakesSummary};

#[derive(Clone, Debug)]
pub struct RegionSpan {
    pub id: String,
    pub label: Option<String>,
    pub start_frame: u64,
    pub end_frame: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct BarTick {
    pub bar: i64,
    pub frame: u64,
    pub beats: u32,
    pub score_q: f64,
}

#[derive(Clone, Debug)]
pub struct RollNote {
    pub address: String,
    pub source_path: Vec<String>,
    pub shared_occurrences: usize,
    pub track_idx: usize,
    pub on_frame: u64,
    pub off_frame: u64,
    pub midi_pitch: f32,
    pub velocity: f32,
    pub join_from: Option<String>,
    pub join_slur: bool,
    pub join_slide_s: Option<f32>,
    pub has_pitch_expr: bool,
    pub has_gain_expr: bool,
}

#[derive(Clone, Debug)]
pub struct RollHit {
    pub address: String,
    pub source_path: Vec<String>,
    pub shared_occurrences: usize,
    pub key: String,
    pub track_idx: usize,
    pub on_frame: u64,
    pub velocity: f32,
}

#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub name: String,
    pub note_count: usize,
    pub hit_count: usize,
}

#[derive(Clone, Debug)]
pub struct ProjectData {
    pub entry_path: PathBuf,
    pub project_root: PathBuf,
    pub title: String,
    pub bundle: Arc<SourceBundle>,
    pub plan: PlanArtifact,
    pub plan_json: Option<Arc<serde_json::Value>>,
    pub limits: PlanLimits,
    pub meter: Option<MeterMap>,
    pub total_frames: u64,
    pub sample_rate_hz: u32,
    pub channels: usize,
    pub tempo_bpm: f32,
    pub regions: Vec<RegionSpan>,
    pub bars: Vec<BarTick>,
    pub notes: Vec<RollNote>,
    pub hits: Vec<RollHit>,
    pub tracks: Vec<TrackInfo>,
    pub track_hit_keys: BTreeMap<usize, Vec<String>>,
    pub track_placements: BTreeMap<String, Vec<PlacementInfo>>,
    pub mixer_nodes: Vec<MixerNodeInfo>,
    pub automations: Vec<AutomationLane>,
    pub audio_clips: Vec<AudioClipVisual>,
    pub routing: RoutingSummary,
    pub takes: TakesSummary,
    pub harmony: HarmonySummary,
    pub min_pitch: f32,
    pub max_pitch: f32,
    pub compile_ms: u64,
}

impl ProjectData {
    /// Snap `frame` to the nearest bar boundary (or return `frame` if no bars).
    pub fn snap_frame_to_bar(&self, frame: u64) -> u64 {
        if self.bars.is_empty() {
            return frame;
        }
        let idx = self.bars.partition_point(|b| b.frame < frame);
        let prev = idx.checked_sub(1).and_then(|i| self.bars.get(i));
        let next = self.bars.get(idx);
        match (prev, next) {
            (Some(a), Some(b)) => {
                if frame.abs_diff(a.frame) <= frame.abs_diff(b.frame) {
                    a.frame
                } else {
                    b.frame
                }
            }
            (Some(a), None) => {
                // Also consider the song's end as a snap point after the last bar.
                if frame.abs_diff(a.frame) <= frame.abs_diff(self.total_frames) {
                    a.frame
                } else {
                    self.total_frames
                }
            }
            (None, Some(b)) => b.frame,
            (None, None) => frame,
        }
    }

    /// Return the bar boundary strictly after `frame`, or `total_frames`.
    pub fn next_bar_after(&self, frame: u64) -> u64 {
        let idx = self.bars.partition_point(|b| b.frame <= frame);
        self.bars
            .get(idx)
            .map_or(self.total_frames, |b| b.frame)
            .max(frame + 1)
            .min(self.total_frames)
    }

    /// Format a frame as `Bar N.B` using the precomputed bar grid.
    pub fn format_bar_position(&self, frame: u64) -> String {
        if self.bars.is_empty() {
            return String::new();
        }
        let idx = self.bars.partition_point(|b| b.frame <= frame);
        let cur_idx = idx.saturating_sub(1);
        let cur = self.bars[cur_idx];
        let next_frame = self
            .bars
            .get(cur_idx + 1)
            .map_or(self.total_frames, |b| b.frame);
        let span = next_frame.saturating_sub(cur.frame).max(1);
        let frac = (frame.saturating_sub(cur.frame) as f64 / span as f64).clamp(0.0, 0.9999);
        let beat = (frac * cur.beats.max(1) as f64).floor() as u32 + 1;
        format!("Bar {}.{}", cur.bar, beat)
    }

    /// Beats per bar at `frame` (defaulting to 4 when no meter is declared).
    pub fn beats_per_bar_at(&self, frame: u64) -> u32 {
        if self.bars.is_empty() {
            return 4;
        }
        let idx = self.bars.partition_point(|b| b.frame <= frame);
        self.bars[idx.saturating_sub(1)].beats.max(1)
    }

    /// Build sorted metronome beat positions (`accent = true` on bar downbeats)
    /// from the tempo-aware bar grid.
    pub fn build_metronome_beats(&self) -> Vec<crate::audio::MetronomeBeat> {
        let mut beats = Vec::new();
        for (idx, bar) in self.bars.iter().enumerate() {
            let next_frame = self
                .bars
                .get(idx + 1)
                .map_or(self.total_frames, |b| b.frame);
            let span = next_frame.saturating_sub(bar.frame);
            let count = bar.beats.max(1);
            for b in 0..count {
                let frame = if b == 0 {
                    bar.frame
                } else {
                    bar.frame + ((span as f64) * (b as f64 / count as f64)).round() as u64
                };
                if frame < self.total_frames {
                    beats.push(crate::audio::MetronomeBeat {
                        frame,
                        accent: b == 0,
                    });
                }
            }
        }
        beats.sort_by_key(|b| b.frame);
        beats.dedup_by_key(|b| b.frame);
        beats
    }

    /// Convert an audio frame back into an approximate score quarter position
    /// using the precomputed tempo-aware bar grid.
    pub fn frame_to_score_q(&self, frame: u64) -> f64 {
        if self.bars.is_empty() {
            return (frame as f64 / self.sample_rate_hz.max(1) as f64) * 2.0;
        }
        let idx = self.bars.partition_point(|b| b.frame <= frame);
        let cur_idx = idx.saturating_sub(1);
        let cur = self.bars[cur_idx];
        if let Some(next) = self.bars.get(cur_idx + 1) {
            let df = next.frame.saturating_sub(cur.frame).max(1) as f64;
            let dq = (next.score_q - cur.score_q).max(0.0);
            let frac = (frame.saturating_sub(cur.frame) as f64 / df).clamp(0.0, 1.0);
            cur.score_q + frac * dq
        } else {
            let prev_df = if cur_idx > 0 {
                cur.frame
                    .saturating_sub(self.bars[cur_idx - 1].frame)
                    .max(1) as f64
            } else {
                self.sample_rate_hz.max(1) as f64 * 2.0
            };
            let prev_dq = if cur_idx > 0 {
                (cur.score_q - self.bars[cur_idx - 1].score_q).max(1.0)
            } else {
                cur.beats.max(1) as f64
            };
            cur.score_q + (frame.saturating_sub(cur.frame) as f64 / prev_df) * prev_dq
        }
    }

    /// Build a validated `PlanArtifact` with events and audio clip nodes for
    /// `muted_nodes` silenced so solo/mute plays through the exact synth,
    /// effect, and master chain without leaking muted audio clips.
    ///
    /// When the project contains audio clips, re-hydrates inline clip
    /// `audio_assets` from `self.plan` on demand since `self.plan_json`
    /// intentionally strips clip-only PCM arrays during interactive editing.
    pub fn plan_with_muted(&self, muted_nodes: &HashSet<String>) -> Result<PlanArtifact, String> {
        if muted_nodes.is_empty() {
            return Ok(self.plan.clone());
        }
        let mut cloned = if self.plan.audio_clip_count() > 0 {
            let raw = self
                .plan
                .to_json_with_limits(&self.limits)
                .map_err(|e| format!("{}: {}", e.code, e.message))?;
            serde_json::from_slice(&raw)
                .map_err(|e| format!("failed to parse full plan for solo/mute: {e}"))?
        } else {
            let Some(base) = self.plan_json.as_ref() else {
                return Err("plan JSON cache is unavailable".into());
            };
            (**base).clone()
        };
        if let Some(events) = cloned.get_mut("events").and_then(|v| v.as_array_mut()) {
            events.retain(|ev| {
                let target_node = ev
                    .pointer("/target/node")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                !muted_nodes.contains(target_node)
            });
        }

        // Map authored `track <id> { target = &<node>:...; }` declarations so
        // audio clips attached to a muted track's target node are also silenced.
        let mut track_targets: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        if let Some(entry_src) = self.bundle.sources.get(&self.bundle.entry) {
            if let Ok(doc) = maac::editing::SourceDocument::parse(entry_src) {
                if let Some(objects) = doc
                    .authored()
                    .tree()
                    .get("objects")
                    .and_then(|v| v.as_object())
                {
                    for (obj_id, obj_val) in objects {
                        if obj_val.get("kind").and_then(|k| k.as_str()) == Some("track") {
                            if let Some(target_node) = obj_val
                                .pointer("/fields/target/path/0")
                                .and_then(|v| v.as_str())
                            {
                                track_targets.insert(obj_id.clone(), target_node.to_owned());
                            }
                        }
                    }
                }
            }
        }

        // Also associate `frozen_<node>` clips with `<node>` when a frozen clip
        // predates explicit `track = &...` metadata.
        let frozen_prefixes: Vec<String> = muted_nodes
            .iter()
            .map(|name| {
                let mut clean: String = name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' {
                            c.to_ascii_lowercase()
                        } else {
                            '_'
                        }
                    })
                    .collect();
                if clean.is_empty() || clean.as_bytes()[0].is_ascii_digit() {
                    clean.insert(0, 'n');
                }
                format!("frozen_{clean}")
            })
            .collect();
        let matches_frozen = |id: &str| -> bool {
            frozen_prefixes.iter().any(|prefix| {
                id == prefix
                    || id
                        .strip_prefix(prefix.as_str())
                        .and_then(|rest| rest.strip_prefix('_'))
                        .is_some_and(|suf| {
                            suf == "frozen"
                                || (!suf.is_empty() && suf.chars().all(|c| c.is_ascii_digit()))
                        })
            })
        };
        let is_clip_muted = |node_id: &str, clip: &serde_json::Value| -> bool {
            if muted_nodes.contains(node_id) || matches_frozen(node_id) {
                return true;
            }
            if clip
                .pointer("/source/object")
                .and_then(|v| v.as_str())
                .is_some_and(|s| muted_nodes.contains(s) || matches_frozen(s))
            {
                return true;
            }
            if let Some(track_id) = clip.get("track").and_then(|v| v.as_str()) {
                if muted_nodes.contains(track_id)
                    || track_targets
                        .get(track_id)
                        .is_some_and(|target| muted_nodes.contains(target))
                {
                    return true;
                }
            }
            false
        };

        if let Some(nodes) = cloned.get_mut("nodes").and_then(|v| v.as_array_mut()) {
            for node in nodes {
                let node_id = node
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let Some(proc_obj) = node.get_mut("processor").and_then(|v| v.as_object_mut())
                else {
                    continue;
                };
                match proc_obj.get("kind").and_then(|v| v.as_str()) {
                    Some("audio" | "warp_rate") => {
                        if let Some(clip) = proc_obj.get_mut("clip") {
                            if is_clip_muted(&node_id, clip) {
                                if let Some(clip_obj) = clip.as_object_mut() {
                                    clip_obj.insert(
                                        "gain".into(),
                                        serde_json::Value::String("0/1".into()),
                                    );
                                }
                            }
                        }
                    }
                    Some("clips") => {
                        if let Some(entries) =
                            proc_obj.get_mut("clips").and_then(|v| v.as_array_mut())
                        {
                            for entry in entries {
                                if let Some(clip) = entry.get_mut("clip") {
                                    if is_clip_muted(&node_id, clip) {
                                        if let Some(clip_obj) = clip.as_object_mut() {
                                            clip_obj.insert(
                                                "gain".into(),
                                                serde_json::Value::String("0/1".into()),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        let bytes = serde_json::to_vec(&cloned)
            .map_err(|e| format!("failed to encode solo/mute plan: {e}"))?;
        PlanArtifact::from_json_with_limits(&bytes, &self.limits)
            .map_err(|e| format!("{}: {}", e.code, e.message))
    }
}

/// Result of a compile-checked Protocol 2 edit: the updated source bundle plus
/// the `PlanArtifact` produced during compile validation so Studio does not
/// compile the same bundle a second time.
#[derive(Clone)]
pub struct EditedBundle {
    pub bundle: SourceBundle,
    pub compiled_plan: Option<PlanArtifact>,
}

/// Construct a compile-checked `BundleEditContext`, seeding its cache with
/// `base_plan` when available so `SourceDocument::apply` does not recompile
/// the unchanged base document.
pub fn build_edit_context(
    bundle: &SourceBundle,
    doc: &maac::editing::SourceDocument,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<maac::editing::BundleEditContext, String> {
    let mut ctx = maac::editing::BundleEditContext::new(bundle)
        .map_err(|err| format!("{}: {}", err.code, err.message))?
        .checking_compile(*limits);
    if let Some(plan) = base_plan {
        ctx = ctx
            .with_compiled_base(doc.authored(), plan.clone())
            .map_err(|err| format!("{}: {}", err.code, err.message))?;
    }
    Ok(ctx)
}

pub fn load_and_compile(entry_path: &Path) -> Result<ProjectData, String> {
    let canonical_entry = std::fs::canonicalize(entry_path)
        .map_err(|err| format!("cannot open {}: {err}", entry_path.display()))?;
    let mut project_root = canonical_entry
        .parent()
        .ok_or_else(|| format!("no parent directory for {}", canonical_entry.display()))?
        .to_path_buf();

    let bundle = match load_bundle(&canonical_entry, &project_root) {
        Ok(b) => b,
        Err(first_diags) => {
            // Examples like `examples/audio-clips.maac` reference repo-root-relative
            // paths (`examples/sounds/...`); retry once with the parent directory.
            if let Some(parent_root) = project_root.parent().map(Path::to_path_buf) {
                if let Ok(b) = load_bundle(&canonical_entry, &parent_root) {
                    project_root = parent_root;
                    b
                } else {
                    return Err(first_diags
                        .iter()
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join("\n"));
                }
            } else {
                return Err(first_diags
                    .iter()
                    .map(|d| d.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"));
            }
        }
    };

    load_from_bundle(canonical_entry, project_root, bundle)
}

pub fn load_from_bundle(
    canonical_entry: PathBuf,
    project_root: PathBuf,
    bundle: SourceBundle,
) -> Result<ProjectData, String> {
    load_from_bundle_with_plan(canonical_entry, project_root, bundle, None)
}

pub fn load_from_edited(
    canonical_entry: PathBuf,
    project_root: PathBuf,
    edited: EditedBundle,
) -> Result<ProjectData, String> {
    load_from_bundle_with_plan(
        canonical_entry,
        project_root,
        edited.bundle,
        edited.compiled_plan,
    )
}

pub fn load_from_bundle_with_plan(
    canonical_entry: PathBuf,
    project_root: PathBuf,
    bundle: SourceBundle,
    precompiled: Option<PlanArtifact>,
) -> Result<ProjectData, String> {
    let started = Instant::now();

    // Parse the entry `.maac` document ONCE and share the authored tree across
    // meter extraction and all 7 Studio extractors.
    let parsed_entry = bundle
        .sources
        .get(&bundle.entry)
        .and_then(|src| maac::parse(src).ok());
    let meter = parsed_entry.as_ref().and_then(meter_of);
    let authored_doc = parsed_entry
        .as_ref()
        .and_then(|doc| maac::editing::AuthoredDocument::from_document(doc).ok());
    let authored_tree = authored_doc.as_ref().map(|doc| doc.tree());

    let limits = PlanLimits::song();
    let plan = match precompiled {
        Some(plan) => plan,
        None => compile_bundle_artifact_with_limits(&bundle, &limits).map_err(|diags| {
            diags
                .iter()
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })?,
    };

    let output = plan.output();
    let total_frames = output.total_frames;
    let sample_rate_hz = output.sample_rate_hz;
    let channels = usize::from(output.channels);

    let events = plan
        .query_events_score_window_with_limits(&output.score_start_q, &output.score_end_q, &limits)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut track_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut tracks: Vec<TrackInfo> = Vec::new();
    let mut notes: Vec<RollNote> = Vec::new();
    let mut hits: Vec<RollHit> = Vec::new();
    let mut source_counts: BTreeMap<Vec<String>, usize> = BTreeMap::new();
    let mut min_pitch = f32::INFINITY;
    let mut max_pitch = f32::NEG_INFINITY;

    for ev in events {
        let name = ev.target.node.clone();
        let track_idx = match track_map.get(&name) {
            Some(&idx) => idx,
            None => {
                let idx = tracks.len();
                track_map.insert(name.clone(), idx);
                tracks.push(TrackInfo {
                    name,
                    note_count: 0,
                    hit_count: 0,
                });
                idx
            }
        };
        match ev.kind {
            EventKind::Note {
                pitch_hz,
                velocity,
                pitch_expression,
                gain_expression,
                ..
            } => {
                let midi = if pitch_hz > 0.0 {
                    (69.0 + 12.0 * (pitch_hz / 440.0).log2()) as f32
                } else {
                    60.0
                };
                min_pitch = min_pitch.min(midi);
                max_pitch = max_pitch.max(midi);
                let off_frame = ev
                    .off_frame
                    .unwrap_or_else(|| ev.on_frame.saturating_add(sample_rate_hz as u64 / 8))
                    .min(total_frames);
                let vel = velocity.to_f32().unwrap_or(0.7).clamp(0.05, 1.0);
                tracks[track_idx].note_count += 1;
                if !ev.source.path.is_empty() {
                    *source_counts.entry(ev.source.path.clone()).or_insert(0) += 1;
                }
                notes.push(RollNote {
                    address: ev.address,
                    source_path: ev.source.path,
                    shared_occurrences: 1,
                    track_idx,
                    on_frame: ev.on_frame,
                    off_frame: off_frame.max(ev.on_frame + 1),
                    midi_pitch: midi,
                    velocity: vel,
                    join_from: None,
                    join_slur: false,
                    join_slide_s: None,
                    has_pitch_expr: pitch_expression.is_some(),
                    has_gain_expr: gain_expression.is_some(),
                });
            }
            EventKind::Hit { key, velocity } => {
                let vel = velocity.to_f32().unwrap_or(0.7).clamp(0.05, 1.0);
                tracks[track_idx].hit_count += 1;
                if !ev.source.path.is_empty() {
                    *source_counts.entry(ev.source.path.clone()).or_insert(0) += 1;
                }
                hits.push(RollHit {
                    address: ev.address,
                    source_path: ev.source.path,
                    shared_occurrences: 1,
                    key,
                    track_idx,
                    on_frame: ev.on_frame,
                    velocity: vel,
                });
            }
            EventKind::Message { .. } => {}
        }
    }

    for note in &mut notes {
        if let Some(&count) = source_counts.get(&note.source_path) {
            note.shared_occurrences = count;
        }
    }
    let mut track_hit_keys_sets: BTreeMap<usize, std::collections::BTreeSet<String>> =
        BTreeMap::new();
    for hit in &mut hits {
        if let Some(&count) = source_counts.get(&hit.source_path) {
            hit.shared_occurrences = count;
        }
        track_hit_keys_sets
            .entry(hit.track_idx)
            .or_default()
            .insert(hit.key.clone());
    }
    let track_hit_keys: BTreeMap<usize, Vec<String>> = track_hit_keys_sets
        .into_iter()
        .map(|(idx, set)| (idx, set.into_iter().collect()))
        .collect();

    if !min_pitch.is_finite() || !max_pitch.is_finite() {
        min_pitch = 48.0;
        max_pitch = 72.0;
    } else if (max_pitch - min_pitch) < 12.0 {
        let mid = 0.5 * (min_pitch + max_pitch);
        min_pitch = mid - 6.0;
        max_pitch = mid + 6.0;
    }

    let joins = plan.note_joins();
    if !joins.is_empty() {
        for note in &mut notes {
            if let Some(join) = joins.get(&note.address) {
                note.join_from = Some(join.from.clone());
                note.join_slur = join.slur;
                note.join_slide_s = join
                    .slide_seconds
                    .as_ref()
                    .and_then(|r| r.to_f32())
                    .filter(|s| *s > 0.0);
            }
        }
    }

    let checked_tempo = plan.tempo().checked().ok();
    let tempo_bpm = plan
        .tempo()
        .points
        .first()
        .and_then(|pt| pt.bpm.to_f32())
        .filter(|b| b.is_finite() && *b > 1.0)
        .unwrap_or(120.0);

    let plan_json = plan
        .to_json_with_limits(&limits)
        .ok()
        .and_then(|bytes| parse_plan_json_lightweight(&bytes))
        .map(Arc::new);

    let (regions, bars) = extract_timeline_grid(
        plan_json.as_deref(),
        &plan,
        checked_tempo.as_ref(),
        meter.as_ref(),
        sample_rate_hz,
        total_frames,
    );
    let (mixer_nodes, automations) = match plan_json.as_deref() {
        Some(json) => {
            let mixer_nodes =
                extract_mixer_nodes_with_tree(authored_tree, json, &tracks, sample_rate_hz);
            let automations = extract_automations_with_tree(
                authored_tree,
                json,
                checked_tempo.as_ref(),
                Some(&output.score_start_q),
                &tracks,
                &mixer_nodes,
                sample_rate_hz,
                total_frames,
            );
            (mixer_nodes, automations)
        }
        None => (Vec::new(), Vec::new()),
    };

    let title = canonical_entry
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".into());

    let (track_placements, audio_clips, routing, takes, harmony) = match authored_tree {
        Some(tree) => (
            extract_placements_by_node_from_tree(tree),
            extract_audio_clips_with_tree(
                &bundle,
                tree,
                plan_json.as_deref(),
                sample_rate_hz,
                total_frames,
            ),
            extract_routing_summary_from_tree(tree),
            extract_takes_summary_from_tree(tree),
            extract_harmony_summary_with_tree(
                tree,
                None,
                checked_tempo.as_ref(),
                Some(&output.score_start_q),
                sample_rate_hz,
                total_frames,
            ),
        ),
        None => (
            BTreeMap::new(),
            Vec::new(),
            RoutingSummary::default(),
            TakesSummary::default(),
            HarmonySummary::default(),
        ),
    };

    Ok(ProjectData {
        entry_path: canonical_entry,
        project_root,
        title,
        bundle: Arc::new(bundle),
        plan,
        plan_json,
        limits,
        meter,
        total_frames,
        sample_rate_hz,
        channels,
        tempo_bpm,
        regions,
        bars,
        notes,
        hits,
        tracks,
        track_hit_keys,
        track_placements,
        mixer_nodes,
        automations,
        audio_clips,
        routing,
        takes,
        harmony,
        min_pitch: (min_pitch - 2.0).max(0.0),
        max_pitch: (max_pitch + 2.0).min(127.0),
        compile_ms: started.elapsed().as_millis() as u64,
    })
}

/// Stream-parse a serialized `PlanArtifact` JSON object while skipping
/// `source_mappings` (unused in Studio) and multi-MB audio-clip `audio_assets`
/// byte arrays. Assets genuinely referenced by `kit` nodes or `instruments`
/// sample zones are selectively hydrated in a second pass over `bytes` so
/// sample-instrument preview remains intact without materializing audio-clip PCM.
fn parse_plan_json_lightweight(bytes: &[u8]) -> Option<serde_json::Value> {
    struct MetadataMapVisitor;
    impl<'de> serde::de::Visitor<'de> for MetadataMapVisitor {
        type Value = (serde_json::Map<String, serde_json::Value>, bool);

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a MaaC plan JSON object")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut out = serde_json::Map::new();
            let mut had_audio_assets = false;
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "audio_assets" => {
                        let _: serde::de::IgnoredAny = map.next_value()?;
                        had_audio_assets = true;
                    }
                    "source_mappings" => {
                        let _: serde::de::IgnoredAny = map.next_value()?;
                    }
                    _ => {
                        let val: serde_json::Value = map.next_value()?;
                        out.insert(key, val);
                    }
                }
            }
            Ok((out, had_audio_assets))
        }
    }

    struct MetadataSeed;
    impl<'de> serde::de::DeserializeSeed<'de> for MetadataSeed {
        type Value = (serde_json::Map<String, serde_json::Value>, bool);
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_map(MetadataMapVisitor)
        }
    }

    let mut de = serde_json::Deserializer::from_slice(bytes);
    let (mut map, had_audio_assets) =
        serde::de::DeserializeSeed::deserialize(MetadataSeed, &mut de).ok()?;

    if had_audio_assets {
        let needed = collect_instrument_asset_ids(&map);
        let assets = if needed.is_empty() {
            Vec::new()
        } else {
            extract_selected_audio_assets(bytes, &needed)
        };
        map.insert("audio_assets".into(), serde_json::Value::Array(assets));
    }

    Some(serde_json::Value::Object(map))
}

/// Collect `audio_assets` IDs referenced by `kit` nodes or `instruments.samples`
/// (excluding audio-clip / warp-clip nodes whose multi-MB PCM is never needed
/// inside the lightweight plan JSON cache).
fn collect_instrument_asset_ids(
    map: &serde_json::Map<String, serde_json::Value>,
) -> HashSet<String> {
    let mut ids = HashSet::new();
    if let Some(nodes) = map.get("nodes").and_then(|v| v.as_array()) {
        for node in nodes {
            if node.pointer("/processor/kind").and_then(|v| v.as_str()) == Some("kit") {
                if let Some(samples) = node
                    .pointer("/processor/samples")
                    .and_then(|v| v.as_array())
                {
                    for s in samples {
                        if let Some(id) = s.get("asset").and_then(|v| v.as_str()) {
                            ids.insert(id.to_owned());
                        }
                    }
                }
            }
        }
    }
    if let Some(samples) = map
        .get("instruments")
        .and_then(|v| v.get("samples"))
        .and_then(|v| v.as_array())
    {
        for s in samples {
            if let Some(id) = s.pointer("/asset/id").and_then(|v| v.as_str()) {
                ids.insert(id.to_owned());
            }
        }
    }
    ids
}

/// Selectively extract only `audio_assets` entries whose `id` is in `needed`,
/// skipping all other entries' `bytes` arrays via `IgnoredAny` with zero heap
/// allocations.
fn extract_selected_audio_assets(bytes: &[u8], needed: &HashSet<String>) -> Vec<serde_json::Value> {
    struct SingleAssetSeed<'a>(&'a HashSet<String>);
    impl<'de> serde::de::DeserializeSeed<'de> for SingleAssetSeed<'_> {
        type Value = Option<serde_json::Value>;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct AssetVisitor<'a>(&'a HashSet<String>);
            impl<'de> serde::de::Visitor<'de> for AssetVisitor<'_> {
                type Value = Option<serde_json::Value>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an audio asset object")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut out = serde_json::Map::new();
                    let mut keep: Option<bool> = None;
                    while let Some(key) = map.next_key::<String>()? {
                        if key == "id" {
                            let id: String = map.next_value()?;
                            let wanted = self.0.contains(&id);
                            keep = Some(wanted);
                            if wanted {
                                out.insert(key, serde_json::Value::String(id));
                            }
                        } else if keep == Some(false) {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        } else {
                            let val: serde_json::Value = map.next_value()?;
                            out.insert(key, val);
                        }
                    }
                    if keep == Some(true) {
                        Ok(Some(serde_json::Value::Object(out)))
                    } else {
                        Ok(None)
                    }
                }
            }
            deserializer.deserialize_map(AssetVisitor(self.0))
        }
    }

    struct AssetSeqSeed<'a>(&'a HashSet<String>);
    impl<'de> serde::de::DeserializeSeed<'de> for AssetSeqSeed<'_> {
        type Value = Vec<serde_json::Value>;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct SeqVisitor<'a>(&'a HashSet<String>);
            impl<'de> serde::de::Visitor<'de> for SeqVisitor<'_> {
                type Value = Vec<serde_json::Value>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("an audio_assets array")
                }
                fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::SeqAccess<'de>,
                {
                    let mut out = Vec::new();
                    while let Some(item) = seq.next_element_seed(SingleAssetSeed(self.0))? {
                        if let Some(asset) = item {
                            out.push(asset);
                        }
                    }
                    Ok(out)
                }
            }
            deserializer.deserialize_seq(SeqVisitor(self.0))
        }
    }

    struct TopSeed<'a>(&'a HashSet<String>);
    impl<'de> serde::de::DeserializeSeed<'de> for TopSeed<'_> {
        type Value = Vec<serde_json::Value>;
        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            struct TopVisitor<'a>(&'a HashSet<String>);
            impl<'de> serde::de::Visitor<'de> for TopVisitor<'_> {
                type Value = Vec<serde_json::Value>;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a MaaC plan JSON object")
                }
                fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
                where
                    A: serde::de::MapAccess<'de>,
                {
                    let mut found = Vec::new();
                    while let Some(key) = map.next_key::<String>()? {
                        if key == "audio_assets" {
                            found = map.next_value_seed(AssetSeqSeed(self.0))?;
                        } else {
                            let _: serde::de::IgnoredAny = map.next_value()?;
                        }
                    }
                    Ok(found)
                }
            }
            deserializer.deserialize_map(TopVisitor(self.0))
        }
    }

    let mut de = serde_json::Deserializer::from_slice(bytes);
    serde::de::DeserializeSeed::deserialize(TopSeed(needed), &mut de).unwrap_or_default()
}

fn extract_timeline_grid(
    json: Option<&serde_json::Value>,
    plan: &PlanArtifact,
    checked_tempo: Option<&maac::music::TempoMap>,
    meter: Option<&MeterMap>,
    sample_rate_hz: u32,
    total_frames: u64,
) -> (Vec<RegionSpan>, Vec<BarTick>) {
    let Some(checked_tempo) = checked_tempo else {
        return (Vec::new(), Vec::new());
    };
    let score_start_q = &plan.output().score_start_q;
    let score_end_q = &plan.output().score_end_q;
    let origin_s = checked_tempo
        .seconds_at(score_start_q)
        .ok()
        .and_then(|t| t.to_f64())
        .unwrap_or(0.0);

    let q_to_frame = |q: &maac::Rational| -> Option<u64> {
        let secs = checked_tempo.seconds_at(q).ok()?.to_f64()?;
        let rel = (secs - origin_s).max(0.0);
        Some(((rel * sample_rate_hz as f64).round() as u64).min(total_frames))
    };

    // 1. Regions
    let mut regions_out = Vec::new();
    if let Some(raw_regions) = json.and_then(|j| j.get("regions")).cloned() {
        if let Ok(regions) = serde_json::from_value::<Vec<Region>>(raw_regions) {
            for region in regions {
                let (Some(start_frame), Some(end_frame)) =
                    (q_to_frame(&region.start_q), q_to_frame(&region.end_q))
                else {
                    continue;
                };
                regions_out.push(RegionSpan {
                    id: region.id,
                    label: region.label,
                    start_frame,
                    end_frame: end_frame.max(start_frame),
                });
            }
            regions_out.sort_by_key(|r| (r.start_frame, r.end_frame));
        }
    }

    // 2. Bar ticks (from MeterMap, or 4/4 fallback).
    let mut bars = Vec::new();
    let one = parse_rational("1").unwrap();
    if let Some(meter) = meter {
        if let (Ok(first), Ok(last)) = (meter.q_to_bar(score_start_q), meter.q_to_bar(score_end_q))
        {
            let max_bars = (last.bar - first.bar + 2).clamp(0, 4_096);
            for offset in 0..max_bars {
                let bar_num = first.bar + offset;
                let Ok(bar_q) = meter.bar_to_q(bar_num, &one) else {
                    break;
                };
                if &bar_q > score_end_q {
                    break;
                }
                if &bar_q < score_start_q {
                    continue;
                }
                let Some(frame) = q_to_frame(&bar_q) else {
                    break;
                };
                // Infer beat count from bar length in quarter notes.
                let score_q = bar_q.to_f64().unwrap_or(0.0);
                let beats = meter
                    .bar_to_q(bar_num + 1, &one)
                    .ok()
                    .and_then(|next_q| (next_q - bar_q).to_f64())
                    .map(|dq| dq.round().clamp(1.0, 16.0) as u32)
                    .unwrap_or(4);
                bars.push(BarTick {
                    bar: bar_num,
                    frame,
                    beats,
                    score_q,
                });
            }
        }
    } else {
        // Fallback: 4/4 bars starting from score_start_q.
        let four = parse_rational("4").unwrap();
        let mut q = score_start_q.clone();
        let mut bar_num = 1i64;
        while &q <= score_end_q && bars.len() < 4_096 {
            let Some(frame) = q_to_frame(&q) else {
                break;
            };
            bars.push(BarTick {
                bar: bar_num,
                frame,
                beats: 4,
                score_q: q.to_f64().unwrap_or(0.0),
            });
            q += &four;
            bar_num += 1;
        }
    }

    (regions_out, bars)
}

pub fn format_time(frames: u64, sample_rate_hz: u32) -> String {
    let rate = sample_rate_hz.max(1) as f64;
    let total_secs = frames as f64 / rate;
    let mins = (total_secs / 60.0).floor() as u64;
    let secs = total_secs - (mins as f64) * 60.0;
    format!("{mins:02}:{secs:04.1}")
}

/// Build a validated muted `PlanArtifact` for WAV/stem export and analysis,
/// re-hydrating inline audio-clip `audio_assets` from `proj.plan` on demand
/// when the project has audio clips and silencing muted audio clips.
pub fn plan_with_muted_for_export(
    proj: &ProjectData,
    muted_nodes: &HashSet<String>,
) -> Result<PlanArtifact, String> {
    proj.plan_with_muted(muted_nodes)
}

/// Export the full master WAV (`00_master.wav`) plus one isolated stem WAV per
/// track (`01_<track>.wav`, `02_<track>.wav`, ...) into `out_dir`, preserving
/// each track's full synth, FX, and master chain via `plan_with_muted`.
pub fn export_stems_to_dir(
    proj: &ProjectData,
    out_dir: &Path,
    loop_span: Option<RenderSpan>,
) -> Result<Vec<PathBuf>, String> {
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("failed to create {}: {e}", out_dir.display()))?;

    let render_one = |plan: &PlanArtifact, path: &Path| -> Result<(), String> {
        match loop_span {
            Some(span) => {
                let end = span.end.min(plan.output().total_frames);
                let range = FrameRange::new(span.start, end);
                render_wav_to_path_artifact_range_with_limits(
                    plan,
                    path,
                    WavFormat::Float32,
                    true,
                    range,
                    &proj.limits,
                )
            }
            None => render_wav_to_path_artifact_with_limits(
                plan,
                path,
                WavFormat::Float32,
                true,
                &proj.limits,
            ),
        }
        .map(|_| ())
        .map_err(|e| format!("failed to render {}: {e}", path.display()))
    };

    let mut written = Vec::with_capacity(proj.tracks.len() + 1);
    let master_path = out_dir.join("00_master.wav");
    render_one(&proj.plan, &master_path)?;
    written.push(master_path);

    let all_names: Vec<String> = proj.tracks.iter().map(|t| t.name.clone()).collect();
    for (idx, track) in proj.tracks.iter().enumerate() {
        let muted: HashSet<String> = all_names
            .iter()
            .filter(|name| name.as_str() != track.name.as_str())
            .cloned()
            .collect();
        let stem_plan = if muted.is_empty() {
            proj.plan.clone()
        } else {
            plan_with_muted_for_export(proj, &muted)?
        };
        let safe_name: String = track
            .name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let stem_path = out_dir.join(format!("{:02}_{safe_name}.wav", idx + 1));
        render_one(&stem_plan, &stem_path)?;
        written.push(stem_path);
    }

    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_example_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&path).expect("compile hello.maac");
        assert!(data.total_frames > 0);
        assert_eq!(data.sample_rate_hz, 48_000);
        assert!(!data.notes.is_empty());
        assert!(!data.hits.is_empty());
        assert!(data.tracks.len() >= 2);
        assert!(!data.bars.is_empty());
    }

    #[test]
    fn extracts_regions_and_bars_from_real_song() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry.maac");
        assert!(
            data.regions.len() >= 4,
            "expected declared regions in ferry"
        );
        assert!(data.regions.iter().all(|r| r.end_frame > r.start_frame));
        assert!(data.bars.len() >= 30, "expected bar ticks in ferry");
        assert!(data.bars.windows(2).all(|w| w[0].frame < w[1].frame));
        let snapped = data.snap_frame_to_bar(data.bars[4].frame + 500);
        assert_eq!(snapped, data.bars[4].frame);
        assert!(data
            .format_bar_position(data.bars[4].frame)
            .starts_with("Bar 5."));
    }

    #[test]
    fn mutes_and_solos_tracks_cleanly() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry.maac");
        let muted: HashSet<String> = data
            .tracks
            .iter()
            .filter(|t| t.name != "lead")
            .map(|t| t.name.clone())
            .collect();
        let solo_plan = data.plan_with_muted(&muted).expect("solo lead plan");
        assert!(solo_plan.event_count() < data.plan.event_count());
        assert!(solo_plan.event_count() > 0);
        // Verify the filtered plan renders cleanly.
        let mut engine =
            maac::dsp::DspEngine::new_artifact_with_limits(&solo_plan, &data.limits).unwrap();
        engine
            .render_chunk(
                maac::dsp::RenderSpan {
                    start: 0,
                    end: 1_024,
                },
                |_| Ok(()),
            )
            .expect("render solo chunk");
    }

    #[test]
    fn runs_analysis_on_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&path).expect("compile hello.maac");
        let summary = crate::analysis::run_analysis(data.plan, data.meter, data.limits)
            .expect("analyze hello.maac");
        assert!(summary.integrated_lufs.is_some());
        assert!(!summary.sources.is_empty());
    }

    #[test]
    fn live_mute_unmute_and_param_sweep_on_ferry() {
        use maac::dsp::{BackgroundSession, Playback, PlaybackConfig, SessionPolicy};
        use std::time::Duration;

        fn read_frames(play: &Playback, frames: usize) -> Vec<f64> {
            let channels = play.channels();
            let mut out = Vec::with_capacity(frames * channels);
            let mut chunk = vec![0.0_f64; 512 * channels];
            let deadline = Instant::now() + Duration::from_secs(30);
            while out.len() < frames * channels {
                let want = 512.min(frames - out.len() / channels);
                let got = play.read(&mut chunk[..want * channels]);
                if got > 0 {
                    out.extend_from_slice(&chunk[..got * channels]);
                } else {
                    assert!(
                        Instant::now() < deadline,
                        "playback stalled: {:?}",
                        play.status()
                    );
                    assert!(play.status().last_error.is_none(), "{:?}", play.status());
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            out
        }

        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry.maac");
        let rate = data.sample_rate_hz as u64;
        let policy = SessionPolicy::new(rate * 4)
            .with_render_threads(2)
            .with_prerender_threads(1);
        let session = BackgroundSession::new(&data.plan, &data.limits, policy).expect("session");
        let play = session
            .play(
                0,
                PlaybackConfig {
                    lead_frames: 3_072,
                    chunk_frames: 512,
                    pause_prerender: true,
                    preview_preroll_frames: 0,
                    approximate_start: false,
                    render_threads: Some(2),
                    loop_range: None,
                    edit_debounce: Duration::from_millis(20),
                },
            )
            .expect("playback");

        // 1. Confirm audible signal before mute.
        let before = read_frames(&play, 8_192);
        let peak_before = before.iter().map(|s| s.abs()).fold(0.0_f64, f64::max);
        assert!(
            peak_before > 1e-4,
            "expected audible signal before mute, got peak {peak_before}"
        );

        // 2. Mute all tracks & mixer nodes in place: silence must arrive within
        //    lead (3072) + chunk (512) + 5 ms ramp (~240) frames, with 0 plan switches.
        let switches_before = play.status().switches.len();
        let mut mutes: HashSet<String> = data.tracks.iter().map(|t| t.name.clone()).collect();
        for node in &data.mixer_nodes {
            mutes.insert(node.id.clone());
        }
        play.set_muted_nodes(mutes);

        let mut muted_frames_until_silence: Option<usize> = None;
        for step in 0..16usize {
            let slice = read_frames(&play, 512);
            let peak = slice.iter().map(|s| s.abs()).fold(0.0_f64, f64::max);
            if peak < 1e-9 {
                muted_frames_until_silence = Some((step + 1) * 512);
                break;
            }
        }
        let frames_to_silence = muted_frames_until_silence
            .expect("expected live mute to reach silence within 8192 frames");
        assert!(
            frames_to_silence <= 5_120,
            "expected silence within lead + chunk + ramp (<= 5120 frames), got {frames_to_silence}"
        );

        // 3. Unmute in place and confirm signal returns.
        play.set_muted_nodes(HashSet::new());
        let _transition = read_frames(&play, 4_096);
        let after_unmute = read_frames(&play, 4_096);
        let peak_after = after_unmute.iter().map(|s| s.abs()).fold(0.0_f64, f64::max);
        assert!(
            peak_after > 1e-4,
            "expected audible signal after unmute, got peak {peak_after}"
        );

        // 4. Live continuous mixer slider sweep on `hall.mix` (0.10 -> 0.55) + clear.
        for step in 0..10u32 {
            let frac = step as f64 / 9.0;
            play.set_live_param("hall", "mix", 0.10 + frac * 0.45);
            let _ = read_frames(&play, 512);
        }
        play.clear_live_params();
        let _ = read_frames(&play, 1_024);

        let st = play.status();
        assert!(st.last_error.is_none(), "{st:?}");
        assert_eq!(
            st.switches.len(),
            switches_before,
            "live mute/param sweep must not trigger spurious plan switches: {:?}",
            st.switches
        );
    }

    #[test]
    #[ignore = "real-time wall-clock benchmark; run locally with --release -- --ignored"]
    fn bench_low_latency_realtime_streaming_on_ferry() {
        use maac::dsp::{BackgroundSession, PlaybackConfig, SessionPolicy};
        use std::time::Duration;

        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry.maac");
        let rate = data.sample_rate_hz as u64;
        let channels = data.channels;
        let policy = SessionPolicy::new(rate * 4)
            .with_render_threads(4)
            .with_prerender_threads(1);
        let session = BackgroundSession::new(&data.plan, &data.limits, policy).expect("session");
        // Start mid-song (bar 17) where all tracks are active.
        let start = data.bars.get(16).map_or(rate * 20, |b| b.frame);
        let play = session
            .play(
                start,
                PlaybackConfig {
                    lead_frames: 3_072,
                    chunk_frames: 512,
                    pause_prerender: false,
                    preview_preroll_frames: rate / 4,
                    approximate_start: true,
                    render_threads: Some(4),
                    loop_range: None,
                    edit_debounce: Duration::from_millis(20),
                },
            )
            .expect("playback");

        let warm_start = Instant::now();
        while play.status().buffered_frames < 1_536 {
            assert!(
                warm_start.elapsed() < Duration::from_secs(10),
                "timed out warming ferry playback: {:?}",
                play.status()
            );
            std::thread::sleep(Duration::from_millis(2));
        }

        let mut buf = vec![0.0_f64; 512 * channels];
        let mut peak_before_mute = 0.0_f64;
        let mut mute_sent_at: Option<Instant> = None;
        let mut silence_heard_ms: Option<f64> = None;
        let all_tracks: HashSet<String> = data.tracks.iter().map(|t| t.name.clone()).collect();
        let switches_before = play.status().switches.len();

        let stream_origin = Instant::now();
        for step in 0..150u64 {
            let target_time = Duration::from_micros(step * 10_667);
            if let Some(rem) = target_time.checked_sub(stream_origin.elapsed()) {
                std::thread::sleep(rem);
            }
            let got = play.read(&mut buf);
            assert_eq!(got, 512, "short read at step {step}: {:?}", play.status());
            let peak = buf.iter().map(|s| s.abs()).fold(0.0_f64, f64::max);
            if step < 30 {
                peak_before_mute = peak_before_mute.max(peak);
            }

            if step == 30 {
                let mut mutes = all_tracks.clone();
                for node in &data.mixer_nodes {
                    mutes.insert(node.id.clone());
                }
                mute_sent_at = Some(Instant::now());
                play.set_muted_nodes(mutes);
            } else if let Some(t0) = mute_sent_at {
                if silence_heard_ms.is_none() && peak < 1e-9 {
                    silence_heard_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                }
            }

            if step == 70 {
                play.set_muted_nodes(HashSet::new());
            }

            if (90..120).contains(&step) {
                let frac = (step - 90) as f64 / 29.0;
                play.set_live_param("hall", "mix", 0.10 + frac * 0.45);
            }
            if step == 125 {
                play.clear_live_params();
            }
        }

        let st = play.status();
        assert!(
            peak_before_mute > 1e-4,
            "expected audible signal before mute, got peak {peak_before_mute}"
        );
        let lat_ms = silence_heard_ms.expect("expected live mute to reach silence promptly");
        eprintln!(
            "[ferry low-latency bench] mute-to-silence={lat_ms:.1} ms, underruns={}, switches={}, stale={}",
            st.underruns,
            st.switches.len(),
            st.stale
        );
        assert!(st.last_error.is_none(), "{st:?}");
        assert_eq!(
            st.underruns, 0,
            "expected 0 underruns at lead=3072/chunk=512 on ferry.maac"
        );
        assert!(
            lat_ms < 120.0,
            "expected mute-to-silence < 120 ms, got {lat_ms:.1} ms"
        );
        assert!(
            st.switches.len() <= switches_before + 1,
            "live mute/param sweep must not trigger spurious plan switches: {:?}",
            st.switches
        );
    }

    #[test]
    fn builds_bar_aligned_metronome_beats_on_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&path).expect("compile hello");
        let beats = data.build_metronome_beats();
        assert!(beats.len() >= 16, "expected 4 bars * 4 beats = 16+ beats");
        assert!(beats[0].accent, "bar 1 beat 1 must be accented");
        assert_eq!(beats[0].frame, 0);
        assert!(!beats[1].accent, "beat 2 must not be accented");
        assert!(beats[4].accent, "bar 2 beat 1 must be accented");
        assert!(beats.windows(2).all(|w| w[0].frame < w[1].frame));
    }

    #[test]
    fn exports_master_and_track_stems_for_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&path).expect("compile hello");
        let out_dir =
            std::env::temp_dir().join(format!("maac-studio-stems-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out_dir);

        // Render first 2 seconds for fast deterministic stem verification.
        let span = Some(RenderSpan {
            start: 0,
            end: (data.sample_rate_hz as u64 * 2).min(data.total_frames),
        });
        let files = export_stems_to_dir(&data, &out_dir, span).expect("export stems");
        assert_eq!(files.len(), data.tracks.len() + 1);
        assert!(out_dir.join("00_master.wav").is_file());

        for file in &files {
            let mut reader = hound::WavReader::open(file).expect("open stem wav");
            assert_eq!(reader.spec().sample_rate, data.sample_rate_hz);
            let peak = reader
                .samples::<f32>()
                .filter_map(Result::ok)
                .map(f32::abs)
                .fold(0.0_f32, f32::max);
            assert!(
                peak > 1e-4,
                "expected audible audio in {}, got peak {peak}",
                file.display()
            );
        }

        let _ = std::fs::remove_dir_all(&out_dir);
    }

    #[test]
    fn single_parse_load_matches_standalone_extractors_and_strips_clip_assets() {
        let ferry_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let ferry = load_and_compile(&ferry_path).expect("compile ferry");
        let pj = ferry.plan_json.as_deref().expect("plan json available");

        // Compare parse-once load_from_bundle_with_plan results against the
        // standalone &SourceBundle wrapper extractors.
        let standalone_mixer = crate::mixer::extract_mixer_nodes(
            &ferry.bundle,
            pj,
            &ferry.tracks,
            ferry.sample_rate_hz,
        );
        assert_eq!(ferry.mixer_nodes.len(), standalone_mixer.len());
        for (a, b) in ferry.mixer_nodes.iter().zip(standalone_mixer.iter()) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.editable_in_entry, b.editable_in_entry);
            assert_eq!(a.params.len(), b.params.len());
        }

        let standalone_auto = crate::automation::extract_automations(
            &ferry.bundle,
            pj,
            &ferry.tracks,
            &ferry.mixer_nodes,
            ferry.sample_rate_hz,
            ferry.total_frames,
        );
        assert_eq!(ferry.automations.len(), standalone_auto.len());
        for (a, b) in ferry.automations.iter().zip(standalone_auto.iter()) {
            assert_eq!(a.id, b.id);
            assert_eq!(a.curve_id, b.curve_id);
            assert_eq!(a.points.len(), b.points.len());
        }

        let standalone_places = crate::editor::extract_placements_by_node(&ferry.bundle);
        assert_eq!(ferry.track_placements.len(), standalone_places.len());
        for (node, list) in &ferry.track_placements {
            let other = &standalone_places[node];
            assert_eq!(list.len(), other.len());
            for (a, b) in list.iter().zip(other.iter()) {
                assert_eq!(a.place_id, b.place_id);
                assert_eq!(a.at_q, b.at_q);
                assert_eq!(a.count, b.count);
            }
        }

        let standalone_routing = crate::routing::extract_routing_summary(&ferry.bundle);
        assert_eq!(ferry.routing.meter_points, standalone_routing.meter_points);
        assert_eq!(ferry.routing.tempo_points, standalone_routing.tempo_points);
        assert_eq!(ferry.routing.send_buses, standalone_routing.send_buses);
        assert_eq!(ferry.routing.sidechains, standalone_routing.sidechains);
        assert_eq!(ferry.routing.modulations, standalone_routing.modulations);

        // Verify harmony equivalence on lantern.maac
        let lantern_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/lantern/lantern.maac");
        let lantern = load_and_compile(&lantern_path).expect("compile lantern");
        let standalone_harmony = crate::harmony::extract_harmony_summary(
            &lantern.bundle,
            lantern.plan_json.as_deref(),
            lantern.sample_rate_hz,
            lantern.total_frames,
        );
        assert_eq!(
            lantern.harmony.harmonies.len(),
            standalone_harmony.harmonies.len()
        );
        assert_eq!(lantern.harmony.spans.len(), standalone_harmony.spans.len());

        // Verify takes equivalence on take-comp.maac
        let takes_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/take-comp.maac");
        let takes_proj = load_and_compile(&takes_path).expect("compile take-comp");
        let standalone_takes = crate::takes::extract_takes_summary(&takes_proj.bundle);
        assert_eq!(takes_proj.takes.extension_id, standalone_takes.extension_id);
        assert_eq!(takes_proj.takes.groups.len(), standalone_takes.groups.len());

        // Verify lightweight parser strips clip-only inline PCM assets and source_mappings
        // while keeping assets referenced by `kit` or `instruments.samples`.
        let synthetic = serde_json::json!({
            "version": 7,
            "output": { "sample_rate_hz": 48000, "score_start_q": "0/1", "score_end_q": "4/1", "tail_seconds": "0/1", "channels": 2, "total_frames": 96000 },
            "tempo": { "points": [{ "q": "0/1", "bpm": "120/1", "shape": "step" }] },
            "nodes": [
                { "id": "clip_node", "processor": { "kind": "audio", "clip": { "asset": "huge_wav_clip", "channels": 2, "start_frame": 0, "end_frame": 48000 } } },
                { "id": "drums", "processor": { "kind": "kit", "channels": 1, "voices": 4, "samples": [{ "key": "kick", "asset": "kit_kick" }] } }
            ],
            "audio_assets": [
                { "id": "huge_wav_clip", "format": "pcm_f32le_interleaved/1", "rate_hz": 48000, "channels": 2, "frames": 4, "hash": "sha256:00", "bytes": [1, 2, 3, 4, 5, 6, 7, 8] },
                { "id": "kit_kick", "format": "pcm_f32le_interleaved/1", "rate_hz": 48000, "channels": 1, "frames": 1, "hash": "sha256:11", "bytes": [0, 0, 0, 0] }
            ],
            "source_mappings": [{ "object": "n1", "path": ["p", "n1"] }],
            "events": []
        });
        let raw_bytes = serde_json::to_vec(&synthetic).unwrap();
        let parsed = parse_plan_json_lightweight(&raw_bytes).expect("lightweight parse");
        assert!(parsed.get("source_mappings").is_none());
        let assets = parsed["audio_assets"]
            .as_array()
            .expect("audio_assets array");
        assert_eq!(assets.len(), 1, "clip-only PCM asset should be stripped");
        assert_eq!(assets[0]["id"], "kit_kick");
    }

    #[test]
    fn project_data_clone_shares_arc_source_bundle() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/audio-clips.maac");
        let data = load_and_compile(&path).expect("compile audio-clips");
        let cloned = data.clone();
        assert!(
            Arc::ptr_eq(&data.bundle, &cloned.bundle),
            "ProjectData::clone must share Arc<SourceBundle> without copying PCM assets"
        );
        assert!(
            Arc::ptr_eq(
                data.plan_json.as_ref().expect("plan_json"),
                cloned.plan_json.as_ref().expect("cloned plan_json"),
            ),
            "ProjectData::clone must share Arc<Value> plan_json"
        );
    }

    #[test]
    fn plan_with_muted_silences_muted_audio_clips_without_muting_own_stem() {
        let render_peak = |plan: &PlanArtifact, limits: &PlanLimits, span: RenderSpan| -> f64 {
            let mut engine =
                maac::dsp::DspEngine::new_artifact_with_limits(plan, limits).expect("init engine");
            let mut peak = 0.0_f64;
            engine
                .render_span(span, |frame| {
                    for &s in frame {
                        peak = peak.max(s.abs());
                    }
                    Ok(())
                })
                .expect("render span");
            peak
        };

        // 1. `examples/audio-clips.maac` has clips `forward` (0s), `backward` (1s),
        //    `slow_slice` (2s) on track `arranged`, plus `kit` (2q, 6q) and `tone` (6q..7q).
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/audio-clips.maac");
        let data = load_and_compile(&path).expect("compile audio-clips.maac");
        let forward_window = RenderSpan {
            start: 0,
            end: 9_600,
        };
        let backward_window = RenderSpan {
            start: 48_000,
            end: 57_600,
        };
        let tone_window = RenderSpan {
            start: 144_000,
            end: 168_000,
        };

        // Muting `kit` and `arranged` (the audio clips' track) must yield ZERO bleed
        // from audio clips during `0..9600`, while `tone` remains audible at `6q..7q`.
        let muted_clips: HashSet<String> = ["kit".to_owned(), "arranged".to_owned()]
            .into_iter()
            .collect();
        let tone_stem = data
            .plan_with_muted(&muted_clips)
            .expect("tone stem plan with muted audio clips");
        assert_eq!(
            render_peak(&tone_stem, &data.limits, forward_window),
            0.0,
            "muted audio clips must not bleed into tone stem"
        );
        assert!(
            render_peak(&tone_stem, &data.limits, tone_window) > 1e-3,
            "unmuted tone track must remain audible"
        );

        // Soloing the audio clips' track (`muted = {kit, tone}`) keeps `forward` audible
        // while silencing `tone`.
        let muted_synths: HashSet<String> =
            ["kit".to_owned(), "tone".to_owned()].into_iter().collect();
        let clips_stem = data
            .plan_with_muted(&muted_synths)
            .expect("audio clips own stem");
        assert!(
            render_peak(&clips_stem, &data.limits, forward_window) > 1e-3,
            "unmuted audio clip must remain audible in its own stem"
        );
        assert_eq!(
            render_peak(&clips_stem, &data.limits, tone_window),
            0.0,
            "muted tone track must be silent in audio clips stem"
        );

        // Muting one specific clip node ID (`backward`) silences `backward` while keeping `forward`.
        let muted_one_clip: HashSet<String> = [
            "kit".to_owned(),
            "tone".to_owned(),
            "backward".to_owned(),
            "slow_slice".to_owned(),
        ]
        .into_iter()
        .collect();
        let forward_only = data
            .plan_with_muted(&muted_one_clip)
            .expect("forward-only stem");
        assert!(
            render_peak(&forward_only, &data.limits, forward_window) > 1e-3,
            "unmuted `forward` clip must remain audible"
        );
        assert_eq!(
            render_peak(&forward_only, &data.limits, backward_window),
            0.0,
            "muted `backward` clip must produce zero bleed"
        );

        // 2. Track-owned / frozen audio clip: muting the owning instrument node (`piano`)
        //    must silence `frozen_piano` (zero bleed into `drums` stem), while muting `drums`
        //    keeps `frozen_piano` audible in `piano`'s stem.
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let kick_bytes =
            std::fs::read(repo_root.join("examples/sounds/core-kit/kick.pcm")).expect("kick.pcm");
        let kick_hash = maac::bundle::sha256_digest(&kick_bytes);
        let frozen_src = format!(
            r#"
maac 1;
project stem_freeze_test {{
  score = [0q, 4q]; rate = 48000Hz; tail = 0s;
  tempo = &clock; meter = &metre; output = &mix:out;
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
asset frozen_piano_pcm {{
  kind = audio;
  path = "kick.pcm";
  hash = "{kick_hash}";
  format = "pcm_f32le_interleaved/1";
  rate = 24000Hz; channels = 1; frames = 4800;
}}
node piano {{ type = "core.sine/1"; }}
node drums {{ type = "core.sine/1"; }}
audio frozen_piano {{
  asset = &frozen_piano_pcm;
  at = 0s;
  source = [0frame, 4800frame];
  mode = rate;
  track = &keys;
}}
node mix {{ type = "core.sum/1"; config = {{ channels = 1; }}; }}
connect c1 {{ from = &frozen_piano:out; to = &mix:in; }}
connect c2 {{ from = &drums:out; to = &mix:in; }}
track keys {{ target = &piano:events; }}
track kit {{ target = &drums:events; }}
pattern p1 {{ length = 4q; note n1 {{ at = 0q; dur = 1q; pitch = C4; velocity = 0.7; }} }}
pattern p2 {{ length = 4q; note n2 {{ at = 2q; dur = 1q; pitch = G4; velocity = 0.7; }} }}
place pl1 {{ pattern = &p1; track = &keys; at = 0q; }}
place pl2 {{ pattern = &p2; track = &kit; at = 0q; }}
"#
        );
        let mut bundle = SourceBundle::new("stem_freeze.maac", frozen_src);
        bundle.assets.insert("kick.pcm".into(), kick_bytes);
        let frozen_proj = load_from_bundle(
            repo_root.join("stem_freeze.maac"),
            repo_root.to_path_buf(),
            bundle,
        )
        .expect("compile frozen stem test");

        // Drums stem (`muted = {"piano"}`): `frozen_piano` at 0..9600 must be completely silent,
        // while `drums` at 2q (48_000..72_000) stays audible.
        let drums_stem = frozen_proj
            .plan_with_muted(&HashSet::from(["piano".to_owned()]))
            .expect("drums stem");
        assert_eq!(
            render_peak(&drums_stem, &frozen_proj.limits, forward_window),
            0.0,
            "frozen_piano must not bleed into drums stem when piano is muted"
        );
        assert!(
            render_peak(&drums_stem, &frozen_proj.limits, backward_window) > 1e-3,
            "drums must stay audible in drums stem"
        );

        // Piano stem (`muted = {"drums"}`): `frozen_piano` must stay audible in piano's own stem!
        let piano_stem = frozen_proj
            .plan_with_muted(&HashSet::from(["drums".to_owned()]))
            .expect("piano stem");
        assert!(
            render_peak(&piano_stem, &frozen_proj.limits, forward_window) > 1e-3,
            "frozen_piano must remain audible in piano's own stem"
        );
        assert_eq!(
            render_peak(&piano_stem, &frozen_proj.limits, backward_window),
            0.0,
            "drums must be silent in piano stem"
        );
    }
}
