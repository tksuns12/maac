//! Right-hand inspector, track/hit/automation, and analysis sidebar.

use iced::widget::column;

use super::*;

impl StudioApp {
    pub(super) fn view_sidebar<'a>(&'a self, proj: &'a ProjectData) -> Element<'a, Message> {
        let mut col = Column::new().spacing(10).padding(12);

        let open_pins = self.collab_pins.iter().filter(|p| !p.resolved).count();
        let collab_tab_lbl = if self.agent_running {
            "AI Collab ●".to_owned()
        } else if open_pins > 0 {
            format!("AI Collab ({open_pins})")
        } else {
            "AI Collab".to_owned()
        };
        let is_collab = self.show_collab;
        let mode_tabs = row![
            button(text("Inspector").size(11))
                .padding([4, 8])
                .width(Length::FillPortion(1))
                .style(move |t, s| {
                    if !is_collab {
                        accent_button_style(Color::from_rgb(0.26, 0.44, 0.72), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SetSidebarCollab(false)),
            button(text(collab_tab_lbl).size(11))
                .padding([4, 8])
                .width(Length::FillPortion(1))
                .style(move |t, s| {
                    if is_collab {
                        accent_button_style(Color::from_rgb(0.14, 0.56, 0.64), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SetSidebarCollab(true)),
        ]
        .spacing(6);
        col = col.push(mode_tabs);

        if self.show_collab {
            return self.view_collab_sidebar(proj, col);
        }

        if let Some(err) = &self.compile_error {
            col = col.push(
                container(
                    text(err)
                        .size(11.5)
                        .color(Color::from_rgb(0.98, 0.56, 0.56)),
                )
                .padding(8)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.65, 0.12, 0.14, 0.35))),
                    border: Border {
                        color: Color::from_rgb(0.85, 0.30, 0.32),
                        width: 1.0,
                        radius: 4.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }

        if let Some(err) = &self.playback_error {
            col = col.push(
                container(
                    text(format!("Playback: {err}"))
                        .size(11.5)
                        .color(Color::from_rgb(0.98, 0.68, 0.42)),
                )
                .padding(8)
                .width(Length::Fill),
            );
        }

        if let Some(err) = &self.edit_error {
            col = col.push(
                container(
                    text(format!("Edit: {err}"))
                        .size(11.5)
                        .color(Color::from_rgb(0.98, 0.56, 0.56)),
                )
                .padding(8)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.65, 0.12, 0.14, 0.30))),
                    border: Border {
                        color: Color::from_rgb(0.85, 0.30, 0.32),
                        width: 1.0,
                        radius: 4.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }

        // Direct note editor inspector (multi-note batch mode or single-note mode)
        if self.selected_notes.len() > 1 {
            let unique_sources: HashSet<&[String]> = proj
                .notes
                .iter()
                .filter(|n| self.selected_notes.contains(&n.address))
                .map(|n| n.source_path.as_slice())
                .filter(|sp| !sp.is_empty())
                .collect();
            let busy = self.editing;
            let header = row![
                text(format!("SELECTED NOTES ({})", self.selected_notes.len()))
                    .size(10.5)
                    .color(Color::from_rgb(0.45, 0.82, 0.98)),
                space::horizontal(),
                button(text("×").size(11))
                    .padding([1, 6])
                    .style(studio_button_style)
                    .on_press(Message::ClearSelection),
            ]
            .align_y(Alignment::Center);

            let bp_btn = |lbl: &'static str, delta: i32| {
                button(text(lbl).size(10.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::ApplyBatchNoteEdit(
                        BatchNoteEdit::ShiftPitchSemitones(delta),
                    )))
            };
            let bat_btn = |lbl: &'static str, delta: i64| {
                button(text(lbl).size(10.5))
                    .padding([2, 6])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::ApplyBatchNoteEdit(
                        BatchNoteEdit::ShiftAtQuarter16ths(delta),
                    )))
            };
            let bdur_btn = |lbl: &'static str, delta: i64| {
                button(text(lbl).size(10.5))
                    .padding([2, 6])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::ApplyBatchNoteEdit(
                        BatchNoteEdit::ShiftDurQuarter16ths(delta),
                    )))
            };

            let vel_val = self.velocity_draft.unwrap_or(0.7);
            let vel_slider = slider(0.05..=1.0_f32, vel_val, Message::VelocitySliderChanged)
                .step(0.01_f32)
                .on_release(Message::CommitVelocity)
                .width(Length::Fill);

            let del_btn = button(text("Delete All (⌫)").size(11))
                .padding([3, 9])
                .style(|theme, status| {
                    accent_button_style(Color::from_rgb(0.68, 0.22, 0.26), theme, status)
                })
                .on_press_maybe(
                    (!busy).then_some(Message::ApplyBatchNoteEdit(BatchNoteEdit::Delete)),
                );

            let batch_card = column![
                header,
                text(format!(
                    "{} unique authored note(s) · edits apply in one Undo step",
                    unique_sources.len()
                ))
                .size(10.5)
                .color(Color::from_rgb(0.66, 0.72, 0.82)),
                row![
                    text("Pitch")
                        .size(11)
                        .width(Length::Fixed(34.0))
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    bp_btn("-12", -12),
                    bp_btn("-1", -1),
                    bp_btn("+1", 1),
                    bp_btn("+12", 12),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
                row![
                    text("At")
                        .size(11)
                        .width(Length::Fixed(34.0))
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    bat_btn("-½", -2),
                    bat_btn("-¼", -1),
                    bat_btn("+¼", 1),
                    bat_btn("+½", 2),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
                row![
                    text("Dur")
                        .size(11)
                        .width(Length::Fixed(34.0))
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    bdur_btn("-¼", -1),
                    bdur_btn("+¼", 1),
                    bdur_btn("+½", 2),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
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
                row![
                    button(text("Quantize (Q)").size(10.5))
                        .padding([3, 7])
                        .style(studio_button_style)
                        .on_press_maybe((!busy).then_some(Message::QuantizeSelectedNotes)),
                    button(text("Copy (⌘C)").size(10.5))
                        .padding([3, 7])
                        .style(studio_button_style)
                        .on_press(Message::CopySelectedNotes),
                    space::horizontal(),
                    del_btn,
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            ]
            .spacing(6);

            col = col.push(
                container(batch_card)
                    .padding(9)
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgb(0.115, 0.132, 0.170))),
                        border: Border {
                            color: Color::from_rgba(0.40, 0.84, 0.98, 0.45),
                            width: 1.2,
                            radius: 5.0.into(),
                        },
                        ..Default::default()
                    }),
            );
        } else if let Some(note) = self
            .selected_note_address
            .as_deref()
            .and_then(|addr| proj.notes.iter().find(|n| n.address == addr))
        {
            let track_name = proj
                .tracks
                .get(note.track_idx)
                .map(|t| t.name.as_str())
                .unwrap_or("track");
            let track_col = track_color(note.track_idx);
            let mut header = row![
                text("SELECTED NOTE")
                    .size(10.5)
                    .color(Color::from_rgb(0.58, 0.66, 0.78)),
                Space::new().width(6),
                text(track_name).size(11).color(track_col),
                space::horizontal(),
            ]
            .align_y(Alignment::Center);
            if note.shared_occurrences > 1 {
                header = header.push(
                    container(
                        text(format!("×{}", note.shared_occurrences))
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

            let path_label = if note.source_path.is_empty() {
                note.address.clone()
            } else {
                note.source_path.join(" / ")
            };
            let pos_label = format!(
                "{} · {}",
                proj.format_bar_position(note.on_frame),
                format_time(note.on_frame, proj.sample_rate_hz)
            );
            let mut card = Column::new().spacing(6).push(header).push(
                text(format!("{path_label}   ({pos_label})"))
                    .size(11)
                    .color(Color::from_rgb(0.76, 0.82, 0.90)),
            );

            if let Some(info) = &self.selected_note_info {
                let busy = self.editing;
                let sp = info.path.clone();

                if info.kind == "note" {
                    if let Some(midi) = info.pitch_midi {
                        let pitch_str = info
                            .pitch_symbol
                            .clone()
                            .unwrap_or_else(|| midi_to_pitch_symbol(midi));
                        let p_btn = |lbl: &'static str, delta: i32| {
                            let path = sp.clone();
                            button(text(lbl).size(10.5))
                                .padding([2, 6])
                                .style(studio_button_style)
                                .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                                    source_path: path,
                                    edit: NoteEdit::SetPitchMidi(midi + delta),
                                }))
                        };
                        card = card.push(
                            row![
                                text("Pitch")
                                    .size(11)
                                    .width(Length::Fixed(34.0))
                                    .color(Color::from_rgb(0.62, 0.68, 0.78)),
                                p_btn("-12", -12),
                                p_btn("-1", -1),
                                container(text(pitch_str).size(12).color(Color::WHITE))
                                    .width(Length::Fixed(36.0))
                                    .center_x(Length::Fixed(36.0)),
                                p_btn("+1", 1),
                                p_btn("+12", 12),
                            ]
                            .spacing(4)
                            .align_y(Alignment::Center),
                        );
                    }
                } else if info.kind == "chord" && !info.chord_pitches_midi.is_empty() {
                    let midis = info.chord_pitches_midi.clone();
                    let mut voice_chips = Row::new().spacing(4).align_y(Alignment::Center);
                    let can_remove = midis.len() > 1;
                    for (idx, sym) in info.chord_pitches.iter().enumerate() {
                        let mut without = midis.clone();
                        without.remove(idx);
                        let path = sp.clone();
                        let chip_lbl = if can_remove {
                            format!("{sym} ×")
                        } else {
                            sym.clone()
                        };
                        voice_chips = voice_chips.push(
                            button(text(chip_lbl).size(10))
                                .padding([2, 6])
                                .style(studio_button_style)
                                .on_press_maybe((!busy && can_remove).then_some(
                                    Message::ApplyNoteEdit {
                                        source_path: path,
                                        edit: NoteEdit::SetChordPitches(without),
                                    },
                                )),
                        );
                    }
                    card = card.push(
                        row![
                            text("Chord")
                                .size(11)
                                .width(Length::Fixed(34.0))
                                .color(Color::from_rgb(0.62, 0.68, 0.78)),
                            scrollable(voice_chips).direction(scrollable::Direction::Horizontal(
                                scrollable::Scrollbar::new().width(3).scroller_width(3),
                            )),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );

                    let trans_btn = |lbl: &'static str, delta: i32| {
                        let path = sp.clone();
                        let shifted: Vec<i32> =
                            midis.iter().map(|m| (m + delta).clamp(12, 119)).collect();
                        button(text(lbl).size(10))
                            .padding([2, 5])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                                source_path: path,
                                edit: NoteEdit::SetChordPitches(shifted),
                            }))
                    };
                    let inv_up = {
                        let mut v = midis.clone();
                        v.sort_unstable();
                        if let Some(first) = v.first_mut() {
                            *first = (*first + 12).clamp(12, 119);
                        }
                        v.sort_unstable();
                        v
                    };
                    let inv_dn = {
                        let mut v = midis.clone();
                        v.sort_unstable();
                        if let Some(last) = v.last_mut() {
                            *last = (*last - 12).clamp(12, 119);
                        }
                        v.sort_unstable();
                        v
                    };
                    card = card.push(
                        row![
                            text("Move")
                                .size(10.5)
                                .width(Length::Fixed(34.0))
                                .color(Color::from_rgb(0.62, 0.68, 0.78)),
                            trans_btn("-12", -12),
                            trans_btn("-1", -1),
                            trans_btn("+1", 1),
                            trans_btn("+12", 12),
                            button(text("Inv↓").size(10))
                                .padding([2, 5])
                                .style(studio_button_style)
                                .on_press_maybe((!busy && midis.len() > 1).then_some(
                                    Message::ApplyNoteEdit {
                                        source_path: sp.clone(),
                                        edit: NoteEdit::SetChordPitches(inv_dn),
                                    },
                                )),
                            button(text("Inv↑").size(10))
                                .padding([2, 5])
                                .style(studio_button_style)
                                .on_press_maybe((!busy && midis.len() > 1).then_some(
                                    Message::ApplyNoteEdit {
                                        source_path: sp.clone(),
                                        edit: NoteEdit::SetChordPitches(inv_up),
                                    },
                                )),
                        ]
                        .spacing(3)
                        .align_y(Alignment::Center),
                    );

                    let root_midi = midis.iter().copied().min().unwrap_or(60);
                    let add_int_btn = |lbl: &'static str, semis: i32| {
                        let target = (root_midi + semis).clamp(12, 119);
                        let exists = midis.contains(&target);
                        let mut next = midis.clone();
                        if !exists {
                            next.push(target);
                            next.sort_unstable();
                        }
                        button(text(lbl).size(10))
                            .padding([2, 5])
                            .style(studio_button_style)
                            .on_press_maybe((!busy && !exists).then_some(Message::ApplyNoteEdit {
                                source_path: sp.clone(),
                                edit: NoteEdit::SetChordPitches(next),
                            }))
                    };
                    card = card.push(
                        row![
                            text("Add")
                                .size(10.5)
                                .width(Length::Fixed(34.0))
                                .color(Color::from_rgb(0.62, 0.68, 0.78)),
                            add_int_btn("+m3", 3),
                            add_int_btn("+M3", 4),
                            add_int_btn("+5", 7),
                            add_int_btn("+m7", 10),
                            add_int_btn("+M7", 11),
                            add_int_btn("+8", 12),
                        ]
                        .spacing(3)
                        .align_y(Alignment::Center),
                    );

                    let cur_strum = info.strum_dir.as_deref();
                    let strum_btn = |lbl: &'static str, val: Option<&'static str>| {
                        let active = cur_strum == val;
                        button(text(lbl).size(10))
                            .padding([2, 6])
                            .style(move |t, s| {
                                if active {
                                    accent_button_style(Color::from_rgb(0.24, 0.56, 0.72), t, s)
                                } else {
                                    studio_button_style(t, s)
                                }
                            })
                            .on_press_maybe((!busy && !active).then_some(Message::ApplyNoteEdit {
                                source_path: sp.clone(),
                                edit: NoteEdit::SetChordStrum(val.map(str::to_owned)),
                            }))
                    };
                    card = card.push(
                        row![
                            text("Strum")
                                .size(10.5)
                                .width(Length::Fixed(34.0))
                                .color(Color::from_rgb(0.62, 0.68, 0.78)),
                            strum_btn("Off", None),
                            strum_btn("Down", Some("down")),
                            strum_btn("Up", Some("up")),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );
                } else {
                    card = card.push(
                        text(format!(
                            "Kind: {} (timing/dur/velocity editable)",
                            info.kind
                        ))
                        .size(10.5)
                        .color(Color::from_rgb(0.64, 0.70, 0.80)),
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

                let dur_btn = |lbl: &'static str, delta: i64| {
                    let path = sp.clone();
                    button(text(lbl).size(10.5))
                        .padding([2, 5])
                        .style(studio_button_style)
                        .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                            source_path: path,
                            edit: NoteEdit::ShiftDurQuarter16ths(delta),
                        }))
                };
                card = card.push(
                    row![
                        text("Dur")
                            .size(11)
                            .width(Length::Fixed(34.0))
                            .color(Color::from_rgb(0.62, 0.68, 0.78)),
                        dur_btn("-¼", -1),
                        container(text(format_q(info.dur_q.0, info.dur_q.1)).size(11.5))
                            .width(Length::Fixed(46.0))
                            .center_x(Length::Fixed(46.0)),
                        dur_btn("+¼", 1),
                        dur_btn("+½", 2),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );

                let vel_val = self
                    .velocity_draft
                    .or(info.velocity)
                    .unwrap_or(note.velocity);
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

                // Connected-note Join (`slur` / `slide`) controls
                if info.kind == "note" || info.kind == "chord" {
                    let slur_on = info.slur;
                    let cur_slide = info.slide_ms;
                    let slide_btn = |lbl: &'static str, ms: Option<i64>| {
                        let active = cur_slide == ms;
                        button(text(lbl).size(9.5))
                            .padding([2, 5])
                            .style(move |t, s| {
                                if active {
                                    accent_button_style(Color::from_rgb(0.18, 0.56, 0.68), t, s)
                                } else {
                                    studio_button_style(t, s)
                                }
                            })
                            .on_press_maybe((!busy && !active).then_some(Message::ApplyNoteEdit {
                                source_path: sp.clone(),
                                edit: NoteEdit::SetSlideMs(ms),
                            }))
                    };
                    card = card.push(
                        row![
                            text("Join")
                                .size(10.5)
                                .width(Length::Fixed(34.0))
                                .color(Color::from_rgb(0.62, 0.68, 0.78)),
                            button(text(if slur_on { "Slur ●" } else { "Slur" }).size(9.5))
                                .padding([2, 6])
                                .style(move |t, s| {
                                    if slur_on {
                                        accent_button_style(Color::from_rgb(0.76, 0.58, 0.16), t, s)
                                    } else {
                                        studio_button_style(t, s)
                                    }
                                })
                                .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                                    source_path: sp.clone(),
                                    edit: NoteEdit::SetSlur(!slur_on),
                                })),
                            text("Slide")
                                .size(9.5)
                                .color(Color::from_rgb(0.56, 0.62, 0.72)),
                            slide_btn("Off", None),
                            slide_btn("60", Some(60)),
                            slide_btn("140", Some(140)),
                        ]
                        .spacing(3)
                        .align_y(Alignment::Center),
                    );
                }

                // Per-note pure-MaaC Expression presets (`vibrato` / `curve`)
                if info.kind == "note" {
                    let expr_btn = |lbl: &'static str, preset: ExpressionPreset| {
                        button(text(lbl).size(9.5))
                            .padding([2, 5])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                                source_path: sp.clone(),
                                edit: NoteEdit::ApplyExpressionPreset(preset),
                            }))
                    };
                    let mut expr_row = row![
                        text("Expr")
                            .size(10.5)
                            .width(Length::Fixed(34.0))
                            .color(Color::from_rgb(0.62, 0.68, 0.78)),
                        expr_btn("Vib", ExpressionPreset::Vibrato),
                        expr_btn("Scoop", ExpressionPreset::PitchScoop),
                        expr_btn("Fall", ExpressionPreset::PitchFall),
                        expr_btn("Swell", ExpressionPreset::GainSwell),
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center);
                    if !info.expressions.is_empty() {
                        expr_row = expr_row.push(
                            button(text("×").size(9.5))
                                .padding([2, 5])
                                .style(|t, s| {
                                    accent_button_style(Color::from_rgb(0.58, 0.22, 0.24), t, s)
                                })
                                .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                                    source_path: sp.clone(),
                                    edit: NoteEdit::ApplyExpressionPreset(
                                        ExpressionPreset::ClearAll,
                                    ),
                                })),
                        );
                    }
                    card = card.push(expr_row);
                    if !info.expressions.is_empty() {
                        let summary = info
                            .expressions
                            .iter()
                            .map(|(_, d)| d.as_str())
                            .collect::<Vec<_>>()
                            .join(" · ");
                        card = card.push(
                            text(summary)
                                .size(9.5)
                                .color(Color::from_rgb(0.70, 0.58, 0.96)),
                        );
                    }
                }

                let quant_btn = button(text("Quant (Q)").size(10.5))
                    .padding([3, 7])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::QuantizeSelectedNotes));
                let copy_btn = button(text("Copy").size(10.5))
                    .padding([3, 7])
                    .style(studio_button_style)
                    .on_press(Message::CopySelectedNotes);
                let dup_btn = button(text("Dup (⌘D)").size(10.5))
                    .padding([3, 7])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                        source_path: sp.clone(),
                        edit: NoteEdit::Duplicate,
                    }));
                let del_btn = button(text("Del (⌫)").size(10.5))
                    .padding([3, 7])
                    .style(|theme, status| {
                        accent_button_style(Color::from_rgb(0.68, 0.22, 0.26), theme, status)
                    })
                    .on_press_maybe((!busy).then_some(Message::ApplyNoteEdit {
                        source_path: sp,
                        edit: NoteEdit::Delete,
                    }));
                card = card.push(
                    row![quant_btn, copy_btn, dup_btn, space::horizontal(), del_btn]
                        .spacing(4)
                        .align_y(Alignment::Center),
                );

                if note.shared_occurrences > 1 {
                    card = card.push(
                        row![
                            text(format!("Shared ×{} occurrences", note.shared_occurrences))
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
                                .on_press_maybe(
                                    (!busy).then_some(Message::MaterializeSelectedNote)
                                ),
                        ]
                        .align_y(Alignment::Center),
                    );
                }
            } else {
                card = card.push(
                    text(format!(
                        "{} · vel {:.2} — defined outside entry file (read-only)",
                        midi_to_pitch_symbol(note.midi_pitch.round() as i32),
                        note.velocity
                    ))
                    .size(10.5)
                    .color(Color::from_rgb(0.60, 0.66, 0.76)),
                );
            }

            col = col.push(container(card).padding(9).width(Length::Fill).style(|_| {
                container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.115, 0.132, 0.170))),
                    border: Border {
                        color: Color::from_rgba(0.45, 0.72, 0.98, 0.35),
                        width: 1.0,
                        radius: 5.0.into(),
                    },
                    ..Default::default()
                }
            }));
        } else if let Some(hit) = self
            .selected_hit_address
            .as_deref()
            .and_then(|addr| proj.hits.iter().find(|h| h.address == addr))
        {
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
                    card = card.push(scrollable(key_row).direction(
                        scrollable::Direction::Horizontal(
                            scrollable::Scrollbar::new().width(3).scroller_width(3),
                        ),
                    ));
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
                                .on_press_maybe(
                                    (!busy).then_some(Message::MaterializeSelectedNote)
                                ),
                        ]
                        .align_y(Alignment::Center),
                    );
                }
            }

            col = col.push(container(card).padding(9).width(Length::Fill).style(|_| {
                container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.112, 0.138, 0.150))),
                    border: Border {
                        color: Color::from_rgba(0.45, 0.86, 0.62, 0.40),
                        width: 1.0,
                        radius: 5.0.into(),
                    },
                    ..Default::default()
                }
            }));
        } else if let Some((lane_idx, point_idx)) = self.selected_auto_point {
            if let Some(lane) = proj.automations.get(lane_idx) {
                if let Some(pt) = lane.points.iter().find(|p| p.index == point_idx) {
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
                                button(
                                    text(format!("{}.{}", l.target_node, l.target_param)).size(10),
                                )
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
                        card = card.push(scrollable(lanes_row).direction(
                            scrollable::Direction::Horizontal(
                                scrollable::Scrollbar::new().width(3).scroller_width(3),
                            ),
                        ));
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

                    col = col.push(container(card).padding(9).width(Length::Fill).style(|_| {
                        container::Style {
                            background: Some(Background::Color(Color::from_rgb(
                                0.125, 0.122, 0.152,
                            ))),
                            border: Border {
                                color: Color::from_rgba(0.96, 0.76, 0.30, 0.45),
                                width: 1.0,
                                radius: 5.0.into(),
                            },
                            ..Default::default()
                        }
                    }));
                }
            }
        } else {
            col = col.push(
                text("Click or ⌘-drag notes, click HITS or AUTO points to edit · Double-click empty lane to insert.")
                    .size(10.5)
                    .color(Color::from_rgb(0.50, 0.56, 0.66)),
            );
        }

        // External AU / CLAP Plugin Picker, SF2 Preset Picker, Stdlib Track Picker, Native MaaC FX Picker, and Hosted Plugin Inspector
        if self.show_track_picker {
            col = col.push(self.view_track_picker_card());
        }
        if let Some(target) = &self.native_fx_picker_target {
            col = col.push(self.view_native_fx_picker_card(target.as_deref()));
        }
        if let Some((target, kind)) = &self.plugin_picker {
            col = col.push(self.view_plugin_picker_card(target, *kind));
        }
        if let Some((path, presets, target_track)) = &self.sf2_picker {
            col = col.push(self.view_sf2_picker_card(proj, path, presets, target_track.as_deref()));
        }
        if let Some(slot) = self
            .selected_plugin_slot
            .and_then(|id| self.plugin_slots.iter().find(|s| s.slot_id == id))
        {
            col = col.push(self.view_plugin_slot_inspector_card(slot));
        }

        // Declared regions quick jump & loop
        // Quick FX / Bus selector chips & Node/FX Parameter Inspector
        let can_delete_track = proj.tracks.len() > 1;
        if let Some(node) = self
            .selected_node_id
            .as_deref()
            .and_then(|id| proj.mixer_nodes.iter().find(|n| n.id == id))
        {
            col = col.push(self.view_node_inspector_card(node, can_delete_track));
        } else if proj
            .mixer_nodes
            .iter()
            .any(|n| n.category != NodeCategory::Instrument)
        {
            let mut fx_chips = Row::new().spacing(4).align_y(Alignment::Center);
            for node in proj
                .mixer_nodes
                .iter()
                .filter(|n| n.category != NodeCategory::Instrument)
            {
                let id = node.id.clone();
                fx_chips = fx_chips.push(
                    button(text(&node.id).size(10.5))
                        .padding([2, 7])
                        .style(studio_button_style)
                        .on_press(Message::SelectMixerNode(Some(id))),
                );
            }
            col = col.push(
                column![
                    row![
                        text("BUS / FX NODES")
                            .size(10.5)
                            .color(Color::from_rgb(0.58, 0.66, 0.78)),
                        space::horizontal(),
                        button(text("+ MaaC FX").size(10))
                            .padding([2, 6])
                            .style(|t, s| {
                                accent_button_style(Color::from_rgb(0.62, 0.40, 0.14), t, s)
                            })
                            .on_press_maybe(
                                (!self.editing).then_some(Message::OpenNativeFxPicker(None)),
                            ),
                        button(text("Mixer (M)").size(10))
                            .padding([2, 6])
                            .style(studio_button_style)
                            .on_press(Message::ToggleMixer),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                    scrollable(fx_chips).direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(3).scroller_width(3),
                    )),
                ]
                .spacing(5),
            );
        }

        if let Some(arr_card) = self.view_arrangement_card(proj) {
            col = col.push(arr_card);
        }

        col = col.push(Space::new().height(4));
        let busy = self.editing;
        let add_reg_lbl = if self.loop_range.is_some() {
            "+ From Loop"
        } else {
            "+ 4 Bars"
        };
        col = col.push(
            row![
                text("REGIONS")
                    .size(11)
                    .color(Color::from_rgb(0.58, 0.66, 0.78)),
                space::horizontal(),
                button(text(add_reg_lbl).size(10.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::AddRegionFromLoop)),
            ]
            .align_y(Alignment::Center),
        );
        col = col.push(
            text_input(
                "New region name (e.g. Verse, Chorus)",
                &self.region_name_draft,
            )
            .on_input(Message::RegionNameDraftChanged)
            .on_submit(Message::AddRegionFromLoop)
            .size(11)
            .padding([4, 7]),
        );
        if proj.regions.is_empty() {
            col = col.push(
                text("No declared regions in this score.")
                    .size(11.5)
                    .color(Color::from_rgb(0.50, 0.55, 0.64)),
            );
        } else {
            for r in &proj.regions {
                let caption = r.label.as_deref().unwrap_or(&r.id);
                let span = RenderSpan {
                    start: r.start_frame,
                    end: r.end_frame,
                };
                let reg_id = r.id.clone();
                let time_str = format!(
                    "{}–{}",
                    format_time(r.start_frame, proj.sample_rate_hz),
                    format_time(r.end_frame, proj.sample_rate_hz)
                );
                col = col.push(
                    row![
                        button(text(caption).size(12))
                            .padding([3, 8])
                            .style(studio_button_style)
                            .on_press(Message::Seek(r.start_frame)),
                        space::horizontal(),
                        text(time_str)
                            .size(11)
                            .color(Color::from_rgb(0.60, 0.66, 0.75)),
                        button(text("Loop").size(11))
                            .padding([2, 7])
                            .style(studio_button_style)
                            .on_press(Message::LoopRegion(span)),
                        button(text("×").size(11))
                            .padding([2, 6])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::DeleteRegion(reg_id))),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
        }

        // Standard MIDI File (.mid) Import / Export quick actions
        col = col.push(Space::new().height(4));
        col = col.push(
            row![
                text("MIDI FILE")
                    .size(11)
                    .color(Color::from_rgb(0.58, 0.66, 0.78)),
                space::horizontal(),
                button(text("Import .mid").size(10.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press_maybe((!self.compiling).then_some(Message::ImportMidiDialog)),
                button(text("Export .mid").size(10.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press_maybe((!self.exporting).then_some(Message::ExportMidi)),
            ]
            .spacing(5)
            .align_y(Alignment::Center),
        );

        // Analysis section
        col = col.push(Space::new().height(6));
        col = col.push(
            row![
                text("MAAC ANALYZE")
                    .size(11)
                    .color(Color::from_rgb(0.58, 0.66, 0.78)),
                space::horizontal(),
                button(
                    text(if self.analyzing {
                        "Running..."
                    } else {
                        "Run (A)"
                    })
                    .size(11)
                )
                .padding([3, 9])
                .style(studio_button_style)
                .on_press_maybe((!self.analyzing).then_some(Message::RunAnalysis)),
            ]
            .align_y(Alignment::Center),
        );

        if let Some(err) = &self.analysis_error {
            col = col.push(
                text(err)
                    .size(11.5)
                    .color(Color::from_rgb(0.95, 0.48, 0.48)),
            );
        } else if let Some(summary) = &self.analysis {
            let lufs = summary
                .integrated_lufs
                .map_or_else(|| "—".into(), |v| format!("{v:.1} LUFS"));
            let peak = summary
                .true_peak_dbtp
                .map_or_else(|| "—".into(), |v| format!("{v:.2} dBTP"));
            let crest = summary
                .crest_db
                .map_or_else(|| "—".into(), |v| format!("{v:.1} dB"));
            col = col.push(
                container(
                    column![
                        text(format!("Loudness: {lufs}")).size(12.5),
                        text(format!("True Peak: {peak}   Crest: {crest}")).size(11.5),
                        text(format!(
                            "Clips: {}   ({} ms)",
                            summary.clipped_samples, summary.elapsed_ms
                        ))
                        .size(11)
                        .color(Color::from_rgb(0.62, 0.68, 0.78)),
                    ]
                    .spacing(4),
                )
                .padding(8)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.115, 0.130, 0.165))),
                    border: Border {
                        radius: 4.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );

            if !summary.sections.is_empty() {
                col = col.push(
                    text("SECTIONS")
                        .size(10.5)
                        .color(Color::from_rgb(0.56, 0.64, 0.76)),
                );
                for sec in &summary.sections {
                    let caption = sec.label.as_deref().unwrap_or(&sec.id);
                    let lufs_s = sec
                        .lufs
                        .map_or_else(|| "—".into(), |x| format!("{x:.1} LUFS"));
                    let peak_s = sec
                        .true_peak
                        .map_or_else(String::new, |x| format!(" / {x:.1}"));
                    let span = RenderSpan {
                        start: sec.start_frame,
                        end: sec.end_frame.max(sec.start_frame + 1),
                    };
                    col = col.push(
                        row![
                            button(text(caption).size(11))
                                .padding([2, 7])
                                .style(studio_button_style)
                                .on_press(Message::Seek(sec.start_frame)),
                            space::horizontal(),
                            text(format!("{lufs_s}{peak_s}"))
                                .size(10.5)
                                .color(Color::from_rgb(0.76, 0.82, 0.90)),
                            button(text("Loop").size(10.5))
                                .padding([2, 6])
                                .style(studio_button_style)
                                .on_press(Message::LoopRegion(span)),
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    );
                }
            }

            if !summary.sources.is_empty() {
                col = col.push(
                    text("SOURCES")
                        .size(10.5)
                        .color(Color::from_rgb(0.56, 0.64, 0.76)),
                );
                for src in &summary.sources {
                    let v = src
                        .lufs
                        .map_or_else(|| "—".into(), |x| format!("{x:.1} LUFS"));
                    col = col.push(
                        row![
                            text(format!("{} [{}]", src.port, src.role)).size(11.5),
                            space::horizontal(),
                            text(v).size(11.5).color(Color::from_rgb(0.76, 0.82, 0.90)),
                        ]
                        .align_y(Alignment::Center),
                    );
                }
            }

            col = col.push(
                text(format!("FINDINGS ({})", summary.findings.len()))
                    .size(10.5)
                    .color(Color::from_rgb(0.56, 0.64, 0.76)),
            );
            if summary.findings.is_empty() {
                col = col.push(
                    text("No findings — mix passes checks.")
                        .size(11.5)
                        .color(Color::from_rgb(0.45, 0.84, 0.62)),
                );
            } else {
                for f in summary.findings.iter().take(25) {
                    let sev_color = match f.severity.as_str() {
                        "error" => Color::from_rgb(0.96, 0.42, 0.44),
                        "warning" => Color::from_rgb(0.96, 0.76, 0.34),
                        _ => Color::from_rgb(0.52, 0.76, 0.96),
                    };
                    let header = match &f.section {
                        Some(sec) => format!("[{}] {} @ {}", f.kind, f.source, sec),
                        None => format!("[{}] {}", f.kind, f.source),
                    };
                    col = col.push(
                        column![
                            text(header).size(11).color(sev_color),
                            text(&f.message)
                                .size(11)
                                .color(Color::from_rgb(0.76, 0.80, 0.86)),
                        ]
                        .spacing(2),
                    );
                }
            }
        } else {
            col = col.push(
                text("Press Run (or key A) to compute loudness, peaks, stems, and findings.")
                    .size(11.5)
                    .color(Color::from_rgb(0.54, 0.60, 0.70)),
            );
        }

        container(scrollable(col).height(Length::Fill))
            .width(Length::FillPortion(1))
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.088, 0.098, 0.122))),
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn view_track_picker_card(&self) -> Element<'_, Message> {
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

    fn view_arrangement_card<'a>(&'a self, proj: &'a ProjectData) -> Option<Element<'a, Message>> {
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
