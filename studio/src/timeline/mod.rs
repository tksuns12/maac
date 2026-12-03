//! Interactive iced Canvas for the bar/region ruler, editable piano roll,
//! drum strip, checkpoint frontier, playhead, and draggable bar-snapped loop.

mod draw;
mod geometry;
mod interaction;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::time::Instant;

use iced::mouse;
use iced::widget::canvas::{self, Geometry};
use iced::{Color, Point, Rectangle, Renderer, Theme};
use maac::dsp::RenderSpan;

use crate::collab::{AiEditHighlight, ReviewPin};
use crate::midi::RecordedNote;
use crate::project::ProjectData;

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
struct AutoPointDrag {
    lane_idx: usize,
    point_idx: usize,
    start_pos: Point,
    current_pos: Point,
    moved: bool,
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

pub struct TimelineView<'a> {
    pub project: &'a ProjectData,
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
