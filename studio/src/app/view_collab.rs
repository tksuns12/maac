//! Cursor-style AI Co-Producer main sidebar panel and instant A/B auditioning banner.

use iced::widget::column;

use super::*;

impl StudioApp {
    pub(super) fn view_ab_banner<'a>(
        &'a self,
        proj: &'a ProjectData,
        ab: &'a AbComparison,
    ) -> Element<'a, Message> {
        let is_before = ab.active_side == AbSide::Before;
        let is_after = ab.active_side == AbSide::After;
        let summary = ab.highlight.summary_line(proj);
        let has_span = ab.highlight.bounding_span.is_some();
        let diff_lbl = format!(
            "Diff (+{}/-{})",
            ab.highlight.added_lines, ab.highlight.removed_lines
        );

        let ab_toggle = container(
            row![
                button(text("A: Before").size(10.5))
                    .padding([3, 8])
                    .style(move |t, s| { ghost_button_style(is_before, Some(ACCENT_AMBER), t, s) })
                    .on_press(Message::SwitchAbSide(AbSide::Before)),
                button(text("B: After").size(10.5))
                    .padding([3, 8])
                    .style(move |t, s| ghost_button_style(is_after, Some(ACCENT_CYAN), t, s))
                    .on_press(Message::SwitchAbSide(AbSide::After)),
            ]
            .spacing(2)
            .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        let mut bar = row![
            text("✦ AI REVIEW").size(10.5).color(ACCENT_CYAN),
            text(format!("{} · {summary}", ab.label))
                .size(11.0)
                .color(TEXT_PRIMARY),
            space::horizontal(),
            ab_toggle,
            button(text(diff_lbl).size(10.5))
                .padding([3, 8])
                .style(|t, s| ghost_button_style(true, Some(ACCENT_BLUE), t, s))
                .on_press(Message::OpenAiDiff),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if has_span {
            bar = bar.push(
                button(text("Loop Changed").size(10.5))
                    .padding([3, 8])
                    .style(studio_button_style)
                    .on_press(Message::JumpAndLoopAiEdit),
            );
        }

        bar = bar
            .push(
                button(text("Accept").size(10.5))
                    .padding([3, 10])
                    .style(|t, s| accent_button_style(ACCENT_GREEN, t, s))
                    .on_press(Message::AcceptAiEdit),
            )
            .push(
                button(text("Reject").size(10.5))
                    .padding([3, 8])
                    .style(|t, s| ghost_button_style(true, Some(ACCENT_RED), t, s))
                    .on_press(Message::RejectAiEdit),
            );

        container(bar.padding([5, 12]))
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.068, 0.112, 0.138))),
                border: Border {
                    color: Color::from_rgba(0.18, 0.72, 0.82, 0.40),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_collab_sidebar<'a>(
        &'a self,
        proj: &'a ProjectData,
        tab_bar: Element<'a, Message>,
    ) -> Element<'a, Message> {
        let mut root = Column::new().spacing(8).padding(10).height(Length::Fill);
        root = root.push(tab_bar);

        if let Some(err) = &self.compile_error {
            root = root.push(
                container(
                    text(err)
                        .size(10.5)
                        .color(Color::from_rgb(0.98, 0.56, 0.58)),
                )
                .padding(8)
                .width(Length::Fill)
                .style(|t| card_style(Some(ACCENT_RED), t)),
            );
        }
        if let Some(err) = &self.edit_error {
            root = root.push(
                container(
                    text(err)
                        .size(10.5)
                        .color(Color::from_rgb(0.98, 0.56, 0.58)),
                )
                .padding(8)
                .width(Length::Fill)
                .style(|t| card_style(Some(ACCENT_RED), t)),
            );
        }

        // 1. Slim AI Co-Producer Context & Live Audio Telemetry Header
        let mut agent_row = Row::new().spacing(2).align_y(Alignment::Center);
        if self.detected_agents.is_empty() {
            agent_row = agent_row.push(text("External Agent Mode").size(10.0).color(ACCENT_AMBER));
        } else {
            for agent in &self.detected_agents {
                let kind = agent.kind;
                let active = self.selected_agent == Some(kind);
                agent_row = agent_row.push(
                    button(text(kind.label()).size(10.0))
                        .padding([2, 7])
                        .style(move |t, s| tab_button_style(active, ACCENT_CYAN, t, s))
                        .on_press(Message::SelectAgentBackend(kind)),
                );
            }
        }
        let agent_tray = container(agent_row)
            .padding([2, 3])
            .style(segment_tray_style);

        let status_dot = if self.agent_running {
            row![
                text("●").size(8.5).color(ACCENT_AMBER),
                text("Composing…").size(10.0).color(ACCENT_AMBER),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
        } else {
            row![
                text("●").size(8.5).color(ACCENT_GREEN),
                text("Live").size(10.0).color(ACCENT_GREEN),
            ]
            .spacing(4)
            .align_y(Alignment::Center)
        };

        let agent_header = row![
            text("✦ AI CO-PRODUCER").size(10.0).color(ACCENT_CYAN),
            space::horizontal(),
            status_dot,
            button(text("Copy Context").size(9.5))
                .padding([2, 7])
                .style(studio_button_style)
                .on_press(Message::CopyCollabContext),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        // Focus context chips (playhead bar · loop · selection)
        let playhead_bar = proj.format_bar_position(self.playhead_frame);
        let loop_text = match self.loop_range {
            Some(lr) => format!(
                "Loop {}–{}",
                proj.format_bar_position(lr.start),
                proj.format_bar_position(lr.end)
            ),
            None => "Full Song".into(),
        };
        let sel_text = if !self.selected_notes.is_empty() {
            format!("{} notes", self.selected_notes.len())
        } else if let Some(node) = &self.selected_node_id {
            format!("Track: {node}")
        } else if let Some(clip) = &self.selected_audio_clip_id {
            format!("Clip: {clip}")
        } else {
            format!("{} tracks", proj.tracks.len())
        };

        let chip = |lbl: String, accent: Color| {
            container(text(lbl).size(9.5).color(accent))
                .padding([2, 6])
                .style(segment_tray_style)
        };
        let focus_row = row![
            chip(playhead_bar.clone(), TEXT_PRIMARY),
            chip(
                loop_text,
                if self.loop_range.is_some() {
                    ACCENT_AMBER
                } else {
                    TEXT_SECONDARY
                }
            ),
            chip(sel_text, ACCENT_BLUE),
            space::horizontal(),
            button(
                text(if self.audio_snapshot_busy {
                    "…"
                } else {
                    "↻"
                })
                .size(10.5)
            )
            .padding([1, 5])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press_maybe((!self.audio_snapshot_busy).then_some(Message::RefreshAudioSnapshot),),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let telemetry_block: Element<'a, Message> = match &self.audio_snapshot {
            Some(snap) => column![
                row![
                    text(format!(
                        "RMS {:.1} dB  ·  Peak {:.1} dB  ·  Width {:.0}%",
                        snap.rms_dbfs, snap.peak_dbfs, snap.stereo_width_pct
                    ))
                    .size(10.0)
                    .color(TEXT_PRIMARY),
                    space::horizontal(),
                    text(&snap.bar_span_label).size(9.5).color(TEXT_MUTED),
                ]
                .align_y(Alignment::Center),
                spectral_balance_view(
                    snap.low_pct as f32,
                    snap.mid_pct as f32,
                    snap.high_pct as f32
                ),
                row![
                    text(format!("● Low {:.0}%", snap.low_pct))
                        .size(9.5)
                        .color(Color::from_rgb(0.92, 0.56, 0.32)),
                    Space::new().width(8),
                    text(format!("● Mid {:.0}%", snap.mid_pct))
                        .size(9.5)
                        .color(ACCENT_CYAN),
                    Space::new().width(8),
                    text(format!("● High {:.0}%", snap.high_pct))
                        .size(9.5)
                        .color(Color::from_rgb(0.68, 0.60, 0.98)),
                    space::horizontal(),
                    text(format!("{} ms", snap.elapsed_ms))
                        .size(9.0)
                        .color(TEXT_MUTED),
                ]
                .align_y(Alignment::Center),
            ]
            .spacing(4)
            .into(),
            None if self.audio_snapshot_busy => text("Measuring live audio spectrum & loudness...")
                .size(10.0)
                .color(ACCENT_CYAN)
                .into(),
            None => text("Click ↻ to share live loudness & 3-band spectrum with AI")
                .size(10.0)
                .color(TEXT_MUTED)
                .into(),
        };

        let context_card =
            container(column![agent_header, agent_tray, focus_row, telemetry_block].spacing(6))
                .padding(10)
                .width(Length::Fill)
                .style(|t| card_style(Some(ACCENT_CYAN), t));
        root = root.push(context_card);

        // 2. Collapsible Timeline Review Pins Drawer
        let open_count = self.collab_pins.iter().filter(|p| !p.resolved).count();
        let pins_arrow = if self.show_pins_drawer { "▾" } else { "▸" };
        let mut pin_hdr = row![
            button(
                text(format!("{pins_arrow} REVIEW PINS ({open_count} open)"))
                    .size(10.0)
                    .color(if open_count > 0 {
                        ACCENT_AMBER
                    } else {
                        TEXT_SECONDARY
                    }),
            )
            .padding([2, 4])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press(Message::TogglePinsDrawer),
            space::horizontal(),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        if open_count > 0 {
            pin_hdr = pin_hdr.push(
                button(text("Fix Open Pins").size(9.5))
                    .padding([2, 7])
                    .style(|t, s| ghost_button_style(true, Some(ACCENT_CYAN), t, s))
                    .on_press_maybe((!self.agent_running).then(|| {
                        Message::SendCollabPrompt(Some(
                            "Please address all Open Timeline Review Pins in the score and mark each resolved pin with [RESOLVED #<id>]."
                                .into(),
                        ))
                    })),
            );
        } else if !self.show_pins_drawer {
            pin_hdr = pin_hdr.push(
                button(text("+ Pin @ Bar").size(9.5))
                    .padding([2, 7])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press(Message::OpenQuickPin),
            );
        }

        let mut pins_col = Column::new().spacing(6).push(pin_hdr);
        if self.show_pins_drawer {
            let pin_input = row![
                text_input(
                    &format!("Pin feedback @ {playhead_bar}..."),
                    &self.collab_pin_draft
                )
                .on_input(Message::CollabPinDraftChanged)
                .on_submit(Message::AddReviewPin)
                .size(10.5)
                .padding([4, 7]),
                button(text("+ Pin").size(10.0))
                    .padding([4, 8])
                    .style(|t, s| accent_button_style(ACCENT_AMBER, t, s))
                    .on_press(Message::AddReviewPin),
            ]
            .spacing(4)
            .align_y(Alignment::Center);
            pins_col = pins_col.push(pin_input);

            if self.collab_pins.is_empty() {
                pins_col = pins_col.push(
                    text("Drop a bar-anchored note here to guide the agent's next edit.")
                        .size(10.0)
                        .color(TEXT_MUTED),
                );
            } else {
                let mut pin_list = Column::new().spacing(4);
                for pin in &self.collab_pins {
                    let resolved = pin.resolved;
                    let id = pin.id;
                    let hdr = format!(
                        "#{} {} {}",
                        pin.id,
                        pin.bar_label,
                        pin.track.as_deref().unwrap_or("")
                    );
                    pin_list = pin_list.push(
                        container(
                            column![
                                row![
                                    button(text(hdr).size(9.5))
                                        .padding([1, 6])
                                        .style(move |t, s| {
                                            ghost_button_style(
                                                true,
                                                Some(if resolved {
                                                    ACCENT_GREEN
                                                } else {
                                                    ACCENT_AMBER
                                                }),
                                                t,
                                                s,
                                            )
                                        })
                                        .on_press(Message::JumpToReviewPin(id)),
                                    space::horizontal(),
                                    button(text(if resolved { "✓" } else { "○" }).size(10))
                                        .padding([1, 5])
                                        .style(|t, s| ghost_button_style(false, None, t, s))
                                        .on_press(Message::TogglePinResolved(id)),
                                    button(text("×").size(10))
                                        .padding([1, 5])
                                        .style(|t, s| ghost_button_style(false, None, t, s))
                                        .on_press(Message::DeleteReviewPin(id)),
                                ]
                                .spacing(3)
                                .align_y(Alignment::Center),
                                text(&pin.text).size(10.5).color(if resolved {
                                    TEXT_MUTED
                                } else {
                                    TEXT_PRIMARY
                                }),
                            ]
                            .spacing(3),
                        )
                        .padding(6)
                        .width(Length::Fill)
                        .style(segment_tray_style),
                    );
                }
                pins_col = pins_col.push(
                    scrollable(pin_list)
                        .width(Length::Fill)
                        .height(Length::Fixed(108.0)),
                );
            }
        }

        let pins_accent = if open_count > 0 || self.show_pins_drawer {
            Some(ACCENT_AMBER)
        } else {
            None
        };
        root = root.push(
            container(pins_col)
                .padding(if self.show_pins_drawer { 9 } else { 7 })
                .width(Length::Fill)
                .style(move |t| card_style(pins_accent, t)),
        );

        // 3. Full-Height Conversation & Musical Co-Production Thread (expands to fill!)
        let mut chat_col = Column::new().spacing(7).padding(iced::Padding {
            top: 2.0,
            right: 6.0,
            bottom: 4.0,
            left: 0.0,
        });
        if self.collab_chat.is_empty() {
            chat_col = chat_col
                .push(
                    text("What should we produce next?")
                        .size(13.0)
                        .color(TEXT_PRIMARY),
                )
                .push(
                    text("Ask your agent to compose new parts, reharmonize chords, write fills, or rebalance the mix. Every edit is deterministic .maac code with instant A/B auditioning.")
                        .size(10.5)
                        .color(TEXT_MUTED),
                )
                .push(Space::new().height(2));

            let starters: [(&str, Color, &str, &str); 4] = [
                (
                    "ARRANGE",
                    ACCENT_VIOLET,
                    "Add a fresh B-section or bridge variation",
                    "Compose a contrasting musical variation or transition around the currently focused section while preserving the song's key and instrumentation.",
                ),
                (
                    "HARMONY",
                    ACCENT_BLUE,
                    "Enrich chord voicings & voice-leading",
                    "Inspect the chord progression and voicings in the focused section and enrich them with tasteful extensions and smoother voice-leading.",
                ),
                (
                    "GROOVE",
                    ACCENT_AMBER,
                    "Write a drum fill before the next bar",
                    "Add a tasteful, dynamic drum fill with velocity nuance leading into the next phrase around the focused bar.",
                ),
                (
                    "MIX",
                    ACCENT_CYAN,
                    "Balance loudness & clean up low-mid mud",
                    "Inspect the live RMS, peak, and Low/Mid/High spectral telemetry and tighten levels/EQ/FX so the mix sounds clear and punchy with zero clipping.",
                ),
            ];

            for (tag, accent, title, prompt) in starters {
                let p_owned = prompt.to_owned();
                chat_col = chat_col.push(
                    button(
                        column![
                            row![
                                text(tag).size(9.0).color(accent),
                                space::horizontal(),
                                text("→").size(10.0).color(TEXT_MUTED),
                            ]
                            .align_y(Alignment::Center),
                            text(title).size(11.0).color(TEXT_PRIMARY),
                        ]
                        .spacing(3),
                    )
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(studio_button_style)
                    .on_press_maybe(
                        (!self.agent_running).then_some(Message::SendCollabPrompt(Some(p_owned))),
                    ),
                );
            }
        } else {
            for msg in &self.collab_chat {
                let (who, accent, card_accent) = match msg.role {
                    ChatRole::User => ("You", ACCENT_BLUE, Some(ACCENT_BLUE)),
                    ChatRole::Agent => ("✦ Agent", ACCENT_CYAN, Some(ACCENT_CYAN)),
                    ChatRole::System => ("System", ACCENT_AMBER, Some(ACCENT_AMBER)),
                };
                let bubble = column![
                    row![
                        text(who).size(10.0).color(accent),
                        space::horizontal(),
                        text(msg.detail.as_deref().unwrap_or(""))
                            .size(9.5)
                            .color(TEXT_MUTED),
                    ]
                    .align_y(Alignment::Center),
                    text(&msg.text).size(11.0).color(TEXT_PRIMARY),
                ]
                .spacing(4);
                chat_col = chat_col.push(
                    container(bubble)
                        .padding(9)
                        .width(Length::Fill)
                        .style(move |t| card_style(card_accent, t)),
                );
            }
        }

        root = root.push(
            scrollable(chat_col)
                .width(Length::Fill)
                .height(Length::Fill),
        );

        // 4. Docked Bottom Producer Prompt Composer
        let auto_loop = self.auto_loop_ai_edit;
        let quick_row = row![
            button(text("Variation").size(9.5))
                .padding([2, 6])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press_maybe((!self.agent_running).then(|| {
                    Message::SendCollabPrompt(Some(
                        "Create a subtle musical variation on the focused phrase while keeping the groove tight."
                            .into(),
                    ))
                })),
            button(text("Drum Fill").size(9.5))
                .padding([2, 6])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press_maybe((!self.agent_running).then(|| {
                    Message::SendCollabPrompt(Some(
                        "Add a tasteful drum fill right at the end of the currently focused loop or playhead bar."
                            .into(),
                    ))
                })),
            button(text("Balance Mix").size(9.5))
                .padding([2, 6])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press_maybe((!self.agent_running).then(|| {
                    Message::SendCollabPrompt(Some(
                        "Inspect the live audio telemetry and mix parameters, and tighten the balance so the focused section sounds clearer without clipping."
                            .into(),
                    ))
                })),
            space::horizontal(),
            button(text(if auto_loop { "Auto-Loop" } else { "No Loop" }).size(9.5))
                .padding([2, 6])
                .style(move |t, s| ghost_button_style(auto_loop, Some(ACCENT_GREEN), t, s))
                .on_press(Message::ToggleAutoLoopAiEdit),
        ]
        .spacing(2)
        .align_y(Alignment::Center);

        let agent_hint = self
            .selected_agent
            .map(|a| format!("Ask {} to compose, arrange, or mix...", a.label()))
            .unwrap_or_else(|| "Describe an edit (or Copy Context for external AI)...".into());

        let composer = row![
            text_input(&agent_hint, &self.collab_prompt_input)
                .on_input(Message::CollabPromptChanged)
                .on_submit(Message::SendCollabPrompt(None))
                .size(11.0)
                .padding([6, 8]),
            button(text(if self.agent_running { "…" } else { "Send" }).size(11.0))
                .padding([6, 12])
                .style(|t, s| accent_button_style(ACCENT_CYAN, t, s))
                .on_press_maybe((!self.agent_running).then_some(Message::SendCollabPrompt(None))),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        let composer_card = container(column![quick_row, composer].spacing(6))
            .padding(9)
            .width(Length::Fill)
            .style(|t| card_style(Some(ACCENT_CYAN), t));
        root = root.push(composer_card);

        container(root)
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
}
