//! Mixer console, node/FX inspector, plugin rack, and SF2/SFZ import views.

use iced::widget::column;

use super::*;

impl StudioApp {
    pub(super) fn view_mixer_console<'a>(&'a self, proj: &'a ProjectData) -> Element<'a, Message> {
        let instruments: Vec<&MixerNodeInfo> = proj
            .mixer_nodes
            .iter()
            .filter(|n| n.category == NodeCategory::Instrument)
            .collect();
        let bus_fx: Vec<&MixerNodeInfo> = proj
            .mixer_nodes
            .iter()
            .filter(|n| n.category != NodeCategory::Instrument)
            .collect();

        let plugin_count = self.plugin_catalog.len();
        let header = row![
            text("LIVE MIXER & FX CONSOLE")
                .size(12)
                .color(Color::from_rgb(0.76, 0.84, 0.96)),
            Space::new().width(10),
            text(format!(
                "{} Tracks · {} Bus / FX · {} AU/CLAP/VST3 Plugins",
                instruments.len(),
                bus_fx.len(),
                plugin_count
            ))
            .size(11)
            .color(Color::from_rgb(0.56, 0.64, 0.76)),
            space::horizontal(),
            button(text("+ MaaC FX").size(11))
                .padding([3, 8])
                .style(|t, s| accent_button_style(Color::from_rgb(0.76, 0.48, 0.16), t, s))
                .on_press_maybe((!self.editing).then_some(Message::OpenNativeFxPicker(None))),
            button(text("+ Master FX").size(11))
                .padding([3, 8])
                .style(|t, s| accent_button_style(Color::from_rgb(0.42, 0.30, 0.72), t, s))
                .on_press(Message::OpenPluginPicker {
                    target: SlotTarget::MasterInsert,
                    kind: PluginKind::Effect,
                }),
            button(text("Import SF2 / SFZ...").size(11))
                .padding([3, 8])
                .style(|t, s| accent_button_style(Color::from_rgb(0.18, 0.56, 0.50), t, s))
                .on_press_maybe((!self.editing).then_some(Message::OpenSamplerImportDialog)),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .padding([10, 14]);

        if proj.mixer_nodes.is_empty() {
            return container(
                text("No parameterized instrument or FX nodes found in this score.")
                    .size(13)
                    .color(Color::from_rgb(0.60, 0.66, 0.76)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        }

        let mut body = Column::new().spacing(10).padding([2, 14]);

        let master_slots: Vec<&PluginSlotSummary> = self
            .plugin_slots
            .iter()
            .filter(|s| matches!(s.target, SlotTarget::MasterInsert))
            .collect();
        if !master_slots.is_empty() {
            let mut master_row = Row::new().spacing(6).align_y(Alignment::Center);
            master_row = master_row.push(
                text(format!("MASTER FX ({})", master_slots.len()))
                    .size(10.5)
                    .color(Color::from_rgb(0.76, 0.62, 0.98)),
            );
            for slot in &master_slots {
                let is_sel = self.selected_plugin_slot == Some(slot.slot_id);
                let bypassed = slot.bypassed;
                let label = format!(
                    "[{}] {}{}",
                    slot.descriptor.format.label(),
                    slot.descriptor.name,
                    if bypassed { " (BYP)" } else { "" }
                );
                master_row = master_row.push(
                    button(text(label).size(11))
                        .padding([3, 9])
                        .style(move |t, s| {
                            if is_sel {
                                accent_button_style(Color::from_rgb(0.54, 0.34, 0.86), t, s)
                            } else if bypassed {
                                studio_button_style(t, s)
                            } else {
                                accent_button_style(Color::from_rgb(0.34, 0.24, 0.58), t, s)
                            }
                        })
                        .on_press(Message::SelectPluginSlot(Some(slot.slot_id))),
                );
                if slot.has_native_ui {
                    let ui_open = slot.native_ui_open;
                    master_row = master_row.push(
                        button(text(if ui_open { "UI ●" } else { "UI" }).size(10))
                            .padding([3, 6])
                            .style(move |t, s| {
                                if ui_open {
                                    accent_button_style(Color::from_rgb(0.76, 0.44, 0.16), t, s)
                                } else {
                                    studio_button_style(t, s)
                                }
                            })
                            .on_press(Message::TogglePluginNativeUi(slot.slot_id)),
                    );
                }
            }
            master_row = master_row.push(
                button(
                    text(if self.freezing {
                        "Freezing..."
                    } else {
                        "Freeze Master"
                    })
                    .size(10.5),
                )
                .padding([3, 8])
                .style(|t, s| accent_button_style(Color::from_rgb(0.20, 0.54, 0.72), t, s))
                .on_press_maybe(
                    (!self.freezing && !self.editing)
                        .then_some(Message::FreezePluginTarget(SlotTarget::MasterInsert)),
                ),
            );
            body = body.push(
                container(scrollable(master_row).width(Length::Fill).direction(
                    scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(4).scroller_width(4),
                    ),
                ))
                .padding([5, 10])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.112, 0.108, 0.160))),
                    border: Border {
                        color: Color::from_rgba(0.68, 0.52, 0.96, 0.38),
                        width: 1.0,
                        radius: 5.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }

        let can_delete_track = proj.tracks.len() > 1;
        if !instruments.is_empty() {
            let mut inst_row = Row::new()
                .spacing(10)
                .padding([2, 0])
                .align_y(Alignment::Start);
            for node in &instruments {
                inst_row = inst_row.push(self.view_mixer_strip(node, can_delete_track));
            }
            body = body.push(
                text(format!("INSTRUMENTS ({})", instruments.len()))
                    .size(10.5)
                    .color(Color::from_rgb(0.56, 0.66, 0.78)),
            );
            body = body.push(scrollable(inst_row).width(Length::Fill).direction(
                scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(6).scroller_width(6),
                ),
            ));
        }

        if !bus_fx.is_empty() {
            let mut fx_row = Row::new()
                .spacing(10)
                .padding([2, 0])
                .align_y(Alignment::Start);
            for node in &bus_fx {
                fx_row = fx_row.push(self.view_mixer_strip(node, can_delete_track));
            }
            body = body.push(
                text(format!("BUS / FX / MASTER ({})", bus_fx.len()))
                    .size(10.5)
                    .color(Color::from_rgb(0.90, 0.70, 0.34)),
            );
            body = body.push(scrollable(fx_row).width(Length::Fill).direction(
                scrollable::Direction::Horizontal(
                    scrollable::Scrollbar::new().width(6).scroller_width(6),
                ),
            ));
        }

        // External Master Plugin Rack strip (AU / CLAP master inserts)
        let scroll_body = scrollable(body).width(Length::Fill).height(Length::Fill);

        container(column![header, scroll_body].height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.075, 0.084, 0.105))),
                ..Default::default()
            })
            .into()
    }

    fn view_mixer_strip<'a>(
        &'a self,
        node: &'a MixerNodeInfo,
        can_delete_track: bool,
    ) -> Element<'a, Message> {
        let accent = match node.track_idx {
            Some(idx) => track_color(idx),
            None => match node.category {
                NodeCategory::Effect => Color::from_rgb(0.94, 0.66, 0.24),
                NodeCategory::MixBus => Color::from_rgb(0.32, 0.80, 0.76),
                NodeCategory::Instrument => Color::from_rgb(0.42, 0.72, 0.98),
            },
        };
        let is_selected = self.selected_node_id.as_deref() == Some(node.id.as_str());

        let top_stripe = container(Space::new().height(4))
            .width(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(accent)),
                border: Border {
                    radius: 3.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            });

        let title_btn = button(
            column![
                text(&node.id).size(13).color(Color::WHITE),
                text(&node.processor_label)
                    .size(10.5)
                    .color(Color::from_rgb(0.62, 0.70, 0.80)),
            ]
            .spacing(1),
        )
        .width(Length::Fill)
        .padding([4, 6])
        .style(move |theme, status| {
            if is_selected {
                accent_button_style(Color::from_rgb(0.22, 0.34, 0.54), theme, status)
            } else {
                studio_button_style(theme, status)
            }
        })
        .on_press(Message::SelectMixerNode(Some(node.id.clone())));

        let mut strip = Column::new().spacing(8).push(top_stripe).push(title_btn);

        // Live M/S controls directly on instrument track strips
        if let Some(idx) = node.track_idx {
            let is_muted = self.muted_tracks.contains(&node.id);
            let is_solo = self.solo_tracks.contains(&node.id);
            let m_btn = button(text("Mute").size(10.5))
                .padding([3, 8])
                .width(Length::FillPortion(1))
                .style(move |theme, status| {
                    if is_muted {
                        accent_button_style(Color::from_rgb(0.80, 0.26, 0.30), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleTrackMute(idx));
            let s_btn = button(text("Solo").size(10.5))
                .padding([3, 8])
                .width(Length::FillPortion(1))
                .style(move |theme, status| {
                    if is_solo {
                        accent_button_style(Color::from_rgb(0.84, 0.62, 0.14), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleTrackSolo(idx));
            strip = strip.push(row![m_btn, s_btn].spacing(5));
        }

        // External AU / CLAP instrument & insert FX slots on this strip
        let ext_inst = self
            .plugin_slots
            .iter()
            .find(|s| matches!(&s.target, SlotTarget::TrackInstrument(id) if id == &node.id));
        let ext_inserts: Vec<&PluginSlotSummary> = self
            .plugin_slots
            .iter()
            .filter(|s| matches!(&s.target, SlotTarget::NodeInsert(id) if id == &node.id))
            .collect();

        let mut ext_actions = Row::new().spacing(4);
        if node.category == NodeCategory::Instrument {
            ext_actions = ext_actions.push(
                button(
                    text(if ext_inst.is_some() {
                        "Swap Inst"
                    } else {
                        "+ Inst"
                    })
                    .size(9.5),
                )
                .padding([2, 6])
                .width(Length::FillPortion(1))
                .style(|t, s| accent_button_style(Color::from_rgb(0.32, 0.24, 0.58), t, s))
                .on_press(Message::OpenPluginPicker {
                    target: SlotTarget::TrackInstrument(node.id.clone()),
                    kind: PluginKind::Instrument,
                }),
            );
        }
        ext_actions = ext_actions.push(
            button(text("+ FX").size(9.5))
                .padding([2, 6])
                .width(Length::FillPortion(1))
                .style(|t, s| accent_button_style(Color::from_rgb(0.24, 0.36, 0.54), t, s))
                .on_press(Message::OpenPluginPicker {
                    target: SlotTarget::NodeInsert(node.id.clone()),
                    kind: PluginKind::Effect,
                }),
        );
        strip = strip.push(ext_actions);

        if node.editable_in_entry {
            let busy = self.editing;
            let mut native_row = Row::new().spacing(4).push(
                button(text("+ MaaC FX").size(9.5))
                    .padding([2, 6])
                    .width(Length::FillPortion(2))
                    .style(|t, s| accent_button_style(Color::from_rgb(0.62, 0.40, 0.14), t, s))
                    .on_press_maybe(
                        (!busy).then_some(Message::OpenNativeFxPicker(Some(node.id.clone()))),
                    ),
            );
            if node.category == NodeCategory::Effect {
                native_row = native_row.push(
                    button(text("Del").size(9.5))
                        .padding([2, 6])
                        .width(Length::FillPortion(1))
                        .style(|t, s| accent_button_style(Color::from_rgb(0.58, 0.20, 0.22), t, s))
                        .on_press_maybe(
                            (!busy).then_some(Message::RemoveNativeFx(node.id.clone())),
                        ),
                );
            } else if node.track_idx.is_some() && can_delete_track {
                native_row = native_row.push(
                    button(text("Del").size(9.5))
                        .padding([2, 6])
                        .width(Length::FillPortion(1))
                        .style(|t, s| accent_button_style(Color::from_rgb(0.58, 0.20, 0.22), t, s))
                        .on_press_maybe((!busy).then_some(Message::DeleteTrack(node.id.clone()))),
                );
            }
            strip = strip.push(native_row);
        }

        if let Some(slot) = ext_inst {
            let is_sel = self.selected_plugin_slot == Some(slot.slot_id);
            let bypassed = slot.bypassed;
            let lbl = format!(
                "{} {}{}",
                slot.descriptor.format.label(),
                slot.descriptor.name,
                if bypassed { " [BYP]" } else { "" }
            );
            let mut pill_row = Row::new().spacing(4).push(
                button(text(lbl).size(10))
                    .width(Length::Fill)
                    .padding([3, 6])
                    .style(move |t, s| {
                        if is_sel {
                            accent_button_style(Color::from_rgb(0.56, 0.34, 0.88), t, s)
                        } else if bypassed {
                            studio_button_style(t, s)
                        } else {
                            accent_button_style(Color::from_rgb(0.40, 0.24, 0.68), t, s)
                        }
                    })
                    .on_press(Message::SelectPluginSlot(Some(slot.slot_id))),
            );
            if slot.has_native_ui {
                let ui_open = slot.native_ui_open;
                pill_row = pill_row.push(
                    button(text(if ui_open { "UI●" } else { "UI" }).size(9.5))
                        .padding([3, 6])
                        .style(move |t, s| {
                            if ui_open {
                                accent_button_style(Color::from_rgb(0.76, 0.44, 0.16), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::TogglePluginNativeUi(slot.slot_id)),
                );
            }
            strip = strip.push(pill_row);
        }
        for slot in ext_inserts {
            let is_sel = self.selected_plugin_slot == Some(slot.slot_id);
            let bypassed = slot.bypassed;
            let lbl = format!(
                "FX: {}{}",
                slot.descriptor.name,
                if bypassed { " [BYP]" } else { "" }
            );
            let mut pill_row = Row::new().spacing(4).push(
                button(text(lbl).size(10))
                    .width(Length::Fill)
                    .padding([3, 6])
                    .style(move |t, s| {
                        if is_sel {
                            accent_button_style(Color::from_rgb(0.32, 0.56, 0.84), t, s)
                        } else if bypassed {
                            studio_button_style(t, s)
                        } else {
                            accent_button_style(Color::from_rgb(0.20, 0.38, 0.58), t, s)
                        }
                    })
                    .on_press(Message::SelectPluginSlot(Some(slot.slot_id))),
            );
            if slot.has_native_ui {
                let ui_open = slot.native_ui_open;
                pill_row = pill_row.push(
                    button(text(if ui_open { "UI●" } else { "UI" }).size(9.5))
                        .padding([3, 6])
                        .style(move |t, s| {
                            if ui_open {
                                accent_button_style(Color::from_rgb(0.76, 0.44, 0.16), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::TogglePluginNativeUi(slot.slot_id)),
                );
            }
            strip = strip.push(pill_row);
        }

        // Show top 5 priority controls right on the channel strip
        let shown = 5usize;
        for param in node.params.iter().take(shown) {
            strip = strip.push(self.view_param_slider_row(node, param, true));
        }

        if node.params.len() > shown {
            let extra = node.params.len() - shown;
            strip = strip.push(
                button(text(format!("+{extra} more in Inspector →")).size(10.5))
                    .width(Length::Fill)
                    .padding([4, 6])
                    .style(studio_button_style)
                    .on_press(Message::SelectMixerNode(Some(node.id.clone()))),
            );
        }

        let border_color = if is_selected {
            Color::from_rgb(0.45, 0.74, 0.98)
        } else {
            Color::from_rgba(1.0, 1.0, 1.0, 0.09)
        };
        let border_w = if is_selected { 1.6 } else { 1.0 };

        container(strip)
            .width(Length::Fixed(186.0))
            .height(Length::Shrink)
            .padding(9)
            .style(move |_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.105, 0.118, 0.150))),
                border: Border {
                    color: border_color,
                    width: border_w,
                    radius: 6.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_node_inspector_card<'a>(
        &'a self,
        node: &'a MixerNodeInfo,
        can_delete_track: bool,
    ) -> Element<'a, Message> {
        let accent = match node.track_idx {
            Some(idx) => track_color(idx),
            None => Color::from_rgb(0.94, 0.68, 0.28),
        };
        let mut header = row![
            text("NODE / FX")
                .size(10.5)
                .color(Color::from_rgb(0.58, 0.66, 0.78)),
            Space::new().width(6),
            text(&node.id).size(12).color(accent),
            space::horizontal(),
        ]
        .align_y(Alignment::Center);

        if let Some(idx) = node.track_idx {
            let is_muted = self.muted_tracks.contains(&node.id);
            let is_solo = self.solo_tracks.contains(&node.id);
            header = header
                .push(
                    button(text("M").size(9.5))
                        .padding([2, 5])
                        .style(move |t, s| {
                            if is_muted {
                                accent_button_style(Color::from_rgb(0.80, 0.26, 0.30), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::ToggleTrackMute(idx)),
                )
                .push(Space::new().width(2))
                .push(
                    button(text("S").size(9.5))
                        .padding([2, 5])
                        .style(move |t, s| {
                            if is_solo {
                                accent_button_style(Color::from_rgb(0.84, 0.62, 0.14), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::ToggleTrackSolo(idx)),
                )
                .push(Space::new().width(4));
        }

        header = header.push(
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::SelectMixerNode(None)),
        );

        let mut card = Column::new().spacing(7).push(header).push(
            text(format!(
                "{}  ·  {} params",
                node.processor_label,
                node.params.len()
            ))
            .size(10.5)
            .color(Color::from_rgb(0.60, 0.66, 0.76)),
        );

        for param in &node.params {
            card = card.push(self.view_param_slider_row(node, param, false));
        }

        if node.editable_in_entry {
            let busy = self.editing;
            let mut actions = Row::new().spacing(5).align_y(Alignment::Center).push(
                button(text("+ MaaC FX").size(10))
                    .padding([3, 7])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.62, 0.40, 0.14), t, s))
                    .on_press_maybe(
                        (!busy).then_some(Message::OpenNativeFxPicker(Some(node.id.clone()))),
                    ),
            );
            if node.category == NodeCategory::Effect {
                actions = actions.push(
                    button(text("Remove FX").size(10))
                        .padding([3, 7])
                        .style(|t, s| accent_button_style(Color::from_rgb(0.62, 0.22, 0.24), t, s))
                        .on_press_maybe(
                            (!busy).then_some(Message::RemoveNativeFx(node.id.clone())),
                        ),
                );
            } else if node.track_idx.is_some() && can_delete_track {
                actions = actions.push(
                    button(text("Del Track").size(10))
                        .padding([3, 7])
                        .style(|t, s| accent_button_style(Color::from_rgb(0.62, 0.22, 0.24), t, s))
                        .on_press_maybe((!busy).then_some(Message::DeleteTrack(node.id.clone()))),
                );
            }
            card = card.push(actions);
        } else {
            card = card.push(
                text("Node defined outside entry file (read-only)")
                    .size(10)
                    .color(Color::from_rgb(0.76, 0.62, 0.42)),
            );
        }

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.112, 0.128, 0.164))),
                border: Border {
                    color: Color::from_rgba(0.92, 0.68, 0.26, 0.38),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_native_fx_picker_card<'a>(
        &'a self,
        after_node_id: Option<&'a str>,
    ) -> Element<'a, Message> {
        let busy = self.editing;
        let target_lbl = match after_node_id {
            Some(id) => format!("after `{id}`"),
            None => "Master Chain".into(),
        };
        let header = row![
            text(format!("ADD NATIVE MAAC FX · {target_lbl}"))
                .size(10.5)
                .color(Color::from_rgb(0.96, 0.74, 0.32)),
            space::horizontal(),
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::CloseNativeFxPicker),
        ]
        .align_y(Alignment::Center);

        let mut body = Column::new().spacing(6).push(header).push(
            text("100% bit-identical native MaaC DSP · auto-spliced into graph.")
                .size(10)
                .color(Color::from_rgb(0.58, 0.64, 0.74)),
        );

        for chunk in NATIVE_FX_PRESETS.chunks(2) {
            let mut pair = Row::new().spacing(4);
            for &preset in chunk {
                let target_owned = after_node_id.map(str::to_owned);
                pair = pair.push(
                    button(text(preset.short_label()).size(10.5))
                        .width(Length::FillPortion(1))
                        .padding([4, 6])
                        .style(studio_button_style)
                        .on_press_maybe((!busy).then_some(Message::InsertNativeFx {
                            after_node_id: target_owned,
                            preset,
                        })),
                );
            }
            if chunk.len() == 1 {
                pair = pair.push(Space::new().width(Length::FillPortion(1)));
            }
            body = body.push(pair);
        }

        container(body)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.140, 0.120, 0.095))),
                border: Border {
                    color: Color::from_rgba(0.94, 0.66, 0.24, 0.52),
                    width: 1.0,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_plugin_picker_card<'a>(
        &'a self,
        target: &'a SlotTarget,
        kind: PluginKind,
    ) -> Element<'a, Message> {
        let target_label = match target {
            SlotTarget::TrackInstrument(n) => format!("{n} (Instrument)"),
            SlotTarget::NodeInsert(n) => format!("{n} (Insert FX)"),
            SlotTarget::MasterInsert => "Master (Insert FX)".into(),
        };
        let header = row![
            text(format!(
                "ADD {} · {target_label}",
                kind.label().to_uppercase()
            ))
            .size(10.5)
            .color(Color::from_rgb(0.76, 0.62, 0.98)),
            space::horizontal(),
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::ClosePluginPicker),
        ]
        .align_y(Alignment::Center);

        let search = text_input("Filter AU / CLAP / VST3 plugins...", &self.plugin_search)
            .on_input(Message::PluginSearchChanged)
            .size(11.5)
            .padding([4, 7]);

        let q = self.plugin_search.trim().to_ascii_lowercase();
        let matches: Vec<&PluginDescriptor> = self
            .plugin_catalog
            .iter()
            .filter(|d| {
                d.kind == kind
                    && (q.is_empty()
                        || d.name.to_ascii_lowercase().contains(&q)
                        || d.vendor.to_ascii_lowercase().contains(&q)
                        || d.format.label().to_ascii_lowercase().contains(&q))
            })
            .take(60)
            .collect();

        let mut list = Column::new().spacing(3);
        if matches.is_empty() {
            list = list.push(
                text(if self.plugin_catalog.is_empty() {
                    "Scanning installed AU / CLAP / VST3 plugins..."
                } else {
                    "No matching plugins found"
                })
                .size(11)
                .color(Color::from_rgb(0.56, 0.62, 0.72)),
            );
        } else {
            for desc in matches {
                let lbl = format!(
                    "[{}] {}  ·  {}",
                    desc.format.label(),
                    desc.name,
                    desc.vendor
                );
                list = list.push(
                    button(text(lbl).size(11))
                        .width(Length::Fill)
                        .padding([4, 7])
                        .style(studio_button_style)
                        .on_press(Message::AddPluginSlot {
                            target: target.clone(),
                            descriptor: desc.clone(),
                        }),
                );
            }
        }

        let card = column![
            header,
            search,
            scrollable(list)
                .width(Length::Fill)
                .height(Length::Fixed(210.0)),
        ]
        .spacing(6);

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.118, 0.112, 0.168))),
                border: Border {
                    color: Color::from_rgba(0.70, 0.52, 0.98, 0.45),
                    width: 1.2,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_plugin_slot_inspector_card<'a>(
        &'a self,
        slot: &'a PluginSlotSummary,
    ) -> Element<'a, Message> {
        let target_label = match &slot.target {
            SlotTarget::TrackInstrument(n) => format!("{n} · Inst"),
            SlotTarget::NodeInsert(n) => format!("{n} · Insert FX"),
            SlotTarget::MasterInsert => "Master · FX".into(),
        };
        let bypassed = slot.bypassed;
        let header = row![
            text(format!(
                "[{}] {}",
                slot.descriptor.format.label(),
                slot.descriptor.name
            ))
            .size(11.5)
            .color(Color::from_rgb(0.84, 0.72, 0.99)),
            space::horizontal(),
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::SelectPluginSlot(None)),
        ]
        .align_y(Alignment::Center);

        let ui_open = slot.native_ui_open;
        let mut actions = Row::new().spacing(5).align_y(Alignment::Center).push(
            button(text(if bypassed { "Bypassed" } else { "Active" }).size(10.5))
                .padding([3, 7])
                .style(move |t, s| {
                    if bypassed {
                        studio_button_style(t, s)
                    } else {
                        accent_button_style(Color::from_rgb(0.18, 0.62, 0.42), t, s)
                    }
                })
                .on_press(Message::TogglePluginBypass(slot.slot_id)),
        );
        if slot.has_native_ui {
            actions = actions.push(
                button(text(if ui_open { "Close UI" } else { "Open UI" }).size(10.5))
                    .padding([3, 7])
                    .style(move |t, s| {
                        if ui_open {
                            accent_button_style(Color::from_rgb(0.76, 0.44, 0.16), t, s)
                        } else {
                            accent_button_style(Color::from_rgb(0.46, 0.30, 0.78), t, s)
                        }
                    })
                    .on_press(Message::TogglePluginNativeUi(slot.slot_id)),
            );
        }
        actions = actions
            .push(
                button(
                    text(if self.freezing {
                        "Freezing..."
                    } else {
                        "Freeze"
                    })
                    .size(10.5),
                )
                .padding([3, 7])
                .style(|t, s| accent_button_style(Color::from_rgb(0.20, 0.54, 0.72), t, s))
                .on_press_maybe(
                    (!self.freezing && !self.editing)
                        .then_some(Message::FreezePluginTarget(slot.target.clone())),
                ),
            )
            .push(space::horizontal())
            .push(
                button(text("Remove").size(10.5))
                    .padding([3, 7])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.68, 0.22, 0.26), t, s))
                    .on_press(Message::RemovePluginSlot(slot.slot_id)),
            );

        let mut params_col = Column::new().spacing(5);
        if slot.params.is_empty() {
            params_col = params_col.push(
                text("No exposed writable parameters")
                    .size(10.5)
                    .color(Color::from_rgb(0.56, 0.62, 0.72)),
            );
        } else {
            for p in slot.params.iter().take(32) {
                let current = slot
                    .param_values
                    .iter()
                    .find(|(id, _)| *id == p.id)
                    .map(|(_, v)| *v)
                    .unwrap_or(p.default);
                let pos = p.to_slider_pos(current);
                let val_str = p.format_value(current);
                let p_clone = p.clone();
                let slot_id = slot.slot_id;
                let param_id = p.id;
                params_col = params_col.push(
                    column![
                        row![
                            text(&p.name)
                                .size(10.5)
                                .color(Color::from_rgb(0.84, 0.88, 0.96)),
                            space::horizontal(),
                            text(val_str)
                                .size(10.5)
                                .color(Color::from_rgb(0.58, 0.86, 0.78)),
                        ]
                        .align_y(Alignment::Center),
                        slider(0.0_f32..=1.0_f32, pos, move |new_pos| {
                            Message::PluginParamChanged {
                                slot_id,
                                param_id,
                                value: p_clone.value_at_slider_pos(new_pos),
                            }
                        })
                        .step(0.005_f32)
                        .width(Length::Fill),
                    ]
                    .spacing(2),
                );
            }
        }

        let card = column![
            header,
            text(format!(
                "{target_label} · {} · {} params (live ~64 ms)",
                slot.descriptor.vendor,
                slot.params.len()
            ))
            .size(10)
            .color(Color::from_rgb(0.60, 0.66, 0.78)),
            actions,
            scrollable(params_col.padding(iced::Padding {
                top: 0.0,
                right: 12.0,
                bottom: 0.0,
                left: 0.0,
            }))
            .width(Length::Fill)
            .height(Length::Fixed(220.0)),
        ]
        .spacing(6);

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.115, 0.112, 0.165))),
                border: Border {
                    color: Color::from_rgba(0.66, 0.48, 0.96, 0.45),
                    width: 1.2,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    pub(super) fn view_sf2_picker_card<'a>(
        &'a self,
        proj: &'a ProjectData,
        path: &'a std::path::Path,
        presets: &'a [Sf2PresetInfo],
        target_track: Option<&'a str>,
    ) -> Element<'a, Message> {
        let fname = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "SoundFont.sf2".into());
        let header = row![
            text(format!("IMPORT SF2 · {fname}"))
                .size(10.5)
                .color(Color::from_rgb(0.42, 0.88, 0.78)),
            space::horizontal(),
            button(text("×").size(11))
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::CloseSf2Picker),
        ]
        .align_y(Alignment::Center);

        let mut track_row = Row::new().spacing(4).align_y(Alignment::Center);
        track_row = track_row.push(
            button(text("Import Only").size(10))
                .padding([2, 6])
                .style(move |t, s| {
                    if target_track.is_none() {
                        accent_button_style(Color::from_rgb(0.18, 0.56, 0.50), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SelectSf2TargetTrack(None)),
        );
        for tr in &proj.tracks {
            let active = target_track == Some(tr.name.as_str());
            let name = tr.name.clone();
            track_row = track_row.push(
                button(text(&tr.name).size(10))
                    .padding([2, 6])
                    .style(move |t, s| {
                        if active {
                            accent_button_style(Color::from_rgb(0.18, 0.56, 0.50), t, s)
                        } else {
                            studio_button_style(t, s)
                        }
                    })
                    .on_press(Message::SelectSf2TargetTrack(Some(name))),
            );
        }

        let mut preset_col = Column::new().spacing(3);
        for p in presets.iter().take(128) {
            let lbl = format!("[{:03}:{:03}] {}", p.bank, p.program, p.name);
            preset_col = preset_col.push(
                button(text(lbl).size(11))
                    .width(Length::Fill)
                    .padding([4, 7])
                    .style(studio_button_style)
                    .on_press(Message::ImportSf2Preset {
                        bank: p.bank,
                        program: p.program,
                    }),
            );
        }

        let card = column![
            header,
            text("Assign imported MaaC library to track:")
                .size(10)
                .color(Color::from_rgb(0.60, 0.68, 0.78)),
            scrollable(track_row).direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().width(3).scroller_width(3),
            )),
            scrollable(preset_col)
                .width(Length::Fill)
                .height(Length::Fixed(180.0)),
        ]
        .spacing(6);

        container(card)
            .padding(9)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.105, 0.145, 0.148))),
                border: Border {
                    color: Color::from_rgba(0.32, 0.84, 0.74, 0.45),
                    width: 1.2,
                    radius: 5.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn view_param_slider_row<'a>(
        &'a self,
        node: &'a MixerNodeInfo,
        param: &'a NodeParamInfo,
        compact: bool,
    ) -> Element<'a, Message> {
        let current = self
            .param_drafts
            .get(&(node.id.clone(), param.name.clone()))
            .copied()
            .unwrap_or(param.value);
        let pos = param.to_slider_pos(current);
        let val_text = param.format_value(current);

        let mut top = row![text(&param.name)
            .size(if compact { 10.5 } else { 11.0 })
            .color(if param.is_authored {
                Color::from_rgb(0.90, 0.94, 0.99)
            } else {
                Color::from_rgb(0.68, 0.74, 0.82)
            })]
        .spacing(4)
        .align_y(Alignment::Center);

        if param.is_automated {
            top = top.push(
                container(text("AUTO").size(8.5).color(Color::BLACK))
                    .padding([1, 4])
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgb(0.92, 0.72, 0.24))),
                        border: Border {
                            radius: 3.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
            );
        }

        top = top.push(space::horizontal()).push(
            text(val_text)
                .size(if compact { 10.5 } else { 11.0 })
                .color(Color::from_rgb(0.55, 0.86, 0.78)),
        );

        if !compact && param.is_authored && node.editable_in_entry {
            let nid = node.id.clone();
            let pname = param.name.clone();
            top = top.push(
                button(text("↺").size(10))
                    .padding([1, 5])
                    .style(studio_button_style)
                    .on_press_maybe((!self.editing).then_some(Message::ResetNodeParam {
                        node_id: nid,
                        param_name: pname,
                    })),
            );
        }

        let nid_change = node.id.clone();
        let pname_change = param.name.clone();
        let nid_commit = node.id.clone();
        let pname_commit = param.name.clone();
        let param_clone = param.clone();

        let ctrl: Element<'a, Message> = if node.editable_in_entry {
            slider(0.0_f32..=1.0_f32, pos, move |new_pos| {
                Message::NodeParamDraft {
                    node_id: nid_change.clone(),
                    param_name: pname_change.clone(),
                    value: param_clone.value_at_slider_pos(new_pos),
                }
            })
            .step(0.005_f32)
            .on_release(Message::CommitNodeParam {
                node_id: nid_commit,
                param_name: pname_commit,
            })
            .width(Length::Fill)
            .into()
        } else {
            slider(0.0_f32..=1.0_f32, pos, |_| Message::Tick)
                .width(Length::Fill)
                .into()
        };

        column![top, ctrl].spacing(2).into()
    }
}
