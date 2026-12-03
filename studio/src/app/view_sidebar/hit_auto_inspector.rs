//! Drum hit and automation curve point sidebar inspectors.

use crate::automation::{AutomationLane, AutomationPointView};
use crate::project::RollHit;

use super::super::*;

impl StudioApp {
    pub(super) fn view_drum_hit_inspector<'a>(
        &'a self,
        proj: &'a ProjectData,
        hit: &'a RollHit,
    ) -> Element<'a, Message> {
        let track_name = proj
            .tracks
            .get(hit.track_idx)
            .map(|t| t.name.as_str())
            .unwrap_or("drums");
        let track_col = track_color(hit.track_idx);
        let busy = self.editing;
        let mut header = row![
            text("SELECTED HIT")
                .size(10.5)
                .color(Color::from_rgb(0.58, 0.66, 0.78)),
            Space::new().width(6),
            text(format!("{track_name} · {}", hit.key))
                .size(11)
                .color(track_col),
            space::horizontal(),
        ]
        .align_y(Alignment::Center);
        if hit.shared_occurrences > 1 {
            header = header.push(
                container(
                    text(format!("×{}", hit.shared_occurrences))
                        .size(10)
                        .color(Color::BLACK),
                )
                .padding([1, 5])
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.92, 0.72, 0.24))),
                    border: Border {
                        radius: 3.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );
            header = header.push(Space::new().width(4));
        }
        header = header.push(
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::ClearSelection),
        );

        let path_label = if hit.source_path.is_empty() {
            hit.address.clone()
        } else {
            hit.source_path.join(" / ")
        };
        let pos_label = format!(
            "{} · {}",
            proj.format_bar_position(hit.on_frame),
            format_time(hit.on_frame, proj.sample_rate_hz)
        );
        let mut card = Column::new().spacing(6).push(header).push(
            text(format!("{path_label}   ({pos_label})"))
                .size(11)
                .color(Color::from_rgb(0.76, 0.82, 0.90)),
        );

        if let Some(info) = &self.selected_note_info {
            let sp = info.path.clone();
            if let Some(keys) = proj.track_hit_keys.get(&hit.track_idx) {
                let mut key_row = Row::new().spacing(4).align_y(Alignment::Center);
                for k in keys {
                    let active = info.hit_key.as_deref() == Some(k.as_str());
                    let path = sp.clone();
                    let k_owned = k.clone();
                    key_row = key_row.push(
                        button(text(k).size(10))
                            .padding([2, 6])
                            .style(move |t, s| {
                                if active {
                                    accent_button_style(Color::from_rgb(0.24, 0.62, 0.44), t, s)
                                } else {
                                    studio_button_style(t, s)
                                }
                            })
                            .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                                source_path: path,
                                edit: NoteEdit::SetHitKey(k_owned),
                            })),
                    );
                }
                card = card.push(
                    scrollable(key_row).direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(3).scroller_width(3),
                    )),
                );
            }

            let at_btn = |lbl: &'static str, delta: i64| {
                let path = sp.clone();
                button(text(lbl).size(10.5))
                    .padding([2, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                        source_path: path,
                        edit: NoteEdit::ShiftAtQuarter16ths(delta),
                    }))
            };
            card = card.push(
                row![
                    text("At")
                        .size(11)
                        .width(Length::Fixed(34.0))
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    at_btn("-½", -2),
                    at_btn("-¼", -1),
                    container(text(format_q(info.at_q.0, info.at_q.1)).size(11.5))
                        .width(Length::Fixed(46.0))
                        .center_x(Length::Fixed(46.0)),
                    at_btn("+¼", 1),
                    at_btn("+½", 2),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            );

            let vel_val = self
                .velocity_draft
                .or(info.velocity)
                .unwrap_or(hit.velocity);
            let vel_slider = slider(0.05..=1.0_f32, vel_val, Message::VelocitySliderChanged)
                .step(0.01_f32)
                .on_release(Message::CommitVelocity)
                .width(Length::Fill);
            card = card.push(
                row![
                    text("Vel")
                        .size(11)
                        .width(Length::Fixed(34.0))
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    vel_slider,
                    text(format!("{vel_val:.2}"))
                        .size(11)
                        .color(Color::from_rgb(0.76, 0.82, 0.90)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            );

            let quant_btn = button(text("Quant 1/16").size(10.5))
                .padding([3, 7])
                .style(studio_button_style)
                .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                    source_path: sp.clone(),
                    edit: NoteEdit::QuantizeAt(4),
                }));
            let dup_btn = button(text("Duplicate (⌘D)").size(10.5))
                .padding([3, 7])
                .style(studio_button_style)
                .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                    source_path: sp.clone(),
                    edit: NoteEdit::Duplicate,
                }));
            let del_btn = button(text("Delete (⌫)").size(10.5))
                .padding([3, 7])
                .style(|theme, status| {
                    accent_button_style(Color::from_rgb(0.68, 0.22, 0.26), theme, status)
                })
                .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                    source_path: sp,
                    edit: NoteEdit::Delete,
                }));
            card = card.push(
                row![quant_btn, dup_btn, space::horizontal(), del_btn]
                    .spacing(4)
                    .align_y(Alignment::Center),
            );

            if hit.shared_occurrences > 1 {
                card = card.push(
                    row![
                        text(format!("Shared ×{} occurrences", hit.shared_occurrences))
                            .size(10)
                            .color(Color::from_rgb(0.84, 0.70, 0.36)),
                        space::horizontal(),
                        button(text("Make Unique (Split)").size(10.5))
                            .padding([3, 8])
                            .style(|theme, status| {
                                accent_button_style(
                                    Color::from_rgb(0.74, 0.50, 0.14),
                                    theme,
                                    status,
                                )
                            })
                            .on_press_maybe((!busy).then_some(Message::MaterializeSelectedNote)),
                    ]
                    .align_y(Alignment::Center),
                );
            }
        }

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.112, 0.138, 0.150))),
                border: Border {
                    color: Color::from_rgba(0.45, 0.86, 0.62, 0.40),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_auto_point_inspector<'a>(
        &'a self,
        proj: &'a ProjectData,
        lane: &'a AutomationLane,
        pt: &'a AutomationPointView,
        lane_idx: usize,
        point_idx: usize,
    ) -> Element<'a, Message> {
        let busy = self.editing;
        let accent = lane
            .track_idx
            .map(track_color)
            .unwrap_or(Color::from_rgb(0.96, 0.76, 0.30));
        let header = row![
            text("AUTOMATION POINT")
                .size(10.5)
                .color(Color::from_rgb(0.58, 0.66, 0.78)),
            Space::new().width(6),
            text(format!("{}.{}", lane.target_node, lane.target_param))
                .size(11)
                .color(accent),
            space::horizontal(),
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::ClearSelection),
        ]
        .align_y(Alignment::Center);

        let unit_lbl = if lane.clock_is_seconds { "s" } else { "q" };
        let mut card = Column::new().spacing(6).push(header).push(
            text(format!(
                "{} [pt #{}] @ {:.2}{unit_lbl} ({})",
                lane.curve_id.as_deref().unwrap_or(&lane.id),
                point_idx,
                pt.pos_raw,
                proj.format_bar_position(pt.frame)
            ))
            .size(11)
            .color(Color::from_rgb(0.76, 0.82, 0.90)),
        );

        if proj.automations.len() > 1 {
            let mut lanes_row = Row::new().spacing(4);
            for (idx, l) in proj.automations.iter().enumerate() {
                let active = idx == lane_idx;
                lanes_row = lanes_row.push(
                    button(text(format!("{}.{}", l.target_node, l.target_param)).size(10))
                        .padding([2, 6])
                        .style(move |t, s| {
                            if active {
                                accent_button_style(Color::from_rgb(0.76, 0.54, 0.16), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::SelectAutoLane(idx)),
                );
            }
            card = card.push(
                scrollable(lanes_row).direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(3).scroller_width(3),
                )),
            );
        }

        let val = self.auto_value_draft.unwrap_or(pt.value);
        let step = ((lane.max_val - lane.min_val) / 200.0).max(0.01);
        let val_slider = slider(
            lane.min_val..=lane.max_val.max(lane.min_val + 0.01),
            val.clamp(lane.min_val, lane.max_val),
            Message::AutoValueSliderChanged,
        )
        .step(step)
        .on_release(Message::CommitAutoPointValue)
        .width(Length::Fill);

        card = card.push(
            row![
                text("Val")
                    .size(11)
                    .width(Length::Fixed(34.0))
                    .color(Color::from_rgb(0.62, 0.68, 0.78)),
                val_slider,
                text(format_param_value(lane.unit, val))
                    .size(11)
                    .color(Color::from_rgb(0.55, 0.86, 0.78)),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );

        if lane.editable_in_entry {
            let shape_btn = |shape: &'static str| {
                let active = pt.shape == shape;
                button(text(shape).size(10.5))
                    .padding([2, 7])
                    .style(move |t, s| {
                        if active {
                            accent_button_style(Color::from_rgb(0.76, 0.54, 0.16), t, s)
                        } else {
                            studio_button_style(t, s)
                        }
                    })
                    .on_press_maybe((!busy).then_some(Message::ApplyAutoPointEdit {
                        lane_idx,
                        point_idx,
                        value: None,
                        shape: Some(shape.to_owned()),
                    }))
            };
            card = card.push(
                row![
                    text("Curve")
                        .size(11)
                        .width(Length::Fixed(34.0))
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    shape_btn("step"),
                    shape_btn("linear"),
                    shape_btn("exponential"),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            );

            if lane.points.len() > 1 {
                card = card.push(row![
                    space::horizontal(),
                    button(text("Delete Point").size(11))
                        .padding([3, 8])
                        .style(|t, s| {
                            accent_button_style(Color::from_rgb(0.68, 0.22, 0.26), t, s)
                        })
                        .on_press_maybe((!busy).then_some(Message::DeleteAutoPoint {
                            lane_idx,
                            point_idx,
                        })),
                ]);
            }
        }

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.125, 0.122, 0.152))),
                border: Border {
                    color: Color::from_rgba(0.96, 0.76, 0.30, 0.45),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}
