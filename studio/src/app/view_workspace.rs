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

        root = root.push(body);

        container(root)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.070, 0.078, 0.098))),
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
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.092, 0.106, 0.138))),
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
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
            .padding([6, 10])
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.086, 0.102, 0.132))),
                border: Border {
                    color: Color::from_rgba(0.40, 0.72, 0.96, 0.24),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn view_transport_bar(&self) -> Element<'_, Message> {
        let open_btn = button(text("Open").size(12.5))
            .padding([5, 9])
            .style(studio_button_style)
            .on_press(Message::OpenDialog);
        let recent_open = self.show_recent_picker;
        let open_control: Element<'_, Message> =
            if self.project.is_some() && !self.recent_projects.is_empty() {
                row![
                    open_btn,
                    button(text("▾").size(11.5))
                        .padding([5, 5])
                        .style(move |t, s| {
                            if recent_open {
                                accent_button_style(Color::from_rgb(0.24, 0.44, 0.72), t, s)
                            } else {
                                studio_button_style(t, s)
                            }
                        })
                        .on_press(Message::ToggleRecentPicker),
                ]
                .spacing(2)
                .align_y(Alignment::Center)
                .into()
            } else {
                open_btn.into()
            };
        let new_btn = button(text("New").size(12.5))
            .padding([5, 8])
            .style(studio_button_style)
            .on_press(Message::NewProjectDialog);
        let playing = self.audio.is_playing();
        let play_btn = button(text(if playing { "Pause" } else { "Play" }).size(12.5))
            .padding([5, 11])
            .style(move |theme, status| {
                if playing {
                    accent_button_style(Color::from_rgb(0.16, 0.68, 0.46), theme, status)
                } else {
                    accent_button_style(Color::from_rgb(0.24, 0.48, 0.86), theme, status)
                }
            })
            .on_press_maybe(self.project.is_some().then_some(Message::TogglePlay));
        let stop_btn = button(text("Start").size(12.5))
            .padding([5, 9])
            .style(studio_button_style)
            .on_press_maybe(self.project.is_some().then_some(Message::StopToStart));

        let loop_on = self.loop_range.is_some();
        let loop_btn = button(text("Loop").size(12))
            .padding([5, 9])
            .style(move |theme, status| {
                if loop_on {
                    accent_button_style(Color::from_rgb(0.84, 0.60, 0.14), theme, status)
                } else {
                    studio_button_style(theme, status)
                }
            })
            .on_press_maybe(self.project.is_some().then_some(Message::ToggleLoop));

        let click_on = self.audio.metronome_enabled();
        let click_btn = button(text("Click").size(12))
            .padding([5, 9])
            .style(move |theme, status| {
                if click_on {
                    accent_button_style(Color::from_rgb(0.20, 0.58, 0.66), theme, status)
                } else {
                    studio_button_style(theme, status)
                }
            })
            .on_press_maybe(self.project.is_some().then_some(Message::ToggleMetronome));

        let bpm_control: Element<'_, Message> = if let Some(draft) = &self.bpm_edit_draft {
            row![
                text_input("BPM", draft)
                    .on_input(Message::BpmInputChanged)
                    .on_submit(Message::CommitBpmInput)
                    .size(11.5)
                    .padding([4, 6])
                    .width(Length::Fixed(52.0)),
                button(text("✓").size(11.5))
                    .padding([4, 6])
                    .style(|t, s| accent_button_style(Color::from_rgb(0.18, 0.58, 0.42), t, s))
                    .on_press(Message::CommitBpmInput),
                button(text("×").size(11.5))
                    .padding([4, 6])
                    .style(studio_button_style)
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
                button(text("-").size(11.5))
                    .padding([4, 6])
                    .style(studio_button_style)
                    .on_press_maybe(can_edit_bpm.then_some(Message::StepBpm(-5.0))),
                button(text(bpm_label).size(11.5))
                    .padding([4, 7])
                    .style(studio_button_style)
                    .on_press_maybe(can_edit_bpm.then_some(Message::OpenBpmEditor)),
                button(text("+").size(11.5))
                    .padding([4, 6])
                    .style(studio_button_style)
                    .on_press_maybe(can_edit_bpm.then_some(Message::StepBpm(5.0))),
            ]
            .spacing(2)
            .align_y(Alignment::Center)
            .into()
        };

        let time_display = match &self.project {
            Some(proj) => {
                let bar_str = proj.format_bar_position(self.playhead_frame);
                if bar_str.is_empty() {
                    format!(
                        "{} / {}",
                        format_time(self.playhead_frame, proj.sample_rate_hz),
                        format_time(proj.total_frames, proj.sample_rate_hz)
                    )
                } else {
                    format!(
                        "{bar_str}  ·  {} / {}",
                        format_time(self.playhead_frame, proj.sample_rate_hz),
                        format_time(proj.total_frames, proj.sample_rate_hz)
                    )
                }
            }
            None => "--:--.- / --:--.-".into(),
        };

        let (badge_text, badge_color): (String, Color) = if let Some(ci) = self.count_in {
            (
                format!("COUNT {}/{}", ci.beats_fired, ci.beats_total),
                Color::from_rgb(0.98, 0.62, 0.18),
            )
        } else if self.compile_error.is_some() || self.playback_error.is_some() {
            ("ERROR".into(), Color::from_rgb(0.92, 0.30, 0.32))
        } else if self.compiling || self.editing {
            ("COMPILING".into(), Color::from_rgb(0.55, 0.62, 0.96))
        } else if self.approximate {
            ("APPROX".into(), Color::from_rgb(0.95, 0.72, 0.22))
        } else if self.stale {
            ("CATCHING UP".into(), Color::from_rgb(0.32, 0.76, 0.96))
        } else if self.project.is_some() {
            ("EXACT".into(), Color::from_rgb(0.24, 0.80, 0.56))
        } else {
            ("IDLE".into(), Color::from_rgb(0.48, 0.52, 0.60))
        };

        let status_badge = container(text(badge_text).size(11).color(Color::BLACK))
            .padding([3, 8])
            .style(move |_| container::Style {
                background: Some(Background::Color(badge_color)),
                border: Border {
                    radius: 4.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            });

        let ckpt_text = match &self.project {
            Some(proj) => {
                let pct = if proj.total_frames > 0 {
                    ((self.checkpoint_frame as f64 / proj.total_frames as f64) * 100.0).min(100.0)
                } else {
                    0.0
                };
                let suffix = if self.worker_busy { "..." } else { "" };
                format!(
                    "Ckpt: {} ({pct:.0}%{suffix})  UR: {}",
                    self.checkpoint_count, self.underruns
                )
            }
            None => String::new(),
        };

        let dirty = self.is_dirty();
        let can_undo = !self.undo_stack.is_empty() && !self.editing;
        let can_redo = !self.redo_stack.is_empty() && !self.editing;
        let undo_btn = button(text("Undo").size(12))
            .padding([5, 8])
            .style(studio_button_style)
            .on_press_maybe(can_undo.then_some(Message::Undo));
        let redo_btn = button(text("Redo").size(12))
            .padding([5, 8])
            .style(studio_button_style)
            .on_press_maybe(can_redo.then_some(Message::Redo));
        let save_btn = button(text(if dirty { "Save*" } else { "Save" }).size(12))
            .padding([5, 9])
            .style(move |theme, status| {
                if dirty {
                    accent_button_style(Color::from_rgb(0.84, 0.54, 0.16), theme, status)
                } else {
                    studio_button_style(theme, status)
                }
            })
            .on_press_maybe(dirty.then_some(Message::SaveToDisk));

        let meter_text = format!(
            "L {:>3.0}% R {:>3.0}%",
            (self.peaks.0 * 100.0).min(100.0),
            (self.peaks.1 * 100.0).min(100.0)
        );

        let vol_slider = slider(0.0..=1.2_f32, self.audio.gain(), Message::GainChanged)
            .step(0.01_f32)
            .width(Length::Fixed(64.0));

        let watch_toggle = toggler(self.auto_watch)
            .label("Watch")
            .on_toggle(Message::ToggleWatch)
            .size(16.0);

        let export_btn = button(
            text(if self.exporting {
                "Exporting..."
            } else {
                "WAV"
            })
            .size(12),
        )
        .padding([5, 7])
        .style(studio_button_style)
        .on_press_maybe(
            (self.project.is_some() && !self.exporting)
                .then_some(Message::ExportWav { loop_only: false }),
        );

        let export_midi_btn = button(text("MIDI").size(12))
            .padding([5, 7])
            .style(studio_button_style)
            .on_press_maybe(
                (self.project.is_some() && !self.exporting).then_some(Message::ExportMidi),
            );

        let jit_tag = if cfg!(feature = "jit") { "JIT" } else { "INT" };
        let show_sidebar = self.show_sidebar;
        let sidebar_btn = button(text("Panel").size(12))
            .padding([5, 8])
            .style(move |theme, status| {
                if show_sidebar {
                    accent_button_style(Color::from_rgb(0.24, 0.36, 0.56), theme, status)
                } else {
                    studio_button_style(theme, status)
                }
            })
            .on_press(Message::ToggleSidebar);

        let bar = row![
            open_control,
            new_btn,
            play_btn,
            stop_btn,
            loop_btn,
            click_btn,
            bpm_control,
            text(time_display).size(12.5),
            status_badge,
            text(ckpt_text)
                .size(11)
                .color(Color::from_rgb(0.66, 0.72, 0.80)),
            space::horizontal(),
            undo_btn,
            redo_btn,
            save_btn,
            text(meter_text)
                .size(11)
                .color(Color::from_rgb(0.55, 0.85, 0.72)),
            vol_slider,
            watch_toggle,
            export_btn,
            export_midi_btn,
            text(jit_tag)
                .size(11)
                .color(Color::from_rgb(0.56, 0.66, 0.82)),
            sidebar_btn,
        ]
        .spacing(5)
        .align_y(Alignment::Center)
        .padding([8, 10]);

        container(bar)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Color(Color::from_rgb(0.105, 0.118, 0.148))),
                border: Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    }

    fn view_empty_state(&self) -> Element<'_, Message> {
        let mut col = Column::new()
            .spacing(12)
            .align_x(Alignment::Center)
            .push(text("MaaC Studio").size(28))
            .push(
                text("Open a .maac project to play, loop, visualize, and live-reload edits from an AI or editor.")
                    .size(14)
                    .color(Color::from_rgb(0.68, 0.74, 0.84)),
            )
            .push(
                row![
                    button(text("Open .maac Project").size(15))
                        .padding([8, 16])
                        .style(|t, s| {
                            accent_button_style(Color::from_rgb(0.24, 0.48, 0.86), t, s)
                        })
                        .on_press(Message::OpenDialog),
                    button(text("New Starter Project").size(15))
                        .padding([8, 16])
                        .style(studio_button_style)
                        .on_press(Message::NewProjectDialog),
                    button(text("Import MIDI (.mid)").size(15))
                        .padding([8, 16])
                        .style(studio_button_style)
                        .on_press(Message::ImportMidiDialog),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .push(
                button(
                    text(format!("{} ▾", self.audio.device_summary()))
                        .size(12)
                        .color(Color::from_rgb(0.64, 0.72, 0.84)),
                )
                .padding([3, 10])
                .style(studio_button_style)
                .on_press(Message::ToggleAudioDevicePanel),
            )
            .push(
                text("Tip: drag & drop .maac, .mid, .sf2, or .sfz files anywhere onto this window.")
                    .size(11.5)
                    .color(Color::from_rgb(0.50, 0.58, 0.70)),
            );

        if !self.recent_projects.is_empty() {
            let mut recent_col = Column::new().spacing(6).push(
                row![
                    text("RECENT PROJECTS")
                        .size(11)
                        .color(Color::from_rgb(0.62, 0.72, 0.86)),
                    space::horizontal(),
                    button(text("Clear").size(10.5))
                        .padding([2, 7])
                        .style(studio_button_style)
                        .on_press(Message::ClearRecentProjects),
                ]
                .align_y(Alignment::Center),
            );
            for entry in self.recent_projects.iter().take(8) {
                let exists = entry.path.is_file();
                let parent_str = display_short_parent(&entry.path);
                let title = if exists {
                    entry.title.clone()
                } else {
                    format!("{} (missing)", entry.title)
                };
                let title_color = if exists {
                    Color::from_rgb(0.90, 0.94, 0.99)
                } else {
                    Color::from_rgb(0.60, 0.54, 0.54)
                };
                recent_col = recent_col.push(
                    row![
                        button(
                            row![
                                text(title).size(12.5).color(title_color),
                                space::horizontal(),
                                text(parent_str)
                                    .size(11)
                                    .color(Color::from_rgb(0.54, 0.60, 0.70)),
                            ]
                            .spacing(12)
                            .align_y(Alignment::Center)
                            .width(Length::Fill),
                        )
                        .width(Length::Fill)
                        .padding([6, 10])
                        .style(studio_button_style)
                        .on_press(Message::OpenRecentProject(entry.path.clone())),
                        button(text("×").size(11.5))
                            .padding([6, 8])
                            .style(studio_button_style)
                            .on_press(Message::RemoveRecentProject(entry.path.clone())),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                );
            }
            col = col.push(
                container(recent_col)
                    .padding(12)
                    .width(Length::Fixed(560.0))
                    .style(|_| container::Style {
                        background: Some(Background::Color(Color::from_rgb(0.095, 0.106, 0.135))),
                        border: Border {
                            color: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                            width: 1.0,
                            radius: 6.0.into(),
                        },
                        ..Default::default()
                    }),
            );
        }

        if let Some(err) = &self.compile_error {
            col = col.push(
                container(text(err).size(12).color(Color::from_rgb(0.98, 0.56, 0.56)))
                    .padding(12)
                    .max_width(760),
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

        // Track chips with integrated M (Mute) / S (Solo) audio controls
        let mut track_row = Row::new().spacing(6).align_y(Alignment::Center);
        for (idx, tr) in proj.tracks.iter().enumerate() {
            let visible = self.visible_tracks.get(idx).copied().unwrap_or(true);
            let is_muted = self.muted_tracks.contains(&tr.name);
            let is_solo = self.solo_tracks.contains(&tr.name);
            let audible = audible_tracks.get(idx).copied().unwrap_or(true);
            let c = track_color(idx);
            let label = format!(
                "{} ({})",
                tr.name,
                if tr.note_count > 0 {
                    tr.note_count
                } else {
                    tr.hit_count
                }
            );
            let chip_color = if visible && audible {
                c
            } else {
                Color::from_rgb(0.42, 0.46, 0.54)
            };

            let name_btn = button(text(label).size(11).color(chip_color))
                .padding([3, 7])
                .style(move |theme, status| track_chip_style(c, visible && audible, theme, status))
                .on_press(Message::ToggleTrackVisible(idx));

            let m_btn = button(text("M").size(10))
                .padding([3, 5])
                .style(move |theme, status| {
                    if is_muted {
                        accent_button_style(Color::from_rgb(0.80, 0.26, 0.30), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleTrackMute(idx));

            let s_btn = button(text("S").size(10))
                .padding([3, 5])
                .style(move |theme, status| {
                    if is_solo {
                        accent_button_style(Color::from_rgb(0.84, 0.62, 0.14), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleTrackSolo(idx));

            track_row = track_row.push(
                row![name_btn, m_btn, s_btn]
                    .spacing(2)
                    .align_y(Alignment::Center),
            );
        }
        if any_mix_filter {
            track_row = track_row.push(
                button(text("All").size(10.5))
                    .padding([3, 7])
                    .style(studio_button_style)
                    .on_press(Message::ClearSoloMute),
            );
        }
        let picker_on = self.show_track_picker;
        track_row = track_row.push(
            button(text("+ Track").size(10.5))
                .padding([3, 7])
                .style(move |theme, status| {
                    if picker_on {
                        accent_button_style(Color::from_rgb(0.22, 0.58, 0.44), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleTrackPicker),
        );

        let snap_on = self.snap_to_bar;
        let follow_on = self.auto_follow;
        let mixer_on = self.show_mixer;
        let code_on = self.show_code;
        let has_ext = self.external_change.is_some();
        let diff_changes = self.cached_unsaved_diff.added + self.cached_unsaved_diff.removed;
        let code_label = if has_ext && !code_on {
            "Code AI!".to_owned()
        } else if diff_changes > 0 {
            format!("Code ±{diff_changes}")
        } else {
            "Code".to_owned()
        };
        let mut zoom_controls = row![
            button(text(if mixer_on { "Roll" } else { "Mixer" }).size(11))
                .padding([3, 6])
                .style(move |theme, status| {
                    if mixer_on {
                        accent_button_style(Color::from_rgb(0.42, 0.34, 0.78), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleMixer),
            button(text(code_label).size(11))
                .padding([3, 6])
                .style(move |theme, status| {
                    if has_ext && !code_on {
                        accent_button_style(Color::from_rgb(0.14, 0.56, 0.58), theme, status)
                    } else if code_on {
                        accent_button_style(Color::from_rgb(0.24, 0.44, 0.74), theme, status)
                    } else {
                        studio_button_style(theme, status)
                    }
                })
                .on_press(Message::ToggleCodePanel),
            {
                let collab_on = self.show_sidebar && self.show_collab;
                let open_pins = self.collab_pins.iter().filter(|p| !p.resolved).count();
                let ab_active = self.ab_comparison.is_some();
                let collab_lbl = if self.agent_running {
                    "AI...".to_owned()
                } else if ab_active {
                    "AI A/B!".to_owned()
                } else if open_pins > 0 {
                    format!("AI ({open_pins})")
                } else {
                    "AI".to_owned()
                };
                button(text(collab_lbl).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if ab_active {
                            accent_button_style(Color::from_rgb(0.14, 0.62, 0.68), theme, status)
                        } else if collab_on {
                            accent_button_style(Color::from_rgb(0.16, 0.54, 0.62), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press(Message::ToggleCollabPanel)
            },
        ]
        .spacing(3)
        .align_y(Alignment::Center);

        if !proj.notes.is_empty() {
            let vel_on = self.show_velocity;
            zoom_controls = zoom_controls.push(
                button(text("Vel").size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if vel_on {
                            accent_button_style(Color::from_rgb(0.26, 0.56, 0.78), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press(Message::ToggleVelocityLane),
            );
            let scale_on = self.scale_guide.is_active();
            if scale_on {
                zoom_controls = zoom_controls
                    .push(
                        button(text(self.scale_guide.root_name()).size(11))
                            .padding([3, 5])
                            .style(|theme, status| {
                                accent_button_style(
                                    Color::from_rgb(0.18, 0.54, 0.62),
                                    theme,
                                    status,
                                )
                            })
                            .on_press(Message::CycleScaleRoot),
                    )
                    .push(
                        button(text(self.scale_guide.kind.short_label()).size(11))
                            .padding([3, 5])
                            .style(|theme, status| {
                                accent_button_style(
                                    Color::from_rgb(0.18, 0.54, 0.62),
                                    theme,
                                    status,
                                )
                            })
                            .on_press(Message::CycleScaleKind),
                    );
            } else {
                zoom_controls = zoom_controls.push(
                    button(text("Scale").size(11))
                        .padding([3, 6])
                        .style(studio_button_style)
                        .on_press(Message::CycleScaleKind),
                );
            }
        }

        if !proj.automations.is_empty() {
            let auto_on = self.show_automation;
            zoom_controls = zoom_controls.push(
                button(text("Auto").size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if auto_on {
                            accent_button_style(Color::from_rgb(0.76, 0.54, 0.16), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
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

        zoom_controls = zoom_controls
            .push(Space::new().width(2))
            .push(
                button(text(audition_mode.label()).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| match audition_mode {
                        AuditionMode::TrackTimbre => {
                            accent_button_style(Color::from_rgb(0.42, 0.34, 0.74), theme, status)
                        }
                        AuditionMode::BuiltinSynth => {
                            accent_button_style(Color::from_rgb(0.28, 0.44, 0.68), theme, status)
                        }
                        AuditionMode::Off => studio_button_style(theme, status),
                    })
                    .on_press(Message::CycleAuditionMode),
            )
            .push(
                button(text(midi_label).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if midi_connected {
                            accent_button_style(Color::from_rgb(0.18, 0.56, 0.42), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press(Message::CycleMidiPort),
            )
            .push({
                let keys_on = self.musical_typing;
                let keys_lbl = if keys_on {
                    format!("Keys:C{}", self.typing_octave)
                } else {
                    "Keys".to_owned()
                };
                button(text(keys_lbl).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if keys_on {
                            accent_button_style(Color::from_rgb(0.16, 0.60, 0.46), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press(Message::ToggleMusicalTyping)
            })
            .push(
                button(text(rec_mode.label()).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| match rec_mode {
                        MidiRecordMode::Live => {
                            accent_button_style(Color::from_rgb(0.84, 0.20, 0.24), theme, status)
                        }
                        MidiRecordMode::Step => {
                            accent_button_style(Color::from_rgb(0.76, 0.44, 0.16), theme, status)
                        }
                        MidiRecordMode::Off => studio_button_style(theme, status),
                    })
                    .on_press(Message::CycleMidiRecordMode),
            )
            .push({
                let mic_active = self.mic_recorder.is_some();
                let mic_lbl = if let Some(rec) = &self.mic_recorder {
                    let secs = rec.recorded_frames() as f64 / f64::from(rec.sample_rate().max(1));
                    let pk = (rec.input_peak() * 100.0).min(100.0);
                    format!("Mic ■ {secs:.1}s ({pk:.0}%)")
                } else {
                    "Mic".to_owned()
                };
                button(text(mic_lbl).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if mic_active {
                            accent_button_style(Color::from_rgb(0.86, 0.18, 0.26), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press_maybe((!self.editing).then_some(Message::ToggleMicRecord))
            });

        if rec_mode == MidiRecordMode::Live {
            let q_label = self.quantize_grid.label();
            let ci_on = self.count_in_enabled;
            zoom_controls = zoom_controls
                .push(
                    button(text(q_label).size(11))
                        .padding([3, 6])
                        .style(studio_button_style)
                        .on_press(Message::CycleQuantizeGrid),
                )
                .push(
                    button(text(if ci_on { "1-Bar" } else { "No CI" }).size(11))
                        .padding([3, 6])
                        .style(move |theme, status| {
                            if ci_on {
                                accent_button_style(
                                    Color::from_rgb(0.20, 0.56, 0.64),
                                    theme,
                                    status,
                                )
                            } else {
                                studio_button_style(theme, status)
                            }
                        })
                        .on_press(Message::ToggleCountIn),
                );
        }

        zoom_controls = zoom_controls
            .push(Space::new().width(2))
            .push(
                button(text(if snap_on { "Snap" } else { "Free" }).size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if snap_on {
                            accent_button_style(Color::from_rgb(0.22, 0.50, 0.66), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press(Message::ToggleSnap),
            )
            .push(
                button(text("Follow").size(11))
                    .padding([3, 6])
                    .style(move |theme, status| {
                        if follow_on {
                            accent_button_style(Color::from_rgb(0.20, 0.56, 0.48), theme, status)
                        } else {
                            studio_button_style(theme, status)
                        }
                    })
                    .on_press(Message::ToggleFollow),
            )
            .push(Space::new().width(2))
            .push(
                button(text("-").size(11.5))
                    .padding([3, 6])
                    .style(studio_button_style)
                    .on_press(Message::ZoomDelta {
                        delta: -1.0,
                        anchor: 0.5,
                    }),
            )
            .push(
                button(text("Fit").size(11))
                    .padding([3, 6])
                    .style(studio_button_style)
                    .on_press(Message::ZoomFit),
            )
            .push(
                button(text("+").size(11.5))
                    .padding([3, 6])
                    .style(studio_button_style)
                    .on_press(Message::ZoomDelta {
                        delta: 1.0,
                        anchor: 0.5,
                    }),
            )
            .push(
                text(format!("{:.1}x", self.zoom))
                    .size(10.5)
                    .color(Color::from_rgb(0.66, 0.72, 0.80)),
            )
            .push(Space::new().width(2))
            .push(
                button(text("Reload").size(11))
                    .padding([3, 6])
                    .style(studio_button_style)
                    .on_press(Message::RecompileNow),
            );

        if self.loop_range.is_some() {
            zoom_controls = zoom_controls.push(
                button(text("Export Loop").size(11.5))
                    .padding([3, 8])
                    .style(studio_button_style)
                    .on_press_maybe(
                        (!self.exporting).then_some(Message::ExportWav { loop_only: true }),
                    ),
            );
        }

        let sub_bar = container(
            row![
                scrollable(track_row).width(Length::Fill).direction(
                    scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::new().width(4).scroller_width(4),
                    )
                ),
                zoom_controls,
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .padding([6, 12]),
        )
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.090, 0.100, 0.125))),
            ..Default::default()
        });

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
            .width(Length::FillPortion(3))
            .height(Length::Fill);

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
                    "Click/⌘-click/⌘-drag notes · ⌘C/⌘V copy-paste · Q quantize · Double-click empty roll to add"
                        .into()
                }
            }
        };
        let reload_note = self.last_reload_note.as_deref().unwrap_or("");
        let footer = container(
            row![
                text(loop_desc)
                    .size(11)
                    .color(Color::from_rgb(0.64, 0.70, 0.80)),
                space::horizontal(),
                text(reload_note)
                    .size(11)
                    .color(Color::from_rgb(0.48, 0.80, 0.68)),
                Space::new().width(12),
                button(
                    text(format!("{} ▾", self.audio.device_summary()))
                        .size(11)
                        .color(Color::from_rgb(0.66, 0.76, 0.88)),
                )
                .padding([1, 6])
                .style(studio_button_style)
                .on_press(Message::ToggleAudioDevicePanel),
            ]
            .align_y(Alignment::Center)
            .padding([5, 12]),
        )
        .width(Length::Fill)
        .style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgb(0.095, 0.105, 0.132))),
            ..Default::default()
        });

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
