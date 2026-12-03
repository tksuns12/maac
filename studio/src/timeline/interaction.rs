//! Timeline mouse/keyboard pointer event handling and cursor feedback.

use std::time::Instant;

use iced::mouse;
use iced::widget::canvas;
use iced::Rectangle;
use maac::dsp::RenderSpan;

use super::{
    AudioClipDrag, AudioClipDragMode, AutoPointDrag, HitDrag, InteractionState, NoteDrag,
    NoteDragMode, TimelineAction, TimelineView, VelDrag, PIANO_GUTTER_WIDTH, RULER_HEIGHT,
};

impl TimelineView<'_> {
    pub(super) fn handle_event(
        &self,
        state: &mut InteractionState,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> (bool, Option<TimelineAction>) {
        match event {
            canvas::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(mods)) => {
                state.shift_held = mods.shift();
                state.alt_held = mods.alt();
                state.cmd_held = mods.command() || mods.control();
                return (false, None);
            }
            canvas::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    let (dx, dy) = match *delta {
                        mouse::ScrollDelta::Lines { x, y } => (x, y),
                        mouse::ScrollDelta::Pixels { x, y } => (x / 40.0, y / 40.0),
                    };
                    if state.shift_held || dx.abs() > dy.abs() {
                        let pan = if dx.abs() > 0.01 { -dx } else { -dy };
                        return (true, Some(TimelineAction::Pan(pan * 0.06)));
                    } else if dy.abs() > 0.01 {
                        let anchor = ((pos.x - PIANO_GUTTER_WIDTH)
                            / self.timeline_width(bounds.width))
                        .clamp(0.0, 1.0);
                        return (true, Some(TimelineAction::Zoom { delta: dy, anchor }));
                    }
                }
            }
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                if cursor.is_over(bounds) {
                    state.dragging_loop = None;
                    state.note_drag = None;
                    state.hit_drag = None;
                    state.auto_drag = None;
                    state.marquee = None;
                    return (true, Some(TimelineAction::SetLoop(None)));
                }
            }
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(pos) = cursor.position_in(bounds) {
                    // Clicking inside the left piano keyboard gutter auditions that MIDI pitch.
                    if pos.x < PIANO_GUTTER_WIDTH {
                        let (roll_top, roll_bottom, _, _) = self.roll_bounds(bounds.height);
                        if pos.y >= roll_top && pos.y <= roll_bottom {
                            let midi = self.y_to_midi(pos.y, bounds.height).clamp(0, 127) as u8;
                            return (
                                true,
                                Some(TimelineAction::AuditionPitch {
                                    track_idx: None,
                                    midi,
                                    velocity: 0.85,
                                }),
                            );
                        }
                        return (true, None);
                    }
                    let raw_frame = self.x_to_frame(pos.x, bounds.width);
                    let in_ruler = pos.y <= RULER_HEIGHT;
                    if in_ruler {
                        // Clicking a Review Pin badge jumps directly to that pin.
                        for pin in self.review_pins {
                            let px = self.frame_to_x(pin.frame, bounds.width);
                            if (pos.x - px).abs() <= 14.0 && pos.y >= 18.0 {
                                return (true, Some(TimelineAction::JumpToPin(pin.id)));
                            }
                        }
                        let now = Instant::now();
                        if let Some((prev_t, prev_x)) = state.last_ruler_click {
                            if now.duration_since(prev_t).as_millis() < 360
                                && (pos.x - prev_x).abs() < 12.0
                            {
                                state.last_ruler_click = None;
                                if let Some(region) =
                                    self.project.regions.iter().find(|r| {
                                        raw_frame >= r.start_frame && raw_frame < r.end_frame
                                    })
                                {
                                    return (
                                        true,
                                        Some(TimelineAction::LoopRegion(RenderSpan {
                                            start: region.start_frame,
                                            end: region.end_frame,
                                        })),
                                    );
                                }
                            }
                        }
                        state.last_ruler_click = Some((now, pos.x));
                        let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                        state.dragging_loop = Some((frame, frame));
                        state.drag_moved = false;
                        return (true, None);
                    }

                    // 0b. Hit-test top HARMONY chord track strip.
                    if let Some((ch_top, ch_bot)) = self.chord_track_bounds() {
                        if pos.y >= ch_top && pos.y <= ch_bot {
                            for span in &self.project.harmony.spans {
                                let x0 = self.frame_to_x(span.start_frame, bounds.width);
                                let x1 =
                                    self.frame_to_x(span.end_frame, bounds.width).max(x0 + 10.0);
                                if pos.x >= x0 && pos.x <= x1 {
                                    state.last_empty_click = None;
                                    return (
                                        true,
                                        Some(TimelineAction::SelectHarmonyChord {
                                            harmony_id: span.harmony_id.clone(),
                                            entry_index: span.entry_index,
                                        }),
                                    );
                                }
                            }
                            let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                            return (true, Some(TimelineAction::Seek(frame)));
                        }
                    }

                    // Hit-test piano roll notes for direct selection & drag-editing.
                    if let Some((note, mode)) = self.hit_test_note(pos, bounds.width, bounds.height)
                    {
                        let addr = note.address.clone();
                        state.last_empty_click = None;
                        if state.cmd_held || state.shift_held {
                            return (true, Some(TimelineAction::ToggleSelectNote(addr)));
                        }
                        let already_in_multi =
                            self.selected_notes.len() > 1 && self.selected_notes.contains(&addr);
                        let orig_midi_u8 = note.midi_pitch.round().clamp(0.0, 127.0) as u8;
                        state.note_drag = Some(NoteDrag {
                            source_path: note.source_path.clone(),
                            track_idx: note.track_idx,
                            mode,
                            start_pos: pos,
                            current_pos: pos,
                            orig_midi: note.midi_pitch,
                            orig_velocity: note.velocity,
                            last_audition_midi: orig_midi_u8,
                            orig_on: note.on_frame,
                            orig_off: note.off_frame,
                            moved: false,
                        });
                        if already_in_multi {
                            return (
                                true,
                                Some(TimelineAction::AuditionPitch {
                                    track_idx: Some(note.track_idx),
                                    midi: orig_midi_u8,
                                    velocity: note.velocity,
                                }),
                            );
                        }
                        return (true, Some(TimelineAction::SelectNote(Some(addr))));
                    }

                    // 0. Hit-test piano-roll velocity lane stems for direct vertical velocity dragging.
                    if let Some((vel_top, vel_bot)) = self.vel_bounds(bounds.height) {
                        if pos.y >= vel_top && pos.y <= vel_bot {
                            if let Some(note) =
                                self.hit_test_vel_note(pos, bounds.width, bounds.height)
                            {
                                let addr = note.address.clone();
                                let new_vel = self.vel_y_to_val(pos.y, vel_top, vel_bot);
                                state.last_empty_click = None;
                                state.vel_drag = Some(VelDrag {
                                    source_path: note.source_path.clone(),
                                    track_idx: note.track_idx,
                                    midi: note.midi_pitch.round().clamp(0.0, 127.0) as u8,
                                    on_frame: note.on_frame,
                                    current_vel: new_vel,
                                    moved: true,
                                });
                                return (true, Some(TimelineAction::SelectNote(Some(addr))));
                            }
                            let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                            return (true, Some(TimelineAction::Seek(frame)));
                        }
                    }

                    // Shift+drag on empty roll drags a loop range.
                    if state.shift_held {
                        let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                        state.dragging_loop = Some((frame, frame));
                        state.drag_moved = false;
                        return (true, None);
                    }

                    // Cmd/Ctrl+drag on empty roll starts a marquee multi-note selection box.
                    if state.cmd_held {
                        state.marquee = Some((pos, pos));
                        return (true, None);
                    }

                    // 1. Hit-test automation lane control points & double-click to add point.
                    if let Some((auto_top, auto_bot)) = self.auto_bounds(bounds.height) {
                        if pos.y >= auto_top && pos.y <= auto_bot {
                            if let Some((lane_idx, point_idx)) =
                                self.hit_test_auto_point(pos, bounds.width, bounds.height)
                            {
                                state.last_empty_click = None;
                                state.auto_drag = Some(AutoPointDrag {
                                    lane_idx,
                                    point_idx,
                                    start_pos: pos,
                                    current_pos: pos,
                                    moved: false,
                                });
                                return (
                                    true,
                                    Some(TimelineAction::SelectAutoPoint {
                                        lane_idx,
                                        point_idx,
                                    }),
                                );
                            }
                            let now = Instant::now();
                            if let Some((prev_t, prev_p)) = state.last_empty_click {
                                if now.duration_since(prev_t).as_millis() < 360
                                    && (pos.x - prev_p.x).abs() < 10.0
                                    && (pos.y - prev_p.y).abs() < 10.0
                                {
                                    state.last_empty_click = None;
                                    let lane_idx = self
                                        .active_auto_lane
                                        .min(self.project.automations.len().saturating_sub(1));
                                    if let Some(lane) = self.project.automations.get(lane_idx) {
                                        let value = self.auto_y_to_val(
                                            pos.y,
                                            auto_top,
                                            auto_bot,
                                            lane.min_val,
                                            lane.max_val,
                                        );
                                        return (
                                            true,
                                            Some(TimelineAction::AddAutoPoint {
                                                lane_idx,
                                                frame: raw_frame,
                                                value,
                                            }),
                                        );
                                    }
                                }
                            }
                            state.last_empty_click = Some((now, pos));
                            let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                            return (true, Some(TimelineAction::Seek(frame)));
                        }
                    }

                    // 1c. Hit-test AUDIO waveform clip lane for click selection + direct move/trim drag.
                    if let Some((aud_top, aud_bot)) = self.audio_clip_bounds(bounds.height) {
                        if pos.y >= aud_top && pos.y <= aud_bot {
                            if let Some((clip, mode)) =
                                self.hit_test_audio_clip(pos, bounds.width, bounds.height)
                            {
                                state.last_empty_click = None;
                                state.audio_drag = Some(AudioClipDrag {
                                    clip_id: clip.id.clone(),
                                    mode,
                                    start_x: pos.x,
                                    current_x: pos.x,
                                    orig_start_frame: clip.start_frame,
                                    orig_end_frame: clip.end_frame,
                                    orig_source_start: clip.source_start_frame,
                                    orig_source_end: clip.source_end_frame,
                                    asset_frames: clip.asset_frames,
                                    asset_rate: clip.asset_rate,
                                    speed: clip.speed,
                                    moved: false,
                                });
                                return (
                                    true,
                                    Some(TimelineAction::SelectAudioClip(Some(clip.id.clone()))),
                                );
                            }
                            let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                            return (true, Some(TimelineAction::Seek(frame)));
                        }
                    }

                    // 2. Hit-test drum HITS strip for direct selection, velocity/timing drag, & double-click add.
                    if let Some((drum_top, drum_bot)) = self.drum_bounds(bounds.height) {
                        if pos.y >= drum_top && pos.y <= drum_bot {
                            if let Some(hit) = self.hit_test_hit(pos, bounds.width, bounds.height) {
                                let addr = hit.address.clone();
                                state.last_empty_click = None;
                                state.hit_drag = Some(HitDrag {
                                    source_path: hit.source_path.clone(),
                                    start_pos: pos,
                                    current_pos: pos,
                                    orig_on: hit.on_frame,
                                    orig_velocity: hit.velocity,
                                    moved: false,
                                });
                                return (true, Some(TimelineAction::SelectHit(addr)));
                            }
                            let now = Instant::now();
                            if let Some((prev_t, prev_p)) = state.last_empty_click {
                                if now.duration_since(prev_t).as_millis() < 360
                                    && (pos.x - prev_p.x).abs() < 10.0
                                    && (pos.y - prev_p.y).abs() < 10.0
                                {
                                    state.last_empty_click = None;
                                    let drum_h = (drum_bot - drum_top).max(10.0);
                                    let vel = ((drum_bot - 4.0 - pos.y) / (drum_h - 14.0))
                                        .clamp(0.15, 1.0);
                                    return (
                                        true,
                                        Some(TimelineAction::AddHitAt {
                                            frame: raw_frame,
                                            velocity: vel,
                                        }),
                                    );
                                }
                            }
                            state.last_empty_click = Some((now, pos));
                            let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                            return (true, Some(TimelineAction::Seek(frame)));
                        }
                    }

                    // Double-click empty piano roll space to add a new note at (frame, pitch).
                    let (roll_top, roll_bottom, _, _) = self.roll_bounds(bounds.height);
                    if pos.y >= roll_top && pos.y <= roll_bottom {
                        let now = Instant::now();
                        if let Some((prev_t, prev_p)) = state.last_empty_click {
                            if now.duration_since(prev_t).as_millis() < 360
                                && (pos.x - prev_p.x).abs() < 10.0
                                && (pos.y - prev_p.y).abs() < 10.0
                            {
                                state.last_empty_click = None;
                                let midi_pitch = self
                                    .scale_guide
                                    .snap_midi(self.y_to_midi(pos.y, bounds.height));
                                return (
                                    true,
                                    Some(TimelineAction::AddNoteAt {
                                        frame: raw_frame,
                                        midi_pitch,
                                    }),
                                );
                            }
                        }
                        state.last_empty_click = Some((now, pos));
                    }

                    // Single-click empty space: seek playhead.
                    let frame = self.snap_if_enabled(raw_frame, state.alt_held);
                    return (true, Some(TimelineAction::Seek(frame)));
                }
            }
            canvas::Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if let Some(drag) = state.audio_drag.as_mut() {
                    if let Some(pos) = cursor.position_in(bounds) {
                        if (pos.x - drag.start_x).abs() > 3.0 {
                            drag.moved = true;
                        }
                        drag.current_x = pos.x;
                        return (true, None);
                    }
                }
                if let Some(drag) = state.vel_drag.as_mut() {
                    if let (Some(pos), Some((vel_top, vel_bot))) =
                        (cursor.position_in(bounds), self.vel_bounds(bounds.height))
                    {
                        drag.current_vel = self.vel_y_to_val(pos.y, vel_top, vel_bot);
                        drag.moved = true;
                        return (true, None);
                    }
                }
                if let Some(drag) = state.auto_drag.as_mut() {
                    if let Some(pos) = cursor.position_in(bounds) {
                        if (pos.y - drag.start_pos.y).abs() > 3.0 {
                            drag.moved = true;
                        }
                        drag.current_pos = pos;
                        return (true, None);
                    }
                }
                if let Some(drag) = state.hit_drag.as_mut() {
                    if let Some(pos) = cursor.position_in(bounds) {
                        if (pos.x - drag.start_pos.x).abs() > 4.0
                            || (pos.y - drag.start_pos.y).abs() > 4.0
                        {
                            drag.moved = true;
                        }
                        drag.current_pos = pos;
                        return (true, None);
                    }
                }
                if let Some((_, end)) = state.marquee.as_mut() {
                    if let Some(pos) = cursor.position_in(bounds) {
                        *end = pos;
                        return (true, None);
                    }
                }
                if let Some(drag) = state.note_drag.as_mut() {
                    if let Some(pos) = cursor.position_in(bounds) {
                        if (pos.x - drag.start_pos.x).abs() > 4.0
                            || (pos.y - drag.start_pos.y).abs() > 4.0
                        {
                            drag.moved = true;
                        }
                        drag.current_pos = pos;
                        if matches!(drag.mode, NoteDragMode::Move) && drag.moved {
                            let dx = drag.current_pos.x - drag.start_pos.x;
                            let dy = drag.start_pos.y - drag.current_pos.y;
                            if dy.abs() >= dx.abs() {
                                let (_, _, roll_h, _) = self.roll_bounds(bounds.height);
                                let pitch_span =
                                    (self.project.max_pitch - self.project.min_pitch).max(1.0);
                                let semis = ((dy / roll_h) * pitch_span).round() as i32;
                                let target_midi =
                                    (drag.orig_midi.round() as i32 + semis).clamp(0, 127) as u8;
                                if target_midi != drag.last_audition_midi {
                                    drag.last_audition_midi = target_midi;
                                    return (
                                        true,
                                        Some(TimelineAction::AuditionPitch {
                                            track_idx: Some(drag.track_idx),
                                            midi: target_midi,
                                            velocity: drag.orig_velocity,
                                        }),
                                    );
                                }
                            }
                        }
                        return (true, None);
                    }
                }
                if let Some((anchor, _)) = state.dragging_loop {
                    if let Some(pos) = cursor.position_in(bounds) {
                        let raw = self.x_to_frame(pos.x, bounds.width);
                        let current = self.snap_if_enabled(raw, state.alt_held);
                        if raw.abs_diff(anchor) > self.project.sample_rate_hz as u64 / 20 {
                            state.drag_moved = true;
                        }
                        state.dragging_loop = Some((anchor, current));
                        return (true, None);
                    }
                }
            }
            canvas::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = state.audio_drag.take() {
                    if drag.moved {
                        let (v0, v1) = self.view_window();
                        let dx = drag.current_x - drag.start_x;
                        let df = (dx as f64 / self.timeline_width(bounds.width) as f64) * (v1 - v0);
                        let sr = f64::from(self.project.sample_rate_hz.max(1));
                        let asset_sr = f64::from(drag.asset_rate.max(1));
                        let speed = f64::from(drag.speed.max(0.01));
                        match drag.mode {
                            AudioClipDragMode::Move => {
                                let raw_frame =
                                    (drag.orig_start_frame as f64 + df).max(0.0).round() as u64;
                                let snapped = self.snap_if_enabled(raw_frame, state.alt_held);
                                return (
                                    true,
                                    Some(TimelineAction::MoveAudioClip {
                                        clip_id: drag.clip_id,
                                        new_at_seconds: snapped as f64 / sr,
                                    }),
                                );
                            }
                            AudioClipDragMode::TrimLeft => {
                                let delta_s = df / sr;
                                let delta_src = (delta_s * asset_sr * speed).round() as i64;
                                let new_src = (drag.orig_source_start as i64 + delta_src)
                                    .clamp(0, (drag.orig_source_end as i64 - 1).max(0))
                                    as u64;
                                let actual_delta_s =
                                    (new_src as i64 - drag.orig_source_start as i64) as f64
                                        / (asset_sr * speed);
                                let new_at =
                                    (drag.orig_start_frame as f64 / sr + actual_delta_s).max(0.0);
                                return (
                                    true,
                                    Some(TimelineAction::TrimAudioClipLeft {
                                        clip_id: drag.clip_id,
                                        new_at_seconds: new_at,
                                        new_source_start: new_src,
                                    }),
                                );
                            }
                            AudioClipDragMode::TrimRight => {
                                let delta_s = df / sr;
                                let delta_src = (delta_s * asset_sr * speed).round() as i64;
                                let new_end = (drag.orig_source_end as i64 + delta_src).clamp(
                                    drag.orig_source_start as i64 + 1,
                                    drag.asset_frames as i64,
                                ) as u64;
                                return (
                                    true,
                                    Some(TimelineAction::TrimAudioClipRight {
                                        clip_id: drag.clip_id,
                                        new_source_end: new_end,
                                    }),
                                );
                            }
                        }
                    }
                    return (true, None);
                }
                if let Some(drag) = state.vel_drag.take() {
                    if drag.moved {
                        return (
                            true,
                            Some(TimelineAction::DragNoteVelocity {
                                source_path: drag.source_path,
                                velocity: drag.current_vel,
                                track_idx: drag.track_idx,
                                midi: drag.midi,
                            }),
                        );
                    }
                    return (true, None);
                }
                if let Some(drag) = state.auto_drag.take() {
                    if drag.moved {
                        if let (Some((auto_top, auto_bot)), Some(lane)) = (
                            self.auto_bounds(bounds.height),
                            self.project.automations.get(drag.lane_idx),
                        ) {
                            let val = self.auto_y_to_val(
                                drag.current_pos.y,
                                auto_top,
                                auto_bot,
                                lane.min_val,
                                lane.max_val,
                            );
                            return (
                                true,
                                Some(TimelineAction::DragAutoPointValue {
                                    lane_idx: drag.lane_idx,
                                    point_idx: drag.point_idx,
                                    value: val,
                                }),
                            );
                        }
                    }
                    return (true, None);
                }
                if let Some(drag) = state.hit_drag.take() {
                    if drag.moved {
                        let dx = drag.current_pos.x - drag.start_pos.x;
                        let dy = drag.start_pos.y - drag.current_pos.y;
                        if dy.abs() >= dx.abs() {
                            if let Some((drum_top, drum_bot)) = self.drum_bounds(bounds.height) {
                                let drum_h = (drum_bot - drum_top).max(10.0);
                                let new_vel =
                                    (drag.orig_velocity + dy / (drum_h - 14.0)).clamp(0.05, 1.0);
                                return (
                                    true,
                                    Some(TimelineAction::DragHitVelocity {
                                        source_path: drag.source_path,
                                        velocity: new_vel,
                                    }),
                                );
                            }
                        } else {
                            let (v0, v1) = self.view_window();
                            let df =
                                (dx as f64 / self.timeline_width(bounds.width) as f64) * (v1 - v0);
                            let delta_q16 = (df / (self.quarter_frames() / 4.0)).round() as i64;
                            if delta_q16 != 0 {
                                return (
                                    true,
                                    Some(TimelineAction::DragNoteTiming {
                                        source_path: drag.source_path,
                                        delta_quarter_16ths: delta_q16,
                                    }),
                                );
                            }
                        }
                    }
                    return (true, None);
                }
                if let Some((a, b)) = state.marquee.take() {
                    if (a.x - b.x).abs() > 4.0 || (a.y - b.y).abs() > 4.0 {
                        let selected = self.notes_in_marquee(a, b, bounds.width, bounds.height);
                        return (true, Some(TimelineAction::SelectNotesBox(selected)));
                    }
                    return (true, None);
                }
                if let Some(drag) = state.note_drag.take() {
                    if !drag.moved {
                        return (true, None);
                    }
                    let (_, _, roll_h, _) = self.roll_bounds(bounds.height);
                    let pitch_span = (self.project.max_pitch - self.project.min_pitch).max(1.0);
                    let dx = drag.current_pos.x - drag.start_pos.x;
                    let dy = drag.start_pos.y - drag.current_pos.y; // up = positive semitones
                    let (v0, v1) = self.view_window();
                    let df = (dx as f64 / self.timeline_width(bounds.width) as f64) * (v1 - v0);
                    let delta_q16 = (df / (self.quarter_frames() / 4.0)).round() as i64;

                    match drag.mode {
                        NoteDragMode::ResizeRight => {
                            if delta_q16 != 0 {
                                return (
                                    true,
                                    Some(TimelineAction::DragNoteDuration {
                                        source_path: drag.source_path,
                                        delta_quarter_16ths: delta_q16,
                                    }),
                                );
                            }
                        }
                        NoteDragMode::Move => {
                            if dy.abs() >= dx.abs() {
                                let semis = ((dy / roll_h) * pitch_span).round() as i32;
                                if semis != 0 {
                                    return (
                                        true,
                                        Some(TimelineAction::DragNotePitch {
                                            source_path: drag.source_path,
                                            delta_semitones: semis,
                                        }),
                                    );
                                }
                            } else if delta_q16 != 0 {
                                return (
                                    true,
                                    Some(TimelineAction::DragNoteTiming {
                                        source_path: drag.source_path,
                                        delta_quarter_16ths: delta_q16,
                                    }),
                                );
                            }
                        }
                    }
                    return (true, None);
                }

                if let Some((a, b)) = state.dragging_loop.take() {
                    let moved = state.drag_moved;
                    state.drag_moved = false;
                    let (start, mut end) = if a <= b { (a, b) } else { (b, a) };
                    if moved && self.snap_to_bar && !state.alt_held && end == start {
                        end = self.project.next_bar_after(start);
                    }
                    if moved && end > start + 256 {
                        return (
                            true,
                            Some(TimelineAction::SetLoop(Some(RenderSpan { start, end }))),
                        );
                    } else {
                        return (true, Some(TimelineAction::Seek(start)));
                    }
                }
            }
            _ => {}
        }
        (false, None)
    }

    pub(super) fn mouse_interaction_cursor(
        &self,
        state: &InteractionState,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if let Some(drag) = &state.audio_drag {
            return match drag.mode {
                AudioClipDragMode::Move => mouse::Interaction::Grabbing,
                AudioClipDragMode::TrimLeft | AudioClipDragMode::TrimRight => {
                    mouse::Interaction::ResizingHorizontally
                }
            };
        }
        if let Some(drag) = &state.note_drag {
            return match drag.mode {
                NoteDragMode::ResizeRight => mouse::Interaction::ResizingHorizontally,
                NoteDragMode::Move => mouse::Interaction::Grabbing,
            };
        }
        if state.dragging_loop.is_some() {
            return mouse::Interaction::ResizingHorizontally;
        }
        if let Some(pos) = cursor.position_in(bounds) {
            if pos.x < PIANO_GUTTER_WIDTH {
                let (roll_top, roll_bottom, _, _) = self.roll_bounds(bounds.height);
                return if pos.y >= roll_top && pos.y <= roll_bottom {
                    mouse::Interaction::Pointer
                } else {
                    mouse::Interaction::default()
                };
            }
            if pos.y <= RULER_HEIGHT || state.shift_held {
                return mouse::Interaction::Crosshair;
            }
            if let Some((_, mode)) = self.hit_test_audio_clip(pos, bounds.width, bounds.height) {
                return match mode {
                    AudioClipDragMode::Move => mouse::Interaction::Grab,
                    AudioClipDragMode::TrimLeft | AudioClipDragMode::TrimRight => {
                        mouse::Interaction::ResizingHorizontally
                    }
                };
            }
            if let Some((_, mode)) = self.hit_test_note(pos, bounds.width, bounds.height) {
                return match mode {
                    NoteDragMode::ResizeRight => mouse::Interaction::ResizingHorizontally,
                    NoteDragMode::Move => mouse::Interaction::Grab,
                };
            }
            return mouse::Interaction::Pointer;
        }
        mouse::Interaction::default()
    }
}
