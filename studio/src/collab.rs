//! AI + Human live collaboration engine for MaaC Studio.
//!
//! Provides:
//! - Timeline review pins (`ReviewPin`) persisted in `<song>.maac-collab.json`
//! - Shared-focus context builder (playhead, loop, selection, mixer, plugins, pins)
//! - Fast focused-window audio telemetry (RMS, Peak, Crest, Stereo Width, Low/Mid/High balance)
//! - Automatic diffing of AI edits (`AiEditHighlight`) for timeline overlays & jump-to-loop
//! - Pre-compiled Before/After A·B comparison (`AbComparison`) for instant zero-stop auditioning
//! - Local CLI agent runner auto-detecting `claude`, `agy`, `codex`, and `gemini`

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use maac::dsp::{DspEngine, RenderSpan};
pub use maac_workbench::agent::{
    copy_to_clipboard, detect_local_agents, extract_resolved_pin_ids, AgentKind, DetectedAgent,
};
use serde::{Deserialize, Serialize};

use crate::analysis::AnalysisSummary;
use crate::code_view::{compute_line_diff, DiffSummary};
use crate::editor::midi_to_pitch_symbol;
use crate::plugins::{PluginSlotSummary, SlotTarget};
use crate::project::{format_time, load_and_compile, ProjectData};

/// Sidecar collaboration file stored next to `<song>.maac` (keeping `.maac` pure).
pub fn collab_path_for(entry_path: &Path) -> PathBuf {
    let mut name = entry_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project.maac".into());
    name.push_str("-collab.json");
    entry_path.with_file_name(name)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum PinAuthor {
    Human,
    Agent,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewPin {
    pub id: u64,
    pub frame: u64,
    #[serde(default)]
    pub end_frame: Option<u64>,
    pub bar_label: String,
    #[serde(default)]
    pub track: Option<String>,
    pub text: String,
    #[serde(default)]
    pub resolved: bool,
    pub created_by: PinAuthor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChatRole {
    User,
    Agent,
    System,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub text: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CollabFile {
    pub version: u32,
    #[serde(default)]
    pub next_pin_id: u64,
    #[serde(default)]
    pub pins: Vec<ReviewPin>,
    #[serde(default)]
    pub chat: Vec<ChatMessage>,
}

pub fn load_collab_file(entry_path: &Path) -> Result<Option<CollabFile>, String> {
    let path = collab_path_for(entry_path);
    if !path.exists() {
        return Ok(None);
    }
    let bytes =
        std::fs::read(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let parsed: CollabFile = serde_json::from_slice(&bytes)
        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    Ok(Some(parsed))
}

pub fn save_collab_file(entry_path: &Path, file: &CollabFile) -> Result<(), String> {
    let path = collab_path_for(entry_path);
    if file.pins.is_empty() && file.chat.is_empty() {
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        return Ok(());
    }
    let json = serde_json::to_string_pretty(file)
        .map_err(|e| format!("failed to serialize collab file: {e}"))?;
    std::fs::write(&path, json).map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(())
}

/// Visual summary of what an AI edit changed so the timeline & A/B banner can
/// highlight modified notes, drum hits, and time spans.
#[derive(Clone, Debug, Default)]
pub struct AiEditHighlight {
    pub changed_note_addresses: HashSet<String>,
    pub changed_hit_addresses: HashSet<String>,
    pub changed_spans: Vec<RenderSpan>,
    pub bounding_span: Option<RenderSpan>,
    pub changed_tracks: Vec<String>,
    pub added_lines: usize,
    pub removed_lines: usize,
}

impl AiEditHighlight {
    pub fn summary_line(&self, project: &ProjectData) -> String {
        let mut parts = Vec::new();
        parts.push(format!(
            "+{} / -{} lines",
            self.added_lines, self.removed_lines
        ));
        let ev_count = self.changed_note_addresses.len() + self.changed_hit_addresses.len();
        if ev_count > 0 {
            parts.push(format!("{ev_count} events"));
        }
        if !self.changed_tracks.is_empty() {
            parts.push(self.changed_tracks.join(", "));
        }
        if let Some(span) = self.bounding_span {
            let b0 = project.format_bar_position(span.start);
            let b1 = project.format_bar_position(span.end);
            parts.push(format!("{b0}–{b1}"));
        }
        parts.join(" · ")
    }
}

/// Map a logical bundle source key (POSIX relative path in `bundle.sources`)
/// to its concrete filesystem path under `project.project_root`.
pub fn bundle_source_disk_path(project: &ProjectData, logical_path: &str) -> PathBuf {
    if logical_path == project.bundle.entry {
        return project.entry_path.clone();
    }
    let mut path = project.project_root.clone();
    for part in logical_path.split('/') {
        if !part.is_empty() && part != "." && part != ".." {
            path.push(part);
        }
    }
    path
}

/// Snapshot all local `.maac` source files belonging to `project`'s bundle,
/// preferring the provided `entry_override` for `bundle.entry` and current
/// on-disk contents for imported local modules.
pub fn snapshot_bundle_maac_sources(
    project: &ProjectData,
    entry_override: Option<&str>,
) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    for (logical_path, bundle_src) in &project.bundle.sources {
        if logical_path == &project.bundle.entry {
            if let Some(src) = entry_override {
                files.insert(logical_path.clone(), src.to_owned());
                continue;
            }
        }
        let disk_path = bundle_source_disk_path(project, logical_path);
        let content = std::fs::read_to_string(&disk_path).unwrap_or_else(|_| bundle_src.clone());
        files.insert(logical_path.clone(), content);
    }
    if let Some(src) = entry_override {
        files
            .entry(project.bundle.entry.clone())
            .or_insert_with(|| src.to_owned());
    }
    files
}

/// Compute a combined unified line diff across all local `.maac` files in a
/// bundle, prefixing hunk headers with the relative file path whenever
/// multiple files or non-entry modules changed.
pub fn compute_bundle_diff(
    entry: &str,
    before_files: &BTreeMap<String, String>,
    after_files: &BTreeMap<String, String>,
    context_lines: usize,
) -> DiffSummary {
    let mut keys: Vec<&String> = before_files.keys().chain(after_files.keys()).collect();
    keys.sort();
    keys.dedup();
    if let Some(pos) = keys.iter().position(|k| k.as_str() == entry) {
        let entry_key = keys.remove(pos);
        keys.insert(0, entry_key);
    }

    let changed_keys: Vec<&String> = keys
        .into_iter()
        .filter(|k| {
            before_files.get(*k).map(String::as_str).unwrap_or("")
                != after_files.get(*k).map(String::as_str).unwrap_or("")
        })
        .collect();
    let show_file_headers =
        changed_keys.len() > 1 || changed_keys.iter().any(|k| k.as_str() != entry);

    let mut combined = DiffSummary::default();
    for key in changed_keys {
        let old = before_files.get(key).map(String::as_str).unwrap_or("");
        let new = after_files.get(key).map(String::as_str).unwrap_or("");
        let file_diff = compute_line_diff(old, new, context_lines);
        combined.added += file_diff.added;
        combined.removed += file_diff.removed;
        for mut hunk in file_diff.hunks {
            if show_file_headers {
                hunk.header = format!("{key}  {}", hunk.header);
            }
            combined.hunks.push(hunk);
        }
    }
    combined
}

/// Write a snapshot of local bundle `.maac` files to disk, surfacing the first
/// I/O error instead of silently ignoring failures.
pub fn write_bundle_sources_to_disk(
    project: &ProjectData,
    files: &BTreeMap<String, String>,
) -> Result<(), String> {
    if files.is_empty() {
        if let Some(entry_src) = project.bundle.sources.get(&project.bundle.entry) {
            std::fs::write(&project.entry_path, entry_src)
                .map_err(|e| format!("failed to write {}: {e}", project.entry_path.display()))?;
        }
        return Ok(());
    }
    for (logical_path, content) in files {
        let disk_path = bundle_source_disk_path(project, logical_path);
        if let Some(parent) = disk_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        std::fs::write(&disk_path, content)
            .map_err(|e| format!("failed to write {}: {e}", disk_path.display()))?;
    }
    Ok(())
}

/// Restore all pre-edit bundle `.maac` files on disk and remove any newly added
/// `.maac` files created during an AI edit.
pub fn revert_ab_files_to_disk(ab: &AbComparison) -> Result<(), String> {
    if ab.before_files.is_empty() {
        std::fs::write(&ab.before_project.entry_path, &ab.before_source).map_err(|e| {
            format!(
                "failed to revert {}: {e}",
                ab.before_project.entry_path.display()
            )
        })?;
    } else {
        write_bundle_sources_to_disk(&ab.before_project, &ab.before_files)?;
    }
    for logical_path in ab.after_files.keys() {
        if !ab.before_files.contains_key(logical_path)
            && logical_path != &ab.before_project.bundle.entry
        {
            let disk_path = bundle_source_disk_path(&ab.after_project, logical_path);
            if let Err(err) = std::fs::remove_file(&disk_path) {
                if err.kind() != std::io::ErrorKind::NotFound {
                    return Err(format!("failed to remove {}: {err}", disk_path.display()));
                }
            }
        }
    }
    Ok(())
}

/// Compare `before` and `after` compiled projects to pinpoint every note, drum
/// hit, track, and time span modified by an AI edit.
pub fn diff_projects_for_highlight(
    before: &ProjectData,
    after: &ProjectData,
    before_src: &str,
    after_src: &str,
) -> AiEditHighlight {
    let mut before_files = before.bundle.sources.clone();
    before_files.insert(before.bundle.entry.clone(), before_src.to_owned());
    let mut after_files = after.bundle.sources.clone();
    after_files.insert(after.bundle.entry.clone(), after_src.to_owned());
    let diff = compute_bundle_diff(&after.bundle.entry, &before_files, &after_files, 2);

    let before_notes: HashMap<&str, (u64, u64, i32, i32)> = before
        .notes
        .iter()
        .map(|n| {
            (
                n.address.as_str(),
                (
                    n.on_frame,
                    n.off_frame,
                    n.midi_pitch.round() as i32,
                    (n.velocity * 100.0).round() as i32,
                ),
            )
        })
        .collect();

    let after_notes: HashMap<&str, (u64, u64, i32, i32)> = after
        .notes
        .iter()
        .map(|n| {
            (
                n.address.as_str(),
                (
                    n.on_frame,
                    n.off_frame,
                    n.midi_pitch.round() as i32,
                    (n.velocity * 100.0).round() as i32,
                ),
            )
        })
        .collect();

    let mut changed_note_addresses = HashSet::new();
    let mut raw_spans: Vec<RenderSpan> = Vec::new();
    let mut track_set: Vec<String> = Vec::new();
    let mut push_track = |name: &str| {
        if !track_set.iter().any(|t| t == name) {
            track_set.push(name.to_owned());
        }
    };

    for n in &after.notes {
        let key = (
            n.on_frame,
            n.off_frame,
            n.midi_pitch.round() as i32,
            (n.velocity * 100.0).round() as i32,
        );
        if before_notes.get(n.address.as_str()) != Some(&key) {
            changed_note_addresses.insert(n.address.clone());
            raw_spans.push(RenderSpan {
                start: n.on_frame,
                end: n.off_frame.max(n.on_frame + 1),
            });
            if let Some(tr) = after.tracks.get(n.track_idx) {
                push_track(&tr.name);
            }
        }
    }
    // Also record time spans where notes were deleted.
    for n in &before.notes {
        if !after_notes.contains_key(n.address.as_str()) {
            raw_spans.push(RenderSpan {
                start: n.on_frame,
                end: n.off_frame.max(n.on_frame + 1),
            });
            if let Some(tr) = before.tracks.get(n.track_idx) {
                push_track(&tr.name);
            }
        }
    }

    let before_hits: HashMap<&str, (u64, &str, i32)> = before
        .hits
        .iter()
        .map(|h| {
            (
                h.address.as_str(),
                (
                    h.on_frame,
                    h.key.as_str(),
                    (h.velocity * 100.0).round() as i32,
                ),
            )
        })
        .collect();
    let after_hits: HashMap<&str, (u64, &str, i32)> = after
        .hits
        .iter()
        .map(|h| {
            (
                h.address.as_str(),
                (
                    h.on_frame,
                    h.key.as_str(),
                    (h.velocity * 100.0).round() as i32,
                ),
            )
        })
        .collect();

    let mut changed_hit_addresses = HashSet::new();
    let hit_pad = u64::from(after.sample_rate_hz / 4);
    for h in &after.hits {
        let key = (
            h.on_frame,
            h.key.as_str(),
            (h.velocity * 100.0).round() as i32,
        );
        if before_hits.get(h.address.as_str()) != Some(&key) {
            changed_hit_addresses.insert(h.address.clone());
            raw_spans.push(RenderSpan {
                start: h.on_frame,
                end: h.on_frame.saturating_add(hit_pad),
            });
            if let Some(tr) = after.tracks.get(h.track_idx) {
                push_track(&tr.name);
            }
        }
    }
    for h in &before.hits {
        if !after_hits.contains_key(h.address.as_str()) {
            raw_spans.push(RenderSpan {
                start: h.on_frame,
                end: h.on_frame.saturating_add(hit_pad),
            });
            if let Some(tr) = before.tracks.get(h.track_idx) {
                push_track(&tr.name);
            }
        }
    }

    // Merge adjacent spans within ~1.5 seconds into clean timeline highlight regions.
    raw_spans.sort_by_key(|s| s.start);
    let merge_gap = u64::from(after.sample_rate_hz) * 3 / 2;
    let mut merged: Vec<RenderSpan> = Vec::new();
    for s in raw_spans {
        if let Some(last) = merged.last_mut() {
            if s.start <= last.end.saturating_add(merge_gap) {
                last.end = last.end.max(s.end);
                continue;
            }
        }
        merged.push(s);
    }

    let bounding_span = if merged.is_empty() {
        None
    } else {
        let raw_start = merged.first().map(|s| s.start).unwrap_or(0);
        let raw_end = merged.last().map(|s| s.end).unwrap_or(after.total_frames);
        let snapped_start = after.snap_frame_to_bar(raw_start);
        let snapped_end = after
            .next_bar_after(raw_end.saturating_sub(1))
            .min(after.total_frames)
            .max(snapped_start.saturating_add(u64::from(after.sample_rate_hz)));
        Some(RenderSpan {
            start: snapped_start,
            end: snapped_end.min(after.total_frames),
        })
    };

    AiEditHighlight {
        changed_note_addresses,
        changed_hit_addresses,
        changed_spans: merged,
        bounding_span,
        changed_tracks: track_set,
        added_lines: diff.added,
        removed_lines: diff.removed,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AbSide {
    Before,
    After,
}

/// Pre-compiled Before/After snapshot pair for zero-stop A/B auditioning.
#[derive(Clone)]
pub struct AbComparison {
    pub label: String,
    pub before_source: String,
    pub before_files: BTreeMap<String, String>,
    pub before_project: ProjectData,
    pub after_source: String,
    pub after_files: BTreeMap<String, String>,
    pub after_project: ProjectData,
    pub active_side: AbSide,
    pub highlight: AiEditHighlight,
}

/// Measured audio telemetry for the currently focused loop or playhead window.
#[derive(Clone, Debug)]
pub struct AudioRegionSnapshot {
    pub span: RenderSpan,
    pub bar_span_label: String,
    pub rms_dbfs: f64,
    pub peak_dbfs: f64,
    pub crest_db: f64,
    pub stereo_width_pct: f64,
    pub low_pct: f64,
    pub mid_pct: f64,
    pub high_pct: f64,
    pub track_activity: Vec<(String, usize)>,
    pub elapsed_ms: u64,
}

/// Render up to 10 seconds of the focused span (`loop_range` or 4 bars around
/// `playhead_frame`) using pure `DspEngine` and compute objective level, stereo,
/// and 3-band spectral telemetry so the AI agent can "hear" the section numerically.
pub fn measure_region_audio(
    project: &ProjectData,
    loop_range: Option<RenderSpan>,
    playhead_frame: u64,
) -> Result<AudioRegionSnapshot, String> {
    let started = Instant::now();
    let rate = f64::from(project.sample_rate_hz.max(1));
    let max_frames = (project.sample_rate_hz as u64) * 10; // cap at 10s for instant response
    let raw_span = if let Some(lr) = loop_range {
        RenderSpan {
            start: lr.start.min(project.total_frames.saturating_sub(1)),
            end: lr.end.min(project.total_frames),
        }
    } else {
        let start = project.snap_frame_to_bar(playhead_frame);
        let default_len = (project.sample_rate_hz as u64) * 6;
        RenderSpan {
            start,
            end: start.saturating_add(default_len).min(project.total_frames),
        }
    };
    let span = RenderSpan {
        start: raw_span.start,
        end: raw_span
            .end
            .min(raw_span.start.saturating_add(max_frames))
            .min(project.total_frames),
    };
    if span.end <= span.start {
        return Err("empty focus span for audio snapshot".into());
    }

    let mut engine = DspEngine::new_artifact_with_limits(&project.plan, &project.limits)
        .map_err(|e| format!("audio snapshot init failed: {e}"))?;
    let ch = project.channels.max(1);
    let mut samples: Vec<f64> = Vec::with_capacity((span.end - span.start) as usize * ch);
    let mut pos = span.start;
    while pos < span.end {
        let next = (pos + 1024).min(span.end);
        let chunk = RenderSpan {
            start: pos,
            end: next,
        };
        let res = if span.start > 0 {
            engine.render_preview_chunk(chunk, |s| {
                samples.extend_from_slice(s);
                Ok(())
            })
        } else {
            engine.render_chunk(chunk, |s| {
                samples.extend_from_slice(s);
                Ok(())
            })
        };
        res.map_err(|e| format!("audio snapshot render failed: {e}"))?;
        pos = next;
    }

    // Simple 1-pole crossovers at 250 Hz and 4000 Hz on the mono sum for fast
    // 3-band spectral balance (pure Rust, zero FFT dependency).
    let alpha_lo = 1.0 - (-2.0 * std::f64::consts::PI * 250.0 / rate).exp();
    let alpha_hi = 1.0 - (-2.0 * std::f64::consts::PI * 4000.0 / rate).exp();
    let mut lp_lo = 0.0_f64;
    let mut lp_hi = 0.0_f64;

    let mut sum_sq = 0.0_f64;
    let mut peak = 0.0_f64;
    let mut mid_sq = 0.0_f64;
    let mut side_sq = 0.0_f64;
    let mut low_sq = 0.0_f64;
    let mut mid_band_sq = 0.0_f64;
    let mut high_sq = 0.0_f64;
    let frame_count = samples.len() / ch;

    for f in 0..frame_count {
        let l = samples[f * ch];
        let r = if ch >= 2 { samples[f * ch + 1] } else { l };
        sum_sq += 0.5 * (l * l + r * r);
        peak = peak.max(l.abs()).max(r.abs());
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r);
        mid_sq += mid * mid;
        side_sq += side * side;

        lp_lo += alpha_lo * (mid - lp_lo);
        lp_hi += alpha_hi * (mid - lp_hi);
        let low = lp_lo;
        let mid_b = lp_hi - lp_lo;
        let high = mid - lp_hi;
        low_sq += low * low;
        mid_band_sq += mid_b * mid_b;
        high_sq += high * high;
    }

    let rms = (sum_sq / frame_count.max(1) as f64).sqrt();
    let to_db = |v: f64| {
        if v <= 1e-9 {
            -120.0
        } else {
            20.0 * v.log10()
        }
    };
    let rms_dbfs = to_db(rms);
    let peak_dbfs = to_db(peak);
    let crest_db = (peak_dbfs - rms_dbfs).max(0.0);
    let stereo_width_pct = if mid_sq + side_sq > 1e-12 {
        (side_sq.sqrt() / (mid_sq.sqrt() + side_sq.sqrt())) * 200.0
    } else {
        0.0
    }
    .clamp(0.0, 100.0);

    let total_band = (low_sq + mid_band_sq + high_sq).max(1e-12);
    let low_pct = (low_sq / total_band) * 100.0;
    let mid_pct = (mid_band_sq / total_band) * 100.0;
    let high_pct = (high_sq / total_band) * 100.0;

    // Count active notes + hits per track inside `span`.
    let mut per_track: BTreeMap<String, usize> = BTreeMap::new();
    for n in &project.notes {
        if n.off_frame > span.start && n.on_frame < span.end {
            if let Some(tr) = project.tracks.get(n.track_idx) {
                *per_track.entry(tr.name.clone()).or_insert(0) += 1;
            }
        }
    }
    for h in &project.hits {
        if h.on_frame >= span.start && h.on_frame < span.end {
            if let Some(tr) = project.tracks.get(h.track_idx) {
                *per_track.entry(tr.name.clone()).or_insert(0) += 1;
            }
        }
    }

    let bar_span_label = format!(
        "{}–{} ({}–{})",
        project.format_bar_position(span.start),
        project.format_bar_position(span.end),
        format_time(span.start, project.sample_rate_hz),
        format_time(span.end, project.sample_rate_hz),
    );

    Ok(AudioRegionSnapshot {
        span,
        bar_span_label,
        rms_dbfs,
        peak_dbfs,
        crest_db,
        stereo_width_pct,
        low_pct,
        mid_pct,
        high_pct,
        track_activity: per_track.into_iter().collect(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// Snapshot of everything the user currently sees & selected in Studio, fed into
/// the agent prompt so human and AI literally look at the exact same musical state.
#[derive(Clone, Debug)]
pub struct SharedFocusContext {
    pub entry_path: PathBuf,
    pub project_root: PathBuf,
    pub title: String,
    pub sample_rate_hz: u32,
    pub total_frames: u64,
    pub playhead_bar: String,
    pub playhead_time: String,
    pub loop_label: Option<String>,
    pub selected_track: Option<String>,
    pub selected_notes_desc: Vec<String>,
    pub selected_node: Option<String>,
    pub muted_tracks: Vec<String>,
    pub solo_tracks: Vec<String>,
    pub mounted_plugins: Vec<String>,
    pub open_pins: Vec<ReviewPin>,
    pub audio_snapshot: Option<AudioRegionSnapshot>,
    pub analysis: Option<AnalysisSummary>,
    pub recent_chat: Vec<ChatMessage>,
}

impl SharedFocusContext {
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        project: &ProjectData,
        playhead_frame: u64,
        loop_range: Option<RenderSpan>,
        selected_notes: &HashSet<String>,
        selected_node_id: Option<&str>,
        muted_tracks: &HashSet<String>,
        solo_tracks: &HashSet<String>,
        plugin_slots: &[PluginSlotSummary],
        pins: &[ReviewPin],
        audio_snapshot: Option<&AudioRegionSnapshot>,
        analysis: Option<&AnalysisSummary>,
        recent_chat: &[ChatMessage],
    ) -> Self {
        let playhead_bar = project.format_bar_position(playhead_frame);
        let playhead_time = format_time(playhead_frame, project.sample_rate_hz);
        let loop_label = loop_range.map(|lr| {
            format!(
                "{}–{} ({}–{})",
                project.format_bar_position(lr.start),
                project.format_bar_position(lr.end),
                format_time(lr.start, project.sample_rate_hz),
                format_time(lr.end, project.sample_rate_hz),
            )
        });

        let mut selected_notes_desc = Vec::new();
        let mut selected_track = None;
        for n in &project.notes {
            if selected_notes.contains(&n.address) {
                let tr = project
                    .tracks
                    .get(n.track_idx)
                    .map(|t| t.name.as_str())
                    .unwrap_or("?");
                if selected_track.is_none() {
                    selected_track = Some(tr.to_owned());
                }
                if selected_notes_desc.len() < 16 {
                    selected_notes_desc.push(format!(
                        "{} @ {} {} (vel {:.2}, path={})",
                        tr,
                        project.format_bar_position(n.on_frame),
                        midi_to_pitch_symbol(n.midi_pitch.round() as i32),
                        n.velocity,
                        n.source_path.join(".")
                    ));
                }
            }
        }
        if selected_notes.len() > 16 {
            selected_notes_desc.push(format!(
                "... +{} more selected notes",
                selected_notes.len() - 16
            ));
        }

        let mounted_plugins = plugin_slots
            .iter()
            .map(|s| {
                let tgt = match &s.target {
                    SlotTarget::TrackInstrument(n) => format!("{n} Inst"),
                    SlotTarget::NodeInsert(n) => format!("{n} FX"),
                    SlotTarget::MasterInsert => "Master FX".into(),
                };
                format!(
                    "[{}] {} on {tgt}{}",
                    s.descriptor.format.label(),
                    s.descriptor.name,
                    if s.bypassed { " (bypassed)" } else { "" }
                )
            })
            .collect();

        let open_pins = pins.iter().filter(|p| !p.resolved).cloned().collect();

        let mut muted: Vec<String> = muted_tracks.iter().cloned().collect();
        muted.sort();
        let mut solo: Vec<String> = solo_tracks.iter().cloned().collect();
        solo.sort();

        Self {
            entry_path: project.entry_path.clone(),
            project_root: project.project_root.clone(),
            title: project.title.clone(),
            sample_rate_hz: project.sample_rate_hz,
            total_frames: project.total_frames,
            playhead_bar,
            playhead_time,
            loop_label,
            selected_track,
            selected_notes_desc,
            selected_node: selected_node_id.map(str::to_owned),
            muted_tracks: muted,
            solo_tracks: solo,
            mounted_plugins,
            open_pins,
            audio_snapshot: audio_snapshot.cloned(),
            analysis: analysis.cloned(),
            recent_chat: recent_chat.iter().rev().take(6).rev().cloned().collect(),
        }
    }
}

/// Build the structured collaboration prompt passed to the local CLI agent (or
/// copied to clipboard via `Copy Context`).
pub fn build_agent_prompt(ctx: &SharedFocusContext, user_instruction: &str) -> String {
    let mut out = String::new();
    out.push_str("You are co-producing a MaaC (Music as a Code) project live alongside the user inside MaaC Studio.\n");
    out.push_str(&format!(
        "Project file: {}\nProject dir: {}\nTitle: {} ({} Hz, {:.1}s)\n",
        ctx.entry_path.display(),
        ctx.project_root.display(),
        ctx.title,
        ctx.sample_rate_hz,
        ctx.total_frames as f64 / f64::from(ctx.sample_rate_hz.max(1)),
    ));
    out.push_str("\n## Shared Studio View (What the user is looking at right now)\n");
    out.push_str(&format!(
        "- Playhead: {} ({})\n",
        ctx.playhead_bar, ctx.playhead_time
    ));
    if let Some(loop_lbl) = &ctx.loop_label {
        out.push_str(&format!("- Active Loop: {loop_lbl}\n"));
    }
    if let Some(tr) = &ctx.selected_track {
        out.push_str(&format!("- Focused Track: {tr}\n"));
    }
    if let Some(node) = &ctx.selected_node {
        out.push_str(&format!("- Selected Mixer/FX Node: {node}\n"));
    }
    if !ctx.muted_tracks.is_empty() {
        out.push_str(&format!(
            "- Muted Tracks: {}\n",
            ctx.muted_tracks.join(", ")
        ));
    }
    if !ctx.solo_tracks.is_empty() {
        out.push_str(&format!("- Solo Tracks: {}\n", ctx.solo_tracks.join(", ")));
    }
    if !ctx.mounted_plugins.is_empty() {
        out.push_str(&format!(
            "- External AU/CLAP/VST3 Plugins: {}\n",
            ctx.mounted_plugins.join("; ")
        ));
    }
    if !ctx.selected_notes_desc.is_empty() {
        out.push_str("- Selected Notes:\n");
        for line in &ctx.selected_notes_desc {
            out.push_str(&format!("  - {line}\n"));
        }
    }

    if let Some(snap) = &ctx.audio_snapshot {
        out.push_str("\n## Focused Audio Telemetry (Measured from current MaaC render)\n");
        out.push_str(&format!(
            "- Span: {} (frames {}..{})\n- RMS: {:.1} dBFS | Peak: {:.1} dBFS | Crest: {:.1} dB | Stereo Width: {:.0}%\n- Spectral Energy: Low(<250Hz) {:.0}% | Mid(250Hz-4kHz) {:.0}% | High(>4kHz) {:.0}%\n",
            snap.bar_span_label,
            snap.span.start,
            snap.span.end,
            snap.rms_dbfs,
            snap.peak_dbfs,
            snap.crest_db,
            snap.stereo_width_pct,
            snap.low_pct,
            snap.mid_pct,
            snap.high_pct,
        ));
        if !snap.track_activity.is_empty() {
            let act: Vec<String> = snap
                .track_activity
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            out.push_str(&format!("- Active events in span: {}\n", act.join(", ")));
        }
    }

    if let Some(an) = &ctx.analysis {
        out.push_str("\n## Latest `maac analyze` Summary\n");
        if let Some(lufs) = an.integrated_lufs {
            out.push_str(&format!("- Integrated Loudness: {lufs:.1} LUFS"));
            if let Some(tp) = an.true_peak_dbtp {
                out.push_str(&format!(" | True Peak: {tp:.1} dBTP"));
            }
            out.push('\n');
        }
        if !an.findings.is_empty() {
            out.push_str("- Findings:\n");
            for f in an.findings.iter().take(6) {
                out.push_str(&format!(
                    "  - [{}] {}: {}\n",
                    f.severity, f.source, f.message
                ));
            }
        }
    }

    if !ctx.open_pins.is_empty() {
        out.push_str("\n## Open Timeline Review Pins\n");
        for pin in &ctx.open_pins {
            let tr = pin.track.as_deref().unwrap_or("all");
            out.push_str(&format!(
                "- [Pin #{}] {} ({tr}): {}\n",
                pin.id, pin.bar_label, pin.text
            ));
        }
    }

    if !ctx.recent_chat.is_empty() {
        out.push_str("\n## Recent Collaboration History\n");
        for msg in &ctx.recent_chat {
            let who = match msg.role {
                ChatRole::User => "User",
                ChatRole::Agent => "Agent",
                ChatRole::System => "System",
            };
            let snippet: String = msg.text.chars().take(240).collect();
            out.push_str(&format!("- {who}: {snippet}\n"));
        }
    }

    out.push_str("\n## Editing Guidelines\n");
    out.push_str(&format!(
        "- Edit `{}` directly on disk using valid MaaC v1 syntax, keeping changes minimal and musical.\n",
        ctx.entry_path.display()
    ));
    out.push_str("- Preserve existing comments and unrelated sections.\n");
    out.push_str("- If you resolve any Open Timeline Review Pins, include `[RESOLVED #<id>]` in your reply.\n");
    out.push_str("- Keep your final reply concise (2-5 bullet points) explaining what you changed and which bars to listen to.\n");

    out.push_str("\n## User Request\n");
    out.push_str(user_instruction.trim());
    out.push('\n');
    out
}

#[derive(Clone)]
pub struct AgentTurnOutcome {
    pub reply_text: String,
    pub elapsed_ms: u64,
    pub resolved_pins: Vec<u64>,
    pub updated_project: Option<(String, ProjectData, AiEditHighlight)>,
    pub before_files: BTreeMap<String, String>,
    pub after_files: BTreeMap<String, String>,
    pub diff: DiffSummary,
    pub compile_error: Option<String>,
}

impl std::fmt::Debug for AgentTurnOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentTurnOutcome")
            .field("elapsed_ms", &self.elapsed_ms)
            .field("resolved_pins", &self.resolved_pins)
            .field("has_edit", &self.updated_project.is_some())
            .field("diff_added", &self.diff.added)
            .field("diff_removed", &self.diff.removed)
            .field("compile_error", &self.compile_error)
            .finish()
    }
}

/// Result of comparing local `.maac` bundle files on disk after an agent turn.
pub struct AgentDiskEvaluation {
    pub updated_project: Option<(String, ProjectData, AiEditHighlight)>,
    pub after_files: BTreeMap<String, String>,
    pub diff: DiffSummary,
    pub compile_error: Option<String>,
}

/// Inspect all local `.maac` files in `before_files` on disk after an agent
/// turn, compiling and computing a multi-file diff whenever any local module
/// changed.
pub fn evaluate_agent_disk_changes(
    before_project: &ProjectData,
    before_source: &str,
    before_files: &BTreeMap<String, String>,
) -> AgentDiskEvaluation {
    let mut after_disk_files = BTreeMap::new();
    for logical_path in before_files.keys() {
        let disk_path = bundle_source_disk_path(before_project, logical_path);
        if let Ok(content) = std::fs::read_to_string(&disk_path) {
            after_disk_files.insert(logical_path.clone(), content);
        }
    }

    if &after_disk_files == before_files {
        return AgentDiskEvaluation {
            updated_project: None,
            after_files: after_disk_files,
            diff: DiffSummary::default(),
            compile_error: None,
        };
    }

    let after_source = after_disk_files
        .get(&before_project.bundle.entry)
        .cloned()
        .unwrap_or_else(|| before_source.to_owned());

    match load_and_compile(&before_project.entry_path) {
        Ok(after_proj) => {
            let mut after_files = after_proj.bundle.sources.clone();
            after_files
                .entry(after_proj.bundle.entry.clone())
                .or_insert_with(|| after_source.clone());
            let diff = compute_bundle_diff(&after_proj.bundle.entry, before_files, &after_files, 2);
            let highlight = diff_projects_for_highlight(
                before_project,
                &after_proj,
                before_source,
                &after_source,
            );
            AgentDiskEvaluation {
                updated_project: Some((after_source, after_proj, highlight)),
                after_files,
                diff,
                compile_error: None,
            }
        }
        Err(err) => {
            let diff = compute_bundle_diff(
                &before_project.bundle.entry,
                before_files,
                &after_disk_files,
                2,
            );
            AgentDiskEvaluation {
                updated_project: None,
                after_files: after_disk_files,
                diff,
                compile_error: Some(err),
            }
        }
    }
}

/// Run one non-interactive turn against a local agent CLI (`claude`, `agy`,
/// `codex`, `gemini`) on a background thread, then check & compile any `.maac`
/// edit it wrote across the project's local `.maac` bundle files.
pub fn run_agent_turn(
    agent: &DetectedAgent,
    before_project: &ProjectData,
    before_source: &str,
    prompt: &str,
) -> Result<AgentTurnOutcome, String> {
    // Ensure the current in-memory source is saved to disk so the CLI sees the exact state.
    std::fs::write(&before_project.entry_path, before_source).map_err(|e| {
        format!(
            "failed to sync {} before agent run: {e}",
            before_project.entry_path.display()
        )
    })?;

    // Snapshot ALL local `.maac` files in the bundle (entry + imported modules).
    let before_files = snapshot_bundle_maac_sources(before_project, Some(before_source));

    let (reply_text, elapsed_ms) =
        maac_workbench::agent::run_cli_agent_prompt(agent, &before_project.project_root, prompt)?;
    let resolved_pins = extract_resolved_pin_ids(&reply_text);

    // Check if the agent modified ANY local `.maac` file in the bundle on disk.
    let eval = evaluate_agent_disk_changes(before_project, before_source, &before_files);

    Ok(AgentTurnOutcome {
        reply_text,
        elapsed_ms,
        resolved_pins,
        updated_project: eval.updated_project,
        before_files,
        after_files: eval.after_files,
        diff: eval.diff,
        compile_error: eval.compile_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_and_compile;

    #[test]
    fn collab_sidecar_roundtrips_pins_and_chat() {
        let dir = std::env::temp_dir().join("maac_studio_collab_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = dir.join("song.maac");

        let file = CollabFile {
            version: 1,
            next_pin_id: 2,
            pins: vec![ReviewPin {
                id: 1,
                frame: 96_000,
                end_frame: Some(192_000),
                bar_label: "Bar 3.1".into(),
                track: Some("drums".into()),
                text: "Add snare fill before chorus".into(),
                resolved: false,
                created_by: PinAuthor::Human,
            }],
            chat: vec![ChatMessage {
                role: ChatRole::User,
                text: "Make the chorus punchier".into(),
                detail: None,
            }],
        };
        save_collab_file(&entry, &file).unwrap();
        let loaded = load_collab_file(&entry).unwrap().expect("collab file");
        assert_eq!(loaded.pins.len(), 1);
        assert_eq!(loaded.pins[0].text, "Add snare fill before chorus");
        assert_eq!(loaded.chat.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn measures_audio_telemetry_and_diffs_edits_on_hello() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let hello = manifest.join("../examples/hello.maac");
        let proj = load_and_compile(&hello).expect("load hello");

        let snap = measure_region_audio(
            &proj,
            Some(RenderSpan {
                start: 0,
                end: 48_000 * 2,
            }),
            0,
        )
        .expect("measure audio snapshot");
        assert!(
            snap.rms_dbfs > -60.0 && snap.rms_dbfs < 0.0,
            "rms={}",
            snap.rms_dbfs
        );
        assert!(snap.peak_dbfs > -40.0);
        let band_sum = snap.low_pct + snap.mid_pct + snap.high_pct;
        assert!((band_sum - 100.0).abs() < 1.0, "band_sum={band_sum}");
        assert!(!snap.track_activity.is_empty());

        // Simulate an AI edit changing pitch C3 -> D3 in hello.maac
        let before_src = proj.bundle.sources.get(&proj.bundle.entry).unwrap().clone();
        let after_src = before_src.replacen("C3", "D3", 1);
        let mut edited_bundle = (*proj.bundle).clone();
        edited_bundle
            .sources
            .insert(edited_bundle.entry.clone(), after_src.clone());
        let after_proj = crate::project::load_from_bundle(
            proj.entry_path.clone(),
            proj.project_root.clone(),
            edited_bundle,
        )
        .expect("compile edited hello");

        let hl = diff_projects_for_highlight(&proj, &after_proj, &before_src, &after_src);
        assert!(
            !hl.changed_note_addresses.is_empty(),
            "expected changed notes"
        );
        assert!(hl.bounding_span.is_some());
        assert_eq!(hl.added_lines, 1);
        assert_eq!(hl.removed_lines, 1);

        let ctx = SharedFocusContext::capture(
            &proj,
            0,
            Some(snap.span),
            &HashSet::new(),
            None,
            &HashSet::new(),
            &HashSet::new(),
            &[],
            &[ReviewPin {
                id: 7,
                frame: 0,
                end_frame: None,
                bar_label: "Bar 1.1".into(),
                track: Some("piano".into()),
                text: "Brighten chord voicing".into(),
                resolved: false,
                created_by: PinAuthor::Human,
            }],
            Some(&snap),
            None,
            &[],
        );
        let prompt = build_agent_prompt(&ctx, "Resolve pin #7");
        assert!(prompt.contains("[Pin #7]"));
        assert!(prompt.contains("Focused Audio Telemetry"));
        assert_eq!(
            extract_resolved_pin_ids("Done! [RESOLVED #7] and [resolved #12]."),
            vec![7, 12]
        );
    }

    #[test]
    fn multi_file_bundle_detects_imported_module_edits_and_reverts_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "maac_studio_multifile_collab_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let part_v1 = r#"maac 1;
library part { version = "1"; }
pattern riff {
  length = 2q;
  note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 0.8; }
}
"#;
        let part_path = dir.join("part.maac");
        std::fs::write(&part_path, part_v1).unwrap();

        let hash_v1 = maac::bundle::sha256_digest(part_v1.as_bytes());
        let song_v1 = format!(
            r#"maac 1;
import part {{ path = "part.maac"; hash = "{hash_v1}"; }}
project p {{ score = [0q, 2q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &s:out; tail = 0s; }}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
node s {{ type = "core.sine/1"; }}
track notes {{ target = &s:events; }}
place play {{ pattern = &part.riff; track = &notes; at = 0q; }}
"#
        );
        let song_path = dir.join("song.maac");
        std::fs::write(&song_path, &song_v1).unwrap();

        let before_proj = load_and_compile(&song_path).expect("compile multi-file v1");
        let before_files = snapshot_bundle_maac_sources(&before_proj, Some(&song_v1));
        assert!(before_files.contains_key("part.maac"));

        // 1. Agent edits ONLY imported `part.maac` without updating `song.maac` hash:
        //    must be detected as a change (compile error due to hash mismatch), NOT "no edits".
        let part_v2 = part_v1.replace("pitch = C4;", "pitch = D4;");
        std::fs::write(&part_path, &part_v2).unwrap();
        let err_eval = evaluate_agent_disk_changes(&before_proj, &song_v1, &before_files);
        assert!(err_eval.updated_project.is_none());
        assert!(
            err_eval.compile_error.is_some(),
            "expected hash-mismatch compile error when imported part.maac changed"
        );
        assert!(!err_eval.diff.is_empty());
        assert!(err_eval
            .diff
            .hunks
            .iter()
            .any(|h| h.header.contains("part.maac")));

        // 2. Agent also updates hash in `song.maac` so the project compiles:
        //    must produce updated_project + multi-file diff + complete before/after snapshots.
        let hash_v2 = maac::bundle::sha256_digest(part_v2.as_bytes());
        let song_v2 = song_v1.replace(&hash_v1, &hash_v2);
        std::fs::write(&song_path, &song_v2).unwrap();
        let ok_eval = evaluate_agent_disk_changes(&before_proj, &song_v1, &before_files);
        assert!(
            ok_eval.compile_error.is_none(),
            "unexpected compile error: {:?}",
            ok_eval.compile_error
        );
        let (after_src, after_proj, highlight) =
            ok_eval.updated_project.expect("updated multi-file project");
        assert_eq!(after_src, song_v2);
        assert!(ok_eval
            .diff
            .hunks
            .iter()
            .any(|h| h.header.contains("part.maac")));
        assert!(highlight.added_lines >= 2);
        assert!(highlight.removed_lines >= 2);

        // 3. Reverting the A/B edit must restore BOTH `song.maac` and `part.maac` on disk.
        let ab = AbComparison {
            label: "Transpose riff".into(),
            before_source: song_v1.clone(),
            before_files,
            before_project: before_proj,
            after_source: song_v2,
            after_files: ok_eval.after_files,
            after_project: after_proj,
            active_side: AbSide::After,
            highlight,
        };
        revert_ab_files_to_disk(&ab).expect("revert multi-file edit");
        assert_eq!(std::fs::read_to_string(&song_path).unwrap(), song_v1);
        assert_eq!(std::fs::read_to_string(&part_path).unwrap(), part_v1);
        load_and_compile(&song_path).expect("reverted multi-file project compiles");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
