//! Project lifecycle, transport, viewport, export, timeline, and tick handlers.

use super::super::*;

impl StudioApp {
    pub(super) fn update_playback(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenDialog => Task::perform(
                async {
                    rfd::FileDialog::new()
                        .add_filter("MaaC Score / MIDI", &["maac", "mid", "midi"])
                        .add_filter("MaaC Score", &["maac"])
                        .add_filter("Standard MIDI File", &["mid", "midi"])
                        .pick_file()
                },
                Message::FilePicked,
            ),
            Message::FilePicked(Some(path)) => {
                let is_midi = path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                    e.eq_ignore_ascii_case("mid") || e.eq_ignore_ascii_case("midi")
                });
                if is_midi {
                    return self.import_midi_file(path);
                }
                self.compiling = true;
                self.compile_error = None;
                spawn_compile(path, false)
            }
            Message::FilePicked(None) => Task::none(),

            Message::ToggleRecentPicker => {
                self.show_recent_picker =
                    !self.show_recent_picker && !self.recent_projects.is_empty();
                Task::none()
            }
            Message::OpenRecentProject(path) => {
                if !path.is_file() {
                    remove_recent_project(&mut self.recent_projects, &path);
                    if self.recent_projects.is_empty() {
                        self.show_recent_picker = false;
                    }
                    let msg = format!("Recent file not found (removed): {}", path.display());
                    self.last_reload_note = Some(msg.clone());
                    if self.project.is_none() {
                        self.compile_error = Some(msg);
                    }
                    return Task::none();
                }
                self.show_recent_picker = false;
                self.compiling = true;
                self.compile_error = None;
                spawn_compile(path, false)
            }
            Message::RemoveRecentProject(path) => {
                remove_recent_project(&mut self.recent_projects, &path);
                if self.recent_projects.is_empty() {
                    self.show_recent_picker = false;
                }
                Task::none()
            }
            Message::ClearRecentProjects => {
                clear_recent_projects(&mut self.recent_projects);
                self.show_recent_picker = false;
                Task::none()
            }
            Message::FileDragHovered(path) => {
                self.drag_hover_path = Some(path);
                Task::none()
            }
            Message::FileDragLeft => {
                self.drag_hover_path = None;
                Task::none()
            }
            Message::FileDropped(path) => {
                self.drag_hover_path = None;
                match classify_dropped_file(&path) {
                    DroppedFileKind::MaacScore => {
                        self.show_recent_picker = false;
                        self.compiling = true;
                        self.compile_error = None;
                        spawn_compile(path, false)
                    }
                    DroppedFileKind::MidiFile => {
                        self.show_recent_picker = false;
                        self.import_midi_file(path)
                    }
                    DroppedFileKind::SamplerBank => {
                        if self.project.is_some() {
                            self.show_mixer = true;
                            self.update(Message::SamplerFilePicked(Some(path)))
                        } else {
                            let msg = "Open or create a .maac project first, then drop a .sf2 or .sfz file to import it.".to_string();
                            self.compile_error = Some(msg.clone());
                            self.last_reload_note = Some(msg);
                            Task::none()
                        }
                    }
                    DroppedFileKind::Unsupported => {
                        let msg = drop_action_label(&path);
                        self.last_reload_note = Some(msg.clone());
                        if self.project.is_none() {
                            self.compile_error = Some(msg);
                        }
                        Task::none()
                    }
                }
            }

            Message::ImportMidiDialog => {
                let dir = self.project.as_ref().map(|p| p.project_root.clone());
                Task::perform(
                    async move {
                        let mut dlg = rfd::FileDialog::new()
                            .add_filter("Standard MIDI File", &["mid", "midi"]);
                        if let Some(d) = dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.pick_file()
                    },
                    Message::ImportMidiPicked,
                )
            }
            Message::ImportMidiPicked(Some(path)) => self.import_midi_file(path),
            Message::ImportMidiPicked(None) => Task::none(),

            Message::NewProjectDialog => Task::perform(
                async {
                    rfd::FileDialog::new()
                        .set_file_name("untitled.maac")
                        .add_filter("MaaC Score", &["maac"])
                        .save_file()
                },
                Message::NewProjectPathPicked,
            ),

            Message::NewProjectPathPicked(Some(path)) => {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "song".into());
                let source = create_starter_project_source(&stem);
                match std::fs::write(&path, source) {
                    Ok(()) => {
                        self.compiling = true;
                        self.compile_error = None;
                        self.last_reload_note =
                            Some(format!("Created starter project {}", path.display()));
                        spawn_compile(path, false)
                    }
                    Err(err) => {
                        self.compile_error =
                            Some(format!("Failed to create {}: {err}", path.display()));
                        Task::none()
                    }
                }
            }
            Message::NewProjectPathPicked(None) => Task::none(),

            Message::RecompileNow => {
                if let Some(proj) = &self.project {
                    if !self.compiling {
                        self.compiling = true;
                        return spawn_compile(proj.entry_path.clone(), true);
                    }
                }
                Task::none()
            }

            Message::ProjectCompiled {
                path,
                is_reload,
                result,
            } => {
                self.compiling = false;
                match result {
                    Ok(data) => {
                        self.compile_error = None;
                        return self.apply_compiled_project(*data, is_reload);
                    }
                    Err(err) => {
                        self.compile_error =
                            Some(format!("Compile failed ({}):\n{err}", path.display()));
                    }
                }
                Task::none()
            }

            Message::TogglePlay => {
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                if self.count_in.is_some() {
                    self.count_in = None;
                    self.last_reload_note = Some("Count-in cancelled".into());
                    return Task::none();
                }
                if self.audio.is_playing() {
                    self.audio.set_playing(false);
                    if self.live_recorder.has_notes() {
                        return self.update(Message::CommitRecordedMidiNotes);
                    }
                } else if self.midi_record_mode == MidiRecordMode::Live && self.count_in_enabled {
                    let beats_total = proj.beats_per_bar_at(self.playhead_frame).clamp(1, 12);
                    let bpm = proj.tempo_bpm.clamp(30.0, 280.0) as f64;
                    let beat_duration = Duration::from_secs_f64(60.0 / bpm);
                    self.ensure_playback_started();
                    self.audio.sync_transport(
                        self.playhead_frame,
                        self.loop_range.map(|r| (r.start, r.end)),
                    );
                    self.audio.trigger_metronome_click(true);
                    self.count_in = Some(CountInState {
                        beats_total,
                        beats_fired: 1,
                        beat_duration,
                        next_beat_at: Instant::now() + beat_duration,
                    });
                    self.last_reload_note = Some(format!("Count-in 1/{beats_total}..."));
                } else {
                    self.ensure_playback_started();
                    self.audio.sync_transport(
                        self.playhead_frame,
                        self.loop_range.map(|r| (r.start, r.end)),
                    );
                    self.audio.set_playing(true);
                }
                Task::none()
            }

            Message::StopToStart => {
                self.count_in = None;
                self.audio.set_playing(false);
                let commit_task = if self.live_recorder.has_notes() {
                    self.update(Message::CommitRecordedMidiNotes)
                } else {
                    Task::none()
                };
                let target = self.loop_range.map_or(0, |r| r.start);
                self.seek_to(target);
                commit_task
            }

            Message::Seek(frame) => {
                self.seek_to(frame);
                Task::none()
            }

            Message::SetLoop(range) => {
                self.apply_loop(range);
                Task::none()
            }

            Message::LoopRegion(span) => {
                self.apply_loop(Some(span));
                self.seek_to(span.start);
                if self.project.is_some() && !self.audio.is_playing() {
                    self.ensure_playback_started();
                    self.audio.set_playing(true);
                }
                Task::none()
            }

            Message::ToggleLoop => {
                if self.loop_range.is_some() {
                    self.last_loop_range = self.loop_range;
                    self.apply_loop(None);
                } else if let Some(prev) = self.last_loop_range {
                    self.apply_loop(Some(prev));
                } else if let Some(proj) = &self.project {
                    let span = proj
                        .regions
                        .first()
                        .map(|r| RenderSpan {
                            start: r.start_frame,
                            end: r.end_frame,
                        })
                        .unwrap_or(RenderSpan {
                            start: 0,
                            end: proj.total_frames.max(1),
                        });
                    self.apply_loop(Some(span));
                }
                Task::none()
            }

            Message::ToggleSnap => {
                self.snap_to_bar = !self.snap_to_bar;
                Task::none()
            }

            Message::ToggleFollow => {
                self.auto_follow = !self.auto_follow;
                Task::none()
            }

            Message::ToggleWatch(on) => {
                self.auto_watch = on;
                self.pending_watch_at = None;
                Task::none()
            }

            Message::ToggleTrackVisible(idx) => {
                if let Some(vis) = self.visible_tracks.get_mut(idx) {
                    *vis = !*vis;
                }
                Task::none()
            }

            Message::ToggleTrackMute(idx) => {
                if let Some(name) = self
                    .project
                    .as_ref()
                    .and_then(|p| p.tracks.get(idx))
                    .map(|t| t.name.clone())
                {
                    if !self.muted_tracks.remove(&name) {
                        self.muted_tracks.insert(name);
                    }
                    self.apply_live_mutes();
                }
                Task::none()
            }

            Message::ToggleTrackSolo(idx) => {
                if let Some(name) = self
                    .project
                    .as_ref()
                    .and_then(|p| p.tracks.get(idx))
                    .map(|t| t.name.clone())
                {
                    if !self.solo_tracks.remove(&name) {
                        self.solo_tracks.insert(name);
                    }
                    self.apply_live_mutes();
                }
                Task::none()
            }

            Message::ClearSoloMute => {
                if !self.muted_tracks.is_empty() || !self.solo_tracks.is_empty() {
                    self.muted_tracks.clear();
                    self.solo_tracks.clear();
                    self.apply_live_mutes();
                }
                Task::none()
            }

            Message::ToggleMixer => {
                self.show_mixer = !self.show_mixer;
                if self.show_mixer && self.selected_node_id.is_none() {
                    if let Some(proj) = &self.project {
                        self.selected_node_id = proj
                            .mixer_nodes
                            .iter()
                            .find(|n| n.category == NodeCategory::Effect)
                            .or_else(|| proj.mixer_nodes.first())
                            .map(|n| n.id.clone());
                    }
                }
                self.refresh_code_cache();
                Task::none()
            }

            Message::SelectMixerNode(id) => {
                self.selected_node_id = id;
                self.edit_error = None;
                self.refresh_code_cache();
                Task::none()
            }

            Message::ToggleCodePanel => {
                self.show_code = !self.show_code;
                if self.show_code {
                    self.refresh_code_cache();
                }
                Task::none()
            }

            Message::SelectCodeTab(tab) => {
                self.code_tab = tab;
                self.show_code = true;
                self.refresh_code_cache();
                Task::none()
            }

            Message::ToggleCodeFocused => {
                self.code_focused_only = !self.code_focused_only;
                Task::none()
            }

            Message::GainChanged(g) => {
                self.audio.set_gain(g);
                Task::none()
            }

            Message::ZoomDelta { delta, anchor } => {
                let old_zoom = self.zoom;
                let factor = if delta > 0.0 {
                    1.18_f32
                } else {
                    1.0 / 1.18_f32
                };
                let new_zoom = (old_zoom * factor).clamp(1.0, 40.0);
                let old_vis = 1.0 / old_zoom;
                let new_vis = 1.0 / new_zoom;
                let cursor_frac = self.scroll + anchor * old_vis;
                self.zoom = new_zoom;
                self.scroll = (cursor_frac - anchor * new_vis).clamp(0.0, (1.0 - new_vis).max(0.0));
                Task::none()
            }

            Message::ZoomFit => {
                self.zoom = 1.0;
                self.scroll = 0.0;
                Task::none()
            }

            Message::PanDelta(delta) => {
                let vis = 1.0 / self.zoom.max(1.0);
                self.scroll = (self.scroll + delta * vis).clamp(0.0, (1.0 - vis).max(0.0));
                Task::none()
            }

            Message::ScrollChanged(val) => {
                let vis = 1.0 / self.zoom.max(1.0);
                self.scroll = val.clamp(0.0, (1.0 - vis).max(0.0));
                Task::none()
            }

            Message::ExportWav { loop_only } => {
                if self.exporting {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let stem = proj
                    .entry_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "export".into());
                let default_name = if loop_only {
                    format!("{stem}-loop.wav")
                } else {
                    format!("{stem}.wav")
                };
                let dir = proj.project_root.clone();
                Task::perform(
                    async move {
                        rfd::FileDialog::new()
                            .set_directory(dir)
                            .set_file_name(default_name)
                            .add_filter("WAV Audio", &["wav"])
                            .save_file()
                    },
                    move |path| Message::ExportPathPicked { loop_only, path },
                )
            }

            Message::ExportPathPicked {
                loop_only,
                path: Some(path),
            } => {
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                let muted = self.effective_muted_nodes(&proj);
                let limits = proj.limits;
                let loop_span = if loop_only { self.loop_range } else { None };
                let rate = proj.sample_rate_hz;
                self.exporting = true;
                self.last_reload_note = Some(format!(
                    "Exporting {}...",
                    path.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string())
                ));
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let plan = if muted.is_empty() {
                                proj.plan.clone()
                            } else {
                                proj.plan_with_muted(&muted)?
                            };
                            let stats = match loop_span {
                                Some(span) => {
                                    let end = span.end.min(plan.output().total_frames);
                                    let range = FrameRange::new(span.start, end);
                                    render_wav_to_path_artifact_range_with_limits(
                                        &plan,
                                        &path,
                                        WavFormat::Float32,
                                        true,
                                        range,
                                        &limits,
                                    )
                                }
                                None => render_wav_to_path_artifact_with_limits(
                                    &plan,
                                    &path,
                                    WavFormat::Float32,
                                    true,
                                    &limits,
                                ),
                            }
                            .map_err(|e| format!("Export failed: {e}"))?;
                            let secs = started.elapsed().as_secs_f64();
                            let name = path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            Ok(format!(
                                "Exported {name} ({}) in {secs:.1}s",
                                format_time(stats.frames, rate)
                            ))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("export worker panicked".into()))
                    },
                    Message::ExportFinished,
                )
            }
            Message::ExportPathPicked { path: None, .. } => Task::none(),

            Message::ExportMidi => {
                if self.exporting {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let stem = proj
                    .entry_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "export".into());
                let default_name = format!("{stem}.mid");
                let dir = proj.project_root.clone();
                Task::perform(
                    async move {
                        rfd::FileDialog::new()
                            .set_directory(dir)
                            .set_file_name(default_name)
                            .add_filter("Standard MIDI File", &["mid"])
                            .save_file()
                    },
                    Message::ExportMidiPathPicked,
                )
            }
            Message::ExportMidiPathPicked(Some(path)) => {
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                self.exporting = true;
                let display_name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.last_reload_note = Some(format!("Exporting {display_name}..."));
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let summary = export_project_to_midi(&proj)?;
                            std::fs::write(&path, &summary.bytes)
                                .map_err(|e| format!("MIDI write failed: {e}"))?;
                            let name = path
                                .file_name()
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            let mut parts = vec![format!("{} trk", summary.track_count)];
                            if summary.note_count > 0 {
                                parts.push(format!("{} notes", summary.note_count));
                            }
                            if summary.hit_count > 0 {
                                parts.push(format!("{} hits", summary.hit_count));
                            }
                            if summary.interchange_losses > 0 {
                                parts.push(format!("{} §25 notices", summary.interchange_losses));
                            }
                            Ok(format!("Exported {name} ({})", parts.join(", ")))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("MIDI export worker panicked".into()))
                    },
                    Message::ExportFinished,
                )
            }
            Message::ExportMidiPathPicked(None) => Task::none(),

            Message::ExportFinished(res) => {
                self.exporting = false;
                match res {
                    Ok(msg) => self.last_reload_note = Some(msg),
                    Err(err) => self.playback_error = Some(err),
                }
                Task::none()
            }

            Message::RunAnalysis => {
                if self.analyzing {
                    return Task::none();
                }
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                self.analyzing = true;
                self.analysis_error = None;
                let muted = self.effective_muted_nodes(&proj);
                let meter = proj.meter.clone();
                let limits = proj.limits;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let plan = if muted.is_empty() {
                                proj.plan.clone()
                            } else {
                                proj.plan_with_muted(&muted)?
                            };
                            run_analysis(plan, meter, limits)
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("analysis worker panicked".into()))
                    },
                    Message::AnalysisFinished,
                )
            }

            Message::AnalysisFinished(res) => {
                self.analyzing = false;
                match res {
                    Ok(summary) => {
                        self.analysis = Some(summary);
                        self.analysis_error = None;
                    }
                    Err(err) => {
                        self.analysis_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::ToggleSidebar => {
                self.show_sidebar = !self.show_sidebar;
                Task::none()
            }

            Message::ToggleMetronome => {
                let next = !self.audio.metronome_enabled();
                self.audio.set_metronome_enabled(next);
                if next {
                    self.audio.sync_transport(
                        self.playhead_frame,
                        self.loop_range.map(|r| (r.start, r.end)),
                    );
                }
                Task::none()
            }

            Message::ToggleCountIn => {
                self.count_in_enabled = !self.count_in_enabled;
                if !self.count_in_enabled {
                    self.count_in = None;
                }
                self.last_reload_note = Some(if self.count_in_enabled {
                    "Recording count-in: 1 bar".into()
                } else {
                    "Recording count-in: Off".into()
                });
                Task::none()
            }

            Message::ToggleVelocityLane => {
                self.show_velocity = !self.show_velocity;
                Task::none()
            }

            Message::CycleScaleKind => {
                self.scale_guide.kind = self.scale_guide.kind.next();
                self.last_reload_note = Some(if self.scale_guide.is_active() {
                    format!(
                        "Scale guide: {} {} (double-click snaps to scale)",
                        self.scale_guide.root_name(),
                        self.scale_guide.kind.short_label()
                    )
                } else {
                    "Scale guide: Off".into()
                });
                Task::none()
            }

            Message::CycleScaleRoot => {
                self.scale_guide.root = (self.scale_guide.root + 1) % 12;
                if self.scale_guide.is_active() {
                    self.last_reload_note = Some(format!(
                        "Scale guide: {} {}",
                        self.scale_guide.root_name(),
                        self.scale_guide.kind.short_label()
                    ));
                }
                Task::none()
            }

            Message::ToggleMusicalTyping => {
                self.musical_typing = !self.musical_typing;
                if !self.musical_typing {
                    // Release any currently held typing notes cleanly.
                    let held: Vec<u8> = self.typing_held_keys.drain().map(|(_, m)| m).collect();
                    let now_frame = self.playhead_frame;
                    for midi in held {
                        self.audio.preview_handle().midi_note_off(midi);
                        if self.midi_record_mode == MidiRecordMode::Live {
                            self.live_recorder.on_note_off(midi, now_frame);
                        }
                    }
                    self.midi_last_note = None;
                    self.last_reload_note = Some("Musical Typing: Off".into());
                } else {
                    self.last_reload_note = Some(format!(
                        "Musical Typing ON (C{}): A–L white · W E T Y U O P black · Z/X octave · Esc exit",
                        self.typing_octave
                    ));
                }
                Task::none()
            }

            Message::ShiftTypingOctave(delta) => {
                let next = (self.typing_octave + delta).clamp(1, 6);
                if next != self.typing_octave {
                    self.typing_octave = next;
                    self.last_reload_note = Some(format!("Musical Typing octave → C{next}"));
                }
                Task::none()
            }

            Message::MusicalKeyDown(ch) => {
                let key = ch.to_ascii_lowercase();
                if self.typing_held_keys.contains_key(&key) {
                    return Task::none(); // Ignore OS key-repeat while held
                }
                let Some(midi) = musical_typing_key_to_midi(key, self.typing_octave) else {
                    return Task::none();
                };
                self.typing_held_keys.insert(key, midi);
                self.midi_last_note = Some(midi);
                let velocity = 0.80_f32;
                match self.audition_mode {
                    AuditionMode::TrackTimbre => {
                        self.audition_note_on_track(None, midi, velocity, true);
                    }
                    AuditionMode::BuiltinSynth => {
                        self.audio.preview_handle().midi_note_on(midi, velocity);
                    }
                    AuditionMode::Off => {}
                }
                match self.midi_record_mode {
                    MidiRecordMode::Live if self.audio.is_playing() => {
                        self.live_recorder
                            .on_note_on(midi, velocity, self.playhead_frame);
                    }
                    MidiRecordMode::Step if !self.editing => {
                        if let Some(proj) = &self.project {
                            let insert_frame = self.playhead_frame;
                            let step_frames = proj
                                .bars
                                .windows(2)
                                .find(|w| w[0].frame <= insert_frame && insert_frame < w[1].frame)
                                .or_else(|| proj.bars.windows(2).next())
                                .map(|w| {
                                    let dq = (w[1].score_q - w[0].score_q).max(0.25);
                                    ((w[1].frame.saturating_sub(w[0].frame)) as f64 / dq).round()
                                        as u64
                                })
                                .unwrap_or_else(|| (proj.sample_rate_hz as u64) / 2)
                                .max(1);
                            let next_frame = (insert_frame + step_frames)
                                .min(proj.total_frames.saturating_sub(1));
                            self.seek_to(next_frame);
                            return self.update(Message::AddNoteAt {
                                frame: insert_frame,
                                midi_pitch: i32::from(midi),
                            });
                        }
                    }
                    _ => {}
                }
                Task::none()
            }

            Message::MusicalKeyUp(ch) => {
                let key = ch.to_ascii_lowercase();
                if let Some(midi) = self.typing_held_keys.remove(&key) {
                    if self.midi_last_note == Some(midi) {
                        self.midi_last_note = None;
                    }
                    self.audio.preview_handle().midi_note_off(midi);
                    if self.midi_record_mode == MidiRecordMode::Live {
                        self.live_recorder.on_note_off(midi, self.playhead_frame);
                    }
                }
                Task::none()
            }

            Message::CycleAuditionMode => {
                self.audition_mode = self.audition_mode.next();
                self.audio
                    .set_midi_direct_synth(self.audition_mode == AuditionMode::BuiltinSynth);
                if !self.audition_mode.is_enabled() {
                    self.audio.preview_handle().midi_all_notes_off();
                }
                self.last_reload_note = Some(format!("Audition: {}", self.audition_mode.label()));
                Task::none()
            }

            Message::CycleMidiPort => {
                self.midi_ports = MidiInputManager::list_ports().unwrap_or_default();
                if self.midi_ports.is_empty() {
                    self.midi.disconnect();
                    self.midi_port_idx = None;
                    self.midi_last_note = None;
                    self.last_reload_note = Some("No MIDI input devices found".into());
                    return Task::none();
                }
                let next_idx = match self.midi_port_idx {
                    None => Some(0),
                    Some(i) if i + 1 < self.midi_ports.len() => Some(i + 1),
                    Some(_) => None,
                };
                match next_idx {
                    Some(idx) => {
                        self.audio.set_midi_direct_synth(
                            self.audition_mode == AuditionMode::BuiltinSynth,
                        );
                        match self.midi.connect(Some(idx), self.audio.preview_handle()) {
                            Ok(name) => {
                                self.midi_port_idx = Some(idx);
                                self.last_reload_note = Some(format!("MIDI connected: {name}"));
                            }
                            Err(err) => {
                                self.midi_port_idx = None;
                                self.edit_error = Some(err);
                            }
                        }
                    }
                    None => {
                        self.midi.disconnect();
                        self.midi_port_idx = None;
                        self.midi_record_mode = MidiRecordMode::Off;
                        self.midi_last_note = None;
                        self.audio.preview_handle().midi_all_notes_off();
                        self.last_reload_note = Some("MIDI disconnected".into());
                        if self.live_recorder.has_notes() {
                            return self.update(Message::CommitRecordedMidiNotes);
                        }
                    }
                }
                Task::none()
            }

            Message::CycleMidiRecordMode => {
                let prev = self.midi_record_mode;
                self.midi_record_mode = prev.next();
                if prev == MidiRecordMode::Live && self.live_recorder.has_notes() {
                    return self.update(Message::CommitRecordedMidiNotes);
                }
                if self.midi_record_mode != MidiRecordMode::Off
                    && self.midi.connected_port_name().is_none()
                {
                    self.midi_ports = MidiInputManager::list_ports().unwrap_or_default();
                    if !self.midi_ports.is_empty() {
                        self.audio.set_midi_direct_synth(
                            self.audition_mode == AuditionMode::BuiltinSynth,
                        );
                        match self.midi.connect(Some(0), self.audio.preview_handle()) {
                            Ok(name) => {
                                self.midi_port_idx = Some(0);
                                self.last_reload_note = Some(format!(
                                    "{} armed ({name})",
                                    self.midi_record_mode.label()
                                ));
                            }
                            Err(err) => {
                                self.edit_error = Some(err);
                            }
                        }
                    } else {
                        self.last_reload_note = Some(match self.midi_record_mode {
                            MidiRecordMode::Live => {
                                "Live MIDI overdub armed — connect a MIDI keyboard & press Play"
                                    .into()
                            }
                            MidiRecordMode::Step => {
                                "MIDI step-input armed — connect a MIDI keyboard".into()
                            }
                            MidiRecordMode::Off => "MIDI recording off".into(),
                        });
                    }
                } else {
                    self.last_reload_note = Some(match self.midi_record_mode {
                        MidiRecordMode::Live => {
                            "Live MIDI overdub armed — press Play (Space) to record".into()
                        }
                        MidiRecordMode::Step => {
                            "MIDI step-input armed — play notes to advance beat-by-beat".into()
                        }
                        MidiRecordMode::Off => "MIDI recording off".into(),
                    });
                }
                Task::none()
            }

            Message::CycleQuantizeGrid => {
                self.quantize_grid = self.quantize_grid.next();
                self.last_reload_note =
                    Some(format!("MIDI Quantize: {}", self.quantize_grid.label()));
                Task::none()
            }

            Message::Timeline(action) => match action {
                TimelineAction::Seek(frame) => self.update(Message::Seek(frame)),
                TimelineAction::SetLoop(range) => self.update(Message::SetLoop(range)),
                TimelineAction::LoopRegion(span) => self.update(Message::LoopRegion(span)),
                TimelineAction::SelectNote(addr) => self.update(Message::SelectNote(addr)),
                TimelineAction::ToggleSelectNote(addr) => {
                    self.update(Message::ToggleSelectNote(addr))
                }
                TimelineAction::SelectNotesBox(addrs) => {
                    self.update(Message::SelectNotesBox(addrs))
                }
                TimelineAction::AddNoteAt { frame, midi_pitch } => {
                    self.update(Message::AddNoteAt { frame, midi_pitch })
                }
                TimelineAction::SelectHit(addr) => self.update(Message::SelectHit(Some(addr))),
                TimelineAction::DragHitVelocity {
                    source_path,
                    velocity,
                } => self.update(Message::ApplyNoteEdit {
                    source_path,
                    edit: NoteEdit::SetVelocity(velocity),
                }),
                TimelineAction::AddHitAt { frame, velocity } => {
                    self.update(Message::AddHitAt { frame, velocity })
                }
                TimelineAction::SelectAutoPoint {
                    lane_idx,
                    point_idx,
                } => self.update(Message::SelectAutoPoint {
                    lane_idx,
                    point_idx,
                }),
                TimelineAction::DragAutoPointValue {
                    lane_idx,
                    point_idx,
                    value,
                } => self.update(Message::ApplyAutoPointEdit {
                    lane_idx,
                    point_idx,
                    value: Some(value),
                    shape: None,
                }),
                TimelineAction::AddAutoPoint {
                    lane_idx,
                    frame,
                    value,
                } => self.update(Message::AddAutoPoint {
                    lane_idx,
                    frame,
                    value,
                }),
                TimelineAction::DragNotePitch {
                    source_path,
                    delta_semitones,
                } => {
                    if self.selected_notes.len() > 1 {
                        return self.update(Message::ApplyBatchNoteEdit(
                            BatchNoteEdit::ShiftPitchSemitones(delta_semitones),
                        ));
                    }
                    let cur_midi = self
                        .project
                        .as_ref()
                        .and_then(|proj| inspect_note_in_bundle(&proj.bundle, &source_path))
                        .and_then(|info| info.pitch_midi);
                    if let Some(midi) = cur_midi {
                        self.update(Message::ApplyNoteEdit {
                            source_path,
                            edit: NoteEdit::SetPitchMidi(midi + delta_semitones),
                        })
                    } else {
                        Task::none()
                    }
                }
                TimelineAction::DragNoteTiming {
                    source_path,
                    delta_quarter_16ths,
                } => {
                    if self.selected_notes.len() > 1 {
                        return self.update(Message::ApplyBatchNoteEdit(
                            BatchNoteEdit::ShiftAtQuarter16ths(delta_quarter_16ths),
                        ));
                    }
                    self.update(Message::ApplyNoteEdit {
                        source_path,
                        edit: NoteEdit::ShiftAtQuarter16ths(delta_quarter_16ths),
                    })
                }
                TimelineAction::DragNoteDuration {
                    source_path,
                    delta_quarter_16ths,
                } => {
                    if self.selected_notes.len() > 1 {
                        return self.update(Message::ApplyBatchNoteEdit(
                            BatchNoteEdit::ShiftDurQuarter16ths(delta_quarter_16ths),
                        ));
                    }
                    self.update(Message::ApplyNoteEdit {
                        source_path,
                        edit: NoteEdit::ShiftDurQuarter16ths(delta_quarter_16ths),
                    })
                }
                TimelineAction::DragNoteVelocity {
                    source_path,
                    velocity,
                    track_idx,
                    midi,
                } => {
                    let track_name = self
                        .project
                        .as_ref()
                        .and_then(|p| p.tracks.get(track_idx))
                        .map(|t| t.name.clone());
                    self.audition_note_on_track(track_name, midi, velocity, false);
                    self.update(Message::ApplyNoteEdit {
                        source_path,
                        edit: NoteEdit::SetVelocity(velocity),
                    })
                }
                TimelineAction::Zoom { delta, anchor } => {
                    self.update(Message::ZoomDelta { delta, anchor })
                }
                TimelineAction::Pan(delta) => self.update(Message::PanDelta(delta)),
                TimelineAction::JumpToPin(pin_id) => self.update(Message::JumpToReviewPin(pin_id)),
                TimelineAction::AuditionPitch {
                    track_idx,
                    midi,
                    velocity,
                } => {
                    let track_name = track_idx.and_then(|idx| {
                        self.project
                            .as_ref()
                            .and_then(|p| p.tracks.get(idx))
                            .map(|t| t.name.clone())
                    });
                    self.audition_note_on_track(track_name, midi, velocity, false);
                    Task::none()
                }
            },

            Message::Tick => {
                // 0. Advance 1-bar recording count-in if active.
                if let Some(mut ci) = self.count_in {
                    let now = Instant::now();
                    if now >= ci.next_beat_at {
                        if ci.beats_fired < ci.beats_total {
                            self.audio.trigger_metronome_click(false);
                            ci.beats_fired += 1;
                            ci.next_beat_at += ci.beat_duration;
                            self.count_in = Some(ci);
                            self.last_reload_note =
                                Some(format!("Count-in {}/{}...", ci.beats_fired, ci.beats_total));
                        } else {
                            self.count_in = None;
                            self.ensure_playback_started();
                            self.audio.sync_transport(
                                self.playhead_frame,
                                self.loop_range.map(|r| (r.start, r.end)),
                            );
                            self.audio.set_playing(true);
                            self.last_reload_note = Some("Recording live MIDI...".into());
                        }
                    }
                }

                // 1. Poll session & playback status.
                if let Some(session) = &self.session {
                    let s = session.status();
                    self.checkpoint_frame = s.last_checkpoint;
                    self.checkpoint_count = s.checkpoints;
                    self.worker_busy = s.busy;
                }
                let mut playback_ended = false;
                if let Some(playback) = &self.playback {
                    let st = playback.status();
                    self.playhead_frame = st.position;
                    self.underruns = st.underruns;
                    self.stale = st.stale;
                    self.approximate = st.approximate;
                    self.playback_error = st.last_error;
                    if st.ended && self.audio.is_playing() {
                        self.audio.set_playing(false);
                        playback_ended = true;
                    }
                }
                self.peaks = self.audio.peaks();

                // 1a. Drain live MIDI keyboard events (audio-clock-stamped on the MIDI thread).
                let mut midi_step_note: Option<u8> = None;
                let playing_now = self.audio.is_playing();
                for timed in self.midi.drain_events() {
                    match timed.event {
                        MidiEvent::NoteOn { midi, velocity, .. } => {
                            self.midi_last_note = Some(midi);
                            if self.audition_mode == AuditionMode::TrackTimbre {
                                self.audition_note_on_track(None, midi, velocity, true);
                            }
                            match self.midi_record_mode {
                                MidiRecordMode::Step => {
                                    if midi_step_note.is_none() {
                                        midi_step_note = Some(midi);
                                    }
                                }
                                MidiRecordMode::Live if playing_now => {
                                    self.live_recorder.on_note_on(
                                        midi,
                                        velocity,
                                        timed.audio_frame,
                                    );
                                }
                                _ => {}
                            }
                        }
                        MidiEvent::NoteOff { midi, .. } => {
                            if self.midi_last_note == Some(midi) {
                                self.midi_last_note = None;
                            }
                            if self.midi_record_mode == MidiRecordMode::Live {
                                self.live_recorder.on_note_off(midi, timed.audio_frame);
                            }
                        }
                        MidiEvent::AllNotesOff => {
                            self.midi_last_note = None;
                            if self.midi_record_mode == MidiRecordMode::Live {
                                self.live_recorder.on_all_notes_off(timed.audio_frame);
                            }
                        }
                    }
                }
                if self.live_recorder.has_notes() {
                    self.live_recorded_preview =
                        self.live_recorder.preview_notes(self.playhead_frame);
                } else if !self.live_recorded_preview.is_empty() {
                    self.live_recorded_preview.clear();
                }
                if playback_ended && self.live_recorder.has_notes() {
                    return self.update(Message::CommitRecordedMidiNotes);
                }
                if let Some(midi) = midi_step_note {
                    if !self.editing {
                        if let Some(proj) = &self.project {
                            let insert_frame = self.playhead_frame;
                            let step_frames = proj
                                .bars
                                .windows(2)
                                .find(|w| w[0].frame <= insert_frame && insert_frame < w[1].frame)
                                .or_else(|| proj.bars.windows(2).next())
                                .map(|w| {
                                    let dq = (w[1].score_q - w[0].score_q).max(0.25);
                                    ((w[1].frame.saturating_sub(w[0].frame)) as f64 / dq).round()
                                        as u64
                                })
                                .unwrap_or_else(|| (proj.sample_rate_hz as u64) / 2)
                                .max(1);
                            let next_frame = (insert_frame + step_frames)
                                .min(proj.total_frames.saturating_sub(1));
                            self.seek_to(next_frame);
                            return self.update(Message::AddNoteAt {
                                frame: insert_frame,
                                midi_pitch: i32::from(midi),
                            });
                        }
                    }
                }

                // 1b. Pump hosted plugin main-thread callbacks & floating Cocoa UI windows.
                let poll_res = self
                    .host_rack
                    .try_lock()
                    .ok()
                    .map(|mut rack| rack.poll_main_thread());
                if let Some((any_ui_open, changed)) = poll_res {
                    if changed {
                        self.refresh_plugin_slots();
                    } else if any_ui_open {
                        self.plugin_ui_sync_tick = self.plugin_ui_sync_tick.wrapping_add(1);
                        if self.plugin_ui_sync_tick.is_multiple_of(6) {
                            self.refresh_plugin_slots();
                        }
                    }
                }

                // 2. Auto-follow playhead when zoomed in and playing.
                if self.auto_follow && self.audio.is_playing() && self.zoom > 1.01 {
                    if let Some(proj) = &self.project {
                        let total = proj.total_frames.max(1) as f32;
                        let pos_frac = self.playhead_frame as f32 / total;
                        let vis = 1.0 / self.zoom;
                        let max_scroll = (1.0 - vis).max(0.0);
                        if pos_frac < self.scroll || pos_frac > self.scroll + vis * 0.88 {
                            self.scroll = (pos_frac - vis * 0.12).clamp(0.0, max_scroll);
                        }
                    }
                }

                // 3. Poll project file watcher (debounced, suppressing our own saves).
                if self.auto_watch {
                    let suppress = self
                        .last_self_save
                        .is_some_and(|t| t.elapsed() < SELF_SAVE_SUPPRESS);
                    if let Some(watcher) = &self.watcher {
                        if let Some(at) = watcher.poll_latest() {
                            if !suppress {
                                self.pending_watch_at = Some(at);
                            }
                        }
                    }
                    if suppress {
                        self.pending_watch_at = None;
                    } else if let Some(at) = self.pending_watch_at {
                        if at.elapsed() >= WATCH_DEBOUNCE && !self.compiling && !self.editing {
                            self.pending_watch_at = None;
                            if let Some(proj) = &self.project {
                                self.compiling = true;
                                return spawn_compile(proj.entry_path.clone(), true);
                            }
                        }
                    }
                }
                Task::none()
            }
            _ => unreachable!("handled by domain update dispatcher"),
        }
    }

    fn import_midi_file(&mut self, midi_path: PathBuf) -> Task<Message> {
        let bytes = match std::fs::read(&midi_path) {
            Ok(b) => b,
            Err(err) => {
                self.compile_error = Some(format!("Failed to read {}: {err}", midi_path.display()));
                return Task::none();
            }
        };
        let stem = midi_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "midi_import".into());
        let imported = match midi_bytes_to_maac_source(&bytes, &stem) {
            Ok(r) => r,
            Err(err) => {
                self.compile_error = Some(format!("MIDI import failed: {err}"));
                return Task::none();
            }
        };
        let parent = midi_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut out_path = parent.join(format!("{stem}.maac"));
        if out_path.exists() {
            let mut suffix = 1usize;
            loop {
                let candidate = if suffix == 1 {
                    parent.join(format!("{stem}-imported.maac"))
                } else {
                    parent.join(format!("{stem}-imported-{suffix}.maac"))
                };
                if !candidate.exists() {
                    out_path = candidate;
                    break;
                }
                suffix += 1;
            }
        }
        if let Err(err) = std::fs::write(&out_path, &imported.source) {
            self.compile_error = Some(format!("Failed to write {}: {err}", out_path.display()));
            return Task::none();
        }
        let out_name = out_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| out_path.display().to_string());
        self.compiling = true;
        self.compile_error = None;
        self.last_reload_note = Some(format!(
            "Imported MIDI → {out_name} ({} trk, {} notes, {:.0} BPM, {}/{})",
            imported.track_count,
            imported.note_count,
            imported.bpm,
            imported.meter.0,
            imported.meter.1
        ));
        spawn_compile(out_path, false)
    }
}
