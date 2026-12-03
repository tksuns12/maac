//! Right-hand tabbed sidebar: Inspect, Arrange, Audio & Routing, and AI Co-Producer.

mod arrangement;
mod audio_routing;
mod hit_auto_inspector;
mod note_inspector;

use iced::widget::column;

use super::*;

impl StudioApp {
    pub(super) fn view_sidebar<'a>(&'a self, proj: &'a ProjectData) -> Element<'a, Message> {
        let mut col = Column::new().spacing(10).padding(10);

        let open_pins = self.collab_pins.iter().filter(|p| !p.resolved).count();
        let ai_tab_lbl = if self.agent_running {
            "✦ AI…".to_owned()
        } else if open_pins > 0 {
            format!("✦ AI ({open_pins})")
        } else {
            "✦ AI".to_owned()
        };

        let cur_tab = if self.show_collab {
            SidebarTab::Ai
        } else {
            self.sidebar_tab
        };

        let mk_tab = |lbl: String, tab: SidebarTab, accent: Color| {
            let active = cur_tab == tab;
            button(
                container(text(lbl).size(10.5))
                    .width(Length::Fill)
                    .center_x(Length::Fill),
            )
            .padding([5, 4])
            .width(Length::FillPortion(1))
            .style(move |t, s| tab_button_style(active, accent, t, s))
            .on_press(Message::SelectSidebarTab(tab))
        };

        let tab_bar = container(
            row![
                mk_tab(ai_tab_lbl, SidebarTab::Ai, ACCENT_CYAN),
                mk_tab("Inspect".into(), SidebarTab::Inspect, ACCENT_BLUE),
                mk_tab("Arrange".into(), SidebarTab::Arrange, ACCENT_VIOLET),
                mk_tab("Audio".into(), SidebarTab::Audio, ACCENT_GREEN),
            ]
            .spacing(3),
        )
        .padding(3)
        .width(Length::Fill)
        .style(segment_tray_style);

        if cur_tab == SidebarTab::Ai {
            return self.view_collab_sidebar(proj, tab_bar.into());
        }

        col = col.push(tab_bar);

        // Surface compile / playback / edit diagnostics on every active tab.
        if let Some(err) = &self.compile_error {
            col = col.push(
                container(
                    text(err)
                        .size(11.0)
                        .color(Color::from_rgb(0.98, 0.56, 0.58)),
                )
                .padding(9)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.62, 0.14, 0.16, 0.28))),
                    border: Border {
                        color: Color::from_rgba(0.88, 0.30, 0.34, 0.55),
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }

        if let Some(err) = &self.playback_error {
            col = col.push(
                container(
                    text(format!("Playback: {err}"))
                        .size(11.0)
                        .color(Color::from_rgb(0.96, 0.72, 0.40)),
                )
                .padding(9)
                .width(Length::Fill)
                .style(|t| card_style(Some(ACCENT_AMBER), t)),
            );
        }

        if let Some(err) = &self.edit_error {
            col = col.push(
                container(
                    text(format!("Edit: {err}"))
                        .size(11.0)
                        .color(Color::from_rgb(0.98, 0.56, 0.58)),
                )
                .padding(9)
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgba(0.62, 0.14, 0.16, 0.24))),
                    border: Border {
                        color: Color::from_rgba(0.88, 0.30, 0.34, 0.50),
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }

        match cur_tab {
            SidebarTab::Inspect => {
                col = self.push_inspect_tab(proj, col);
            }
            SidebarTab::Arrange => {
                col = self.push_arrange_tab(proj, col);
            }
            SidebarTab::Audio => {
                col = self.push_audio_tab(proj, col);
            }
            SidebarTab::Ai => unreachable!(),
        }

        container(scrollable(col).height(Length::Fill))
            .width(Length::FillPortion(6))
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(BG_PANEL)),
                border: Border {
                    color: BORDER_HAIRLINE,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn push_inspect_tab<'a>(
        &'a self,
        proj: &'a ProjectData,
        mut col: Column<'a, Message>,
    ) -> Column<'a, Message> {
        // Active pickers appear right at the top when opened.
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

        // Direct note / chord / hit / automation selection inspector.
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
        } else if !self.show_track_picker
            && self.native_fx_picker_target.is_none()
            && self.plugin_picker.is_none()
            && self.sf2_picker.is_none()
            && self.selected_plugin_slot.is_none()
            && self.selected_node_id.is_none()
        {
            col = col.push(
                container(
                    column![
                        text("INSPECTOR").size(10.0).color(TEXT_MUTED),
                        text("Click or ⌘-drag notes, click HITS or AUTO points to edit. Double-click empty grid to insert.")
                            .size(10.5)
                            .color(TEXT_SECONDARY),
                    ]
                    .spacing(4),
                )
                .padding(10)
                .width(Length::Fill)
                .style(|t| card_style(None, t)),
            );
        }

        // Quick FX / Bus selector & Node/FX Parameter Inspector.
        let can_delete_track = proj.tracks.len() > 1;
        if let Some(node) = self
            .selected_node_id
            .as_deref()
            .and_then(|id| proj.mixer_nodes.iter().find(|n| n.id == id))
        {
            col = col.push(self.view_node_inspector_card(node, can_delete_track));
        } else {
            let mut fx_chips = Row::new().spacing(4).align_y(Alignment::Center);
            for node in &proj.mixer_nodes {
                let id = node.id.clone();
                let is_fx = node.category != NodeCategory::Instrument;
                fx_chips = fx_chips.push(
                    button(text(&node.id).size(10.5))
                        .padding([3, 7])
                        .style(move |t, s| {
                            if is_fx {
                                ghost_button_style(true, Some(ACCENT_AMBER), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::SelectMixerNode(Some(id))),
                );
            }
            col = col.push(
                container(
                    column![
                        row![
                            text("NODES & FX").size(10.0).color(TEXT_MUTED),
                            space::horizontal(),
                            button(text("+ Track").size(10))
                                .padding([2, 6])
                                .style(studio_button_style)
                                .on_press_maybe(
                                    (!self.editing).then_some(Message::ToggleTrackPicker)
                                ),
                            button(text("+ FX").size(10))
                                .padding([2, 6])
                                .style(|t, s| ghost_button_style(true, Some(ACCENT_AMBER), t, s))
                                .on_press_maybe(
                                    (!self.editing).then_some(Message::OpenNativeFxPicker(None)),
                                ),
                            button(text("Mixer").size(10))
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
                    .spacing(7),
                )
                .padding(10)
                .width(Length::Fill)
                .style(|t| card_style(None, t)),
            );
        }

        col
    }

    fn push_arrange_tab<'a>(
        &'a self,
        proj: &'a ProjectData,
        mut col: Column<'a, Message>,
    ) -> Column<'a, Message> {
        let busy = self.editing;

        if let Some(harm_card) = self.view_harmony_card(proj) {
            col = col.push(harm_card);
        } else {
            col = col.push(
                container(
                    row![
                        column![
                            text("HARMONY · CHORD TRACK")
                                .size(10.0)
                                .color(Color::from_rgb(0.74, 0.66, 0.96)),
                            text("No harmony block declared yet.")
                                .size(10.5)
                                .color(TEXT_MUTED),
                        ]
                        .spacing(2),
                        space::horizontal(),
                        button(text("+ Add Harmony").size(10))
                            .padding([3, 8])
                            .style(|t, s| ghost_button_style(true, Some(ACCENT_VIOLET), t, s))
                            .on_press_maybe((!busy).then_some(Message::CreateStarterHarmony)),
                    ]
                    .align_y(Alignment::Center),
                )
                .padding(10)
                .width(Length::Fill)
                .style(|t| card_style(Some(ACCENT_VIOLET), t)),
            );
        }

        if let Some(arr_card) = self.view_arrangement_card(proj) {
            col = col.push(arr_card);
        }

        // Regions card
        let add_reg_lbl = if self.loop_range.is_some() {
            "+ From Loop"
        } else {
            "+ 4 Bars"
        };
        let mut reg_col = Column::new()
            .spacing(6)
            .push(
                row![
                    text(format!("REGIONS ({})", proj.regions.len()))
                        .size(10.0)
                        .color(TEXT_MUTED),
                    space::horizontal(),
                    button(text(add_reg_lbl).size(10))
                        .padding([2, 7])
                        .style(studio_button_style)
                        .on_press_maybe((!busy).then_some(Message::AddRegionFromLoop)),
                ]
                .align_y(Alignment::Center),
            )
            .push(
                text_input(
                    "New region name (e.g. Verse, Chorus)",
                    &self.region_name_draft,
                )
                .on_input(Message::RegionNameDraftChanged)
                .on_submit(Message::AddRegionFromLoop)
                .size(10.5)
                .padding([5, 8]),
            );

        if proj.regions.is_empty() {
            reg_col = reg_col.push(
                text("No declared regions in this score.")
                    .size(10.5)
                    .color(TEXT_MUTED),
            );
        } else {
            for (idx, r) in proj.regions.iter().enumerate() {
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
                let dot_col = track_color(idx);
                reg_col = reg_col.push(
                    row![
                        button(
                            row![
                                text("●").size(8.5).color(dot_col),
                                text(caption).size(11).color(TEXT_PRIMARY),
                            ]
                            .spacing(5)
                            .align_y(Alignment::Center)
                        )
                        .padding([3, 7])
                        .style(|t, s| ghost_button_style(false, None, t, s))
                        .on_press(Message::Seek(r.start_frame)),
                        space::horizontal(),
                        text(time_str).size(10.0).color(TEXT_MUTED),
                        button(text("Loop").size(10))
                            .padding([2, 6])
                            .style(studio_button_style)
                            .on_press(Message::LoopRegion(span)),
                        button(text("×").size(10))
                            .padding([2, 5])
                            .style(|t, s| ghost_button_style(false, None, t, s))
                            .on_press_maybe((!busy).then_some(Message::DeleteRegion(reg_id))),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
        }

        col = col.push(
            container(reg_col)
                .padding(10)
                .width(Length::Fill)
                .style(|t| card_style(None, t)),
        );

        col
    }

    fn push_audio_tab<'a>(
        &'a self,
        proj: &'a ProjectData,
        mut col: Column<'a, Message>,
    ) -> Column<'a, Message> {
        col = col.push(self.view_audio_clips_card(proj));

        if let Some(takes_card) = self.view_takes_comping_card(proj) {
            col = col.push(takes_card);
        }

        col = col.push(self.view_timing_routing_card(proj));

        // Export & MIDI card
        col = col.push(
            container(
                column![
                    text("EXPORT & MIDI").size(10.0).color(TEXT_MUTED),
                    row![
                        button(
                            container(text("Import .mid").size(10.5))
                                .width(Length::Fill)
                                .center_x(Length::Fill),
                        )
                        .padding([4, 6])
                        .width(Length::FillPortion(1))
                        .style(studio_button_style)
                        .on_press_maybe((!self.compiling).then_some(Message::ImportMidiDialog)),
                        button(
                            container(text("Export .mid").size(10.5))
                                .width(Length::Fill)
                                .center_x(Length::Fill),
                        )
                        .padding([4, 6])
                        .width(Length::FillPortion(1))
                        .style(studio_button_style)
                        .on_press_maybe((!self.exporting).then_some(Message::ExportMidi)),
                        button(
                            container(text("Stems WAV").size(10.5))
                                .width(Length::Fill)
                                .center_x(Length::Fill),
                        )
                        .padding([4, 6])
                        .width(Length::FillPortion(1))
                        .style(studio_button_style)
                        .on_press_maybe(
                            (!self.exporting).then_some(Message::ExportStems { loop_only: false }),
                        ),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center),
                ]
                .spacing(6),
            )
            .padding(10)
            .width(Length::Fill)
            .style(|t| card_style(None, t)),
        );

        // Analysis card
        let mut an_col = Column::new().spacing(7).push(
            row![
                text("MAAC ANALYZE").size(10.0).color(TEXT_MUTED),
                space::horizontal(),
                button(
                    text(if self.analyzing {
                        "Running..."
                    } else {
                        "Run (A)"
                    })
                    .size(10.5)
                )
                .padding([3, 9])
                .style(|t, s| ghost_button_style(true, Some(ACCENT_BLUE), t, s))
                .on_press_maybe((!self.analyzing).then_some(Message::RunAnalysis)),
            ]
            .align_y(Alignment::Center),
        );

        if let Some(err) = &self.analysis_error {
            an_col = an_col.push(
                text(err)
                    .size(11.0)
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
            an_col = an_col.push(
                container(
                    column![
                        text(format!("Loudness: {lufs}"))
                            .size(12.0)
                            .color(TEXT_PRIMARY),
                        text(format!("True Peak: {peak}   Crest: {crest}"))
                            .size(11.0)
                            .color(TEXT_SECONDARY),
                        text(format!(
                            "Clips: {}   ({} ms)",
                            summary.clipped_samples, summary.elapsed_ms
                        ))
                        .size(10.5)
                        .color(TEXT_MUTED),
                    ]
                    .spacing(3),
                )
                .padding(8)
                .width(Length::Fill)
                .style(segment_tray_style),
            );

            if !summary.sections.is_empty() {
                an_col = an_col.push(text("SECTIONS").size(9.5).color(TEXT_MUTED));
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
                    an_col = an_col.push(
                        row![
                            button(text(caption).size(10.5))
                                .padding([2, 6])
                                .style(|t, s| ghost_button_style(false, None, t, s))
                                .on_press(Message::Seek(sec.start_frame)),
                            space::horizontal(),
                            text(format!("{lufs_s}{peak_s}"))
                                .size(10.0)
                                .color(TEXT_SECONDARY),
                            button(text("Loop").size(10))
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
                an_col = an_col.push(text("SOURCES").size(9.5).color(TEXT_MUTED));
                for src in &summary.sources {
                    let v = src
                        .lufs
                        .map_or_else(|| "—".into(), |x| format!("{x:.1} LUFS"));
                    an_col = an_col.push(
                        row![
                            text(format!("{} [{}]", src.port, src.role))
                                .size(10.5)
                                .color(TEXT_PRIMARY),
                            space::horizontal(),
                            text(v).size(10.5).color(TEXT_SECONDARY),
                        ]
                        .align_y(Alignment::Center),
                    );
                }
            }

            an_col = an_col.push(
                text(format!("FINDINGS ({})", summary.findings.len()))
                    .size(9.5)
                    .color(TEXT_MUTED),
            );
            if summary.findings.is_empty() {
                an_col = an_col.push(
                    text("No findings — mix passes checks.")
                        .size(10.5)
                        .color(ACCENT_GREEN),
                );
            } else {
                for f in summary.findings.iter().take(25) {
                    let sev_color = match f.severity.as_str() {
                        "error" => ACCENT_RED,
                        "warning" => ACCENT_AMBER,
                        _ => ACCENT_BLUE,
                    };
                    let header = match &f.section {
                        Some(sec) => format!("[{}] {} @ {}", f.kind, f.source, sec),
                        None => format!("[{}] {}", f.kind, f.source),
                    };
                    an_col = an_col.push(
                        column![
                            text(header).size(10.5).color(sev_color),
                            text(&f.message).size(10.5).color(TEXT_SECONDARY),
                        ]
                        .spacing(2),
                    );
                }
            }
        } else {
            an_col = an_col.push(
                text("Press Run (or key A) to compute loudness, true peak, stems, and findings.")
                    .size(10.5)
                    .color(TEXT_MUTED),
            );
        }

        col = col.push(
            container(an_col)
                .padding(10)
                .width(Length::Fill)
                .style(|t| card_style(None, t)),
        );

        col
    }
}
