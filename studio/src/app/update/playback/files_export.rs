//! Project open/new/recent/drag-drop, WAV/Stems/MIDI export, and audio I/O device selection handlers.

use super::super::super::*;

impl StudioApp {
    pub(super) fn update_files_export(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenDialog => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .add_filter("MaaC Score / MIDI", &["maac", "mid", "midi"])
                        .add_filter("MaaC Score", &["maac"])
                        .add_filter("Standard MIDI File", &["mid", "midi"])
                        .pick_file()
                        .await
                        .map(|f| f.path().to_path_buf())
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
                self.begin_open_project(path)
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
                self.begin_open_project(path)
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
                        self.begin_open_project(path)
                    }
                    DroppedFileKind::MidiFile => {
                        self.show_recent_picker = false;
                        self.import_midi_file(path)
                    }
                    DroppedFileKind::WavAudio => {
                        if self.project.is_some() {
                            self.update(Message::ImportWavPicked(Some(path)))
                        } else {
                            let msg = "Open or create a .maac project first, then drop a .wav file to add it as an audio clip.".to_string();
                            self.compile_error = Some(msg.clone());
                            self.last_reload_note = Some(msg);
                            Task::none()
                        }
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
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .add_filter("Standard MIDI File", &["mid", "midi"]);
                        if let Some(d) = dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.pick_file().await.map(|f| f.path().to_path_buf())
                    },
                    Message::ImportMidiPicked,
                )
            }
            Message::ImportMidiPicked(Some(path)) => self.import_midi_file(path),
            Message::ImportMidiPicked(None) => Task::none(),

            Message::NewProjectDialog => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_file_name("untitled.maac")
                        .add_filter("MaaC Score", &["maac"])
                        .save_file()
                        .await
                        .map(|f| f.path().to_path_buf())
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
                        self.last_reload_note =
                            Some(format!("Created starter project {}", path.display()));
                        self.begin_open_project(path)
                    }
                    Err(err) => {
                        self.compile_error =
                            Some(format!("Failed to create {}: {err}", path.display()));
                        Task::none()
                    }
                }
            }
            Message::NewProjectPathPicked(None) => {
                self.pending_ai_prompt = None;
                Task::none()
            }

            Message::RecompileNow => {
                if let Some(proj) = &self.project {
                    if self.agent_running {
                        self.last_reload_note =
                            Some("Wait for AI co-producer turn to finish before reloading".into());
                        return Task::none();
                    }
                    if !self.compiling {
                        self.compiling = true;
                        self.pending_watch_at = None;
                        self.pending_external_reload = false;
                        return spawn_compile(
                            proj.entry_path.clone(),
                            true,
                            true,
                            self.project_gen,
                        );
                    }
                }
                Task::none()
            }

            Message::ProjectCompiled {
                path,
                is_reload,
                force_reload,
                project_gen,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.compiling = false;
                match result {
                    Ok(data) => {
                        self.compile_error = None;
                        return self.apply_compiled_project(*data, is_reload, force_reload);
                    }
                    Err(err) => {
                        self.compile_error =
                            Some(format!("Compile failed ({}):\n{err}", path.display()));
                    }
                }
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
                        rfd::AsyncFileDialog::new()
                            .set_directory(dir)
                            .set_file_name(default_name)
                            .add_filter("WAV Audio", &["wav"])
                            .save_file()
                            .await
                            .map(|f| f.path().to_path_buf())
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
                        run_blocking(move || {
                            let started = Instant::now();
                            let plan = if muted.is_empty() {
                                proj.plan.clone()
                            } else {
                                plan_with_muted_for_export(&proj, &muted)?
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
                        })
                        .await
                        .unwrap_or_else(|_| Err("export worker panicked".into()))
                    },
                    Message::ExportFinished,
                )
            }
            Message::ExportPathPicked { path: None, .. } => Task::none(),

            Message::ExportStems { loop_only } => {
                if self.exporting {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let dir = proj.project_root.clone();
                Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_directory(dir)
                            .set_title("Choose folder for multi-track WAV stems")
                            .pick_folder()
                            .await
                            .map(|f| f.path().to_path_buf())
                    },
                    move |dir| Message::ExportStemsDirPicked { loop_only, dir },
                )
            }
            Message::ExportStemsDirPicked {
                loop_only,
                dir: Some(dir),
            } => {
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                let loop_span = if loop_only { self.loop_range } else { None };
                self.exporting = true;
                self.last_reload_note = Some(format!(
                    "Exporting {} stem(s) + master to {}...",
                    proj.tracks.len(),
                    dir.display()
                ));
                Task::perform(
                    async move {
                        run_blocking(move || {
                            let started = Instant::now();
                            let files = export_stems_to_dir(&proj, &dir, loop_span)?;
                            let secs = started.elapsed().as_secs_f64();
                            Ok(format!(
                                "Exported {} WAV stem(s) into {} in {secs:.1}s",
                                files.len(),
                                dir.file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| dir.display().to_string())
                            ))
                        })
                        .await
                        .unwrap_or_else(|_| Err("Stem export worker panicked".into()))
                    },
                    Message::ExportFinished,
                )
            }
            Message::ExportStemsDirPicked { dir: None, .. } => Task::none(),

            Message::ToggleAudioDevicePanel => {
                self.show_audio_devices = !self.show_audio_devices;
                if self.show_audio_devices {
                    self.output_devices = AudioEngine::list_output_devices();
                    self.input_devices = AudioEngine::list_input_devices();
                }
                Task::none()
            }
            Message::RefreshAudioDevices => {
                self.output_devices = AudioEngine::list_output_devices();
                self.input_devices = AudioEngine::list_input_devices();
                self.last_reload_note = Some(format!(
                    "Found {} output, {} input audio device(s)",
                    self.output_devices.len(),
                    self.input_devices.len()
                ));
                Task::none()
            }
            Message::SelectOutputDevice(choice) => {
                match self.audio.select_output_device(choice.as_deref()) {
                    Ok(summary) => {
                        self.selected_output_device = choice;
                        self.playback_error = None;
                        self.last_reload_note = Some(format!("Audio output → {summary}"));
                    }
                    Err(err) => {
                        self.playback_error = Some(format!("Audio switch failed: {err}"));
                    }
                }
                Task::none()
            }
            Message::SelectInputDevice(choice) => {
                let label = choice.as_deref().unwrap_or("System Default").to_string();
                self.selected_input_device = choice;
                self.last_reload_note = Some(format!("Audio input → {label}"));
                Task::none()
            }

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
                        rfd::AsyncFileDialog::new()
                            .set_directory(dir)
                            .set_file_name(default_name)
                            .add_filter("Standard MIDI File", &["mid"])
                            .save_file()
                            .await
                            .map(|f| f.path().to_path_buf())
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
                        run_blocking(move || {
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
                        })
                        .await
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

            _ => unreachable!("dispatched by update::playback"),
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
        self.last_reload_note = Some(format!(
            "Imported MIDI → {out_name} ({} trk, {} notes, {:.0} BPM, {}/{})",
            imported.track_count,
            imported.note_count,
            imported.bpm,
            imported.meter.0,
            imported.meter.1
        ));
        self.begin_open_project(out_path)
    }
}
