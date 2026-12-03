//! Multi-note batch editor and single-note / chord / expression sidebar inspectors.

use iced::widget::column;

use crate::project::RollNote;

use super::super::*;

impl StudioApp {
    pub(super) fn view_batch_notes_inspector<'a>(
        &'a self,
        proj: &'a ProjectData,
    ) -> Element<'a, Message> {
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
            .on_press_maybe((!busy).then_some(Message::ApplyBatchNoteEdit(BatchNoteEdit::Delete)));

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
            })
            .into()
    }

    pub(super) fn view_single_note_inspector<'a>(
        &'a self,
        proj: &'a ProjectData,
        note: &'a RollNote,
    ) -> Element<'a, Message> {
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
                                edit: NoteEdit::ApplyExpressionPreset(ExpressionPreset::ClearAll),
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
                            .on_press_maybe((!busy).then_some(Message::MaterializeSelectedNote)),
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

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.115, 0.132, 0.170))),
                border: Border {
                    color: Color::from_rgba(0.45, 0.72, 0.98, 0.35),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}
