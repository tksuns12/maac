//! Timeline coordinate transforms, lane geometry, and hit-testing helpers.

use iced::{Point, Rectangle};

use crate::audio_clips::AudioClipVisual;
use crate::project::{RollHit, RollNote};

use super::{
    AudioClipDragMode, NoteDragMode, TimelineView, AUDIO_LANE_HEIGHT, AUTO_LANE_HEIGHT,
    CHECKPOINT_BAR_HEIGHT, CHORD_TRACK_HEIGHT, DRUM_STRIP_HEIGHT, PIANO_GUTTER_WIDTH, RULER_HEIGHT,
    VELOCITY_LANE_HEIGHT,
};

impl<'a> TimelineView<'a> {
    pub(super) fn timeline_width(&self, width: f32) -> f32 {
        (width - PIANO_GUTTER_WIDTH).max(1.0)
    }

    pub(super) fn view_window(&self) -> (f64, f64) {
        let total = self.project.total_frames.max(1) as f64;
        let visible_frac = (1.0 / self.zoom.max(1.0)) as f64;
        let max_start = (1.0 - visible_frac).max(0.0);
        let start_frac = (self.scroll as f64).clamp(0.0, max_start);
        let start = start_frac * total;
        let end = (start_frac + visible_frac).min(1.0) * total;
        (start, end.max(start + 1.0))
    }

    pub(super) fn x_to_frame(&self, x: f32, width: f32) -> u64 {
        let (v0, v1) = self.view_window();
        let tw = self.timeline_width(width);
        let frac = ((x - PIANO_GUTTER_WIDTH) / tw).clamp(0.0, 1.0) as f64;
        let frame = v0 + frac * (v1 - v0);
        (frame.round() as u64).min(self.project.total_frames.saturating_sub(1))
    }

    pub(super) fn frame_to_x(&self, frame: u64, width: f32) -> f32 {
        let (v0, v1) = self.view_window();
        let tw = self.timeline_width(width);
        PIANO_GUTTER_WIDTH + (((frame as f64 - v0) / (v1 - v0)) as f32) * tw
    }

    pub(super) fn snap_if_enabled(&self, frame: u64, alt_held: bool) -> u64 {
        if self.snap_to_bar && !alt_held {
            self.project.snap_frame_to_bar(frame)
        } else {
            frame
        }
    }

    pub(super) fn has_chord_lane(&self) -> bool {
        !self.project.harmony.spans.is_empty()
    }

    pub(super) fn chord_track_bounds(&self) -> Option<(f32, f32)> {
        if !self.has_chord_lane() {
            return None;
        }
        Some((RULER_HEIGHT, RULER_HEIGHT + CHORD_TRACK_HEIGHT))
    }

    pub(super) fn has_vel_lane(&self) -> bool {
        self.show_velocity && !self.project.notes.is_empty()
    }

    pub(super) fn has_auto_lane(&self) -> bool {
        self.show_automation && !self.project.automations.is_empty()
    }

    pub(super) fn has_audio_lane(&self) -> bool {
        !self.project.audio_clips.is_empty()
    }

    pub(super) fn roll_bounds(&self, h: f32) -> (f32, f32, f32, f32) {
        let has_hits = !self.project.hits.is_empty();
        let drum_h = if has_hits { DRUM_STRIP_HEIGHT } else { 0.0 };
        let audio_h = if self.has_audio_lane() {
            AUDIO_LANE_HEIGHT
        } else {
            0.0
        };
        let vel_h = if self.has_vel_lane() {
            VELOCITY_LANE_HEIGHT
        } else {
            0.0
        };
        let auto_h = if self.has_auto_lane() {
            AUTO_LANE_HEIGHT
        } else {
            0.0
        };
        let roll_top = RULER_HEIGHT
            + if self.has_chord_lane() {
                CHORD_TRACK_HEIGHT
            } else {
                0.0
            };
        let roll_bottom =
            (h - vel_h - auto_h - audio_h - drum_h - CHECKPOINT_BAR_HEIGHT).max(roll_top + 20.0);
        let roll_h = roll_bottom - roll_top;
        let pitch_span = (self.project.max_pitch - self.project.min_pitch).max(1.0);
        let note_h = ((roll_h / pitch_span) * 0.85).clamp(2.5, 11.0);
        (roll_top, roll_bottom, roll_h, note_h)
    }

    pub(super) fn vel_bounds(&self, h: f32) -> Option<(f32, f32)> {
        if !self.has_vel_lane() {
            return None;
        }
        let (_, roll_bottom, _, _) = self.roll_bounds(h);
        Some((roll_bottom, roll_bottom + VELOCITY_LANE_HEIGHT))
    }

    pub(super) fn auto_bounds(&self, h: f32) -> Option<(f32, f32)> {
        if !self.has_auto_lane() {
            return None;
        }
        let top = match self.vel_bounds(h) {
            Some((_, vb)) => vb,
            None => self.roll_bounds(h).1,
        };
        Some((top, top + AUTO_LANE_HEIGHT))
    }

    pub(super) fn audio_clip_bounds(&self, h: f32) -> Option<(f32, f32)> {
        if !self.has_audio_lane() {
            return None;
        }
        let top = match self.auto_bounds(h) {
            Some((_, ab)) => ab,
            None => match self.vel_bounds(h) {
                Some((_, vb)) => vb,
                None => self.roll_bounds(h).1,
            },
        };
        Some((top, top + AUDIO_LANE_HEIGHT))
    }

    pub(super) fn hit_test_audio_clip(
        &self,
        pos: Point,
        w: f32,
        h: f32,
    ) -> Option<(&AudioClipVisual, AudioClipDragMode)> {
        if pos.x < PIANO_GUTTER_WIDTH {
            return None;
        }
        let (aud_top, aud_bot) = self.audio_clip_bounds(h)?;
        if pos.y < aud_top + 12.0 || pos.y > aud_bot {
            return None;
        }
        for clip in self.project.audio_clips.iter().rev() {
            let x0 = self.frame_to_x(clip.start_frame, w);
            let x1 = self.frame_to_x(clip.end_frame, w).max(x0 + 8.0);
            if pos.x >= x0 - 3.0 && pos.x <= x1 + 3.0 {
                let edge_zone = ((x1 - x0) * 0.22).clamp(5.0, 9.0);
                let mode = if x1 - x0 >= 18.0 && pos.x <= x0 + edge_zone {
                    AudioClipDragMode::TrimLeft
                } else if x1 - x0 >= 18.0 && pos.x >= x1 - edge_zone {
                    AudioClipDragMode::TrimRight
                } else {
                    AudioClipDragMode::Move
                };
                return Some((clip, mode));
            }
        }
        None
    }

    pub(super) fn drum_bounds(&self, h: f32) -> Option<(f32, f32)> {
        if self.project.hits.is_empty() {
            return None;
        }
        let top = match self.audio_clip_bounds(h) {
            Some((_, cb)) => cb,
            None => match self.auto_bounds(h) {
                Some((_, ab)) => ab,
                None => match self.vel_bounds(h) {
                    Some((_, vb)) => vb,
                    None => self.roll_bounds(h).1,
                },
            },
        };
        Some((top, top + DRUM_STRIP_HEIGHT))
    }

    pub(super) fn vel_y_to_val(&self, y: f32, top: f32, bottom: f32) -> f32 {
        let inner_top = top + 14.0;
        let inner_bot = bottom - 4.0;
        ((inner_bot - y) / (inner_bot - inner_top).max(1.0)).clamp(0.05, 1.0)
    }

    pub(super) fn hit_test_vel_note(&self, pos: Point, w: f32, h: f32) -> Option<&RollNote> {
        if pos.x < PIANO_GUTTER_WIDTH {
            return None;
        }
        let (top, bottom) = self.vel_bounds(h)?;
        if pos.y < top || pos.y > bottom {
            return None;
        }
        let (v0, v1) = self.view_window();
        let mut best: Option<(f32, &RollNote)> = None;
        for note in &self.project.notes {
            if !self
                .visible_tracks
                .get(note.track_idx)
                .copied()
                .unwrap_or(true)
            {
                continue;
            }
            if (note.on_frame as f64) < v0 || (note.on_frame as f64) > v1 {
                continue;
            }
            let x = self.frame_to_x(note.on_frame, w);
            let dx = (pos.x - x).abs();
            // Prefer already-selected notes if multiple notes share an onset (chords).
            let bias = if self.selected_notes.contains(&note.address) {
                0.0
            } else {
                1.5
            };
            let score = dx + bias;
            if dx <= 7.0 && best.is_none_or(|(d, _)| score < d) {
                best = Some((score, note));
            }
        }
        best.map(|(_, n)| n)
    }

    pub(super) fn auto_val_to_y(
        &self,
        v: f32,
        top: f32,
        bottom: f32,
        min_v: f32,
        max_v: f32,
    ) -> f32 {
        let inner_top = top + 16.0;
        let inner_bot = bottom - 7.0;
        let span = (max_v - min_v).max(1e-4);
        let norm = ((v - min_v) / span).clamp(0.0, 1.0);
        inner_bot - norm * (inner_bot - inner_top)
    }

    pub(super) fn auto_y_to_val(
        &self,
        y: f32,
        top: f32,
        bottom: f32,
        min_v: f32,
        max_v: f32,
    ) -> f32 {
        let inner_top = top + 16.0;
        let inner_bot = bottom - 7.0;
        let norm = ((inner_bot - y) / (inner_bot - inner_top).max(1.0)).clamp(0.0, 1.0);
        min_v + norm * (max_v - min_v)
    }

    pub(super) fn hit_test_auto_point(&self, pos: Point, w: f32, h: f32) -> Option<(usize, usize)> {
        if pos.x < PIANO_GUTTER_WIDTH {
            return None;
        }
        let (top, bottom) = self.auto_bounds(h)?;
        if pos.y < top || pos.y > bottom {
            return None;
        }
        let lane_idx = self
            .active_auto_lane
            .min(self.project.automations.len().saturating_sub(1));
        let lane = self.project.automations.get(lane_idx)?;
        let mut best: Option<(f32, usize)> = None;
        for pt in &lane.points {
            let px = self.frame_to_x(pt.frame, w);
            let py = self.auto_val_to_y(pt.value, top, bottom, lane.min_val, lane.max_val);
            let dist = ((pos.x - px).powi(2) + (pos.y - py).powi(2)).sqrt();
            if dist <= 10.0 && best.is_none_or(|(d, _)| dist < d) {
                best = Some((dist, pt.index));
            }
        }
        best.map(|(_, pidx)| (lane_idx, pidx))
    }

    pub(super) fn hit_test_hit(&self, pos: Point, w: f32, h: f32) -> Option<&RollHit> {
        if pos.x < PIANO_GUTTER_WIDTH {
            return None;
        }
        let (strip_top, strip_bottom) = self.drum_bounds(h)?;
        if pos.y < strip_top || pos.y > strip_bottom {
            return None;
        }
        let (v0, v1) = self.view_window();
        let mut best: Option<(f32, &RollHit)> = None;
        for hit in &self.project.hits {
            if !self
                .visible_tracks
                .get(hit.track_idx)
                .copied()
                .unwrap_or(true)
            {
                continue;
            }
            if (hit.on_frame as f64) < v0 || (hit.on_frame as f64) > v1 {
                continue;
            }
            let x = self.frame_to_x(hit.on_frame, w);
            let dx = (pos.x - (x + 1.25)).abs();
            if dx <= 5.5 && best.is_none_or(|(d, _)| dx < d) {
                best = Some((dx, hit));
            }
        }
        best.map(|(_, hit)| hit)
    }

    pub(super) fn note_rect(&self, note: &RollNote, w: f32, h: f32) -> Rectangle {
        let (roll_top, roll_bottom, roll_h, note_h) = self.roll_bounds(h);
        let pitch_span = (self.project.max_pitch - self.project.min_pitch).max(1.0);
        let x0 = self.frame_to_x(note.on_frame, w);
        let x1 = self.frame_to_x(note.off_frame, w);
        let nw = (x1 - x0).max(4.0);
        let norm = ((note.midi_pitch - self.project.min_pitch) / pitch_span).clamp(0.0, 1.0);
        let y = (roll_bottom - norm * roll_h - note_h * 0.5).clamp(roll_top, roll_bottom - note_h);
        Rectangle {
            x: x0,
            y,
            width: nw,
            height: note_h,
        }
    }

    pub(super) fn hit_test_note(
        &self,
        pos: Point,
        w: f32,
        h: f32,
    ) -> Option<(&RollNote, NoteDragMode)> {
        if pos.x < PIANO_GUTTER_WIDTH {
            return None;
        }
        let (roll_top, roll_bottom, _, _) = self.roll_bounds(h);
        if pos.y < roll_top || pos.y > roll_bottom {
            return None;
        }
        let (v0, v1) = self.view_window();
        // Search in reverse so topmost drawn notes match first; prefer exact hit,
        // with a small vertical pad for thin zoomed-out notes.
        for note in self.project.notes.iter().rev() {
            if !self
                .visible_tracks
                .get(note.track_idx)
                .copied()
                .unwrap_or(true)
            {
                continue;
            }
            if (note.off_frame as f64) < v0 || (note.on_frame as f64) > v1 {
                continue;
            }
            let r = self.note_rect(note, w, h);
            let pad_y = (6.0 - r.height * 0.5).max(2.0);
            if pos.x >= r.x - 2.0
                && pos.x <= r.x + r.width + 3.0
                && pos.y >= r.y - pad_y
                && pos.y <= r.y + r.height + pad_y
            {
                let resize = r.width >= 10.0 && pos.x >= r.x + r.width - 5.0;
                let mode = if resize {
                    NoteDragMode::ResizeRight
                } else {
                    NoteDragMode::Move
                };
                return Some((note, mode));
            }
        }
        None
    }

    pub(super) fn y_to_midi(&self, y: f32, h: f32) -> i32 {
        let (_, roll_bottom, roll_h, _) = self.roll_bounds(h);
        let pitch_span = (self.project.max_pitch - self.project.min_pitch).max(1.0);
        let norm = ((roll_bottom - y) / roll_h.max(1.0)).clamp(0.0, 1.0);
        (self.project.min_pitch + norm * pitch_span)
            .round()
            .clamp(12.0, 119.0) as i32
    }

    pub(super) fn notes_in_marquee(&self, a: Point, b: Point, w: f32, h: f32) -> Vec<String> {
        let min_x = a.x.min(b.x);
        let max_x = a.x.max(b.x);
        let min_y = a.y.min(b.y);
        let max_y = a.y.max(b.y);
        let (v0, v1) = self.view_window();
        let mut out = Vec::new();
        for note in &self.project.notes {
            if !self
                .visible_tracks
                .get(note.track_idx)
                .copied()
                .unwrap_or(true)
            {
                continue;
            }
            if (note.off_frame as f64) < v0 || (note.on_frame as f64) > v1 {
                continue;
            }
            let r = self.note_rect(note, w, h);
            let overlaps =
                r.x + r.width >= min_x && r.x <= max_x && r.y + r.height >= min_y && r.y <= max_y;
            if overlaps {
                out.push(note.address.clone());
            }
        }
        out
    }

    pub(super) fn quarter_frames(&self) -> f64 {
        if self.project.bars.len() >= 2 {
            let b0 = self.project.bars[0];
            let b1 = self.project.bars[1];
            let beats = b0.beats.max(1) as f64;
            (b1.frame.saturating_sub(b0.frame) as f64 / beats).max(1.0)
        } else {
            self.project.sample_rate_hz as f64 * 0.5
        }
    }
}
