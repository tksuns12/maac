//! AI co-producer collaboration sidebar and A/B auditioning banner.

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

        let mut bar = row![
            text("AI REVIEW")
                .size(11)
                .color(Color::from_rgb(0.32, 0.94, 0.98)),
            text(format!("{} · {summary}", ab.label))
                .size(11)
                .color(Color::from_rgb(0.84, 0.90, 0.96)),
            space::horizontal(),
            button(text("A: Before").size(10.5))
                .padding([3, 8])
                .style(move |t, s| {
                    if is_before {
                        accent_button_style(Color::from_rgb(0.82, 0.52, 0.16), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SwitchAbSide(AbSide::Before)),
            button(text("B: After").size(10.5))
                .padding([3, 8])
                .style(move |t, s| {
                    if is_after {
                        accent_button_style(Color::from_rgb(0.14, 0.62, 0.68), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SwitchAbSide(AbSide::After)),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if has_span {
            bar = bar.push(
                button(text("Loop Changed").size(10.5))
                    .padding([3, 8])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.28, 0.44, 0.74), t, s))
                    .on_press(Message::JumpAndLoopAiEdit),
            );
        }

        bar = bar
            .push(
                button(text("Accept").size(10.5))
                    .padding([3, 8])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.18, 0.62, 0.40), t, s))
                    .on_press(Message::AcceptAiEdit),
            )
            .push(
                button(text("Reject").size(10.5))
                    .padding([3, 8])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.68, 0.24, 0.28), t, s))
                    .on_press(Message::RejectAiEdit),
            );

        container(bar.padding([5, 12]))
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.085, 0.145, 0.175))),
                border: Border {
                    color: Color::from_rgba(0.24, 0.88, 0.96, 0.42),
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
        mut col: Column<'a, Message>,
    ) -> Element<'a, Message> {
        if let Some(err) = &self.edit_error {
            col = col.push(
                container(text(err).size(11).color(Color::from_rgb(0.98, 0.56, 0.56)))
                    .padding(7)
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgba(
                            0.65, 0.12, 0.14, 0.30,
                        ))),
                        border: Border {
                            color: Color::from_rgb(0.85, 0.30, 0.32),
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        ..Default::default()
                    }),
            );
        }

        // 1. Agent Backend & Controls Card
        let mut backend_row = Row::new().spacing(4).align_y(Alignment::Center);
        if self.detected_agents.is_empty() {
            backend_row = backend_row.push(
                text("No local CLI (use Copy Context)")
                    .size(10.5)
                    .color(Color::from_rgb(0.76, 0.64, 0.44)),
            );
        } else {
            for agent in &self.detected_agents {
                let kind = agent.kind;
                let active = self.selected_agent == Some(kind);
                backend_row = backend_row.push(
                    button(text(kind.label()).size(10.5))
                        .padding([2, 7])
                        .style(move |t, s| {
                            if active {
                                accent_button_style(Color::from_rgb(0.16, 0.58, 0.66), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::SelectAgentBackend(kind)),
                );
            }
        }
        let auto_loop = self.auto_loop_ai_edit;
        let backend_actions = row![
            button(
                text(if auto_loop {
                    "Auto-Loop: ON"
                } else {
                    "Auto-Loop: OFF"
                })
                .size(10),
            )
            .padding([2, 7])
            .style(move |t, s| {
                if auto_loop {
                    accent_button_style(Color::from_rgb(0.24, 0.52, 0.46), t, s)
                } else {
                    studio_button_style(t, s)
                }
            })
            .on_press(Message::ToggleAutoLoopAiEdit),
            space::horizontal(),
            button(text("Copy Context").size(10))
                .padding([2, 7])
                .style(studio_button_style)
                .on_press(Message::CopyCollabContext),
        ]
        .spacing(5)
        .align_y(Alignment::Center);

        let backend_card = container(
            column![
                row![
                    text("AI CO-PRODUCER")
                        .size(11)
                        .color(Color::from_rgb(0.36, 0.90, 0.96)),
                    space::horizontal(),
                    text(if self.agent_running {
                        "Running..."
                    } else {
                        "Ready"
                    })
                    .size(10)
                    .color(if self.agent_running {
                        Color::from_rgb(0.98, 0.78, 0.30)
                    } else {
                        Color::from_rgb(0.46, 0.84, 0.64)
                    }),
                ],
                backend_row,
                backend_actions,
            ]
            .spacing(6),
        )
        .padding(8)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.100, 0.125, 0.155))),
            border: Border {
                color: Color::from_rgba(0.26, 0.84, 0.92, 0.35),
                width: 1.0,
                radius: 5.0.into(),
            },
            ..Default::default()
        });
        col = col.push(backend_card);

        // 2. Shared Focus & Audio Telemetry Card
        let playhead_bar = proj.format_bar_position(self.playhead_frame);
        let loop_text = match self.loop_range {
            Some(lr) => format!(
                "Loop {}–{}",
                proj.format_bar_position(lr.start),
                proj.format_bar_position(lr.end)
            ),
            None => "No loop".into(),
        };
        let sel_text = if !self.selected_notes.is_empty() {
            format!("{} selected notes", self.selected_notes.len())
        } else if let Some(node) = &self.selected_node_id {
            format!("Node: {node}")
        } else {
            "Whole mix".into()
        };
        let audio_text = match &self.audio_snapshot {
            Some(snap) => snap.compact_label(),
            None if self.audio_snapshot_busy => "Measuring focused audio...".into(),
            None => "Click Measure to share RMS & spectrum".into(),
        };
        let focus_card = container(
            column![
                row![
                    text("SHARED FOCUS & AUDIO")
                        .size(10.5)
                        .color(Color::from_rgb(0.68, 0.78, 0.90)),
                    space::horizontal(),
                    button(
                        text(if self.audio_snapshot_busy {
                            "Measuring..."
                        } else {
                            "Measure"
                        })
                        .size(10),
                    )
                    .padding([2, 6])
                    .style(studio_button_style)
                    .on_press_maybe(
                        (!self.audio_snapshot_busy).then_some(Message::RefreshAudioSnapshot)
                    ),
                ]
                .align_y(Alignment::Center),
                text(format!("{playhead_bar} · {loop_text} · {sel_text}"))
                    .size(10.5)
                    .color(Color::from_rgb(0.84, 0.90, 0.96)),
                text(audio_text)
                    .size(10)
                    .color(Color::from_rgb(0.54, 0.86, 0.76)),
            ]
            .spacing(4),
        )
        .padding(8)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.098, 0.110, 0.138))),
            border: Border {
                color: Color::from_rgba(1.0, 1.0, 1.0, 0.10),
                width: 1.0,
                radius: 5.0.into(),
            },
            ..Default::default()
        });
        col = col.push(focus_card);

        // 3. Timeline Review Pins Card
        let open_count = self.collab_pins.iter().filter(|p| !p.resolved).count();
        let pin_input = row![
            text_input(
                &format!("Pin note @ {playhead_bar}..."),
                &self.collab_pin_draft
            )
            .on_input(Message::CollabPinDraftChanged)
            .on_submit(Message::AddReviewPin)
            .size(11)
            .padding([4, 6]),
            button(text("+ Pin").size(10.5))
                .padding([4, 8])
                .style(|t, s| accent_button_style(Color::from_rgb(0.84, 0.52, 0.16), t, s))
                .on_press(Message::AddReviewPin),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let mut pin_list = Column::new().spacing(4);
        if self.collab_pins.is_empty() {
            pin_list = pin_list.push(
                text("No review pins yet. Drop a pin on any bar to guide the agent.")
                    .size(10.5)
                    .color(Color::from_rgb(0.54, 0.60, 0.70)),
            );
        } else {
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
                                button(text(hdr).size(10))
                                    .padding([1, 5])
                                    .style(move |t, s| {
                                        if resolved {
                                            accent_button_style(
                                                Color::from_rgb(0.20, 0.54, 0.40),
                                                t,
                                                s,
                                            )
                                        } else {
                                            accent_button_style(
                                                Color::from_rgb(0.82, 0.50, 0.16),
                                                t,
                                                s,
                                            )
                                        }
                                    })
                                    .on_press(Message::JumpToReviewPin(id)),
                                space::horizontal(),
                                button(text(if resolved { "✓" } else { "○" }).size(10))
                                    .padding([1, 5])
                                    .style(studio_button_style)
                                    .on_press(Message::TogglePinResolved(id)),
                                button(text("×").size(10))
                                    .padding([1, 5])
                                    .style(studio_button_style)
                                    .on_press(Message::DeleteReviewPin(id)),
                            ]
                            .spacing(3)
                            .align_y(Alignment::Center),
                            text(&pin.text).size(10.5).color(if resolved {
                                Color::from_rgb(0.54, 0.64, 0.60)
                            } else {
                                Color::from_rgb(0.88, 0.90, 0.95)
                            }),
                        ]
                        .spacing(3),
                    )
                    .padding(5)
                    .width(Length::Fill)
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgb(0.120, 0.132, 0.164))),
                        border: Border {
                            color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        ..Default::default()
                    }),
                );
            }
        }

        let mut pin_header = row![
            text(format!("REVIEW PINS ({open_count} open)"))
                .size(10.5)
                .color(Color::from_rgb(0.96, 0.72, 0.34)),
            space::horizontal(),
        ]
        .align_y(Alignment::Center);
        if open_count > 0 {
            pin_header = pin_header.push(
                button(text("Fix Open Pins").size(10))
                    .padding([2, 6])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.16, 0.56, 0.64), t, s))
                    .on_press_maybe((!self.agent_running).then(|| {
                        Message::SendCollabPrompt(Some(
                            "Please address all Open Timeline Review Pins in the score and mark each resolved pin with [RESOLVED #<id>]."
                                .into(),
                        ))
                    })),
            );
        }

        let pins_card = container(
            column![
                pin_header,
                pin_input,
                scrollable(pin_list.padding(iced::Padding {
                    top: 0.0,
                    right: 10.0,
                    bottom: 0.0,
                    left: 0.0,
                }))
                .width(Length::Fill)
                .height(Length::Fixed(118.0)),
            ]
            .spacing(6),
        )
        .padding(8)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.098, 0.110, 0.138))),
            border: Border {
                color: Color::from_rgba(0.96, 0.66, 0.24, 0.24),
                width: 1.0,
                radius: 5.0.into(),
            },
            ..Default::default()
        });
        col = col.push(pins_card);

        // 4. Live Agent Chat Thread & Prompt Composer
        let mut chat_col = Column::new().spacing(6);
        if self.collab_chat.is_empty() {
            chat_col = chat_col.push(
                text("Ask your AI co-producer to refine chords, add drum fills, balance the mix, or fix open pins. Your playhead, loop, selection, and audio telemetry are shared automatically.")
                    .size(10.5)
                    .color(Color::from_rgb(0.56, 0.64, 0.74)),
            );
        } else {
            for msg in &self.collab_chat {
                let (who, accent, bg) = match msg.role {
                    ChatRole::User => (
                        "You",
                        Color::from_rgb(0.56, 0.78, 0.98),
                        Color::from_rgb(0.125, 0.150, 0.205),
                    ),
                    ChatRole::Agent => (
                        "Agent",
                        Color::from_rgb(0.36, 0.90, 0.86),
                        Color::from_rgb(0.100, 0.145, 0.160),
                    ),
                    ChatRole::System => (
                        "System",
                        Color::from_rgb(0.96, 0.66, 0.42),
                        Color::from_rgb(0.165, 0.125, 0.120),
                    ),
                };
                let mut bubble = Column::new().spacing(3).push(
                    row![
                        text(who).size(10).color(accent),
                        space::horizontal(),
                        text(msg.detail.as_deref().unwrap_or(""))
                            .size(9.5)
                            .color(Color::from_rgb(0.56, 0.64, 0.74)),
                    ]
                    .align_y(Alignment::Center),
                );
                bubble = bubble.push(
                    text(&msg.text)
                        .size(10.5)
                        .color(Color::from_rgb(0.88, 0.92, 0.96)),
                );
                chat_col = chat_col.push(container(bubble).padding(7).width(Length::Fill).style(
                    move |_| container::Style {
                        background: Some(Background::Color(bg)),
                        border: Border {
                            color: Color::from_rgba(accent.r, accent.g, accent.b, 0.22),
                            width: 1.0,
                            radius: 5.0.into(),
                        },
                        ..Default::default()
                    },
                ));
            }
        }

        let quick_row = row![
            button(text("Balance Mix").size(9.5))
                .padding([2, 6])
                .style(studio_button_style)
                .on_press_maybe((!self.agent_running).then(|| {
                    Message::SendCollabPrompt(Some(
                        "Inspect the focused audio telemetry and mix parameters, and tighten the balance so the focused section sounds clearer without clipping."
                            .into(),
                    ))
                })),
            button(text("Drum Fill").size(9.5))
                .padding([2, 6])
                .style(studio_button_style)
                .on_press_maybe((!self.agent_running).then(|| {
                    Message::SendCollabPrompt(Some(
                        "Add a tasteful drum fill right at the end of the currently focused loop or playhead bar."
                            .into(),
                    ))
                })),
            button(text("Brighten").size(9.5))
                .padding([2, 6])
                .style(studio_button_style)
                .on_press_maybe((!self.agent_running).then(|| {
                    Message::SendCollabPrompt(Some(
                        "Make the focused track or section slightly brighter and more expressive while preserving the groove."
                            .into(),
                    ))
                })),
        ]
        .spacing(4);

        let composer = row![
            text_input("Ask AI about this section...", &self.collab_prompt_input)
                .on_input(Message::CollabPromptChanged)
                .on_submit(Message::SendCollabPrompt(None))
                .size(11)
                .padding([5, 7]),
            button(text(if self.agent_running { "..." } else { "Send" }).size(11))
                .padding([5, 10])
                .style(|t, s| accent_button_style(Color::from_rgb(0.16, 0.58, 0.66), t, s))
                .on_press_maybe((!self.agent_running).then_some(Message::SendCollabPrompt(None))),
        ]
        .spacing(5)
        .align_y(Alignment::Center);

        let chat_card = container(
            column![
                text("COLLABORATION CHAT")
                    .size(10.5)
                    .color(Color::from_rgb(0.68, 0.78, 0.90)),
                scrollable(chat_col.padding(iced::Padding {
                    top: 0.0,
                    right: 10.0,
                    bottom: 0.0,
                    left: 0.0,
                }))
                .width(Length::Fill)
                .height(Length::Fixed(240.0)),
                quick_row,
                composer,
            ]
            .spacing(6),
        )
        .padding(8)
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.098, 0.110, 0.138))),
            border: Border {
                color: Color::from_rgba(0.24, 0.84, 0.92, 0.24),
                width: 1.0,
                radius: 5.0.into(),
            },
            ..Default::default()
        });
        col = col.push(chat_card);

        scrollable(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}
