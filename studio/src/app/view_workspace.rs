//! Top-level view, transport bar, empty state, and workspace layout.

use iced::widget::column;

use super::*;

impl StudioApp {
    pub fn view(&self) -> Element<'_, Message> {
        let top_bar = self.view_transport_bar();
        let body: Element<'_, Message> = match &self.project {
            Some(proj) => self.view_workspace(proj),
            None => self.view_empty_state(),
        };

        let mut root = Column::new()
            .width(Length::Fill)
            .height(Length::Fill)
            .push(top_bar);

        if let Some(hovered) = &self.drag_hover_path {
            let supported = classify_dropped_file(hovered) != DroppedFileKind::Unsupported;
            let bg = if supported {
                Color::from_rgb(0.11, 0.24, 0.34)
            } else {
                Color::from_rgb(0.32, 0.16, 0.16)
            };
            let border_c = if supported {
                Color::from_rgb(0.36, 0.78, 0.96)
            } else {
                Color::from_rgb(0.92, 0.44, 0.44)
            };
            root = root.push(
                container(
                    row![text(drop_action_label(hovered))
                        .size(12.5)
                        .color(Color::from_rgb(0.94, 0.98, 1.0)),]
                    .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([6, 12])
                .style(move |_| container::Style {
                    background: Some(Background::Color(bg)),
                    border: Border {
                        color: border_c,
                        width: 1.0,
                        radius: 0.0.into(),
                    },
                    ..Default::default()
                }),
            );
        }

        if self.show_recent_picker && self.project.is_some() && !self.recent_projects.is_empty() {
            root = root.push(self.view_recent_strip());
        }

        if self.show_audio_devices {
            root = root.push(self.view_audio_device_strip());
        }

        if let Some(banner) = self.view_update_banner() {
            root = root.push(banner);
        }

        root = root.push(body);

        container(root)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(BG_CANVAS)),
                ..Default::default()
            })
            .into()
    }

    fn view_recent_strip(&self) -> Element<'_, Message> {
        let current_path = self.project.as_ref().map(|p| p.entry_path.as_path());
        let mut strip = Row::new().spacing(6).align_y(Alignment::Center).push(
            text("RECENT")
                .size(10.5)
                .color(Color::from_rgb(0.62, 0.72, 0.86)),
        );
        for entry in self.recent_projects.iter().take(6) {
            let is_current = current_path == Some(entry.path.as_path());
            let label = if entry.path.is_file() {
                entry.title.clone()
            } else {
                format!("{} (missing)", entry.title)
            };
            let btn = button(text(label).size(11.5))
                .padding([3, 8])
                .style(move |t, s| {
                    if is_current {
                        accent_button_style(Color::from_rgb(0.22, 0.44, 0.72), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::OpenRecentProject(entry.path.clone()));
            strip = strip.push(btn);
        }
        strip = strip
            .push(space::horizontal())
            .push(
                button(text("Clear").size(10.5))
                    .padding([3, 7])
                    .style(studio_button_style)
                    .on_press(Message::ClearRecentProjects),
            )
            .push(
                button(text("×").size(11.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press(Message::ToggleRecentPicker),
            );

        container(strip)
            .width(Length::Fill)
            .padding([5, 10])
            .style(sub_bar_style)
            .into()
    }

    fn view_update_banner(&self) -> Option<Element<'_, Message>> {
        if self.update_banner_dismissed {
            return None;
        }
        let installing = matches!(self.update_status, UpdateStatus::Installing(_));
        let err_msg = match &self.update_status {
            UpdateStatus::Error(e) => Some(e.as_str()),
            _ => None,
        };
        let installing_msg = match &self.update_status {
            UpdateStatus::Installing(m) => Some(m.as_str()),
            _ => None,
        };

        if self.available_update.is_none() && err_msg.is_none() && installing_msg.is_none() {
            return None;
        }

        let (accent, bg) = if err_msg.is_some() {
            (ACCENT_AMBER, Color::from_rgb(0.18, 0.13, 0.08))
        } else {
            (ACCENT_GREEN, Color::from_rgb(0.08, 0.16, 0.14))
        };

        let mut bar = Row::new().spacing(8).align_y(Alignment::Center);

        if let Some(msg) = installing_msg {
            bar = bar
                .push(text("↑ UPDATING").size(10.5).color(ACCENT_CYAN))
                .push(text(msg).size(11.5).color(TEXT_PRIMARY))
                .push(space::horizontal());
        } else if let Some(err) = err_msg {
            bar = bar
                .push(text("UPDATE").size(10.5).color(ACCENT_AMBER))
                .push(text(err).size(11.5).color(TEXT_PRIMARY))
                .push(space::horizontal());
            if self.is_dirty() {
                bar = bar.push(
                    button(text("Save").size(11.0))
                        .padding([3, 10])
                        .style(|t, s| accent_button_style(ACCENT_BLUE, t, s))
                        .on_press(Message::SaveToDisk),
                );
            }
            if let Some(info) = &self.available_update {
                if info.archive_url.is_some() {
                    bar = bar.push(
                        button(text("Retry").size(11.0))
                            .padding([3, 10])
                            .style(|t, s| accent_button_style(ACCENT_GREEN, t, s))
                            .on_press(Message::InstallAvailableUpdate),
                    );
                }
                bar = bar.push(
                    button(text("Open Releases").size(11.0))
                        .padding([3, 10])
                        .style(studio_button_style)
                        .on_press(Message::OpenUpdateReleasePage(info.release_url.clone())),
                );
            } else {
                bar = bar.push(
                    button(text("Open Releases").size(11.0))
                        .padding([3, 10])
                        .style(studio_button_style)
                        .on_press(Message::OpenUpdateReleasePage(format!(
                            "{RELEASES_PAGE_PREFIX}latest"
                        ))),
                );
            }
            bar = bar.push(
                button(text("×").size(11.5))
                    .padding([2, 7])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press(Message::DismissUpdateBanner),
            );
        } else if let Some(info) = &self.available_update {
            let size_tag = info
                .archive_size_bytes
                .map(|b| format!(" · {:.1} MB", b as f64 / (1024.0 * 1024.0)))
                .unwrap_or_default();
            bar = bar
                .push(
                    text(format!("↑ UPDATE {}", info.tag))
                        .size(10.5)
                        .color(ACCENT_GREEN),
                )
                .push(
                    text(format!(
                        "Current v{CURRENT_VERSION}{size_tag} — {}",
                        info.release_summary
                    ))
                    .size(11.0)
                    .color(TEXT_SECONDARY),
                )
                .push(space::horizontal());
            if info.archive_url.is_some() && info.sha256_url.is_some() {
                bar = bar.push(
                    button(text(format!("Install v{} & Restart", info.version)).size(11.0))
                        .padding([4, 11])
                        .style(|t, s| accent_button_style(ACCENT_GREEN, t, s))
                        .on_press_maybe((!installing).then_some(Message::InstallAvailableUpdate)),
                );
            } else {
                bar = bar.push(
                    button(text("Download Release").size(11.0))
                        .padding([4, 11])
                        .style(|t, s| accent_button_style(ACCENT_CYAN, t, s))
                        .on_press(Message::OpenUpdateReleasePage(info.release_url.clone())),
                );
            }
            bar = bar
                .push(
                    button(text("Notes").size(11.0))
                        .padding([3, 9])
                        .style(studio_button_style)
                        .on_press(Message::OpenUpdateReleasePage(info.release_url.clone())),
                )
                .push(
                    button(text("×").size(11.5))
                        .padding([2, 7])
                        .style(|t, s| ghost_button_style(false, None, t, s))
                        .on_press(Message::DismissUpdateBanner),
                );
        }

        Some(
            container(bar)
                .width(Length::Fill)
                .padding([6, 12])
                .style(move |_| container::Style {
                    background: Some(Background::Color(bg)),
                    border: Border {
                        color: accent,
                        width: 1.0,
                        radius: 0.0.into(),
                    },
                    ..Default::default()
                })
                .into(),
        )
    }

    fn view_version_update_button(&self) -> Element<'_, Message> {
        let (label, color, accent) = match &self.update_status {
            UpdateStatus::Checking => (
                format!("v{CURRENT_VERSION} · Checking…"),
                TEXT_SECONDARY,
                None,
            ),
            UpdateStatus::UpToDate => (
                format!("v{CURRENT_VERSION} · Up to date"),
                ACCENT_GREEN,
                None,
            ),
            UpdateStatus::Installing(_) => ("Updating…".to_owned(), ACCENT_CYAN, Some(ACCENT_CYAN)),
            _ if self.available_update.is_some() => {
                let ver = &self.available_update.as_ref().unwrap().version;
                (format!("↑ v{ver}"), ACCENT_GREEN, Some(ACCENT_GREEN))
            }
            _ => (format!("v{CURRENT_VERSION}"), TEXT_MUTED, None),
        };
        button(text(label).size(10.5).color(color))
            .padding([2, 7])
            .style(move |t, s| ghost_button_style(accent.is_some(), accent, t, s))
            .on_press(Message::CheckForUpdates { manual: true })
            .into()
    }

    fn view_audio_device_strip(&self) -> Element<'_, Message> {
        let mut out_row = Row::new().spacing(5).align_y(Alignment::Center).push(
            text("OUTPUT")
                .size(10)
                .width(Length::Fixed(48.0))
                .color(Color::from_rgb(0.56, 0.76, 0.94)),
        );
        let default_out_active = self.selected_output_device.is_none();
        out_row = out_row.push(
            button(text("Default").size(11))
                .padding([2, 7])
                .style(move |t, s| {
                    if default_out_active {
                        accent_button_style(Color::from_rgb(0.20, 0.52, 0.76), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SelectOutputDevice(None)),
        );
        for dev in self.output_devices.iter().take(6) {
            let active = self.selected_output_device.as_deref() == Some(dev.as_str())
                || (self.selected_output_device.is_none()
                    && self.audio.current_device_name() == dev.as_str());
            let name = dev.clone();
            out_row = out_row.push(
                button(text(dev.as_str()).size(11))
                    .padding([2, 7])
                    .style(move |t, s| {
                        if active {
                            accent_button_style(Color::from_rgb(0.18, 0.56, 0.44), t, s)
                        } else {
                            studio_button_style(t, s)
                        }
                    })
                    .on_press(Message::SelectOutputDevice(Some(name))),
            );
        }
        out_row = out_row
            .push(space::horizontal())
            .push(
                button(text("Refresh").size(10.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press(Message::RefreshAudioDevices),
            )
            .push(
                button(text("×").size(11.5))
                    .padding([2, 7])
                    .style(studio_button_style)
                    .on_press(Message::ToggleAudioDevicePanel),
            );

        let mut in_row = Row::new().spacing(5).align_y(Alignment::Center).push(
            text("INPUT")
                .size(10)
                .width(Length::Fixed(48.0))
                .color(Color::from_rgb(0.92, 0.62, 0.46)),
        );
        let default_in_active = self.selected_input_device.is_none();
        in_row = in_row.push(
            button(text("Default").size(11))
                .padding([2, 7])
                .style(move |t, s| {
                    if default_in_active {
                        accent_button_style(Color::from_rgb(0.58, 0.34, 0.24), t, s)
                    } else {
                        studio_button_style(t, s)
                    }
                })
                .on_press(Message::SelectInputDevice(None)),
        );
        for dev in self.input_devices.iter().take(6) {
            let active = self.selected_input_device.as_deref() == Some(dev.as_str());
            let name = dev.clone();
            in_row = in_row.push(
                button(text(dev.as_str()).size(11))
                    .padding([2, 7])
                    .style(move |t, s| {
                        if active {
                            accent_button_style(Color::from_rgb(0.74, 0.30, 0.26), t, s)
                        } else {
                            studio_button_style(t, s)
                        }
                    })
                    .on_press(Message::SelectInputDevice(Some(name))),
            );
        }

        container(column![out_row, in_row].spacing(4))
            .width(Length::Fill)
            .padding([6, 12])
            .style(sub_bar_style)
            .into()
    }

    fn view_transport_bar(&self) -> Element<'_, Message> {
        let open_btn = button(text("Open").size(12))
            .padding([4, 7])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press(Message::OpenDialog);
        let recent_open = self.show_recent_picker;
        let open_control: Element<'_, Message> =
            if self.project.is_some() && !self.recent_projects.is_empty() {
                row![
                    open_btn,
                    button(text("▾").size(10))
                        .padding([4, 3])
                        .style(move |t, s| ghost_button_style(recent_open, Some(ACCENT_BLUE), t, s))
                        .on_press(Message::ToggleRecentPicker),
                ]
                .spacing(0)
                .align_y(Alignment::Center)
                .into()
            } else {
                open_btn.into()
            };
        let new_btn = button(text("New").size(12))
            .padding([4, 8])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press(Message::NewProjectDialog);
        let file_tray = container(
            row![open_control, new_btn]
                .spacing(1)
                .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        let playing = self.audio.is_playing();
        let stop_btn = button(text("|◀").size(11))
            .padding([4, 8])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press_maybe(self.project.is_some().then_some(Message::StopToStart));
        let play_btn = button(text(if playing { "❚❚" } else { "▶" }).size(12))
            .padding([4, 13])
            .style(move |theme, status| {
                if playing {
                    accent_button_style(ACCENT_GREEN, theme, status)
                } else {
                    accent_button_style(ACCENT_BLUE, theme, status)
                }
            })
            .on_press_maybe(self.project.is_some().then_some(Message::TogglePlay));

        let loop_on = self.loop_range.is_some();
        let loop_btn = button(text("⟳ Loop").size(11.5))
            .padding([4, 8])
            .style(move |theme, status| {
                ghost_button_style(loop_on, Some(ACCENT_AMBER), theme, status)
            })
            .on_press_maybe(self.project.is_some().then_some(Message::ToggleLoop));

        let click_on = self.audio.metronome_enabled();
        let click_btn = button(text("♩ Click").size(11.5))
            .padding([4, 8])
            .style(move |theme, status| {
                ghost_button_style(click_on, Some(ACCENT_CYAN), theme, status)
            })
            .on_press_maybe(self.project.is_some().then_some(Message::ToggleMetronome));

        let transport_tray = container(
            row![stop_btn, play_btn, loop_btn, click_btn]
                .spacing(2)
                .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        let bpm_control: Element<'_, Message> = if let Some(draft) = &self.bpm_edit_draft {
            row![
                text_input("BPM", draft)
                    .on_input(Message::BpmInputChanged)
                    .on_submit(Message::CommitBpmInput)
                    .size(11.5)
                    .padding([2, 5])
                    .width(Length::Fixed(48.0)),
                button(text("✓").size(11))
                    .padding([2, 5])
                    .style(|t, s| accent_button_style(ACCENT_GREEN, t, s))
                    .on_press(Message::CommitBpmInput),
                button(text("×").size(11))
                    .padding([2, 5])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press(Message::CancelBpmEditor),
            ]
            .spacing(2)
            .align_y(Alignment::Center)
            .into()
        } else {
            let bpm_label = match &self.project {
                Some(p) => {
                    if (p.tempo_bpm.fract()).abs() < 0.05 {
                        format!("{:.0} BPM", p.tempo_bpm.round())
                    } else {
                        format!("{:.1} BPM", p.tempo_bpm)
                    }
                }
                None => "--- BPM".into(),
            };
            let can_edit_bpm = self.project.is_some() && !self.editing;
            row![
                button(text("−").size(11))
                    .padding([2, 5])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press_maybe(can_edit_bpm.then_some(Message::StepBpm(-5.0))),
                button(text(bpm_label).size(11.5).color(TEXT_PRIMARY))
                    .padding([2, 5])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press_maybe(can_edit_bpm.then_some(Message::OpenBpmEditor)),
                button(text("+").size(11))
                    .padding([2, 5])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press_maybe(can_edit_bpm.then_some(Message::StepBpm(5.0))),
            ]
            .spacing(1)
            .align_y(Alignment::Center)
            .into()
        };

        let (bar_readout, clock_readout) = match &self.project {
            Some(proj) => {
                let bar_str = proj.format_bar_position(self.playhead_frame);
                let clk = format!(
                    "{} / {}",
                    format_time(self.playhead_frame, proj.sample_rate_hz),
                    format_time(proj.total_frames, proj.sample_rate_hz)
                );
                (bar_str, clk)
            }
            None => (String::new(), "--:--.- / --:--.-".into()),
        };

        let (badge_text, badge_color): (String, Color) = if let Some(ci) = self.count_in {
            (
                format!("COUNT {}/{}", ci.beats_fired, ci.beats_total),
                ACCENT_AMBER,
            )
        } else if self.compile_error.is_some() || self.playback_error.is_some() {
            ("ERROR".into(), ACCENT_RED)
        } else if self.compiling || self.editing {
            ("SYNC".into(), ACCENT_VIOLET)
        } else if self.approximate {
            ("APPROX".into(), ACCENT_AMBER)
        } else if self.stale {
            ("RENDER".into(), ACCENT_CYAN)
        } else if self.project.is_some() {
            ("EXACT".into(), ACCENT_GREEN)
        } else {
            ("IDLE".into(), TEXT_MUTED)
        };

        let status_pill = row![
            text("●").size(9).color(badge_color),
            text(badge_text).size(10.5).color(badge_color),
        ]
        .spacing(4)
        .align_y(Alignment::Center);

        let divider = || {
            container(Space::new().width(1).height(14)).style(|_| container::Style {
                background: Some(Background::Color(BORDER_HAIRLINE)),
                ..Default::default()
            })
        };

        let mut lcd_row = Row::new()
            .spacing(8)
            .align_y(Alignment::Center)
            .push(bpm_control)
            .push(divider());
        if !bar_readout.is_empty() {
            lcd_row = lcd_row.push(text(bar_readout).size(12.5).color(Color::WHITE));
        }
        lcd_row = lcd_row
            .push(text(clock_readout).size(11.5).color(TEXT_SECONDARY))
            .push(divider())
            .push(status_pill);

        let lcd_display = container(lcd_row).padding([4, 10]).style(lcd_display_style);

        let dirty = self.is_dirty();
        let can_undo = !self.undo_stack.is_empty() && !self.editing;
        let can_redo = !self.redo_stack.is_empty() && !self.editing;
        let undo_btn = button(text("↶").size(13))
            .padding([3, 7])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press_maybe(can_undo.then_some(Message::Undo));
        let redo_btn = button(text("↷").size(13))
            .padding([3, 7])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press_maybe(can_redo.then_some(Message::Redo));
        let save_btn = button(text(if dirty { "Save ●" } else { "Save" }).size(11.5))
            .padding([4, 8])
            .style(move |theme, status| {
                if dirty {
                    accent_button_style(ACCENT_AMBER, theme, status)
                } else {
                    ghost_button_style(false, None, theme, status)
                }
            })
            .on_press_maybe(dirty.then_some(Message::SaveToDisk));
        let edit_tray = container(
            row![undo_btn, redo_btn, save_btn]
                .spacing(1)
                .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        let meter_widget = container(stereo_meter_view(self.peaks.0, self.peaks.1))
            .padding([1, 2])
            .style(segment_tray_style);

        let vol_slider = slider(0.0..=1.2_f32, self.audio.gain(), Message::GainChanged)
            .step(0.01_f32)
            .width(Length::Fixed(60.0));

        let watch_on = self.auto_watch;
        let watch_btn = button(text(if watch_on { "● Watch" } else { "○ Watch" }).size(11))
            .padding([4, 7])
            .style(move |t, s| ghost_button_style(watch_on, Some(ACCENT_GREEN), t, s))
            .on_press(Message::ToggleWatch(!watch_on));

        let export_btn = button(text(if self.exporting { "Export..." } else { "WAV" }).size(11))
            .padding([4, 7])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press_maybe(
                (self.project.is_some() && !self.exporting)
                    .then_some(Message::ExportWav { loop_only: false }),
            );

        let export_midi_btn = button(text("MIDI").size(11))
            .padding([4, 7])
            .style(|t, s| ghost_button_style(false, None, t, s))
            .on_press_maybe(
                (self.project.is_some() && !self.exporting).then_some(Message::ExportMidi),
            );

        let show_sidebar = self.show_sidebar;
        let sidebar_btn = button(text("✦ AI").size(11))
            .padding([4, 8])
            .style(move |theme, status| {
                ghost_button_style(show_sidebar, Some(ACCENT_CYAN), theme, status)
            })
            .on_press(Message::ToggleSidebar);

        let right_tray = container(
            row![watch_btn, export_btn, export_midi_btn, sidebar_btn]
                .spacing(1)
                .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        let bar = row![
            file_tray,
            transport_tray,
            space::horizontal(),
            lcd_display,
            space::horizontal(),
            edit_tray,
            meter_widget,
            vol_slider,
            right_tray,
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .padding([6, 12]);

        container(bar)
            .width(Length::Fill)
            .style(chrome_bar_style)
            .into()
    }

    fn view_empty_state(&self) -> Element<'_, Message> {
        let mut agent_pills = Row::new().spacing(2).align_y(Alignment::Center);
        if self.detected_agents.is_empty() {
            agent_pills = agent_pills.push(
                text("No local CLI · copies prompt to clipboard")
                    .size(10.0)
                    .color(ACCENT_AMBER),
            );
        } else {
            for agent in &self.detected_agents {
                let kind = agent.kind;
                let active = self.selected_agent == Some(kind);
                agent_pills = agent_pills.push(
                    button(text(kind.label()).size(10.5))
                        .padding([2, 8])
                        .style(move |t, s| tab_button_style(active, ACCENT_CYAN, t, s))
                        .on_press(Message::SelectAgentBackend(kind)),
                );
            }
        }
        let agent_tray = container(agent_pills)
            .padding([2, 3])
            .style(segment_tray_style);

        let agent_cta = match self.selected_agent {
            Some(kind) => format!("Compose with {} →", kind.label()),
            None => "Create & Copy Prompt →".into(),
        };

        let starters: [(&str, &str); 4] = [
            (
                "Lo-fi Chill",
                "Compose a warm 16-bar lo-fi Rhodes and dusty acoustic drum groove at 90 BPM in F major with gentle bass movement.",
            ),
            (
                "Synthwave Drive",
                "Compose a driving 16-bar retro synthwave track at 118 BPM in A minor with pulsing analog bass, lush pads, and punchy drums.",
            ),
            (
                "Piano Ballad",
                "Compose an intimate 16-bar solo piano and warm string pad ballad at 72 BPM in D major with expressive chord voicings and dynamics.",
            ),
            (
                "Jazz Trio",
                "Compose a swung 16-bar acoustic jazz trio groove (piano, upright bass, brushed drums) at 112 BPM with rich 7th/9th chord progressions.",
            ),
        ];
        let mut starter_row = Row::new()
            .spacing(6)
            .align_y(Alignment::Center)
            .push(text("Try:").size(10.5).color(TEXT_MUTED));
        for (lbl, prompt) in starters {
            starter_row = starter_row.push(
                button(text(lbl).size(10.5))
                    .padding([3, 9])
                    .style(studio_button_style)
                    .on_press(Message::PickWelcomeStarter(prompt.to_owned())),
            );
        }

        let ai_hero_card = container(
            column![
                row![
                    text("✦ COMPOSE FROM PROMPT").size(10.0).color(ACCENT_CYAN),
                    space::horizontal(),
                    agent_tray,
                ]
                .align_y(Alignment::Center),
                row![
                    text_input(
                        "Describe the track to compose (e.g. warm 92 BPM lo-fi Rhodes & drums)...",
                        &self.welcome_prompt,
                    )
                    .on_input(Message::WelcomePromptChanged)
                    .on_submit(Message::StartAiComposeFromWelcome)
                    .size(12.5)
                    .padding([9, 11]),
                    button(text(agent_cta).size(12.0))
                        .padding([9, 16])
                        .style(|t, s| accent_button_style(ACCENT_CYAN, t, s))
                        .on_press(Message::StartAiComposeFromWelcome),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
                starter_row,
            ]
            .spacing(10),
        )
        .padding(16)
        .width(Length::Fixed(660.0))
        .style(|t| card_style(Some(ACCENT_CYAN), t));

        let utility_row = row![
            button(text("Open .maac Project").size(12.0))
                .padding([7, 14])
                .style(studio_button_style)
                .on_press(Message::OpenDialog),
            button(text("Blank Starter").size(12.0))
                .padding([7, 14])
                .style(studio_button_style)
                .on_press(Message::NewProjectDialog),
            button(text("Import MIDI (.mid)").size(12.0))
                .padding([7, 14])
                .style(studio_button_style)
                .on_press(Message::ImportMidiDialog),
            container(
                button(
                    text(format!("{} ▾", self.audio.device_summary()))
                        .size(11.0)
                        .color(TEXT_SECONDARY),
                )
                .padding([5, 10])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press(Message::ToggleAudioDevicePanel),
            )
            .padding(2)
            .style(segment_tray_style),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let mut col = Column::new()
            .spacing(12)
            .align_x(Alignment::Center)
            .push(
                container(
                    text("✦ AI-NATIVE MUSIC-AS-CODE WORKSTATION")
                        .size(10.0)
                        .color(ACCENT_CYAN),
                )
                .padding([3, 10])
                .style(segment_tray_style),
            )
            .push(text("MaaC Studio").size(32).color(TEXT_PRIMARY))
            .push(
                text("Compose, arrange, and mix deterministic .maac scores with your AI agent.")
                    .size(13.5)
                    .color(TEXT_SECONDARY),
            )
            .push(Space::new().height(2))
            .push(ai_hero_card)
            .push(utility_row);

        if !self.recent_projects.is_empty() {
            let mut recent_col = Column::new().spacing(4).push(
                row![
                    text("RECENT PROJECTS").size(10.0).color(TEXT_MUTED),
                    space::horizontal(),
                    button(text("Clear").size(10.0))
                        .padding([2, 7])
                        .style(|t, s| ghost_button_style(false, None, t, s))
                        .on_press(Message::ClearRecentProjects),
                ]
                .align_y(Alignment::Center),
            );
            for entry in self.recent_projects.iter().take(5) {
                let exists = entry.path.is_file();
                let parent_str = display_short_parent(&entry.path);
                let title = if exists {
                    entry.title.clone()
                } else {
                    format!("{} (missing)", entry.title)
                };
                let title_color = if exists { TEXT_PRIMARY } else { TEXT_MUTED };
                recent_col = recent_col.push(
                    row![
                        button(
                            row![
                                text(title).size(11.5).color(title_color),
                                space::horizontal(),
                                text(parent_str).size(10.0).color(TEXT_MUTED),
                            ]
                            .spacing(12)
                            .align_y(Alignment::Center)
                            .width(Length::Fill),
                        )
                        .width(Length::Fill)
                        .padding([5, 10])
                        .style(|t, s| ghost_button_style(false, None, t, s))
                        .on_press(Message::OpenRecentProject(entry.path.clone())),
                        button(text("×").size(11))
                            .padding([4, 7])
                            .style(|t, s| ghost_button_style(false, None, t, s))
                            .on_press(Message::RemoveRecentProject(entry.path.clone())),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
            col = col.push(
                container(recent_col)
                    .padding(12)
                    .width(Length::Fixed(660.0))
                    .style(|t| card_style(None, t)),
            );
        }

        col = col.push(
            row![
                text(
                    "Drag & drop .maac, .mid, .wav, .sf2, or .sfz files anywhere onto this window."
                )
                .size(11.0)
                .color(TEXT_MUTED),
                text("·").size(11.0).color(TEXT_MUTED),
                self.view_version_update_button(),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );

        if let Some(err) = &self.compile_error {
            col = col.push(
                container(text(err).size(11.5).color(ACCENT_RED))
                    .padding(10)
                    .max_width(660)
                    .style(|t| card_style(Some(ACCENT_RED), t)),
            );
        }

        container(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into()
    }

    fn view_workspace<'a>(&'a self, proj: &'a ProjectData) -> Element<'a, Message> {
        let audible_tracks = self.audible_track_flags(proj);
        let any_mix_filter = !self.muted_tracks.is_empty() || !self.solo_tracks.is_empty();

        // Track chips with subtle integrated M / S ghost buttons
        let mut track_row = Row::new().spacing(3).align_y(Alignment::Center);
        for (idx, tr) in proj.tracks.iter().enumerate() {
            let visible = self.visible_tracks.get(idx).copied().unwrap_or(true);
            let is_muted = self.muted_tracks.contains(&tr.name);
            let is_solo = self.solo_tracks.contains(&tr.name);
            let audible = audible_tracks.get(idx).copied().unwrap_or(true);
            let c = track_color(idx);
            let active = visible && audible;
            let label = format!("● {}", tr.name);
            let chip_color = if active {
                Color::from_rgb(
                    (c.r * 0.60 + 0.40).min(1.0),
                    (c.g * 0.60 + 0.40).min(1.0),
                    (c.b * 0.60 + 0.40).min(1.0),
                )
            } else {
                TEXT_MUTED
            };

            let name_btn = button(text(label).size(10.5).color(chip_color))
                .padding([2, 5])
                .style(move |theme, status| track_chip_style(c, active, theme, status))
                .on_press(Message::ToggleTrackVisible(idx));

            let m_btn = button(text("M").size(9.0))
                .padding([2, 3])
                .style(move |theme, status| {
                    ghost_button_style(is_muted, Some(ACCENT_RED), theme, status)
                })
                .on_press(Message::ToggleTrackMute(idx));

            let s_btn = button(text("S").size(9.0))
                .padding([2, 3])
                .style(move |theme, status| {
                    ghost_button_style(is_solo, Some(ACCENT_AMBER), theme, status)
                })
                .on_press(Message::ToggleTrackSolo(idx));

            track_row = track_row.push(
                container(
                    row![name_btn, m_btn, s_btn]
                        .spacing(0)
                        .align_y(Alignment::Center),
                )
                .padding([1, 2])
                .style(segment_tray_style),
            );
        }
        if any_mix_filter {
            track_row = track_row.push(
                button(text("All").size(10.5))
                    .padding([3, 7])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press(Message::ClearSoloMute),
            );
        }
        let picker_on = self.show_track_picker;
        track_row = track_row.push(
            button(text("+ Track").size(10.5))
                .padding([3, 7])
                .style(move |theme, status| {
                    ghost_button_style(picker_on, Some(ACCENT_GREEN), theme, status)
                })
                .on_press(Message::ToggleTrackPicker),
        );

        let snap_on = self.snap_to_bar;
        let follow_on = self.auto_follow;
        let mixer_on = self.show_mixer;
        let code_on = self.show_code;
        let has_ext = self.external_change.is_some();
        let diff_changes = self.cached_unsaved_diff.added + self.cached_unsaved_diff.removed;
        let code_label = if let Some(ext) = &self.external_change {
            format!("Diff +{}/-{}", ext.diff.added, ext.diff.removed)
        } else if diff_changes > 0 {
            format!("Code ±{diff_changes}")
        } else {
            "Code".to_owned()
        };

        let tools_open = self.show_daw_tools
            || self.midi_record_mode != MidiRecordMode::Off
            || self.mic_recorder.is_some()
            || self.musical_typing;
        let tools_active_rec =
            self.midi_record_mode == MidiRecordMode::Live || self.mic_recorder.is_some();

        // Group 1: AI & Core Views (Code/Diff · + Pin · Mixer · Tools ▾)
        let view_tray = container(
            row![
                button(text(code_label).size(10.5))
                    .padding([3, 7])
                    .style(move |t, s| {
                        ghost_button_style(
                            code_on || has_ext,
                            Some(if has_ext { ACCENT_CYAN } else { ACCENT_BLUE }),
                            t,
                            s,
                        )
                    })
                    .on_press(if has_ext && !code_on {
                        Message::OpenAiDiff
                    } else {
                        Message::ToggleCodePanel
                    }),
                button(text("+ Pin").size(10.5))
                    .padding([3, 7])
                    .style(|t, s| ghost_button_style(false, Some(ACCENT_AMBER), t, s))
                    .on_press(Message::OpenQuickPin),
                button(text(if mixer_on { "Roll" } else { "Mixer" }).size(10.5))
                    .padding([3, 7])
                    .style(move |t, s| ghost_button_style(mixer_on, Some(ACCENT_VIOLET), t, s))
                    .on_press(Message::ToggleMixer),
                button(text(if tools_open { "Tools ▴" } else { "Tools ▾" }).size(10.5))
                    .padding([3, 7])
                    .style(move |t, s| {
                        ghost_button_style(
                            tools_open,
                            Some(if tools_active_rec {
                                ACCENT_RED
                            } else {
                                ACCENT_BLUE
                            }),
                            t,
                            s,
                        )
                    })
                    .on_press(Message::ToggleDawTools),
            ]
            .spacing(1)
            .align_y(Alignment::Center),
        )
        .padding([2, 3])
        .style(segment_tray_style);

        // Group 2: Navigation & Zoom (Snap / Follow / - 1.0x + / Reload)
        let nav_row = row![
            button(text(if snap_on { "Snap" } else { "Free" }).size(10.5))
                .padding([3, 6])
                .style(move |t, s| ghost_button_style(snap_on, Some(ACCENT_BLUE), t, s))
                .on_press(Message::ToggleSnap),
            button(text("Follow").size(10.5))
                .padding([3, 6])
                .style(move |t, s| ghost_button_style(follow_on, Some(ACCENT_GREEN), t, s))
                .on_press(Message::ToggleFollow),
            button(text("−").size(10.5))
                .padding([3, 5])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press(Message::ZoomDelta {
                    delta: -1.0,
                    anchor: 0.5,
                }),
            button(text(format!("{:.1}×", self.zoom)).size(10.0))
                .padding([3, 5])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press(Message::ZoomFit),
            button(text("+").size(10.5))
                .padding([3, 5])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press(Message::ZoomDelta {
                    delta: 1.0,
                    anchor: 0.5,
                }),
            button(text("↻").size(11.0))
                .padding([3, 6])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press(Message::RecompileNow),
        ]
        .spacing(1)
        .align_y(Alignment::Center);

        let nav_tray = container(nav_row).padding([2, 3]).style(segment_tray_style);

        let zoom_controls = row![view_tray, nav_tray]
            .spacing(5)
            .align_y(Alignment::Center);

        let sub_bar = container(
            row![
                scrollable(track_row).width(Length::Fill).direction(
                    scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(3).scroller_width(3),
                    )
                ),
                zoom_controls,
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([5, 10]),
        )
        .width(Length::Fill)
        .style(sub_bar_style);

        // Collapsible DAW Capture & Lane Tools strip (keeps default view calm & AI-first).
        let daw_tools_bar: Option<Element<'a, Message>> = if tools_open {
            let mut tool_row = Row::new()
                .spacing(3)
                .align_y(Alignment::Center)
                .push(text("DAW TOOLS").size(9.5).color(TEXT_MUTED))
                .push(Space::new().width(4));

            if !proj.notes.is_empty() {
                let vel_on = self.show_velocity;
                tool_row = tool_row.push(
                    button(text("Vel").size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| ghost_button_style(vel_on, Some(ACCENT_BLUE), t, s))
                        .on_press(Message::ToggleVelocityLane),
                );
                let scale_on = self.scale_guide.is_active();
                if scale_on {
                    tool_row = tool_row
                        .push(
                            button(text(self.scale_guide.root_name()).size(10.5))
                                .padding([2, 5])
                                .style(|t, s| ghost_button_style(true, Some(ACCENT_CYAN), t, s))
                                .on_press(Message::CycleScaleRoot),
                        )
                        .push(
                            button(text(self.scale_guide.kind.short_label()).size(10.5))
                                .padding([2, 5])
                                .style(|t, s| ghost_button_style(true, Some(ACCENT_CYAN), t, s))
                                .on_press(Message::CycleScaleKind),
                        );
                } else {
                    tool_row = tool_row.push(
                        button(text("Scale").size(10.5))
                            .padding([2, 6])
                            .style(|t, s| ghost_button_style(false, None, t, s))
                            .on_press(Message::CycleScaleKind),
                    );
                }
            }

            if !proj.automations.is_empty() {
                let auto_on = self.show_automation;
                tool_row = tool_row.push(
                    button(text("Auto").size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| ghost_button_style(auto_on, Some(ACCENT_AMBER), t, s))
                        .on_press(Message::ToggleAutomation),
                );
            }

            let audition_mode = self.audition_mode;
            let midi_connected = self.midi.connected_port_name().is_some();
            let midi_label = match (self.midi.connected_port_name(), self.midi_last_note) {
                (Some(_), Some(n)) => format!("MIDI:{}", midi_to_pitch_symbol(i32::from(n))),
                (Some(name), None) => {
                    let short: String = name.chars().take(8).collect();
                    format!("MIDI:{short}")
                }
                (None, _) => "MIDI".to_owned(),
            };
            let rec_mode = self.midi_record_mode;
            let keys_on = self.musical_typing;
            let keys_lbl = if keys_on {
                format!("Keys:C{}", self.typing_octave)
            } else {
                "Keys".to_owned()
            };
            let mic_active = self.mic_recorder.is_some();
            let mic_lbl = if let Some(rec) = &self.mic_recorder {
                let secs = rec.recorded_frames() as f64 / f64::from(rec.sample_rate().max(1));
                let pk = (rec.input_peak() * 100.0).min(100.0);
                format!("Mic ■ {secs:.1}s ({pk:.0}%)")
            } else {
                "Mic".to_owned()
            };

            tool_row = tool_row
                .push(
                    button(text(audition_mode.label()).size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| match audition_mode {
                            AuditionMode::TrackTimbre => {
                                ghost_button_style(true, Some(ACCENT_VIOLET), t, s)
                            }
                            AuditionMode::BuiltinSynth => {
                                ghost_button_style(true, Some(ACCENT_BLUE), t, s)
                            }
                            AuditionMode::Off => ghost_button_style(false, None, t, s),
                        })
                        .on_press(Message::CycleAuditionMode),
                )
                .push(
                    button(text(midi_label).size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| {
                            ghost_button_style(midi_connected, Some(ACCENT_GREEN), t, s)
                        })
                        .on_press(Message::CycleMidiPort),
                )
                .push(
                    button(text(keys_lbl).size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| ghost_button_style(keys_on, Some(ACCENT_GREEN), t, s))
                        .on_press(Message::ToggleMusicalTyping),
                )
                .push(
                    button(text(rec_mode.label()).size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| match rec_mode {
                            MidiRecordMode::Live => accent_button_style(ACCENT_RED, t, s),
                            MidiRecordMode::Step => {
                                ghost_button_style(true, Some(ACCENT_AMBER), t, s)
                            }
                            MidiRecordMode::Off => ghost_button_style(false, None, t, s),
                        })
                        .on_press(Message::CycleMidiRecordMode),
                )
                .push(
                    button(text(mic_lbl).size(10.5))
                        .padding([2, 6])
                        .style(move |t, s| {
                            if mic_active {
                                accent_button_style(ACCENT_RED, t, s)
                            } else {
                                ghost_button_style(false, None, t, s)
                            }
                        })
                        .on_press_maybe((!self.editing).then_some(Message::ToggleMicRecord)),
                );

            if rec_mode == MidiRecordMode::Live {
                let q_label = self.quantize_grid.label();
                let ci_on = self.count_in_enabled;
                tool_row = tool_row
                    .push(
                        button(text(q_label).size(10.5))
                            .padding([2, 6])
                            .style(|t, s| ghost_button_style(false, None, t, s))
                            .on_press(Message::CycleQuantizeGrid),
                    )
                    .push(
                        button(text(if ci_on { "1-Bar" } else { "No CI" }).size(10.5))
                            .padding([2, 6])
                            .style(move |t, s| ghost_button_style(ci_on, Some(ACCENT_CYAN), t, s))
                            .on_press(Message::ToggleCountIn),
                    );
            }

            if self.loop_range.is_some() {
                tool_row = tool_row.push(
                    button(text("Export Loop WAV").size(10.5))
                        .padding([2, 7])
                        .style(|t, s| ghost_button_style(true, Some(ACCENT_AMBER), t, s))
                        .on_press_maybe(
                            (!self.exporting).then_some(Message::ExportWav { loop_only: true }),
                        ),
                );
            }

            tool_row = tool_row.push(space::horizontal()).push(
                button(text("×").size(11))
                    .padding([1, 6])
                    .style(|t, s| ghost_button_style(false, None, t, s))
                    .on_press(Message::ToggleDawTools),
            );

            Some(
                container(tool_row)
                    .width(Length::Fill)
                    .padding([4, 12])
                    .style(|_| container::Style {
                        background: Some(Background::Color(BG_DEEP)),
                        border: Border {
                            color: BORDER_HAIRLINE,
                            width: 1.0,
                            radius: 0.0.into(),
                        },
                        ..Default::default()
                    })
                    .into(),
            )
        } else {
            None
        };

        let main_pane: Element<'a, Message> = if self.show_mixer {
            self.view_mixer_console(proj)
        } else {
            let selected_source_path = self
                .selected_note_address
                .as_deref()
                .and_then(|addr| {
                    proj.notes
                        .iter()
                        .find(|n| n.address == addr)
                        .map(|n| n.source_path.as_slice())
                })
                .or_else(|| {
                    self.selected_hit_address.as_deref().and_then(|addr| {
                        proj.hits
                            .iter()
                            .find(|h| h.address == addr)
                            .map(|h| h.source_path.as_slice())
                    })
                });

            Element::from(
                canvas(TimelineView {
                    project: proj,
                    visible_tracks: &self.visible_tracks,
                    audible_tracks,
                    selected_notes: &self.selected_notes,
                    selected_source_path,
                    selected_hit_address: self.selected_hit_address.as_deref(),
                    selected_audio_clip_id: self.selected_audio_clip_id.as_deref(),
                    selected_harmony_slot: self
                        .selected_harmony_slot
                        .as_ref()
                        .map(|(h, i)| (h.as_str(), *i)),
                    show_velocity: self.show_velocity,
                    show_automation: self.show_automation,
                    active_auto_lane: self.active_auto_lane,
                    selected_auto_point: self.selected_auto_point,
                    playhead_frame: self.playhead_frame,
                    checkpoint_frame: self.checkpoint_frame,
                    loop_range: self.loop_range,
                    snap_to_bar: self.snap_to_bar,
                    approximate: self.approximate,
                    stale: self.stale,
                    zoom: self.zoom,
                    scroll: self.scroll,
                    review_pins: &self.collab_pins,
                    ai_highlight: self.ab_comparison.as_ref().map(|ab| &ab.highlight),
                    live_recorded_notes: &self.live_recorded_preview,
                    scale_guide: self.scale_guide,
                })
                .width(Length::Fill)
                .height(Length::Fill),
            )
            .map(Message::Timeline)
        };

        let mut left_col = column![sub_bar]
            .width(Length::FillPortion(13))
            .height(Length::Fill);

        if let Some(tools_bar) = daw_tools_bar {
            left_col = left_col.push(tools_bar);
        }

        if self.pending_external_reload {
            let banner = container(
                row![
                    text("⚠ EXTERNAL CHANGE").size(10.5).color(ACCENT_AMBER),
                    text("File changed on disk — unsaved Studio edits preserved.")
                        .size(11.0)
                        .color(TEXT_PRIMARY),
                    space::horizontal(),
                    button(text("Reload from Disk").size(10.5))
                        .padding([3, 9])
                        .style(|t, s| accent_button_style(ACCENT_AMBER, t, s))
                        .on_press_maybe(
                            (!self.compiling && !self.agent_running)
                                .then_some(Message::RecompileNow),
                        ),
                    button(text("Save Over Disk (⌘S)").size(10.5))
                        .padding([3, 9])
                        .style(studio_button_style)
                        .on_press_maybe((!self.agent_running).then_some(Message::SaveToDisk)),
                    button(text("Keep Unsaved").size(10.5))
                        .padding([3, 8])
                        .style(|t, s| ghost_button_style(false, None, t, s))
                        .on_press(Message::DismissPendingExternalReload),
                ]
                .spacing(6)
                .align_y(Alignment::Center)
                .padding([5, 12]),
            )
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.145, 0.110, 0.055))),
                border: Border {
                    color: Color::from_rgba(0.92, 0.64, 0.22, 0.45),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            });
            left_col = left_col.push(banner);
        }

        if let Some(ab) = &self.ab_comparison {
            left_col = left_col.push(self.view_ab_banner(proj, ab));
        }

        if self.show_code {
            let top_wrap = container(main_pane)
                .width(Length::Fill)
                .height(Length::FillPortion(5));
            let code_wrap = container(self.view_code_panel(proj))
                .width(Length::Fill)
                .height(Length::FillPortion(3));
            left_col = left_col.push(top_wrap);
            if !self.show_mixer && self.zoom > 1.01 {
                let max_scroll = (1.0 - 1.0 / self.zoom).max(0.001);
                let pan_bar = container(
                    slider(0.0_f32..=max_scroll, self.scroll, Message::ScrollChanged)
                        .step(0.002_f32)
                        .width(Length::Fill),
                )
                .padding([2, 12]);
                left_col = left_col.push(pan_bar);
            }
            left_col = left_col.push(code_wrap);
        } else {
            left_col = left_col.push(main_pane);
            if !self.show_mixer && self.zoom > 1.01 {
                let max_scroll = (1.0 - 1.0 / self.zoom).max(0.001);
                let pan_bar = container(
                    slider(0.0_f32..=max_scroll, self.scroll, Message::ScrollChanged)
                        .step(0.002_f32)
                        .width(Length::Fill),
                )
                .padding([2, 12]);
                left_col = left_col.push(pan_bar);
            }
        }

        // Bottom status strip
        let loop_desc = if self.musical_typing {
            format!(
                "Musical Typing ON (C{}): A–L/; white · W E T Y U O P black · Z/X octave · Esc exit",
                self.typing_octave
            )
        } else {
            match self.loop_range {
                Some(span) => format!(
                    "Loop {}–{} ({}–{}) · Right-click to clear",
                    proj.format_bar_position(span.start),
                    proj.format_bar_position(span.end.saturating_sub(1)),
                    format_time(span.start, proj.sample_rate_hz),
                    format_time(span.end, proj.sample_rate_hz)
                ),
                None => {
                    "Drag ruler to loop · Click notes/chords to inspect · + Pin to guide AI · Watch live-reloads agent edits"
                        .into()
                }
            }
        };
        let reload_note = self.last_reload_note.as_deref().unwrap_or("");
        let jit_tag = if cfg!(feature = "jit") { "JIT" } else { "INT" };
        let pct = if proj.total_frames > 0 {
            ((self.checkpoint_frame as f64 / proj.total_frames as f64) * 100.0).min(100.0)
        } else {
            0.0
        };
        let engine_meta = format!(
            "{jit_tag} · Ckpt {} ({pct:.0}%{}) · UR {}",
            self.checkpoint_count,
            if self.worker_busy { "…" } else { "" },
            self.underruns
        );
        let footer = container(
            row![
                text(loop_desc).size(10.5).color(TEXT_MUTED),
                space::horizontal(),
                text(reload_note).size(10.5).color(ACCENT_GREEN),
                Space::new().width(10),
                text(engine_meta).size(10.5).color(TEXT_MUTED),
                Space::new().width(10),
                button(
                    text(format!("{} ▾", self.audio.device_summary()))
                        .size(10.5)
                        .color(TEXT_SECONDARY),
                )
                .padding([2, 7])
                .style(|t, s| ghost_button_style(false, None, t, s))
                .on_press(Message::ToggleAudioDevicePanel),
                Space::new().width(6),
                self.view_version_update_button(),
            ]
            .align_y(Alignment::Center)
            .padding([4, 12]),
        )
        .width(Length::Fill)
        .style(chrome_bar_style);

        let main_split: Element<'a, Message> = if self.show_sidebar {
            row![left_col, self.view_sidebar(proj)]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            left_col.into()
        };

        column![main_split, footer]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}
