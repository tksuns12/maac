//! Native MaaC audio clips editor and timing/graph routing sidebar cards.

use super::super::*;

impl StudioApp {
    pub(super) fn view_audio_clips_card<'a>(
        &'a self,
        proj: &'a ProjectData,
    ) -> Element<'a, Message> {
        let busy = self.editing;
        let mic_active = self.mic_recorder.is_some();
        let mic_btn_lbl = if mic_active { "Stop Mic" } else { "Mic ●" };
        let header = row![
            text(format!("AUDIO CLIPS ({})", proj.audio_clips.len()))
                .size(10.5)
                .color(Color::from_rgb(0.42, 0.84, 0.88)),
            space::horizontal(),
            button(text("+ WAV").size(10))
                .padding([2, 6])
                .style(studio_button_style)
                .on_press_maybe((!busy).then_some(Message::ImportWavDialog)),
            button(text(mic_btn_lbl).size(10))
                .padding([2, 6])
                .style(move |t, s| {
                    if mic_active {
                        accent_button_style(Color::from_rgb(0.84, 0.20, 0.26), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press_maybe((!busy).then_some(Message::ToggleMicRecord)),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let mut card = Column::new().spacing(6).push(header);
        if proj.audio_clips.is_empty() {
            card = card.push(
                text("Import/drop a .wav file or click Mic ● to record an audio clip at the playhead.")
                    .size(10.5)
                    .color(Color::from_rgb(0.54, 0.62, 0.72)),
            );
        } else {
            let mut chip_row = Row::new().spacing(4).align_y(Alignment::Center);
            for clip in proj.audio_clips.iter().take(6) {
                let is_sel = self.selected_audio_clip_id.as_deref() == Some(clip.id.as_str());
                let cid = clip.id.clone();
                chip_row = chip_row.push(
                    button(text(&clip.id).size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| {
                            if is_sel {
                                accent_button_style(Color::from_rgb(0.20, 0.58, 0.68), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::SelectAudioClip(Some(cid))),
                );
            }
            card = card.push(
                scrollable(chip_row).direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(3).scroller_width(3),
                )),
            );

            let selected = self
                .selected_audio_clip_id
                .as_deref()
                .and_then(|id| proj.audio_clips.iter().find(|c| c.id == id))
                .or_else(|| proj.audio_clips.first());

            if let Some(clip) = selected {
                let cid = clip.id.clone();
                let dur_s = (clip.end_frame.saturating_sub(clip.start_frame)) as f64
                    / f64::from(proj.sample_rate_hz.max(1));
                let trim_step = (clip.asset_frames / 10).max(1) as i64;
                let info_line = text(format!(
                    "{} ({}, {} Hz) · {:.2}s · gain {:.2} · {:.2}×{} · [{}, {})",
                    clip.id,
                    clip.asset_id,
                    clip.asset_rate,
                    dur_s,
                    clip.gain,
                    clip.speed,
                    if clip.reverse { " · REV" } else { "" },
                    clip.source_start_frame,
                    clip.source_end_frame,
                ))
                .size(10.5)
                .color(Color::from_rgb(0.76, 0.88, 0.94));

                let mk_btn = |lbl: &'static str, edit: AudioClipEdit| {
                    let c = cid.clone();
                    button(text(lbl).size(10))
                        .padding([2, 5])
                        .style(studio_button_style)
                        .on_press_maybe(
                            (!busy).then_some(Message::EditAudioClip { clip_id: c, edit }),
                        )
                };

                let row_pos = row![
                    text("At")
                        .size(10)
                        .width(Length::Fixed(30.0))
                        .color(Color::from_rgb(0.58, 0.66, 0.78)),
                    mk_btn("-0.5s", AudioClipEdit::ShiftAtSeconds(-0.5)),
                    mk_btn("+0.5s", AudioClipEdit::ShiftAtSeconds(0.5)),
                    Space::new().width(4),
                    text("Gain")
                        .size(10)
                        .color(Color::from_rgb(0.58, 0.66, 0.78)),
                    mk_btn("0.5", AudioClipEdit::SetGain(0.5)),
                    mk_btn("1.0", AudioClipEdit::SetGain(1.0)),
                    mk_btn("1.5", AudioClipEdit::SetGain(1.5)),
                ]
                .spacing(3)
                .align_y(Alignment::Center);

                let row_mode = row![
                    text("Spd")
                        .size(10)
                        .width(Length::Fixed(30.0))
                        .color(Color::from_rgb(0.58, 0.66, 0.78)),
                    mk_btn("½×", AudioClipEdit::SetSpeed(1, 2)),
                    mk_btn("1×", AudioClipEdit::SetSpeed(1, 1)),
                    mk_btn("2×", AudioClipEdit::SetSpeed(2, 1)),
                    Space::new().width(4),
                    mk_btn(
                        if clip.reverse { "Rev ✓" } else { "Rev" },
                        AudioClipEdit::ToggleReverse
                    ),
                ]
                .spacing(3)
                .align_y(Alignment::Center);

                let row_trim = row![
                    text("Trim")
                        .size(10)
                        .width(Length::Fixed(30.0))
                        .color(Color::from_rgb(0.58, 0.66, 0.78)),
                    mk_btn("In+", AudioClipEdit::TrimStartByFrames(trim_step)),
                    mk_btn("Out-", AudioClipEdit::TrimEndByFrames(-trim_step)),
                    mk_btn("Reset", AudioClipEdit::ResetTrim),
                    space::horizontal(),
                    button(text("Del").size(10))
                        .padding([2, 6])
                        .style(|t, s| {
                            accent_button_style(Color::from_rgb(0.68, 0.22, 0.26), t, s)
                        })
                        .on_press_maybe((!busy).then_some(Message::EditAudioClip {
                            clip_id: cid.clone(),
                            edit: AudioClipEdit::Delete,
                        })),
                ]
                .spacing(3)
                .align_y(Alignment::Center);

                card = card
                    .push(info_line)
                    .push(row_pos)
                    .push(row_mode)
                    .push(row_trim);
            }
        }

        container(card)
            .padding(8)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.094, 0.110, 0.132))),
                border: Border {
                    color: Color::from_rgba(0.35, 0.80, 0.86, 0.24),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_timing_routing_card<'a>(
        &'a self,
        proj: &'a ProjectData,
    ) -> Element<'a, Message> {
        let busy = self.editing;
        let rs = &proj.routing;

        let mut card = Column::new().spacing(6).push(
            row![
                text("METER · TEMPO RAMPS · ROUTING")
                    .size(10.5)
                    .color(Color::from_rgb(0.84, 0.72, 0.98)),
                space::horizontal(),
            ]
            .align_y(Alignment::Center),
        );

        // 1. Meter time signature row
        let cur_meter = rs
            .meter_points
            .first()
            .map(|m| format!("{}/{}", m.num, m.den))
            .unwrap_or_else(|| "4/4".into());
        let meter_presets: &[(u32, u32)] = &[(4, 4), (3, 4), (6, 8), (5, 4), (7, 8)];
        let mut meter_row = Row::new().spacing(3).align_y(Alignment::Center).push(
            text(format!("Meter {cur_meter}"))
                .size(10)
                .color(Color::from_rgb(0.66, 0.74, 0.86)),
        );
        meter_row = meter_row.push(space::horizontal());
        for &(num, den) in meter_presets {
            let active = rs
                .meter_points
                .first()
                .is_some_and(|m| m.num == num && m.den == den);
            meter_row = meter_row.push(
                button(text(format!("{num}/{den}")).size(9.5))
                    .padding([1, 5])
                    .style(move |t, s| {
                        if active {
                            accent_button_style(Color::from_rgb(0.36, 0.42, 0.78), t, s)
                        } else {
                            studio_button_style(t, s)
                        }
                    })
                    .on_press_maybe((!busy).then_some(Message::SetMeterAt {
                        at_playhead: false,
                        num,
                        den,
                    })),
            );
        }
        card = card.push(meter_row);
        if rs.meter_points.len() > 1 {
            for (idx, mp) in rs.meter_points.iter().enumerate().skip(1) {
                card = card.push(
                    row![
                        text(format!(
                            "  @{} → {}/{}",
                            format_q_short(mp.at_q),
                            mp.num,
                            mp.den
                        ))
                        .size(10)
                        .color(Color::from_rgb(0.64, 0.72, 0.82)),
                        space::horizontal(),
                        button(text("×").size(9.5))
                            .padding([1, 5])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::DeleteMeterPoint(idx))),
                    ]
                    .align_y(Alignment::Center),
                );
            }
        }

        // 2. Tempo ramps
        card = card.push(
            row![
                text(format!("Tempo ({} pt)", rs.tempo_points.len()))
                    .size(10)
                    .color(Color::from_rgb(0.66, 0.74, 0.86)),
                space::horizontal(),
                button(text("+ Accel").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::AddTempoPointAtPlayhead(15.0))),
                button(text("+ Rit").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::AddTempoPointAtPlayhead(-15.0))),
            ]
            .spacing(3)
            .align_y(Alignment::Center),
        );
        if rs.tempo_points.len() > 1 {
            let last_idx = rs.tempo_points.len() - 1;
            for (idx, tp) in rs.tempo_points.iter().enumerate() {
                let mut r = row![
                    text(format!("  @{} {:.0}bpm", format_q_short(tp.at_q), tp.bpm))
                        .size(10)
                        .color(Color::from_rgb(0.76, 0.82, 0.90)),
                    space::horizontal(),
                ]
                .spacing(3)
                .align_y(Alignment::Center);
                if idx < last_idx {
                    let is_lin = tp.shape == "linear";
                    r = r.push(
                        button(text(if is_lin { "linear" } else { "step" }).size(9.5))
                            .padding([1, 5])
                            .style(move |t, s| {
                                if is_lin {
                                    accent_button_style(Color::from_rgb(0.20, 0.56, 0.62), t, s)
                                } else {
                                    studio_button_style(t, s)
                                }
                            })
                            .on_press_maybe((!busy).then_some(Message::ToggleTempoShape(idx))),
                    );
                }
                r = r.push(
                    button(text("×").size(9.5))
                        .padding([1, 5])
                        .style(studio_button_style)
                        .on_press_maybe((!busy).then_some(Message::DeleteTempoPoint(idx))),
                );
                card = card.push(r);
            }
        }

        // 3. Parallel Send FX Buses
        card = card.push(
            row![
                text(format!("Send FX ({})", rs.send_buses.len()))
                    .size(10)
                    .color(Color::from_rgb(0.66, 0.74, 0.86)),
                space::horizontal(),
                button(text("+ Reverb Send").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::CreateSendBus(SendBusKind::Reverb))),
                button(text("+ Delay Send").size(9.5))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::CreateSendBus(SendBusKind::Delay))),
            ]
            .spacing(3)
            .align_y(Alignment::Center),
        );
        for sb in &rs.send_buses {
            let mut trow = Row::new().spacing(3).align_y(Alignment::Center).push(
                text(format!("{}:", sb.bus_id))
                    .size(9.5)
                    .color(Color::from_rgb(0.56, 0.82, 0.88)),
            );
            for tr in proj.tracks.iter().take(6) {
                let connected = sb.sources.iter().any(|s| s == &tr.name);
                let src = tr.name.clone();
                let bus = sb.bus_id.clone();
                trow = trow.push(
                    button(text(&tr.name).size(9.5))
                        .padding([1, 5])
                        .style(move |t, s| {
                            if connected {
                                accent_button_style(Color::from_rgb(0.20, 0.56, 0.66), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press_maybe((!busy).then_some(Message::ToggleTrackSend {
                            source_node: src,
                            send_bus: bus,
                        })),
                );
            }
            card = card.push(
                scrollable(trow).direction(scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(3).scroller_width(3),
                )),
            );
        }

        // 4. Sidechain Compression (`fx.compressor/1` external detector)
        let active_target = self
            .active_note_track_name()
            .or_else(|| proj.tracks.first().map(|t| t.name.clone()));
        let key_candidate = proj
            .tracks
            .iter()
            .find(|t| {
                active_target.as_deref() != Some(t.name.as_str())
                    && (t.name.contains("drum") || t.name.contains("kick") || t.hit_count > 0)
            })
            .or_else(|| {
                proj.tracks
                    .iter()
                    .find(|t| active_target.as_deref() != Some(t.name.as_str()))
            })
            .map(|t| t.name.clone());

        let mut sc_row = row![
            text(format!("Sidechain ({})", rs.sidechains.len()))
                .size(10)
                .color(Color::from_rgb(0.66, 0.74, 0.86)),
            space::horizontal(),
        ]
        .align_y(Alignment::Center);
        if let (Some(key_n), Some(tgt_n)) = (key_candidate, active_target) {
            let lbl = format!("Duck {tgt_n} ← {key_n}");
            sc_row = sc_row.push(
                button(text(lbl).size(9.5))
                    .padding([1, 6])
                    .style(studio_button_style)
                    .on_press_maybe((!busy).then_some(Message::CreateSidechain {
                        key_node: key_n,
                        target_node: tgt_n,
                    })),
            );
        }
        card = card.push(sc_row);
        for sc in &rs.sidechains {
            let tgt = sc.target_input.as_deref().unwrap_or("?");
            card = card.push(
                text(format!(
                    "  {} ← key:{} ({})",
                    tgt, sc.key_source, sc.comp_id
                ))
                .size(9.5)
                .color(Color::from_rgb(0.86, 0.72, 0.50)),
            );
        }

        // 5. LFO Modulation (`core.lfo/1` + `modulate`)
        let lfo_target = self
            .selected_node_id
            .as_deref()
            .and_then(|id| proj.mixer_nodes.iter().find(|n| n.id == id))
            .or_else(|| {
                proj.mixer_nodes
                    .iter()
                    .find(|n| n.editable_in_entry && !n.params.is_empty())
            });
        let mut mod_row = row![
            text(format!("LFO Mod ({})", rs.modulations.len()))
                .size(10)
                .color(Color::from_rgb(0.66, 0.74, 0.86)),
            space::horizontal(),
        ]
        .align_y(Alignment::Center);
        if let Some(node) = lfo_target {
            if let Some(p) = node.params.first() {
                let span = (p.max - p.min).abs();
                let amp_f = (span * 0.15).max(0.05);
                let amp_hundredths = (amp_f * 100.0).round().max(1.0) as i64;
                let unit_opt = match p.unit {
                    crate::mixer::ParamUnit::Hertz => Some("Hz".to_string()),
                    crate::mixer::ParamUnit::Decibels => Some("dB".to_string()),
                    crate::mixer::ParamUnit::Seconds => Some("s".to_string()),
                    crate::mixer::ParamUnit::Quarter => Some("q".to_string()),
                    crate::mixer::ParamUnit::Number => None,
                };
                mod_row = mod_row
                    .push(
                        button(text(self.lfo_wave.short_label()).size(9.5))
                            .padding([1, 5])
                            .style(studio_button_style)
                            .on_press(Message::CycleLfoWave),
                    )
                    .push(
                        button(text(format!("+ {}.{}", node.id, p.name)).size(9.5))
                            .padding([1, 6])
                            .style(studio_button_style)
                            .on_press_maybe((!busy).then_some(Message::AddLfoModulation {
                                target_node: node.id.clone(),
                                target_param: p.name.clone(),
                                amount_num: amp_hundredths,
                                amount_den: 100,
                                amount_unit: unit_opt,
                                period_q: (4, 1),
                                wave: self.lfo_wave,
                            })),
                    );
            }
        }
        card = card.push(mod_row);
        for m in &rs.modulations {
            let mid = m.id.clone();
            card = card.push(
                row![
                    text(format!(
                        "  {} → {}.{} ({})",
                        m.from_node, m.target_node, m.target_param, m.amount_label
                    ))
                    .size(9.5)
                    .color(Color::from_rgb(0.76, 0.68, 0.96)),
                    space::horizontal(),
                    button(text("×").size(9.5))
                        .padding([1, 5])
                        .style(studio_button_style)
                        .on_press_maybe((!busy).then_some(Message::DeleteModulation(mid))),
                ]
                .align_y(Alignment::Center),
            );
        }

        container(card)
            .padding(8)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.098, 0.098, 0.136))),
                border: Border {
                    color: Color::from_rgba(0.76, 0.60, 0.96, 0.24),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }
}
