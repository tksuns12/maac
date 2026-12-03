//! Stdlib instrument track picker and song arrangement / placement sidebar cards.

use iced::widget::column;

use super::super::*;

impl StudioApp {
    pub(super) fn view_track_picker_card(&self) -> Element<'_, Message> {
        let busy = self.editing;
        let header = row![
            text("ADD INSTRUMENT TRACK")
                .size(10.5)
                .color(Color::from_rgb(0.45, 0.88, 0.72)),
            space::horizontal(),
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::ToggleTrackPicker),
        ]
        .align_y(Alignment::Center);

        let mut body = Column::new().spacing(6);
        body = body.push(header);
        body = body.push(
            text("Inserts import, node, mix-bus connect, starter pattern, track & place.")
                .size(10)
                .color(Color::from_rgb(0.56, 0.62, 0.72)),
        );

        for category in ["Studio", "Orchestra", "Acoustic"] {
            body = body.push(
                text(category.to_uppercase())
                    .size(9.5)
                    .color(Color::from_rgb(0.58, 0.68, 0.80)),
            );
            let presets: Vec<StdlibInstrumentPreset> = STDLIB_TRACK_PRESETS
                .iter()
                .copied()
                .filter(|p| p.category == category)
                .collect();
            for chunk in presets.chunks(2) {
                let mut pair = Row::new().spacing(4);
                for &preset in chunk {
                    let badge = if preset.is_kit {
                        format!("{} (Kit)", preset.label)
                    } else {
                        preset.label.to_owned()
                    };
                    pair = pair.push(
                        button(text(badge).size(10.5))
                            .width(Length::FillPortion(1))
                            .padding([4, 6])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::AddStdlibTrack(preset))),
                    );
                }
                if chunk.len() == 1 {
                    pair = pair.push(Space::new().width(Length::FillPortion(1)));
                }
                body = body.push(pair);
            }
        }

        container(body)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.105, 0.132, 0.145))),
                border: Border {
                    color: Color::from_rgba(0.32, 0.76, 0.62, 0.48),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_arrangement_card<'a>(
        &'a self,
        proj: &'a ProjectData,
    ) -> Option<Element<'a, Message>> {
        if proj.track_placements.is_empty() {
            return None;
        }
        let busy = self.editing;
        let selected_track = self
            .selected_node_id
            .as_deref()
            .filter(|id| proj.track_placements.contains_key(*id))
            .or_else(|| {
                proj.tracks
                    .iter()
                    .enumerate()
                    .find(|(idx, tr)| {
                        self.visible_tracks.get(*idx).copied().unwrap_or(true)
                            && proj.track_placements.contains_key(&tr.name)
                    })
                    .map(|(_, tr)| tr.name.as_str())
            })
            .or_else(|| proj.track_placements.keys().next().map(String::as_str))?;

        let placements = proj.track_placements.get(selected_track)?;
        let can_delete_track = proj.tracks.len() > 1;
        let mut header = row![
            text("ARRANGEMENT")
                .size(10.5)
                .color(Color::from_rgb(0.58, 0.66, 0.78)),
            space::horizontal(),
            button(text("+ FX").size(9.5))
                .padding([2, 6])
                .style(|t, s| accent_button_style(Color::from_rgb(0.62, 0.40, 0.14), t, s))
                .on_press_maybe((!busy).then_some(Message::OpenNativeFxPicker(Some(
                    selected_track.to_owned(),
                ))),),
        ]
        .spacing(4)
        .align_y(Alignment::Center);
        if can_delete_track {
            header = header.push(
                button(text("Del Track").size(9.5))
                    .padding([2, 6])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.56, 0.20, 0.22), t, s))
                    .on_press_maybe(
                        (!busy).then_some(Message::DeleteTrack(selected_track.to_owned())),
                    ),
            );
        }

        let mut track_tabs = Row::new().spacing(4).align_y(Alignment::Center);
        for (idx, tr) in proj.tracks.iter().enumerate() {
            if !proj.track_placements.contains_key(&tr.name) {
                continue;
            }
            let active = tr.name == selected_track;
            let c = track_color(idx);
            let id = tr.name.clone();
            track_tabs = track_tabs.push(
                button(text(&tr.name).size(10))
                    .padding([2, 7])
                    .style(move |t, s| {
                        if active {
                            accent_button_style(c, t, s)
                        } else {
                            studio_button_style(t, s)
                        }
                    })
                    .on_press(Message::SelectMixerNode(Some(id))),
            );
        }

        let mut card =
            Column::new()
                .spacing(6)
                .push(header)
                .push(
                    scrollable(track_tabs).direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(3).scroller_width(3),
                    )),
                );

        for p in placements {
            let at_str = format_q(p.at_q.0, p.at_q.1);
            let len_str = format_q(p.pattern_length_q.0, p.pattern_length_q.1);
            let end_q = p.end_q_f64();
            let pid_dup = p.place_id.clone();
            let pid_del = p.place_id.clone();
            let pid_at_m = p.place_id.clone();
            let pid_at_p = p.place_id.clone();
            let pid_cnt_m = p.place_id.clone();
            let pid_cnt_p = p.place_id.clone();

            let top = row![
                text(&p.pattern_id)
                    .size(11)
                    .color(Color::from_rgb(0.84, 0.90, 0.98)),
                text(format!("@{at_str}..{end_q:.0}q"))
                    .size(10)
                    .color(Color::from_rgb(0.56, 0.64, 0.76)),
                space::horizontal(),
                button(text("+ Dup").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::DuplicatePlacement(pid_dup))),
                button(text("×").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::DeletePlacement(pid_del))),
            ]
            .spacing(4)
            .align_y(Alignment::Center);

            let mut controls = row![
                text("At")
                    .size(9.5)
                    .color(Color::from_rgb(0.56, 0.62, 0.72)),
                button(text("-4").size(9.5))
                    .padding([1, 4])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::EditPlacementAt {
                        place_id: pid_at_m,
                        delta_q: (-4, 1),
                    })),
                button(text("+4").size(9.5))
                    .padding([1, 4])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::EditPlacementAt {
                        place_id: pid_at_p,
                        delta_q: (4, 1),
                    })),
                Space::new().width(3),
                text(format!("×{}", p.count))
                    .size(9.5)
                    .color(Color::from_rgb(0.86, 0.78, 0.48)),
                button(text("-").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy && p.count > 1).then_some(
                        Message::EditPlacementCount {
                            place_id: pid_cnt_m,
                            delta: -1,
                        },
                    )),
                button(text("+").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::EditPlacementCount {
                        place_id: pid_cnt_p,
                        delta: 1,
                    })),
            ]
            .spacing(2)
            .align_y(Alignment::Center);

            if p.pattern_editable {
                let pat_m = p.pattern_id.clone();
                let pat_p = p.pattern_id.clone();
                controls = controls
                    .push(Space::new().width(3))
                    .push(
                        text(format!("L:{len_str}"))
                            .size(9.5)
                            .color(Color::from_rgb(0.56, 0.80, 0.88)),
                    )
                    .push(
                        button(text("-4").size(9.5))
                            .padding([1, 4])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::EditPatternLength {
                                pattern_id: pat_m,
                                delta_q: (-4, 1),
                            })),
                    )
                    .push(
                        button(text("+4").size(9.5))
                            .padding([1, 4])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::EditPatternLength {
                                pattern_id: pat_p,
                                delta_q: (4, 1),
                            })),
                    );
            }

            card = card.push(
                container(column![top, controls].spacing(4))
                    .padding([5, 7])
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgb(0.112, 0.124, 0.154))),
                        border: Border {
                            color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        ..Default::default()
                    }),
            );
        }

        Some(
            container(card)
                .padding(8)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.098, 0.108, 0.136))),
                    border: Border {
                        color: Color::from_rgba(0.45, 0.72, 0.96, 0.28),
                        width: 1.0,
                        radius: 5.0.into(),
                    },
                    ..Default::default()
                })
                .into(),
        )
    }
}
