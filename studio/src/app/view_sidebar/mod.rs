//! Right-hand sidebar inspector, arrangement, audio clips, routing, and analysis cards.

mod arrangement;
mod audio_routing;
mod hit_auto_inspector;
mod note_inspector;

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
        // Direct note editor inspector (multi-note batch mode or single-note mode)
        if self.selected_notes.len() > 1 {
            col = col.push(self.view_batch_notes_inspector(proj));
        } else if let Some(note) = self
            .selected_note_address
            .as_deref()
            .and_then(|addr| proj.notes.iter().find(|n| n.address == addr))
        {
            col = col.push(self.view_single_note_inspector(proj, note));
        } else if let Some(hit) = self
            .selected_hit_address
            .as_deref()
            .and_then(|addr| proj.hits.iter().find(|h| h.address == addr))
        {
            col = col.push(self.view_drum_hit_inspector(proj, hit));
        } else if let Some((lane_idx, point_idx)) = self.selected_auto_point {
            if let Some(lane) = proj.automations.get(lane_idx) {
                if let Some(pt) = lane.points.iter().find(|p| p.index == point_idx) {
                    col = col
                        .push(self.view_auto_point_inspector(proj, lane, pt, lane_idx, point_idx));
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

        if let Some(harm_card) = self.view_harmony_card(proj) {
            col = col.push(harm_card);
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

        // Native MaaC Audio Clips (WAV import, Mic recording, & selected clip editor)
        col = col.push(Space::new().height(4));
        col = col.push(self.view_audio_clips_card(proj));

        // Native MaaC Takes & Comping (`maac.takes/1`)
        if let Some(takes_card) = self.view_takes_comping_card(proj) {
            col = col.push(Space::new().height(4));
            col = col.push(takes_card);
        }

        // Advanced MaaC Timing & Graph Routing (Meter, Tempo Ramps, Send Buses, Sidechain, LFO)
        col = col.push(Space::new().height(4));
        col = col.push(self.view_timing_routing_card(proj));

        // Standard MIDI File (.mid) Import / Export & Multi-Track Stems quick actions
        col = col.push(Space::new().height(4));
        col = col.push(
            row![
                text("EXPORT / MIDI")
                    .size(11)
                    .color(Color::from_rgb(0.58, 0.66, 0.78)),
                space::horizontal(),
                button(text("Import .mid").size(10.5))
                    .padding([2, 6])
                    .style(studio_button_style)
                    .on_press_maybe((!self.compiling).then_some(Message::ImportMidiDialog)),
                button(text("Export .mid").size(10.5))
                    .padding([2, 6])
                    .style(studio_button_style)
                    .on_press_maybe((!self.exporting).then_some(Message::ExportMidi)),
                button(text("Stems").size(10.5))
                    .padding([2, 6])
                    .style(studio_button_style)
                    .on_press_maybe(
                        (!self.exporting).then_some(Message::ExportStems { loop_only: false }),
                    ),
            ]
            .spacing(4)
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
}
