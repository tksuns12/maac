//! Timeline canvas renderer: bar/region ruler, chord track, piano keyboard gutter,
//! piano roll, velocity, automation, audio waveform clips, drum strip, and playhead.

use iced::border::Radius;
use iced::widget::canvas::{Frame, Geometry, Path, Stroke, Text};
use iced::{Color, Point, Rectangle, Renderer, Size};
use maac::dsp::RenderSpan;

use crate::editor::midi_to_pitch_symbol;
use crate::mixer::format_param_value;
use crate::project::format_time;

use super::{
    track_color, AudioClipDragMode, AutoPointDrag, InteractionState, NoteDragMode, TimelineView,
    CHECKPOINT_BAR_HEIGHT, PIANO_GUTTER_WIDTH, RULER_HEIGHT,
};

fn is_black_key(midi: i32) -> bool {
    matches!(midi.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

impl TimelineView<'_> {
    pub(super) fn draw_canvas(
        &self,
        state: &InteractionState,
        renderer: &Renderer,
        bounds: Rectangle,
    ) -> Vec<Geometry> {
        let static_geom = self
            .cache
            .draw_static(self, renderer, bounds.size(), |frame| {
                self.draw_static_layer(frame, bounds);
            });
        let mut dynamic = Frame::new(renderer, bounds.size());
        self.draw_dynamic_layer(&mut dynamic, state, bounds);
        vec![static_geom, dynamic.into_geometry()]
    }

    fn draw_static_layer(&self, frame: &mut Frame, bounds: Rectangle) {
        let w = bounds.width;
        let h = bounds.height;
        let gx = PIANO_GUTTER_WIDTH;
        let tw = self.timeline_width(w);
        let (v0, v1) = self.view_window();

        // Main Obsidian Studio canvas backdrop.
        frame.fill_rectangle(
            Point::ORIGIN,
            Size::new(w, h),
            Color::from_rgb(0.058, 0.064, 0.084),
        );

        let (roll_top, roll_bottom, roll_h, note_h) = self.roll_bounds(h);

        // 1. Ruler background & declared regions.
        frame.fill_rectangle(
            Point::ORIGIN,
            Size::new(w, RULER_HEIGHT),
            Color::from_rgb(0.082, 0.092, 0.122),
        );

        for (idx, region) in self.project.regions.iter().enumerate() {
            if (region.end_frame as f64) < v0 || (region.start_frame as f64) > v1 {
                continue;
            }
            let x0 = self.frame_to_x(region.start_frame, w).clamp(gx, w);
            let x1 = self.frame_to_x(region.end_frame, w).clamp(gx, w);
            if x1 <= x0 + 1.0 {
                continue;
            }
            let tint = if idx % 2 == 0 {
                Color::from_rgba(0.20, 0.26, 0.38, 0.32)
            } else {
                Color::from_rgba(0.14, 0.19, 0.29, 0.22)
            };
            frame.fill_rectangle(Point::new(x0, 0.0), Size::new(x1 - x0, RULER_HEIGHT), tint);
            // Crisp DAW arrangement marker accent strip along the top edge.
            let accent = track_color(idx);
            frame.fill_rectangle(
                Point::new(x0, 0.0),
                Size::new((x1 - x0 - 1.0).max(1.0), 2.5),
                Color::from_rgba(accent.r, accent.g, accent.b, 0.65),
            );
            frame.stroke(
                &Path::line(Point::new(x0, 0.0), Point::new(x0, roll_bottom)),
                Stroke::default()
                    .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.09))
                    .with_width(1.0),
            );
            if x1 - x0 > 34.0 {
                let caption = region.label.as_deref().unwrap_or(&region.id);
                frame.fill_text(Text {
                    content: caption.to_owned(),
                    position: Point::new(x0 + 6.0, 5.0),
                    color: Color::from_rgb(0.86, 0.90, 0.96),
                    size: iced::Pixels(11.0),
                    ..Text::default()
                });
            }
        }

        // 2. Piano roll horizontal black-key lane shading, scale highlights, and octave grid lines.
        let min_p = self.project.min_pitch;
        let max_p = self.project.max_pitch;
        let pitch_span = (max_p - min_p).max(1.0);
        let row_h = (roll_h / pitch_span).max(1.5);
        let lo_midi = (min_p.floor() as i32).max(12);
        let hi_midi = (max_p.ceil() as i32).min(119);

        for m in lo_midi..=hi_midi {
            let norm = (m as f32 - min_p) / pitch_span;
            let y_center = roll_bottom - norm * roll_h;
            let y = (y_center - row_h * 0.5).clamp(roll_top, roll_bottom);
            let h_clamped = (y_center + row_h * 0.5).clamp(roll_top, roll_bottom) - y;
            if h_clamped <= 0.25 {
                continue;
            }
            if is_black_key(m) {
                frame.fill_rectangle(
                    Point::new(gx, y),
                    Size::new(tw, h_clamped),
                    Color::from_rgba(0.015, 0.018, 0.028, 0.48),
                );
            }
            if self.scale_guide.is_active() && self.scale_guide.contains_midi(m) {
                let fill = if self.scale_guide.is_tonic(m) {
                    Color::from_rgba(0.20, 0.72, 0.80, 0.14)
                } else {
                    Color::from_rgba(0.46, 0.66, 0.96, 0.05)
                };
                frame.fill_rectangle(Point::new(gx, y), Size::new(tw, h_clamped), fill);
            }
            let pc = m.rem_euclid(12);
            if pc == 0 || pc == 5 {
                let line_y = (y_center + row_h * 0.5).clamp(roll_top, roll_bottom);
                let alpha = if pc == 0 { 0.085 } else { 0.032 };
                frame.stroke(
                    &Path::line(Point::new(gx, line_y), Point::new(w, line_y)),
                    Stroke::default()
                        .with_color(Color::from_rgba(1.0, 1.0, 1.0, alpha))
                        .with_width(1.0),
                );
            }
        }

        // Bar vertical grid lines & bar labels along the bottom half of the ruler.
        if !self.project.bars.is_empty() {
            let first_vis = self.project.bars.partition_point(|b| (b.frame as f64) < v0);
            let last_vis = self
                .project
                .bars
                .partition_point(|b| (b.frame as f64) <= v1);
            let vis_bars = last_vis.saturating_sub(first_vis).max(1);
            let label_stride = choose_bar_stride(vis_bars);
            for b in &self.project.bars[first_vis..last_vis] {
                let x = self.frame_to_x(b.frame, w);
                if x < gx || x > w {
                    continue;
                }
                let is_major = (b.bar - 1) % 4 == 0;
                let line_alpha = if is_major { 0.070 } else { 0.026 };
                if vis_bars <= 96 || is_major {
                    frame.stroke(
                        &Path::line(Point::new(x, roll_top), Point::new(x, roll_bottom)),
                        Stroke::default()
                            .with_color(Color::from_rgba(1.0, 1.0, 1.0, line_alpha))
                            .with_width(1.0),
                    );
                }
                if (b.bar - 1) % label_stride == 0 {
                    frame.stroke(
                        &Path::line(
                            Point::new(x, RULER_HEIGHT - 7.0),
                            Point::new(x, RULER_HEIGHT),
                        ),
                        Stroke::default()
                            .with_color(Color::from_rgba(0.68, 0.74, 0.84, 0.36))
                            .with_width(1.0),
                    );
                    let label = if label_stride == 1 && vis_bars <= 18 {
                        format!(
                            "{} · {}",
                            b.bar,
                            format_time(b.frame, self.project.sample_rate_hz)
                        )
                    } else {
                        format!("{}", b.bar)
                    };
                    frame.fill_text(Text {
                        content: label,
                        position: Point::new(x + 3.0, RULER_HEIGHT - 15.0),
                        color: Color::from_rgba(0.64, 0.70, 0.80, 0.78),
                        size: iced::Pixels(9.5),
                        ..Text::default()
                    });
                }
            }
        }

        // 3. Committed loop overlay (live drag preview renders on the dynamic layer).
        if let Some(span) = self.loop_range {
            let lx0 = self.frame_to_x(span.start, w).clamp(gx, w);
            let lx1 = self.frame_to_x(span.end, w).clamp(gx, w);
            if lx1 > lx0 {
                let band_color = Color::from_rgba(0.94, 0.72, 0.22, 0.10);
                let bar_color = Color::from_rgba(0.95, 0.74, 0.24, 0.88);
                frame.fill_rectangle(
                    Point::new(lx0, roll_top),
                    Size::new(lx1 - lx0, h - roll_top - CHECKPOINT_BAR_HEIGHT),
                    band_color,
                );
                frame.fill_rectangle(Point::new(lx0, 0.0), Size::new(lx1 - lx0, 3.5), bar_color);
                for edge in [lx0, lx1] {
                    frame.stroke(
                        &Path::line(
                            Point::new(edge, 0.0),
                            Point::new(edge, h - CHECKPOINT_BAR_HEIGHT),
                        ),
                        Stroke::default().with_color(bar_color).with_width(1.4),
                    );
                }
            }
        }

        // 3b. AI Edit Highlight bands (shows exact sections touched by the agent).
        if let Some(hl) = self.ai_highlight {
            for span in &hl.changed_spans {
                let ax0 = self.frame_to_x(span.start, w).clamp(gx, w);
                let ax1 = self.frame_to_x(span.end, w).clamp(gx, w);
                if ax1 > ax0 {
                    frame.fill_rectangle(
                        Point::new(ax0, roll_top),
                        Size::new((ax1 - ax0).max(3.0), h - roll_top - CHECKPOINT_BAR_HEIGHT),
                        Color::from_rgba(0.22, 0.84, 0.94, 0.10),
                    );
                    frame.fill_rectangle(
                        Point::new(ax0, RULER_HEIGHT - 3.5),
                        Size::new((ax1 - ax0).max(4.0), 3.5),
                        Color::from_rgba(0.24, 0.88, 0.96, 0.92),
                    );
                }
            }
        }

        // 3c. Top HARMONY chord track strip (drawn directly below the bar ruler).
        if let Some((ch_top, ch_bot)) = self.chord_track_bounds() {
            let ch_h = ch_bot - ch_top;
            frame.fill_rectangle(
                Point::new(gx, ch_top),
                Size::new(tw, ch_h),
                Color::from_rgb(0.068, 0.072, 0.104),
            );
            frame.stroke(
                &Path::line(Point::new(gx, ch_bot), Point::new(w, ch_bot)),
                Stroke::default()
                    .with_color(Color::from_rgba(0.66, 0.52, 0.96, 0.24))
                    .with_width(1.0),
            );
            for (idx, span) in self.project.harmony.spans.iter().enumerate() {
                if (span.end_frame as f64) < v0 || (span.start_frame as f64) > v1 {
                    continue;
                }
                let x0 = self.frame_to_x(span.start_frame, w).max(gx);
                let x1 = self.frame_to_x(span.end_frame, w).min(w);
                let cw = (x1 - x0 - 2.0).max(4.0);
                if x1 <= gx + 1.0 || cw < 4.0 {
                    continue;
                }
                let is_sel = self.selected_harmony_slot
                    == Some((span.harmony_id.as_str(), span.entry_index));
                let base_col = if span.transpose_semitones != 0 {
                    Color::from_rgb(0.76, 0.46, 0.96)
                } else if idx % 2 == 0 {
                    Color::from_rgb(0.45, 0.44, 0.86)
                } else {
                    Color::from_rgb(0.35, 0.50, 0.84)
                };
                let pill_pos = Point::new(x0 + 1.0, ch_top + 2.5);
                let pill_size = Size::new(cw, ch_h - 5.0);
                let pill_path = if cw >= 8.0 {
                    Path::rounded_rectangle(pill_pos, pill_size, Radius::from(3.5))
                } else {
                    Path::rectangle(pill_pos, pill_size)
                };
                frame.fill(
                    &pill_path,
                    Color::from_rgba(
                        base_col.r,
                        base_col.g,
                        base_col.b,
                        if is_sel { 0.52 } else { 0.24 },
                    ),
                );
                frame.stroke(
                    &pill_path,
                    Stroke::default()
                        .with_color(if is_sel {
                            Color::WHITE
                        } else {
                            Color::from_rgba(base_col.r, base_col.g, base_col.b, 0.58)
                        })
                        .with_width(if is_sel { 1.3 } else { 0.85 }),
                );
                if cw >= 11.0 {
                    let label = if span.transpose_semitones != 0 && cw >= 28.0 {
                        format!("{}{:+}", span.chord_name, span.transpose_semitones)
                    } else {
                        span.chord_name.clone()
                    };
                    let max_chars = ((cw - 4.0) / 5.2).floor().max(1.0) as usize;
                    let text_out: String = label.chars().take(max_chars).collect();
                    let font_px = if cw >= 24.0 { 10.0 } else { 8.5 };
                    frame.fill_text(Text {
                        content: text_out,
                        position: Point::new(x0 + if cw >= 24.0 { 5.0 } else { 2.5 }, ch_top + 5.5),
                        color: Color::from_rgba(0.95, 0.96, 1.0, 0.95),
                        size: iced::Pixels(font_px),
                        ..Text::default()
                    });
                }
            }
        }

        // 4. Piano roll notes + 4a. Slur/slide join arcs (binary-searched by visible frame range).
        self.cache.with_project_index(self.project, |index| {
            let note_range = index.visible_note_range(&self.project.notes, v0, v1);
            for note in &self.project.notes[note_range] {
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
                let x0 = r.x.clamp(gx, w);
                let x1 = (r.x + r.width).clamp(gx, w);
                if x1 <= gx + 0.5 || x0 >= w {
                    continue;
                }
                let nw = (x1 - x0).max(2.0);
                let base = track_color(note.track_idx);
                let audible = self
                    .audible_tracks
                    .get(note.track_idx)
                    .copied()
                    .unwrap_or(true);
                let is_selected = self.selected_notes.contains(&note.address);
                let is_sibling = !is_selected
                    && self.selected_notes.len() == 1
                    && self
                        .selected_source_path
                        .is_some_and(|sp| !sp.is_empty() && sp == note.source_path.as_slice());
                let alpha = if is_selected {
                    1.0
                } else if audible {
                    (0.42 + 0.56 * note.velocity).clamp(0.34, 0.98)
                } else {
                    0.15
                };
                let pos = Point::new(x0, r.y);
                let size = Size::new(nw, note_h);
                let radius = (note_h * 0.30).clamp(1.2, 2.6);
                let use_round = nw >= 5.0 && note_h >= 4.0;
                let shape = if use_round {
                    Path::rounded_rectangle(pos, size, Radius::from(radius))
                } else {
                    Path::rectangle(pos, size)
                };
                frame.fill(&shape, Color::from_rgba(base.r, base.g, base.b, alpha));

                // Subtle top inner sheen so notes read like tactile Bitwig/Logic blocks.
                if audible && nw >= 6.0 && note_h >= 5.0 {
                    frame.fill_rectangle(
                        Point::new(x0 + 1.0, r.y + 0.75),
                        Size::new((nw - 2.0).max(1.0), 1.0),
                        Color::from_rgba(1.0, 1.0, 1.0, if is_selected { 0.36 } else { 0.16 }),
                    );
                }

                if note.has_pitch_expr || note.has_gain_expr {
                    let expr_color = if note.has_pitch_expr {
                        Color::from_rgba(0.72, 0.52, 1.0, 0.94)
                    } else {
                        Color::from_rgba(0.98, 0.78, 0.28, 0.94)
                    };
                    frame.fill_rectangle(
                        Point::new(x0 + 0.5, r.y),
                        Size::new((nw - 1.0).max(1.0), (note_h * 0.25).clamp(1.4, 2.2)),
                        expr_color,
                    );
                }

                let is_ai_changed = self
                    .ai_highlight
                    .is_some_and(|hl| hl.changed_note_addresses.contains(&note.address));
                if is_selected {
                    let sel_path = if use_round {
                        Path::rounded_rectangle(
                            Point::new(x0 - 0.8, r.y - 0.8),
                            Size::new(nw + 1.6, note_h + 1.6),
                            Radius::from(radius + 0.6),
                        )
                    } else {
                        Path::rectangle(
                            Point::new(x0 - 0.8, r.y - 0.8),
                            Size::new(nw + 1.6, note_h + 1.6),
                        )
                    };
                    frame.stroke(
                        &sel_path,
                        Stroke::default().with_color(Color::WHITE).with_width(1.6),
                    );
                } else if is_ai_changed {
                    frame.stroke(
                        &shape,
                        Stroke::default()
                            .with_color(Color::from_rgb(0.24, 0.92, 1.0))
                            .with_width(1.5),
                    );
                } else if is_sibling {
                    frame.stroke(
                        &shape,
                        Stroke::default()
                            .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.45))
                            .with_width(1.0),
                    );
                } else if audible && nw >= 4.0 {
                    // Dark hairline outline separates stacked notes in chords cleanly.
                    frame.stroke(
                        &shape,
                        Stroke::default()
                            .with_color(Color::from_rgba(0.03, 0.04, 0.06, 0.52))
                            .with_width(0.75),
                    );
                }
            }

            // 4a. Slur arcs and slide glide lines for MaaC connected (`join`) notes
            // using precomputed join index pairs (zero per-frame HashMap allocation).
            for &(prev_idx, cur_idx) in &index.join_edges {
                let (Some(prev), Some(note)) = (
                    self.project.notes.get(prev_idx),
                    self.project.notes.get(cur_idx),
                ) else {
                    continue;
                };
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
                let r_prev = self.note_rect(prev, w, h);
                let r_cur = self.note_rect(note, w, h);
                let p0 = Point::new(
                    (r_prev.x + r_prev.width * 0.7).clamp(gx, w),
                    r_prev.y + note_h * 0.5,
                );
                let p1 = Point::new(
                    (r_cur.x + (r_cur.width * 0.25).min(12.0)).clamp(gx, w),
                    r_cur.y + note_h * 0.5,
                );
                if note.join_slide_s.is_some() {
                    frame.stroke(
                        &Path::line(p0, p1),
                        Stroke::default()
                            .with_color(Color::from_rgba(0.28, 0.92, 0.98, 0.90))
                            .with_width(1.8),
                    );
                    frame.fill(&Path::circle(p1, 2.4), Color::from_rgb(0.28, 0.92, 0.98));
                } else if note.join_slur {
                    let mid_x = (p0.x + p1.x) * 0.5;
                    let arch_y = (p0.y.min(p1.y) - (note_h + 7.0)).max(roll_top + 2.0);
                    let arc = Path::new(|b| {
                        b.move_to(Point::new(p0.x, r_prev.y));
                        b.quadratic_curve_to(Point::new(mid_x, arch_y), Point::new(p1.x, r_cur.y));
                    });
                    frame.stroke(
                        &arc,
                        Stroke::default()
                            .with_color(Color::from_rgba(0.98, 0.82, 0.34, 0.86))
                            .with_width(1.4),
                    );
                }
            }
        });

        // 5a0. Piano-roll Velocity Lane (collapsible stem editor).
        if let Some((vel_top, vel_bot)) = self.vel_bounds(h) {
            let vel_h = vel_bot - vel_top;
            let inner_top = vel_top + 14.0;
            let inner_bot = vel_bot - 4.0;
            let inner_h = (inner_bot - inner_top).max(6.0);
            frame.fill_rectangle(
                Point::new(gx, vel_top),
                Size::new(tw, vel_h),
                Color::from_rgb(0.052, 0.058, 0.076),
            );
            frame.stroke(
                &Path::line(Point::new(gx, vel_top), Point::new(w, vel_top)),
                Stroke::default()
                    .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.12))
                    .with_width(1.0),
            );
            let mid_y = inner_bot - 0.5 * inner_h;
            frame.stroke(
                &Path::line(Point::new(gx, mid_y), Point::new(w, mid_y)),
                Stroke::default()
                    .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.05))
                    .with_width(1.0),
            );
            frame.fill_text(Text {
                content: "drag stems to edit dynamics".into(),
                position: Point::new(gx + 7.0, vel_top + 2.5),
                color: Color::from_rgba(0.56, 0.62, 0.74, 0.55),
                size: iced::Pixels(9.0),
                ..Text::default()
            });

            self.cache.with_project_index(self.project, |index| {
                let onset_range = index.visible_note_onset_range(&self.project.notes, v0, v1);
                for note in &self.project.notes[onset_range] {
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
                    if x < gx || x > w {
                        continue;
                    }
                    let is_selected = self.selected_notes.contains(&note.address);
                    let audible = self
                        .audible_tracks
                        .get(note.track_idx)
                        .copied()
                        .unwrap_or(true);
                    let stem_h = (note.velocity.clamp(0.05, 1.0) * inner_h).max(2.0);
                    let y_top = inner_bot - stem_h;
                    let base = track_color(note.track_idx);
                    let alpha = if is_selected {
                        1.0
                    } else if audible {
                        0.82
                    } else {
                        0.18
                    };
                    let color = Color::from_rgba(base.r, base.g, base.b, alpha);
                    frame.stroke(
                        &Path::line(Point::new(x, inner_bot), Point::new(x, y_top)),
                        Stroke::default()
                            .with_color(color)
                            .with_width(if is_selected { 2.4 } else { 1.7 }),
                    );
                    frame.fill(
                        &Path::circle(Point::new(x, y_top), if is_selected { 3.3 } else { 2.3 }),
                        if is_selected { Color::WHITE } else { color },
                    );
                }
            });
        }

        // 5a. Automation curve lane (static snapshot; active point drags overlay dynamically).
        self.draw_automation_lane(frame, w, h, None);

        // 5a2. Native MaaC `audio` clip waveform lane (when project has audio clips).
        if let Some((aud_top, aud_bot)) = self.audio_clip_bounds(h) {
            let aud_h = aud_bot - aud_top;
            frame.fill_rectangle(
                Point::new(gx, aud_top),
                Size::new(tw, aud_h),
                Color::from_rgb(0.052, 0.068, 0.084),
            );
            frame.stroke(
                &Path::line(Point::new(gx, aud_top), Point::new(w, aud_top)),
                Stroke::default()
                    .with_color(Color::from_rgba(0.28, 0.78, 0.84, 0.24))
                    .with_width(1.0),
            );
            frame.fill_text(Text {
                content: format!(
                    "{} clips · drag clip to move / edges to trim",
                    self.project.audio_clips.len()
                ),
                position: Point::new(gx + 7.0, aud_top + 2.5),
                color: Color::from_rgba(0.45, 0.82, 0.88, 0.68),
                size: iced::Pixels(9.0),
                ..Text::default()
            });

            let wave_top = aud_top + 15.0;
            let wave_h = (aud_bot - 4.0 - wave_top).max(12.0);
            let mid_y = wave_top + wave_h * 0.5;
            for (idx, clip) in self.project.audio_clips.iter().enumerate() {
                if (clip.end_frame as f64) < v0 || (clip.start_frame as f64) > v1 {
                    continue;
                }
                let x0 = self.frame_to_x(clip.start_frame, w).max(gx);
                let x1 = self.frame_to_x(clip.end_frame, w).min(w).max(x0 + 6.0);
                if x1 <= gx + 1.0 {
                    continue;
                }
                let cw = (x1 - x0).max(6.0);
                let is_sel = self.selected_audio_clip_id == Some(clip.id.as_str());
                let tint = if idx % 2 == 0 {
                    Color::from_rgb(0.18, 0.74, 0.82)
                } else {
                    Color::from_rgb(0.92, 0.52, 0.34)
                };
                let clip_path = Path::rounded_rectangle(
                    Point::new(x0, wave_top),
                    Size::new(cw, wave_h),
                    Radius::from(3.5),
                );
                frame.fill(
                    &clip_path,
                    Color::from_rgba(tint.r, tint.g, tint.b, if is_sel { 0.26 } else { 0.14 }),
                );

                // Mirrored peak waveform envelope.
                if !clip.peaks.is_empty() && cw >= 6.0 {
                    let bins = clip.peaks.len();
                    let bar_w = (cw / bins as f32).max(1.2);
                    for (bi, &pk) in clip.peaks.iter().enumerate() {
                        let bx = x0 + (bi as f32 / bins as f32) * cw;
                        if bx > x1 {
                            break;
                        }
                        let amp = (pk.clamp(0.0, 1.0) * (wave_h * 0.45)).max(1.0);
                        frame.fill_rectangle(
                            Point::new(bx, mid_y - amp),
                            Size::new(bar_w.min(x1 - bx), amp * 2.0),
                            Color::from_rgba(
                                tint.r,
                                tint.g,
                                tint.b,
                                if is_sel { 0.92 } else { 0.72 },
                            ),
                        );
                    }
                }

                // Fade-in / fade-out envelope ramps.
                let clip_ms = ((clip.end_frame.saturating_sub(clip.start_frame)) as f64
                    / f64::from(self.project.sample_rate_hz.max(1))
                    * 1000.0)
                    .max(1.0) as f32;
                if clip.fade_in_ms > 0.0 && cw >= 12.0 {
                    let fw = ((clip.fade_in_ms / clip_ms).clamp(0.0, 0.48) * cw).max(4.0);
                    let tri = Path::new(|b| {
                        b.move_to(Point::new(x0, wave_top));
                        b.line_to(Point::new(x0 + fw, wave_top));
                        b.line_to(Point::new(x0, wave_top + wave_h));
                        b.close();
                    });
                    frame.fill(&tri, Color::from_rgba(0.04, 0.05, 0.08, 0.45));
                    frame.stroke(
                        &Path::line(
                            Point::new(x0, wave_top + wave_h),
                            Point::new(x0 + fw, wave_top),
                        ),
                        Stroke::default()
                            .with_color(Color::from_rgba(0.98, 0.88, 0.46, 0.85))
                            .with_width(1.2),
                    );
                }
                if clip.fade_out_ms > 0.0 && cw >= 12.0 {
                    let fw = ((clip.fade_out_ms / clip_ms).clamp(0.0, 0.48) * cw).max(4.0);
                    let tri = Path::new(|b| {
                        b.move_to(Point::new(x1, wave_top));
                        b.line_to(Point::new(x1 - fw, wave_top));
                        b.line_to(Point::new(x1, wave_top + wave_h));
                        b.close();
                    });
                    frame.fill(&tri, Color::from_rgba(0.04, 0.05, 0.08, 0.45));
                    frame.stroke(
                        &Path::line(
                            Point::new(x1 - fw, wave_top),
                            Point::new(x1, wave_top + wave_h),
                        ),
                        Stroke::default()
                            .with_color(Color::from_rgba(0.98, 0.88, 0.46, 0.85))
                            .with_width(1.2),
                    );
                }

                frame.stroke(
                    &clip_path,
                    Stroke::default()
                        .with_color(if is_sel {
                            Color::WHITE
                        } else {
                            Color::from_rgba(tint.r, tint.g, tint.b, 0.68)
                        })
                        .with_width(if is_sel { 1.6 } else { 1.0 }),
                );
                if is_sel && cw >= 18.0 {
                    let handle_col = Color::from_rgba(1.0, 1.0, 1.0, 0.85);
                    frame.fill_rectangle(
                        Point::new(x0 + 1.5, wave_top + 5.0),
                        Size::new(2.5, (wave_h - 10.0).max(4.0)),
                        handle_col,
                    );
                    frame.fill_rectangle(
                        Point::new(x1 - 4.0, wave_top + 5.0),
                        Size::new(2.5, (wave_h - 10.0).max(4.0)),
                        handle_col,
                    );
                }
                if cw >= 28.0 {
                    let rev = if clip.reverse { " ◀" } else { "" };
                    let raw_label = if cw >= 86.0 {
                        let take_badge = self
                            .project
                            .takes
                            .clip_badge(&clip.id)
                            .map(|(_, tk)| format!(" [{tk}]"))
                            .unwrap_or_default();
                        format!("{}{take_badge}{rev}", clip.id)
                    } else {
                        format!("{}{rev}", clip.id)
                    };
                    let max_chars = ((cw - 10.0) / 5.6).floor().max(2.0) as usize;
                    let clipped: String = raw_label.chars().take(max_chars).collect();
                    frame.fill_text(Text {
                        content: clipped,
                        position: Point::new(x0 + 6.0, wave_top + 2.5),
                        color: Color::from_rgba(0.96, 0.98, 1.0, 0.94),
                        size: iced::Pixels(9.5),
                        ..Text::default()
                    });
                }
            }
        }

        // 5b. Bottom drum / percussion hit strip (binary-searched by visible frame range).
        if let Some((strip_top, strip_bot)) = self.drum_bounds(h) {
            let drum_h = strip_bot - strip_top;
            frame.fill_rectangle(
                Point::new(gx, strip_top),
                Size::new(tw, drum_h),
                Color::from_rgb(0.050, 0.056, 0.072),
            );
            frame.stroke(
                &Path::line(Point::new(gx, strip_top), Point::new(w, strip_top)),
                Stroke::default()
                    .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.12))
                    .with_width(1.0),
            );
            frame.fill_text(Text {
                content: "click / drag vel·time / dbl-click add".into(),
                position: Point::new(gx + 7.0, strip_top + 3.0),
                color: Color::from_rgba(0.56, 0.62, 0.72, 0.50),
                size: iced::Pixels(9.0),
                ..Text::default()
            });
            self.cache.with_project_index(self.project, |index| {
                let hit_range = index.visible_hit_range(&self.project.hits, v0, v1);
                for hit in &self.project.hits[hit_range] {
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
                    if x < gx || x > w {
                        continue;
                    }
                    let bar_h = (hit.velocity * (drum_h - 16.0)).max(6.0);
                    let y = strip_bot - 4.0 - bar_h;
                    let base = track_color(hit.track_idx);
                    let audible = self
                        .audible_tracks
                        .get(hit.track_idx)
                        .copied()
                        .unwrap_or(true);
                    let is_selected = self
                        .selected_hit_address
                        .is_some_and(|addr| addr == hit.address);
                    let is_sibling = !is_selected
                        && self.selected_hit_address.is_some()
                        && self
                            .selected_source_path
                            .is_some_and(|sp| !sp.is_empty() && sp == hit.source_path.as_slice());
                    let alpha = if is_selected {
                        1.0
                    } else if audible {
                        0.88
                    } else {
                        0.16
                    };
                    let bar_w = if is_selected { 4.0 } else { 2.8 };
                    let bar_path = Path::rounded_rectangle(
                        Point::new(x, y),
                        Size::new(bar_w, bar_h),
                        Radius::from(1.2),
                    );
                    frame.fill(&bar_path, Color::from_rgba(base.r, base.g, base.b, alpha));
                    if is_selected {
                        frame.stroke(
                            &Path::rounded_rectangle(
                                Point::new(x - 1.0, y - 1.0),
                                Size::new(bar_w + 2.0, bar_h + 2.0),
                                Radius::from(1.5),
                            ),
                            Stroke::default().with_color(Color::WHITE).with_width(1.5),
                        );
                    } else if is_sibling {
                        frame.stroke(
                            &bar_path,
                            Stroke::default()
                                .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.45))
                                .with_width(1.0),
                        );
                    }
                }
            });
        }

        // 6a. Left 44px Piano Keyboard & Lane Header Gutter (drawn over canvas edge).
        self.draw_left_gutter(frame, h, roll_top, roll_bottom, roll_h);

        // Ruler bottom hairline divider across full width.
        frame.stroke(
            &Path::line(Point::new(0.0, RULER_HEIGHT), Point::new(w, RULER_HEIGHT)),
            Stroke::default()
                .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.13))
                .with_width(1.0),
        );

        // 6b. Timeline Review Pins (collaborative bar annotations shared with the AI agent).
        for pin in self.review_pins {
            if (pin.frame as f64) < v0 || (pin.frame as f64) > v1 {
                continue;
            }
            let px = self.frame_to_x(pin.frame, w);
            if px < gx || px > w {
                continue;
            }
            let pin_color = if pin.resolved {
                Color::from_rgb(0.24, 0.74, 0.54)
            } else {
                Color::from_rgb(0.96, 0.60, 0.18)
            };
            frame.stroke(
                &Path::line(
                    Point::new(px, RULER_HEIGHT),
                    Point::new(px, h - CHECKPOINT_BAR_HEIGHT),
                ),
                Stroke::default()
                    .with_color(Color::from_rgba(
                        pin_color.r,
                        pin_color.g,
                        pin_color.b,
                        if pin.resolved { 0.22 } else { 0.45 },
                    ))
                    .with_width(1.2),
            );
            let badge_w = 24.0;
            let badge_x = (px - badge_w * 0.5).clamp(gx + 2.0, (w - badge_w - 2.0).max(gx + 2.0));
            let badge = Path::rounded_rectangle(
                Point::new(badge_x, RULER_HEIGHT - 16.0),
                Size::new(badge_w, 14.0),
                Radius::from(3.0),
            );
            frame.fill(&badge, pin_color);
            frame.fill_text(Text {
                content: format!("#{}", pin.id),
                position: Point::new(badge_x + 3.5, RULER_HEIGHT - 15.0),
                color: Color::from_rgb(0.05, 0.06, 0.08),
                size: iced::Pixels(9.5),
                ..Text::default()
            });
        }
    }

    /// Lightweight uncached overlay drawn at 60 fps during playback and drags:
    /// playhead needle, checkpoint frontier bar, live MIDI recording notes, and
    /// active drag/marquee/rubberband ghosts.
    fn draw_dynamic_layer(&self, frame: &mut Frame, state: &InteractionState, bounds: Rectangle) {
        let w = bounds.width;
        let h = bounds.height;
        let gx = PIANO_GUTTER_WIDTH;
        let tw = self.timeline_width(w);
        let (v0, v1) = self.view_window();
        let (roll_top, roll_bottom, roll_h, note_h) = self.roll_bounds(h);
        let min_p = self.project.min_pitch;
        let max_p = self.project.max_pitch;
        let pitch_span = (max_p - min_p).max(1.0);

        // Live loop drag preview.
        let preview_loop = state.dragging_loop.and_then(|(a, b)| {
            let (s, mut e) = if a <= b { (a, b) } else { (b, a) };
            if state.drag_moved && self.snap_to_bar && !state.alt_held && e == s {
                e = self.project.next_bar_after(s);
            }
            (state.drag_moved && e > s + 256).then_some(RenderSpan { start: s, end: e })
        });
        if let Some(span) = preview_loop {
            let lx0 = self.frame_to_x(span.start, w).clamp(gx, w);
            let lx1 = self.frame_to_x(span.end, w).clamp(gx, w);
            if lx1 > lx0 {
                let band_color = Color::from_rgba(0.28, 0.80, 0.96, 0.14);
                let bar_color = Color::from_rgba(0.32, 0.84, 0.98, 0.88);
                frame.fill_rectangle(
                    Point::new(lx0, roll_top),
                    Size::new(lx1 - lx0, h - roll_top - CHECKPOINT_BAR_HEIGHT),
                    band_color,
                );
                frame.fill_rectangle(Point::new(lx0, 0.0), Size::new(lx1 - lx0, 3.5), bar_color);
                for edge in [lx0, lx1] {
                    frame.stroke(
                        &Path::line(
                            Point::new(edge, 0.0),
                            Point::new(edge, h - CHECKPOINT_BAR_HEIGHT),
                        ),
                        Stroke::default().with_color(bar_color).with_width(1.4),
                    );
                }
            }
        }

        // Marquee multi-selection rectangle (Cmd/Ctrl+drag).
        if let Some((a, b)) = state.marquee {
            let x = a.x.min(b.x).max(gx);
            let y = a.y.min(b.y);
            let mw = (a.x.max(b.x) - x).max(0.0);
            let mh = (a.y - b.y).abs();
            if mw > 2.0 || mh > 2.0 {
                frame.fill_rectangle(
                    Point::new(x, y),
                    Size::new(mw, mh),
                    Color::from_rgba(0.32, 0.76, 0.98, 0.14),
                );
                frame.stroke(
                    &Path::rectangle(Point::new(x, y), Size::new(mw, mh)),
                    Stroke::default()
                        .with_color(Color::from_rgba(0.38, 0.84, 1.0, 0.85))
                        .with_width(1.2),
                );
            }
        }

        // Live drag ghost preview for pitch/timing/duration edits.
        if let Some(drag) = state.note_drag.as_ref().filter(|d| d.moved) {
            let dx = drag.current_pos.x - drag.start_pos.x;
            let dy = drag.start_pos.y - drag.current_pos.y;
            let mut gx0 = self.frame_to_x(drag.orig_on, w);
            let mut gx1 = self.frame_to_x(drag.orig_off, w);
            let mut gmidi = drag.orig_midi;
            let label = match drag.mode {
                NoteDragMode::ResizeRight => {
                    gx1 = (gx1 + dx).max(gx0 + 4.0);
                    let df = (dx as f64 / tw as f64) * (v1 - v0);
                    let q16 = (df / (self.quarter_frames() / 4.0)).round() as i64;
                    format!("dur {:+}/4q", q16)
                }
                NoteDragMode::Move => {
                    if dy.abs() >= dx.abs() {
                        let semis = ((dy / roll_h) * pitch_span).round() as i32;
                        gmidi = (drag.orig_midi + semis as f32).clamp(min_p, max_p);
                        format!(
                            "{} ({:+})",
                            midi_to_pitch_symbol(gmidi.round() as i32),
                            semis
                        )
                    } else {
                        gx0 += dx;
                        gx1 += dx;
                        let df = (dx as f64 / tw as f64) * (v1 - v0);
                        let q16 = (df / (self.quarter_frames() / 4.0)).round() as i64;
                        format!("at {:+}/4q", q16)
                    }
                }
            };
            gx0 = gx0.clamp(gx, w);
            gx1 = gx1.clamp(gx0 + 4.0, w);
            let norm = ((gmidi - min_p) / pitch_span).clamp(0.0, 1.0);
            let gy =
                (roll_bottom - norm * roll_h - note_h * 0.5).clamp(roll_top, roll_bottom - note_h);
            let gw = (gx1 - gx0).max(4.0);
            let ghost = Path::rounded_rectangle(
                Point::new(gx0, gy),
                Size::new(gw, note_h),
                Radius::from(2.0),
            );
            frame.fill(&ghost, Color::from_rgba(1.0, 1.0, 1.0, 0.30));
            frame.stroke(
                &ghost,
                Stroke::default()
                    .with_color(Color::from_rgb(0.36, 0.88, 1.0))
                    .with_width(1.5),
            );
            frame.fill_text(Text {
                content: label,
                position: Point::new(gx0 + 4.0, (gy - 14.0).max(roll_top + 2.0)),
                color: Color::from_rgb(0.92, 0.98, 1.0),
                size: iced::Pixels(10.5),
                ..Text::default()
            });
        }

        // Live MIDI overdub recording preview notes.
        if !self.live_recorded_notes.is_empty() {
            let rec_fill = Color::from_rgba(0.96, 0.28, 0.34, 0.86);
            let rec_border = Color::from_rgba(1.0, 0.82, 0.82, 0.95);
            for rn in self.live_recorded_notes {
                if (rn.end_frame as f64) < v0 || (rn.start_frame as f64) > v1 {
                    continue;
                }
                let x0 = self.frame_to_x(rn.start_frame, w).clamp(gx, w);
                let x1 = self.frame_to_x(rn.end_frame, w).clamp(gx, w);
                let nw = (x1 - x0).max(5.0);
                let norm = ((f32::from(rn.midi) - min_p) / pitch_span).clamp(0.0, 1.0);
                let y = (roll_bottom - norm * roll_h - note_h * 0.5)
                    .clamp(roll_top, roll_bottom - note_h);
                let p = Path::rounded_rectangle(
                    Point::new(x0, y),
                    Size::new(nw, note_h),
                    Radius::from(2.0),
                );
                frame.fill(&p, rec_fill);
                frame.stroke(&p, Stroke::default().with_color(rec_border).with_width(1.2));
            }
        }

        // Live velocity stem drag ghost.
        if let Some(drag) = state.vel_drag.as_ref().filter(|d| d.moved) {
            if let Some((vel_top, vel_bot)) = self.vel_bounds(h) {
                let inner_top = vel_top + 14.0;
                let inner_bot = vel_bot - 4.0;
                let inner_h = (inner_bot - inner_top).max(6.0);
                let gx_pos = self.frame_to_x(drag.on_frame, w);
                let stem_h = (drag.current_vel.clamp(0.05, 1.0) * inner_h).max(2.0);
                let gy = inner_bot - stem_h;
                let accent = Color::from_rgb(0.36, 0.88, 1.0);
                frame.stroke(
                    &Path::line(Point::new(gx_pos, inner_bot), Point::new(gx_pos, gy)),
                    Stroke::default().with_color(accent).with_width(2.8),
                );
                frame.fill(&Path::circle(Point::new(gx_pos, gy), 3.8), Color::WHITE);
                frame.fill_text(Text {
                    content: format!("vel {:.2}", drag.current_vel),
                    position: Point::new((gx_pos + 7.0).min(w - 58.0), vel_top + 2.0),
                    color: Color::WHITE,
                    size: iced::Pixels(9.5),
                    ..Text::default()
                });
            }
        }

        // Live automation point drag rubberband (redraws only the automation lane strip).
        if let Some(drag) = state.auto_drag.as_ref().filter(|d| d.moved) {
            self.draw_automation_lane(frame, w, h, Some(drag));
        }

        // Live audio clip move/trim drag ghost.
        if let Some(drag) = state.audio_drag.as_ref().filter(|d| d.moved) {
            if let Some((aud_top, aud_bot)) = self.audio_clip_bounds(h) {
                let wave_top = aud_top + 15.0;
                let wave_h = (aud_bot - 4.0 - wave_top).max(12.0);
                let orig_x0 = self.frame_to_x(drag.orig_start_frame, w);
                let orig_x1 = self.frame_to_x(drag.orig_end_frame, w).max(orig_x0 + 6.0);
                let dx = drag.current_x - drag.start_x;
                let (gx0, gx1) = match drag.mode {
                    AudioClipDragMode::Move => {
                        let gx0 = (orig_x0 + dx).max(gx);
                        (gx0, (gx0 + (orig_x1 - orig_x0)).min(w))
                    }
                    AudioClipDragMode::TrimLeft => {
                        ((orig_x0 + dx).clamp(gx, orig_x1 - 6.0), orig_x1)
                    }
                    AudioClipDragMode::TrimRight => {
                        (orig_x0.max(gx), (orig_x1 + dx).clamp(orig_x0 + 6.0, w))
                    }
                };
                let gw = (gx1 - gx0).max(6.0);
                let gpath = Path::rounded_rectangle(
                    Point::new(gx0, wave_top),
                    Size::new(gw, wave_h),
                    Radius::from(3.5),
                );
                frame.fill(&gpath, Color::from_rgba(0.98, 0.84, 0.30, 0.22));
                frame.stroke(
                    &gpath,
                    Stroke::default()
                        .with_color(Color::from_rgb(0.98, 0.84, 0.30))
                        .with_width(1.6),
                );
            }
        }

        // Live drum hit drag ghost.
        if let Some(drag) = state.hit_drag.as_ref().filter(|d| d.moved) {
            if let Some((strip_top, strip_bot)) = self.drum_bounds(h) {
                let drum_h = strip_bot - strip_top;
                let dx = drag.current_pos.x - drag.start_pos.x;
                let dy = drag.start_pos.y - drag.current_pos.y;
                let mut gx_pos = self.frame_to_x(drag.orig_on, w);
                let mut gvel = drag.orig_velocity;
                let label = if dy.abs() >= dx.abs() {
                    gvel = (drag.orig_velocity + dy / (drum_h - 14.0)).clamp(0.05, 1.0);
                    format!("vel {:.2}", gvel)
                } else {
                    gx_pos += dx;
                    let df = (dx as f64 / tw as f64) * (v1 - v0);
                    let q16 = (df / (self.quarter_frames() / 4.0)).round() as i64;
                    format!("at {:+}/4q", q16)
                };
                gx_pos = gx_pos.clamp(gx, w);
                let gh = (gvel * (drum_h - 16.0)).max(6.0);
                let gy = strip_bot - 4.0 - gh;
                frame.fill_rectangle(
                    Point::new(gx_pos, gy),
                    Size::new(4.0, gh),
                    Color::from_rgba(0.36, 0.88, 1.0, 0.78),
                );
                frame.fill_text(Text {
                    content: label,
                    position: Point::new((gx_pos + 6.0).min(w - 60.0), strip_top + 14.0),
                    color: Color::WHITE,
                    size: iced::Pixels(10.0),
                    ..Text::default()
                });
            }
        }

        // Checkpoint frontier bar at the very bottom.
        let ck_y = h - CHECKPOINT_BAR_HEIGHT;
        frame.fill_rectangle(
            Point::new(0.0, ck_y),
            Size::new(w, CHECKPOINT_BAR_HEIGHT),
            Color::from_rgb(0.042, 0.048, 0.064),
        );
        if self.checkpoint_frame > 0 {
            let ck_x = self.frame_to_x(self.checkpoint_frame, w).clamp(gx, w);
            frame.fill_rectangle(
                Point::new(gx, ck_y),
                Size::new((ck_x - gx).max(0.0), CHECKPOINT_BAR_HEIGHT),
                Color::from_rgb(0.20, 0.76, 0.66),
            );
        }

        // Playhead needle + sleek DAW triangle cap.
        if (self.playhead_frame as f64) >= v0 && (self.playhead_frame as f64) <= v1 {
            let px = self.frame_to_x(self.playhead_frame, w).clamp(gx, w);
            let needle_color = if self.approximate {
                Color::from_rgb(0.96, 0.72, 0.22)
            } else if self.stale {
                Color::from_rgb(0.36, 0.76, 0.98)
            } else {
                Color::from_rgb(0.96, 0.34, 0.36)
            };
            frame.stroke(
                &Path::line(
                    Point::new(px, 0.0),
                    Point::new(px, h - CHECKPOINT_BAR_HEIGHT),
                ),
                Stroke::default().with_color(needle_color).with_width(1.8),
            );
            let head = Path::new(|b| {
                b.move_to(Point::new(px - 5.5, 0.0));
                b.line_to(Point::new(px + 5.5, 0.0));
                b.line_to(Point::new(px + 5.5, 4.0));
                b.line_to(Point::new(px, 10.0));
                b.line_to(Point::new(px - 5.5, 4.0));
                b.close();
            });
            frame.fill(&head, needle_color);
        }
    }

    fn draw_automation_lane(
        &self,
        frame: &mut Frame,
        w: f32,
        h: f32,
        auto_drag: Option<&AutoPointDrag>,
    ) {
        let Some((auto_top, auto_bot)) = self.auto_bounds(h) else {
            return;
        };
        let gx = PIANO_GUTTER_WIDTH;
        let tw = self.timeline_width(w);
        let lane_idx = self
            .active_auto_lane
            .min(self.project.automations.len().saturating_sub(1));
        let auto_h = auto_bot - auto_top;
        frame.fill_rectangle(
            Point::new(gx, auto_top),
            Size::new(tw, auto_h),
            Color::from_rgb(0.055, 0.062, 0.082),
        );
        frame.stroke(
            &Path::line(Point::new(gx, auto_top), Point::new(w, auto_top)),
            Stroke::default()
                .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.12))
                .with_width(1.0),
        );
        let Some(lane) = self.project.automations.get(lane_idx) else {
            return;
        };
        let accent = lane
            .track_idx
            .map(track_color)
            .unwrap_or(Color::from_rgb(0.94, 0.74, 0.28));
        let title = format!("{}.{} ({})", lane.target_node, lane.target_param, lane.id);
        frame.fill_text(Text {
            content: title,
            position: Point::new(gx + 7.0, auto_top + 2.5),
            color: Color::from_rgba(accent.r, accent.g, accent.b, 0.90),
            size: iced::Pixels(9.5),
            ..Text::default()
        });
        let range_label = format!(
            "{} .. {}",
            format_param_value(lane.unit, lane.min_val),
            format_param_value(lane.unit, lane.max_val)
        );
        frame.fill_text(Text {
            content: range_label,
            position: Point::new((w - 72.0).max(gx + 160.0), auto_top + 2.5),
            color: Color::from_rgba(0.60, 0.66, 0.76, 0.65),
            size: iced::Pixels(9.0),
            ..Text::default()
        });

        let mut pts_xy: Vec<(f32, f32, &str, usize, f32)> = lane
            .points
            .iter()
            .map(|pt| {
                let effective_val = auto_drag
                    .filter(|d| d.moved && d.lane_idx == lane_idx && d.point_idx == pt.index)
                    .map(|d| {
                        self.auto_y_to_val(
                            d.current_pos.y,
                            auto_top,
                            auto_bot,
                            lane.min_val,
                            lane.max_val,
                        )
                    })
                    .unwrap_or(pt.value);
                let px = self.frame_to_x(pt.frame, w);
                let py = self.auto_val_to_y(
                    effective_val,
                    auto_top,
                    auto_bot,
                    lane.min_val,
                    lane.max_val,
                );
                (px, py, pt.shape.as_str(), pt.index, effective_val)
            })
            .collect();

        if !pts_xy.is_empty() {
            let base_y = auto_bot - 6.0;
            let curve_path = Path::new(|b| {
                let first = pts_xy[0];
                b.move_to(Point::new(first.0.clamp(gx, w), first.1));
                for pair in pts_xy.windows(2) {
                    let (_, y0, shape, _, _) = pair[0];
                    let (x1, y1, _, _, _) = pair[1];
                    let cx1 = x1.clamp(gx, w);
                    if shape == "step" {
                        b.line_to(Point::new(cx1, y0));
                        b.line_to(Point::new(cx1, y1));
                    } else {
                        b.line_to(Point::new(cx1, y1));
                    }
                }
                if let Some(last) = pts_xy.last() {
                    b.line_to(Point::new(w, last.1));
                }
            });
            let area_path = Path::new(|b| {
                let first = pts_xy[0];
                b.move_to(Point::new(first.0.clamp(gx, w), base_y));
                b.line_to(Point::new(first.0.clamp(gx, w), first.1));
                for pair in pts_xy.windows(2) {
                    let (_, y0, shape, _, _) = pair[0];
                    let (x1, y1, _, _, _) = pair[1];
                    let cx1 = x1.clamp(gx, w);
                    if shape == "step" {
                        b.line_to(Point::new(cx1, y0));
                        b.line_to(Point::new(cx1, y1));
                    } else {
                        b.line_to(Point::new(cx1, y1));
                    }
                }
                if let Some(last) = pts_xy.last() {
                    b.line_to(Point::new(w, last.1));
                    b.line_to(Point::new(w, base_y));
                }
                b.close();
            });
            frame.fill(
                &area_path,
                Color::from_rgba(accent.r, accent.g, accent.b, 0.14),
            );
            frame.stroke(
                &curve_path,
                Stroke::default().with_color(accent).with_width(1.8),
            );

            for (px, py, _, pidx, eff_val) in pts_xy.drain(..) {
                if px < gx - 4.0 || px > w + 6.0 {
                    continue;
                }
                let is_sel = self.selected_auto_point == Some((lane_idx, pidx));
                let radius = if is_sel { 4.8 } else { 3.5 };
                frame.fill(
                    &Path::circle(Point::new(px, py), radius),
                    if is_sel { Color::WHITE } else { accent },
                );
                frame.stroke(
                    &Path::circle(Point::new(px, py), radius),
                    Stroke::default()
                        .with_color(Color::from_rgb(0.06, 0.07, 0.10))
                        .with_width(1.2),
                );
                let dragging_this = auto_drag
                    .is_some_and(|d| d.moved && d.lane_idx == lane_idx && d.point_idx == pidx);
                if dragging_this {
                    frame.fill_text(Text {
                        content: format_param_value(lane.unit, eff_val),
                        position: Point::new(
                            (px + 8.0).min(w - 60.0),
                            (py - 12.0).max(auto_top + 12.0),
                        ),
                        color: Color::WHITE,
                        size: iced::Pixels(10.0),
                        ..Text::default()
                    });
                }
            }
        }
    }

    fn draw_left_gutter(
        &self,
        frame: &mut Frame,
        h: f32,
        roll_top: f32,
        roll_bottom: f32,
        roll_h: f32,
    ) {
        let gx = PIANO_GUTTER_WIDTH;
        let min_p = self.project.min_pitch;
        let max_p = self.project.max_pitch;
        let pitch_span = (max_p - min_p).max(1.0);
        let row_h = (roll_h / pitch_span).max(1.5);
        let lo_midi = (min_p.floor() as i32).max(12);
        let hi_midi = (max_p.ceil() as i32).min(119);

        // Base gutter surface.
        frame.fill_rectangle(
            Point::ORIGIN,
            Size::new(gx, h - CHECKPOINT_BAR_HEIGHT),
            Color::from_rgb(0.078, 0.088, 0.114),
        );

        // Ruler corner header.
        frame.fill_text(Text {
            content: "BARS".into(),
            position: Point::new(8.0, RULER_HEIGHT - 15.0),
            color: Color::from_rgba(0.56, 0.62, 0.72, 0.72),
            size: iced::Pixels(8.5),
            ..Text::default()
        });

        // Chord lane corner header.
        if let Some((ch_top, ch_bot)) = self.chord_track_bounds() {
            frame.fill_rectangle(
                Point::new(0.0, ch_top),
                Size::new(gx, ch_bot - ch_top),
                Color::from_rgb(0.075, 0.078, 0.116),
            );
            frame.fill_text(Text {
                content: "CHORD".into(),
                position: Point::new(5.5, ch_top + 6.5),
                color: Color::from_rgba(0.72, 0.60, 0.96, 0.85),
                size: iced::Pixels(8.0),
                ..Text::default()
            });
            frame.stroke(
                &Path::line(Point::new(0.0, ch_bot), Point::new(gx, ch_bot)),
                Stroke::default()
                    .with_color(Color::from_rgba(0.66, 0.52, 0.96, 0.24))
                    .with_width(1.0),
            );
        }

        // Piano keyboard strip across [roll_top..roll_bottom].
        // Refined dark-studio silver-ivory white keys (not glaring pure white).
        frame.fill_rectangle(
            Point::new(0.0, roll_top),
            Size::new(gx - 1.0, roll_h),
            Color::from_rgb(0.73, 0.76, 0.81),
        );
        // Subtle right inner highlight on white keys.
        frame.fill_rectangle(
            Point::new(gx - 2.0, roll_top),
            Size::new(1.0, roll_h),
            Color::from_rgba(1.0, 1.0, 1.0, 0.24),
        );

        let black_w = 24.0_f32;
        for m in lo_midi..=hi_midi {
            let norm = (m as f32 - min_p) / pitch_span;
            let y_center = roll_bottom - norm * roll_h;
            let y_top = (y_center - row_h * 0.5).clamp(roll_top, roll_bottom);
            let y_bot = (y_center + row_h * 0.5).clamp(roll_top, roll_bottom);
            let h_row = y_bot - y_top;
            if h_row <= 0.25 {
                continue;
            }
            let pc = m.rem_euclid(12);
            if is_black_key(m) {
                // Midline seam on the white-key portion behind this black key.
                frame.stroke(
                    &Path::line(
                        Point::new(black_w, y_center),
                        Point::new(gx - 1.0, y_center),
                    ),
                    Stroke::default()
                        .with_color(Color::from_rgba(0.14, 0.16, 0.22, 0.45))
                        .with_width(0.8),
                );
                // Raised charcoal-obsidian black key.
                let key_path = Path::rounded_rectangle(
                    Point::new(0.0, y_top + 0.3),
                    Size::new(black_w, (h_row - 0.6).max(1.0)),
                    Radius {
                        top_left: 0.0,
                        top_right: 2.0,
                        bottom_right: 2.0,
                        bottom_left: 0.0,
                    },
                );
                frame.fill(&key_path, Color::from_rgb(0.10, 0.115, 0.155));
                if h_row >= 3.0 {
                    frame.fill_rectangle(
                        Point::new(black_w - 2.0, y_top + 0.8),
                        Size::new(1.2, (h_row - 1.6).max(1.0)),
                        Color::from_rgba(1.0, 1.0, 1.0, 0.14),
                    );
                }
            } else if pc == 0 || pc == 5 {
                // Full-width divider between B|C and E|F.
                frame.stroke(
                    &Path::line(Point::new(0.0, y_bot), Point::new(gx - 1.0, y_bot)),
                    Stroke::default()
                        .with_color(Color::from_rgba(
                            0.10,
                            0.12,
                            0.17,
                            if pc == 0 { 0.72 } else { 0.48 },
                        ))
                        .with_width(if pc == 0 { 1.0 } else { 0.8 }),
                );
            }

            // Scale tonic indicator bar along the right edge of the key.
            if self.scale_guide.is_tonic(m) {
                frame.fill_rectangle(
                    Point::new(gx - 4.0, y_top + 0.5),
                    Size::new(3.0, (h_row - 1.0).max(1.0)),
                    Color::from_rgb(0.16, 0.76, 0.84),
                );
            }

            // Octave C labels right-aligned on white C keys.
            if pc == 0 && y_center >= roll_top + 5.0 && y_center <= roll_bottom - 4.0 {
                let octave = (m / 12) - 1;
                frame.fill_text(Text {
                    content: format!("C{octave}"),
                    position: Point::new(25.5, (y_center - 4.8).max(roll_top + 1.0)),
                    color: Color::from_rgb(0.14, 0.16, 0.22),
                    size: iced::Pixels(8.5),
                    ..Text::default()
                });
            }
        }

        // Lower lane gutter labels (VEL / AUTO / AUDIO / HITS).
        if let Some((top, bot)) = self.vel_bounds(h) {
            draw_lane_gutter_badge(frame, top, bot, "VEL", Color::from_rgb(0.62, 0.70, 0.84));
        }
        if let Some((top, bot)) = self.auto_bounds(h) {
            draw_lane_gutter_badge(frame, top, bot, "AUTO", Color::from_rgb(0.94, 0.74, 0.28));
        }
        if let Some((top, bot)) = self.audio_clip_bounds(h) {
            draw_lane_gutter_badge(frame, top, bot, "AUDIO", Color::from_rgb(0.32, 0.84, 0.90));
        }
        if let Some((top, bot)) = self.drum_bounds(h) {
            draw_lane_gutter_badge(frame, top, bot, "HITS", Color::from_rgb(0.94, 0.56, 0.36));
        }

        // Right gutter border seam + subtle drop shadow cast onto the timeline.
        frame.stroke(
            &Path::line(
                Point::new(gx, 0.0),
                Point::new(gx, h - CHECKPOINT_BAR_HEIGHT),
            ),
            Stroke::default()
                .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.12))
                .with_width(1.0),
        );
        frame.fill_rectangle(
            Point::new(gx + 1.0, RULER_HEIGHT),
            Size::new(5.0, (h - RULER_HEIGHT - CHECKPOINT_BAR_HEIGHT).max(0.0)),
            Color::from_rgba(0.0, 0.0, 0.0, 0.22),
        );
    }
}

fn draw_lane_gutter_badge(frame: &mut Frame, top: f32, bot: f32, label: &str, accent: Color) {
    let gx = PIANO_GUTTER_WIDTH;
    frame.fill_rectangle(
        Point::new(0.0, top),
        Size::new(gx, bot - top),
        Color::from_rgb(0.072, 0.080, 0.104),
    );
    frame.stroke(
        &Path::line(Point::new(0.0, top), Point::new(gx, top)),
        Stroke::default()
            .with_color(Color::from_rgba(1.0, 1.0, 1.0, 0.12))
            .with_width(1.0),
    );
    // Thin left color rail for lane identity.
    frame.fill_rectangle(
        Point::new(0.0, top + 1.0),
        Size::new(2.5, (bot - top - 2.0).max(1.0)),
        Color::from_rgba(accent.r, accent.g, accent.b, 0.65),
    );
    frame.fill_text(Text {
        content: label.to_owned(),
        position: Point::new(6.5, top + 6.0),
        color: Color::from_rgba(accent.r, accent.g, accent.b, 0.86),
        size: iced::Pixels(8.5),
        ..Text::default()
    });
}

fn choose_bar_stride(visible_bars: usize) -> i64 {
    const STRIDES: [i64; 6] = [1, 2, 4, 8, 16, 32];
    for stride in STRIDES {
        if (visible_bars as i64) / stride <= 24 {
            return stride;
        }
    }
    32
}
