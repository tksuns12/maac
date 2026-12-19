//! Interactive iced Canvas for the bar/region ruler, editable piano roll,
//! drum strip, checkpoint frontier, playhead, and draggable bar-snapped loop.

mod draw;
mod geometry;
mod interaction;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::time::Instant;

use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry};
use iced::{Color, Point, Rectangle, Renderer, Size, Theme};
use maac::dsp::RenderSpan;

use crate::collab::{AiEditHighlight, ReviewPin};
use crate::midi::RecordedNote;
use crate::project::{ProjectData, RollHit, RollNote};

pub const RULER_HEIGHT: f32 = 38.0;
pub const PIANO_GUTTER_WIDTH: f32 = 44.0;
const CHORD_TRACK_HEIGHT: f32 = 24.0;
const VELOCITY_LANE_HEIGHT: f32 = 54.0;
const AUTO_LANE_HEIGHT: f32 = 64.0;
const AUDIO_LANE_HEIGHT: f32 = 58.0;
const DRUM_STRIP_HEIGHT: f32 = 56.0;
const CHECKPOINT_BAR_HEIGHT: f32 = 5.0;

pub const TRACK_PALETTE: [Color; 10] = [
    Color::from_rgb(0.29, 0.66, 0.97), // sky blue
    Color::from_rgb(0.94, 0.49, 0.29), // warm coral
    Color::from_rgb(0.22, 0.79, 0.51), // emerald
    Color::from_rgb(0.66, 0.45, 0.96), // violet
    Color::from_rgb(0.92, 0.70, 0.22), // amber
    Color::from_rgb(0.92, 0.37, 0.53), // rose
    Color::from_rgb(0.17, 0.77, 0.80), // cyan
    Color::from_rgb(0.53, 0.80, 0.24), // lime
    Color::from_rgb(0.43, 0.51, 0.96), // indigo
    Color::from_rgb(0.94, 0.60, 0.43), // peach
];

pub fn track_color(index: usize) -> Color {
    TRACK_PALETTE[index % TRACK_PALETTE.len()]
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScaleKind {
    #[default]
    Off,
    Major,
    Minor,
    PentatonicMajor,
    PentatonicMinor,
    Dorian,
}

impl ScaleKind {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Major,
            Self::Major => Self::Minor,
            Self::Minor => Self::PentatonicMajor,
            Self::PentatonicMajor => Self::PentatonicMinor,
            Self::PentatonicMinor => Self::Dorian,
            Self::Dorian => Self::Off,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Scale",
            Self::Major => "Maj",
            Self::Minor => "Min",
            Self::PentatonicMajor => "Pent",
            Self::PentatonicMinor => "MinP",
            Self::Dorian => "Dor",
        }
    }

    pub fn intervals(self) -> &'static [u8] {
        match self {
            Self::Off => &[],
            Self::Major => &[0, 2, 4, 5, 7, 9, 11],
            Self::Minor => &[0, 2, 3, 5, 7, 8, 10],
            Self::PentatonicMajor => &[0, 2, 4, 7, 9],
            Self::PentatonicMinor => &[0, 3, 5, 7, 10],
            Self::Dorian => &[0, 2, 3, 5, 7, 9, 10],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScaleGuide {
    /// Pitch class root `0..=11` (`0 = C`, `9 = A`, etc.)
    pub root: u8,
    pub kind: ScaleKind,
}

impl ScaleGuide {
    pub const ROOT_NAMES: [&'static str; 12] = [
        "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
    ];

    pub fn is_active(self) -> bool {
        self.kind != ScaleKind::Off
    }

    pub fn root_name(self) -> &'static str {
        Self::ROOT_NAMES[(self.root % 12) as usize]
    }

    pub fn contains_midi(self, midi: i32) -> bool {
        if !self.is_active() {
            return true;
        }
        let pc = ((midi - i32::from(self.root)).rem_euclid(12)) as u8;
        self.kind.intervals().contains(&pc)
    }

    pub fn is_tonic(self, midi: i32) -> bool {
        self.is_active() && (midi.rem_euclid(12) as u8) == (self.root % 12)
    }

    /// Snap a MIDI pitch to the nearest in-scale note when the guide is active.
    pub fn snap_midi(self, midi: i32) -> i32 {
        let clamped = midi.clamp(12, 119);
        if !self.is_active() || self.contains_midi(clamped) {
            return clamped;
        }
        for delta in 1..=6 {
            if clamped + delta <= 119 && self.contains_midi(clamped + delta) {
                return clamped + delta;
            }
            if clamped - delta >= 12 && self.contains_midi(clamped - delta) {
                return clamped - delta;
            }
        }
        clamped
    }
}

#[derive(Clone, Debug)]
pub enum TimelineAction {
    Seek(u64),
    SetLoop(Option<RenderSpan>),
    LoopRegion(RenderSpan),
    SelectNote(Option<String>),
    ToggleSelectNote(String),
    SelectNotesBox(Vec<String>),
    AddNoteAt {
        frame: u64,
        midi_pitch: i32,
    },
    SelectHit(String),
    SelectHarmonyChord {
        harmony_id: String,
        entry_index: usize,
    },
    SelectAudioClip(Option<String>),
    MoveAudioClip {
        clip_id: String,
        new_at_seconds: f64,
    },
    TrimAudioClipLeft {
        clip_id: String,
        new_at_seconds: f64,
        new_source_start: u64,
    },
    TrimAudioClipRight {
        clip_id: String,
        new_source_end: u64,
    },
    DragHitVelocity {
        source_path: Vec<String>,
        velocity: f32,
    },
    AddHitAt {
        frame: u64,
        velocity: f32,
    },
    SelectAutoPoint {
        lane_idx: usize,
        point_idx: usize,
    },
    DragAutoPointValue {
        lane_idx: usize,
        point_idx: usize,
        value: f32,
    },
    AddAutoPoint {
        lane_idx: usize,
        frame: u64,
        value: f32,
    },
    DragNotePitch {
        source_path: Vec<String>,
        delta_semitones: i32,
    },
    DragNoteTiming {
        source_path: Vec<String>,
        delta_quarter_16ths: i64,
    },
    DragNoteDuration {
        source_path: Vec<String>,
        delta_quarter_16ths: i64,
    },
    DragNoteVelocity {
        source_path: Vec<String>,
        velocity: f32,
        track_idx: usize,
        midi: u8,
    },
    Zoom {
        delta: f32,
        anchor: f32,
    },
    Pan(f32),
    JumpToPin(u64),
    AuditionPitch {
        track_idx: Option<usize>,
        midi: u8,
        velocity: f32,
    },
}

#[derive(Clone, Debug)]
enum NoteDragMode {
    Move,
    ResizeRight,
}

#[derive(Clone, Debug)]
struct NoteDrag {
    source_path: Vec<String>,
    track_idx: usize,
    mode: NoteDragMode,
    start_pos: Point,
    current_pos: Point,
    orig_midi: f32,
    orig_velocity: f32,
    last_audition_midi: u8,
    orig_on: u64,
    orig_off: u64,
    moved: bool,
}

#[derive(Clone, Debug)]
struct VelDrag {
    source_path: Vec<String>,
    track_idx: usize,
    midi: u8,
    on_frame: u64,
    current_vel: f32,
    moved: bool,
}

#[derive(Clone, Debug)]
struct HitDrag {
    source_path: Vec<String>,
    start_pos: Point,
    current_pos: Point,
    orig_on: u64,
    orig_velocity: f32,
    moved: bool,
}

#[derive(Clone, Debug)]
pub(super) struct AutoPointDrag {
    pub lane_idx: usize,
    pub point_idx: usize,
    pub start_pos: Point,
    pub current_pos: Point,
    pub moved: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AudioClipDragMode {
    Move,
    TrimLeft,
    TrimRight,
}

#[derive(Clone, Debug)]
pub(super) struct AudioClipDrag {
    pub clip_id: String,
    pub mode: AudioClipDragMode,
    pub start_x: f32,
    pub current_x: f32,
    pub orig_start_frame: u64,
    pub orig_end_frame: u64,
    pub orig_source_start: u64,
    pub orig_source_end: u64,
    pub asset_frames: u64,
    pub asset_rate: u32,
    pub speed: f32,
    pub moved: bool,
}

#[derive(Default)]
pub struct InteractionState {
    dragging_loop: Option<(u64, u64)>,
    drag_moved: bool,
    marquee: Option<(Point, Point)>,
    note_drag: Option<NoteDrag>,
    vel_drag: Option<VelDrag>,
    hit_drag: Option<HitDrag>,
    auto_drag: Option<AutoPointDrag>,
    audio_drag: Option<AudioClipDrag>,
    shift_held: bool,
    alt_held: bool,
    cmd_held: bool,
    last_ruler_click: Option<(Instant, f32)>,
    last_empty_click: Option<(Instant, Point)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ProjectIdentity {
    project_ptr: usize,
    notes_ptr: usize,
    notes_len: usize,
    hits_ptr: usize,
    hits_len: usize,
    bars_len: usize,
    regions_len: usize,
    audio_clips_len: usize,
    automations_len: usize,
    harmony_spans_len: usize,
    total_frames: u64,
    sample_rate_hz: u32,
    min_pitch_bits: u32,
    max_pitch_bits: u32,
    compile_ms: u64,
    source_ptr: usize,
    source_len: usize,
    plan_json_ptr: usize,
    sample_checksum: u64,
}

impl ProjectIdentity {
    fn from_project(proj: &ProjectData) -> Self {
        let (source_ptr, source_len) = proj
            .bundle
            .sources
            .get(&proj.bundle.entry)
            .map_or((0, 0), |s| (s.as_ptr() as usize, s.len()));
        let plan_json_ptr = proj
            .plan_json
            .as_ref()
            .map_or(0, |a| std::sync::Arc::as_ptr(a) as usize);

        // O(1) spot checksum over first/mid/last note & hit so even in-place
        // mutations in tests are detected cleanly without scanning every item.
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for idx in [0, proj.notes.len() / 2, proj.notes.len().saturating_sub(1)] {
            if let Some(n) = proj.notes.get(idx) {
                n.on_frame.hash(&mut h);
                n.off_frame.hash(&mut h);
                n.midi_pitch.to_bits().hash(&mut h);
                n.velocity.to_bits().hash(&mut h);
                n.address.hash(&mut h);
            }
        }
        for idx in [0, proj.hits.len() / 2, proj.hits.len().saturating_sub(1)] {
            if let Some(hit) = proj.hits.get(idx) {
                hit.on_frame.hash(&mut h);
                hit.velocity.to_bits().hash(&mut h);
                hit.address.hash(&mut h);
            }
        }

        Self {
            project_ptr: std::ptr::from_ref(proj) as usize,
            notes_ptr: proj.notes.as_ptr() as usize,
            notes_len: proj.notes.len(),
            hits_ptr: proj.hits.as_ptr() as usize,
            hits_len: proj.hits.len(),
            bars_len: proj.bars.len(),
            regions_len: proj.regions.len(),
            audio_clips_len: proj.audio_clips.len(),
            automations_len: proj.automations.len(),
            harmony_spans_len: proj.harmony.spans.len(),
            total_frames: proj.total_frames,
            sample_rate_hz: proj.sample_rate_hz,
            min_pitch_bits: proj.min_pitch.to_bits(),
            max_pitch_bits: proj.max_pitch.to_bits(),
            compile_ms: proj.compile_ms,
            source_ptr,
            source_len,
            plan_json_ptr,
            sample_checksum: h.finish(),
        }
    }
}

/// Precomputed per-project acceleration structure for `TimelineView`:
/// - `prefix_max_off` enables O(log N) binary-search culling of piano-roll note
///   intervals without ever dropping long sustained notes that start before `v0`.
/// - `join_edges` stores pre-resolved `(prev_idx, cur_idx)` pairs for slur/slide
///   arcs so drawing never allocates a `HashMap<&str, &RollNote>` per frame.
pub(super) struct ProjectIndex {
    identity: ProjectIdentity,
    notes_sorted: bool,
    hits_sorted: bool,
    prefix_max_off: Vec<u64>,
    pub(super) join_edges: Vec<(usize, usize)>,
}

impl ProjectIndex {
    fn build(proj: &ProjectData, identity: ProjectIdentity) -> Self {
        let notes_sorted = proj
            .notes
            .windows(2)
            .all(|w| w[0].on_frame <= w[1].on_frame);
        let hits_sorted = proj.hits.windows(2).all(|w| w[0].on_frame <= w[1].on_frame);

        let mut prefix_max_off = Vec::with_capacity(proj.notes.len());
        let mut running_max = 0_u64;
        let mut any_join = false;
        for note in &proj.notes {
            running_max = running_max.max(note.off_frame);
            prefix_max_off.push(running_max);
            if note.join_from.is_some() {
                any_join = true;
            }
        }

        let join_edges = if any_join {
            let addr_to_idx: HashMap<&str, usize> = proj
                .notes
                .iter()
                .enumerate()
                .map(|(idx, n)| (n.address.as_str(), idx))
                .collect();
            let mut edges = Vec::new();
            for (cur_idx, note) in proj.notes.iter().enumerate() {
                if let Some(prev_addr) = note.join_from.as_deref() {
                    if let Some(&prev_idx) = addr_to_idx.get(prev_addr) {
                        edges.push((prev_idx, cur_idx));
                    }
                }
            }
            edges
        } else {
            Vec::new()
        };

        Self {
            identity,
            notes_sorted,
            hits_sorted,
            prefix_max_off,
            join_edges,
        }
    }

    /// Return the slice range of `notes` that may overlap the visible window `[v0, v1]`.
    pub(super) fn visible_note_range(&self, notes: &[RollNote], v0: f64, v1: f64) -> Range<usize> {
        if !self.notes_sorted || notes.is_empty() || self.prefix_max_off.len() != notes.len() {
            return 0..notes.len();
        }
        let start = self
            .prefix_max_off
            .partition_point(|&max_off| (max_off as f64) < v0);
        let end = notes.partition_point(|n| (n.on_frame as f64) <= v1);
        start.min(end)..end
    }

    /// Return the slice range of `notes` whose onset (`on_frame`) lies in `[v0, v1]`.
    pub(super) fn visible_note_onset_range(
        &self,
        notes: &[RollNote],
        v0: f64,
        v1: f64,
    ) -> Range<usize> {
        if !self.notes_sorted || notes.is_empty() {
            return 0..notes.len();
        }
        let start = notes.partition_point(|n| (n.on_frame as f64) < v0);
        let end = notes.partition_point(|n| (n.on_frame as f64) <= v1);
        start.min(end)..end
    }

    /// Return the slice range of `hits` whose `on_frame` lies in `[v0, v1]`.
    pub(super) fn visible_hit_range(&self, hits: &[RollHit], v0: f64, v1: f64) -> Range<usize> {
        if !self.hits_sorted || hits.is_empty() {
            return 0..hits.len();
        }
        let start = hits.partition_point(|h| (h.on_frame as f64) < v0);
        let end = hits.partition_point(|h| (h.on_frame as f64) <= v1);
        start.min(end)..end
    }
}

fn hash_str_val(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn fingerprint_selected_notes(notes: &HashSet<String>) -> (usize, u64, u64) {
    let mut xor = 0_u64;
    let mut sum = 0_u64;
    for s in notes {
        let h = hash_str_val(s);
        xor ^= h;
        sum = sum.wrapping_add(h);
    }
    (notes.len(), xor, sum)
}

fn fingerprint_source_path(path: Option<&[String]>) -> u64 {
    let Some(parts) = path else {
        return 0;
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.len().hash(&mut h);
    for p in parts {
        p.hash(&mut h);
    }
    h.finish()
}

fn fingerprint_pins(pins: &[ReviewPin]) -> (usize, u64) {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in pins {
        p.id.hash(&mut h);
        p.frame.hash(&mut h);
        p.resolved.hash(&mut h);
    }
    (pins.len(), h.finish())
}

fn fingerprint_ai_highlight(hl: Option<&AiEditHighlight>) -> (usize, usize, u64) {
    let Some(hl) = hl else {
        return (0, 0, 0);
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for span in &hl.changed_spans {
        span.start.hash(&mut h);
        span.end.hash(&mut h);
    }
    let (n_len, n_xor, n_sum) = fingerprint_selected_notes(&hl.changed_note_addresses);
    n_len.hash(&mut h);
    n_xor.hash(&mut h);
    n_sum.hash(&mut h);
    (
        std::ptr::from_ref(hl) as usize,
        hl.changed_spans.len().wrapping_add(n_len),
        h.finish(),
    )
}

struct StaticCacheKey {
    width_bits: u32,
    height_bits: u32,
    zoom_bits: u32,
    scroll_bits: u32,
    project_id: ProjectIdentity,
    visible_tracks: Vec<bool>,
    audible_tracks: Vec<bool>,
    selected_notes_fp: (usize, u64, u64),
    selected_source_path_fp: u64,
    selected_hit_address: Option<String>,
    selected_audio_clip_id: Option<String>,
    selected_harmony_slot: Option<(String, usize)>,
    show_velocity: bool,
    show_automation: bool,
    active_auto_lane: usize,
    selected_auto_point: Option<(usize, usize)>,
    loop_range: Option<(u64, u64)>,
    scale_guide: ScaleGuide,
    review_pins_fp: (usize, u64),
    ai_highlight_fp: (usize, usize, u64),
}

impl StaticCacheKey {
    fn from_view(view: &TimelineView<'_>, size: Size, project_id: ProjectIdentity) -> Self {
        Self {
            width_bits: size.width.to_bits(),
            height_bits: size.height.to_bits(),
            zoom_bits: view.zoom.to_bits(),
            scroll_bits: view.scroll.to_bits(),
            project_id,
            visible_tracks: view.visible_tracks.to_vec(),
            audible_tracks: view.audible_tracks.clone(),
            selected_notes_fp: fingerprint_selected_notes(view.selected_notes),
            selected_source_path_fp: fingerprint_source_path(view.selected_source_path),
            selected_hit_address: view.selected_hit_address.map(str::to_owned),
            selected_audio_clip_id: view.selected_audio_clip_id.map(str::to_owned),
            selected_harmony_slot: view.selected_harmony_slot.map(|(h, i)| (h.to_owned(), i)),
            show_velocity: view.show_velocity,
            show_automation: view.show_automation,
            active_auto_lane: view.active_auto_lane,
            selected_auto_point: view.selected_auto_point,
            loop_range: view.loop_range.map(|r| (r.start, r.end)),
            scale_guide: view.scale_guide,
            review_pins_fp: fingerprint_pins(view.review_pins),
            ai_highlight_fp: fingerprint_ai_highlight(view.ai_highlight),
        }
    }

    fn matches(&self, view: &TimelineView<'_>, size: Size, project_id: ProjectIdentity) -> bool {
        self.width_bits == size.width.to_bits()
            && self.height_bits == size.height.to_bits()
            && self.zoom_bits == view.zoom.to_bits()
            && self.scroll_bits == view.scroll.to_bits()
            && self.project_id == project_id
            && self.visible_tracks.as_slice() == view.visible_tracks
            && self.audible_tracks.as_slice() == view.audible_tracks.as_slice()
            && self.selected_notes_fp == fingerprint_selected_notes(view.selected_notes)
            && self.selected_source_path_fp == fingerprint_source_path(view.selected_source_path)
            && self.selected_hit_address.as_deref() == view.selected_hit_address
            && self.selected_audio_clip_id.as_deref() == view.selected_audio_clip_id
            && self
                .selected_harmony_slot
                .as_ref()
                .map(|(h, i)| (h.as_str(), *i))
                == view.selected_harmony_slot
            && self.show_velocity == view.show_velocity
            && self.show_automation == view.show_automation
            && self.active_auto_lane == view.active_auto_lane
            && self.selected_auto_point == view.selected_auto_point
            && self.loop_range == view.loop_range.map(|r| (r.start, r.end))
            && self.scale_guide == view.scale_guide
            && self.review_pins_fp == fingerprint_pins(view.review_pins)
            && self.ai_highlight_fp == fingerprint_ai_highlight(view.ai_highlight)
    }

    fn update_from(&mut self, view: &TimelineView<'_>, size: Size, project_id: ProjectIdentity) {
        self.width_bits = size.width.to_bits();
        self.height_bits = size.height.to_bits();
        self.zoom_bits = view.zoom.to_bits();
        self.scroll_bits = view.scroll.to_bits();
        self.project_id = project_id;
        self.visible_tracks.clear();
        self.visible_tracks.extend_from_slice(view.visible_tracks);
        self.audible_tracks.clear();
        self.audible_tracks.extend_from_slice(&view.audible_tracks);
        self.selected_notes_fp = fingerprint_selected_notes(view.selected_notes);
        self.selected_source_path_fp = fingerprint_source_path(view.selected_source_path);
        match (&mut self.selected_hit_address, view.selected_hit_address) {
            (Some(dst), Some(src)) => {
                dst.clear();
                dst.push_str(src);
            }
            (slot, src) => *slot = src.map(str::to_owned),
        }
        match (
            &mut self.selected_audio_clip_id,
            view.selected_audio_clip_id,
        ) {
            (Some(dst), Some(src)) => {
                dst.clear();
                dst.push_str(src);
            }
            (slot, src) => *slot = src.map(str::to_owned),
        }
        self.selected_harmony_slot = view.selected_harmony_slot.map(|(h, i)| (h.to_owned(), i));
        self.show_velocity = view.show_velocity;
        self.show_automation = view.show_automation;
        self.active_auto_lane = view.active_auto_lane;
        self.selected_auto_point = view.selected_auto_point;
        self.loop_range = view.loop_range.map(|r| (r.start, r.end));
        self.scale_guide = view.scale_guide;
        self.review_pins_fp = fingerprint_pins(view.review_pins);
        self.ai_highlight_fp = fingerprint_ai_highlight(view.ai_highlight);
    }
}

/// Persistent two-layer cache owned by [`StudioApp`] for [`TimelineView`].
///
/// The heavy static score layer (grid, piano gutter, chords, notes, slur/slide
/// arcs, velocity stems, automation curves, audio waveforms, drum hits, pins)
/// is cached in an `iced::widget::canvas::Cache` and invalidated automatically
/// only when project data, zoom, scroll, selection, visibility, or viewport
/// size changes. Playhead movement and live drag overlays draw on a lightweight
/// uncached dynamic layer with near-zero per-frame cost.
pub struct TimelineCache {
    static_layer: canvas::Cache,
    last_key: RefCell<Option<StaticCacheKey>>,
    project_index: RefCell<Option<ProjectIndex>>,
    static_invalidations: Cell<u64>,
}

impl Default for TimelineCache {
    fn default() -> Self {
        Self::new()
    }
}

impl TimelineCache {
    pub fn new() -> Self {
        Self {
            static_layer: canvas::Cache::new(),
            last_key: RefCell::new(None),
            project_index: RefCell::new(None),
            static_invalidations: Cell::new(0),
        }
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        self.static_layer.clear();
        *self.last_key.borrow_mut() = None;
    }

    /// Ensure the per-project binary-search / join-edge index matches `proj`.
    pub(super) fn with_project_index<R>(
        &self,
        proj: &ProjectData,
        f: impl FnOnce(&ProjectIndex) -> R,
    ) -> R {
        let id = ProjectIdentity::from_project(proj);
        {
            let mut slot = self.project_index.borrow_mut();
            let needs_rebuild = slot.as_ref().is_none_or(|idx| idx.identity != id);
            if needs_rebuild {
                *slot = Some(ProjectIndex::build(proj, id));
            }
        }
        let guard = self.project_index.borrow();
        f(guard.as_ref().expect("project index initialized"))
    }

    /// Check whether the static layer key changed for `view` and `size`,
    /// clearing the underlying `canvas::Cache` if so. Returns `true` when
    /// invalidated (cache miss) and `false` on a cache hit.
    pub(crate) fn sync_static_key(&self, view: &TimelineView<'_>, size: Size) -> bool {
        let project_id = ProjectIdentity::from_project(view.project);
        let mut key_slot = self.last_key.borrow_mut();
        match key_slot.as_mut() {
            Some(existing) if existing.matches(view, size, project_id) => false,
            Some(existing) => {
                existing.update_from(view, size, project_id);
                self.static_layer.clear();
                self.static_invalidations
                    .set(self.static_invalidations.get() + 1);
                true
            }
            None => {
                *key_slot = Some(StaticCacheKey::from_view(view, size, project_id));
                self.static_layer.clear();
                self.static_invalidations
                    .set(self.static_invalidations.get() + 1);
                true
            }
        }
    }

    pub(super) fn draw_static(
        &self,
        view: &TimelineView<'_>,
        renderer: &Renderer,
        size: Size,
        draw_fn: impl FnOnce(&mut Frame),
    ) -> Geometry {
        let _ = self.sync_static_key(view, size);
        self.static_layer.draw(renderer, size, draw_fn)
    }

    #[cfg(test)]
    pub(crate) fn invalidation_count(&self) -> u64 {
        self.static_invalidations.get()
    }
}

pub struct TimelineView<'a> {
    pub project: &'a ProjectData,
    pub cache: &'a TimelineCache,
    pub visible_tracks: &'a [bool],
    pub audible_tracks: Vec<bool>,
    pub selected_notes: &'a HashSet<String>,
    pub selected_source_path: Option<&'a [String]>,
    pub selected_hit_address: Option<&'a str>,
    pub selected_audio_clip_id: Option<&'a str>,
    pub selected_harmony_slot: Option<(&'a str, usize)>,
    pub show_velocity: bool,
    pub show_automation: bool,
    pub active_auto_lane: usize,
    pub selected_auto_point: Option<(usize, usize)>,
    pub playhead_frame: u64,
    pub checkpoint_frame: u64,
    pub loop_range: Option<RenderSpan>,
    pub snap_to_bar: bool,
    pub approximate: bool,
    pub stale: bool,
    pub zoom: f32,
    pub scroll: f32,
    pub review_pins: &'a [ReviewPin],
    pub ai_highlight: Option<&'a AiEditHighlight>,
    pub live_recorded_notes: &'a [RecordedNote],
    pub scale_guide: ScaleGuide,
}

impl canvas::Program<TimelineAction> for TimelineView<'_> {
    type State = InteractionState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<TimelineAction>> {
        let (captured, action) = self.handle_event(state, event, bounds, cursor);
        match (captured, action) {
            (true, Some(msg)) => Some(canvas::Action::publish(msg).and_capture()),
            (false, Some(msg)) => Some(canvas::Action::publish(msg)),
            (true, None) => Some(canvas::Action::capture()),
            (false, None) => None,
        }
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        self.draw_canvas(state, renderer, bounds)
    }

    fn mouse_interaction(
        &self,
        state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        self.mouse_interaction_cursor(state, bounds, cursor)
    }
}
