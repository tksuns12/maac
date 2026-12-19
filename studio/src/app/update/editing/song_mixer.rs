//! Mixer parameter, clipboard/quantize, tempo/region, arrangement, track, native FX, and MIDI recording handlers.

use super::super::super::*;

impl StudioApp {
    pub(super) fn update_editing_song_mixer(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NodeParamDraft {
                node_id,
                param_name,
                value,
            } => {
                if let Some(pb) = &self.playback {
                    pb.set_live_param(node_id.clone(), param_name.clone(), f64::from(value));
                }
                self.param_drafts.insert((node_id, param_name), value);
                Task::none()
            }

            Message::CommitNodeParam {
                node_id,
                param_name,
            } => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(value) = self
                    .param_drafts
                    .get(&(node_id.clone(), param_name.clone()))
                    .copied()
                else {
                    return Task::none();
                };
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(param) = proj
                    .mixer_nodes
                    .iter()
                    .find(|n| n.id == node_id)
                    .and_then(|n| n.params.iter().find(|p| p.name == param_name))
                else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let unit = param.unit;
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = apply_node_param_edit(
                                &bundle,
                                &node_id,
                                &param_name,
                                unit,
                                value,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("node param edit worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::ResetNodeParam {
                node_id,
                param_name,
            } => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                self.param_drafts
                    .remove(&(node_id.clone(), param_name.clone()));
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = apply_node_param_reset(
                                &bundle,
                                &node_id,
                                &param_name,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("node param reset worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::CopySelectedNotes => {
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                if self.selected_notes.is_empty() {
                    return Task::none();
                }
                let mut picked: Vec<(f64, f64, i32, f32)> = proj
                    .notes
                    .iter()
                    .filter(|n| self.selected_notes.contains(&n.address))
                    .map(|n| {
                        let on_q = proj.frame_to_score_q(n.on_frame);
                        let off_q = proj.frame_to_score_q(n.off_frame);
                        let dur_q = (off_q - on_q).max(0.25);
                        (
                            on_q,
                            dur_q,
                            n.midi_pitch.round() as i32,
                            n.velocity.clamp(0.05, 1.0),
                        )
                    })
                    .collect();
                if picked.is_empty() {
                    return Task::none();
                }
                picked.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
                let origin_q = picked[0].0;
                self.note_clipboard = picked
                    .into_iter()
                    .map(|(on_q, dur_q, midi, velocity)| CopiedNote {
                        offset_q: (on_q - origin_q).max(0.0),
                        dur_q,
                        midi,
                        velocity,
                    })
                    .collect();
                self.last_reload_note = Some(format!(
                    "Copied {} note(s) — press ⌘V to paste at playhead",
                    self.note_clipboard.len()
                ));
                Task::none()
            }

            Message::PasteNotesAtPlayhead => {
                if self.note_clipboard.is_empty() || self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let Some(track_name) = self.active_note_track_name() else {
                    self.edit_error = Some("No melodic track available for paste".into());
                    return Task::none();
                };
                let base_q = proj.frame_to_score_q(self.playhead_frame);
                let batch: Vec<BatchInsertNote> = self
                    .note_clipboard
                    .iter()
                    .map(|n| BatchInsertNote {
                        score_q: base_q + n.offset_q,
                        dur_q: n.dur_q,
                        midi_pitch: n.midi,
                        velocity: n.velocity,
                    })
                    .collect();
                let count = batch.len();
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                self.last_reload_note = Some(format!("Pasting {count} note(s)..."));
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, _, summary) = add_notes_batch_at_score_pos(
                                &bundle,
                                &track_name,
                                &batch,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("paste worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: summary.replace("Recorded", "Pasted"),
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::QuantizeSelectedNotes => {
                if self.selected_notes.is_empty() || self.is_edit_blocked() {
                    return Task::none();
                }
                let subdiv = match self.quantize_grid {
                    QuantizeGrid::Quarter => 1,
                    QuantizeGrid::Eighth => 2,
                    QuantizeGrid::Sixteenth | QuantizeGrid::Free => 4,
                };
                self.update(Message::ApplyBatchNoteEdit(BatchNoteEdit::QuantizeAt(
                    subdiv,
                )))
            }

            Message::StepBpm(delta) => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let target_bpm = (proj.tempo_bpm + delta).clamp(30.0, 280.0);
                self.spawn_bpm_update(target_bpm)
            }

            Message::OpenBpmEditor => {
                if let Some(proj) = &self.project {
                    self.bpm_edit_draft = Some(format!("{:.0}", proj.tempo_bpm.round()));
                }
                Task::none()
            }

            Message::BpmInputChanged(val) => {
                self.bpm_edit_draft = Some(val);
                Task::none()
            }

            Message::CancelBpmEditor => {
                self.bpm_edit_draft = None;
                Task::none()
            }

            Message::CommitBpmInput => {
                let Some(raw) = self.bpm_edit_draft.take() else {
                    return Task::none();
                };
                match raw.trim().parse::<f32>() {
                    Ok(bpm) if bpm.is_finite() => self.spawn_bpm_update(bpm.clamp(30.0, 280.0)),
                    _ => {
                        self.edit_error = Some(format!("Invalid BPM value: `{raw}`"));
                        Task::none()
                    }
                }
            }

            Message::RegionNameDraftChanged(s) => {
                self.region_name_draft = s;
                Task::none()
            }

            Message::AddRegionFromLoop => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let (start_q, end_q) = if let Some(span) = self.loop_range {
                    (
                        proj.frame_to_score_q(span.start),
                        proj.frame_to_score_q(span.end),
                    )
                } else {
                    let s = proj.frame_to_score_q(self.playhead_frame);
                    let bar_q = proj.beats_per_bar_at(self.playhead_frame) as f64;
                    (s, s + bar_q * 4.0)
                };
                let label = if self.region_name_draft.trim().is_empty() {
                    format!("Section {}", proj.regions.len() + 1)
                } else {
                    self.region_name_draft.trim().to_owned()
                };
                self.region_name_draft.clear();
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = add_region_to_project(
                                &bundle,
                                start_q,
                                end_q,
                                &label,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("region add worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::DeleteRegion(region_id) => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = delete_region_from_project(
                                &bundle,
                                &region_id,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("region delete worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::ToggleTrackPicker => {
                self.show_track_picker = !self.show_track_picker;
                if self.show_track_picker {
                    self.show_sidebar = true;
                    self.sidebar_tab = SidebarTab::Inspect;
                    self.show_collab = false;
                }
                Task::none()
            }

            Message::AddStdlibTrack(preset) => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.show_track_picker = false;
                self.editing = true;
                self.edit_error = None;
                self.last_reload_note = Some(format!("Adding {} track...", preset.label));
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, node_id, summary) = add_stdlib_track_to_project(
                                &bundle,
                                preset,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), node_id, summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("add track worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, node_id, summary)) => Message::TrackAdded {
                            project_gen,
                            prev_source: prev_source.clone(),
                            node_id,
                            preset,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::TrackAdded {
                            project_gen,
                            prev_source: prev_source.clone(),
                            node_id: String::new(),
                            preset,
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::TrackAdded {
                project_gen,
                prev_source,
                node_id,
                preset,
                summary,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.edit_error = None;
                        self.undo_stack.push(prev_source);
                        self.redo_stack.clear();
                        self.selected_node_id = Some(node_id.clone());
                        let ms = data.compile_ms;
                        let task =
                            self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                        if preset.is_kit {
                            self.audition_hit_on_track(
                                node_id,
                                preset.starter_pitch.to_owned(),
                                0.78,
                            );
                        } else {
                            let midi = match preset.starter_pitch {
                                "C2" => 36,
                                "C3" => 48,
                                "E3" => 52,
                                "E4" => 64,
                                "G4" => 67,
                                _ => 60,
                            };
                            self.audition_note_on_track(Some(node_id), midi, 0.75, false);
                        }
                        return task;
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::EditPlacementAt { place_id, delta_q } => self.spawn_simple_bundle_edit(
                format!("Moving placement `{place_id}`..."),
                move |bundle, limits, base_plan| {
                    edit_placement_at_q(bundle, &place_id, delta_q, limits, Some(base_plan))
                },
            ),

            Message::EditPlacementCount { place_id, delta } => self.spawn_simple_bundle_edit(
                format!("Updating `{place_id}` repeats..."),
                move |bundle, limits, base_plan| {
                    edit_placement_count(bundle, &place_id, delta, limits, Some(base_plan))
                },
            ),

            Message::DuplicatePlacement(place_id) => self.spawn_simple_bundle_edit(
                format!("Duplicating `{place_id}`..."),
                move |bundle, limits, base_plan| {
                    duplicate_placement_after(bundle, &place_id, limits, Some(base_plan))
                },
            ),

            Message::DeletePlacement(place_id) => self.spawn_simple_bundle_edit(
                format!("Deleting `{place_id}`..."),
                move |bundle, limits, base_plan| {
                    delete_placement(bundle, &place_id, limits, Some(base_plan))
                },
            ),

            Message::EditPatternLength {
                pattern_id,
                delta_q,
            } => self.spawn_simple_bundle_edit(
                format!("Resizing pattern `{pattern_id}`..."),
                move |bundle, limits, base_plan| {
                    edit_pattern_length_q(bundle, &pattern_id, delta_q, limits, Some(base_plan))
                },
            ),

            Message::DeleteTrack(node_id) => {
                if self.selected_node_id.as_deref() == Some(node_id.as_str()) {
                    self.selected_node_id = None;
                }
                self.muted_tracks.remove(&node_id);
                self.solo_tracks.remove(&node_id);
                self.spawn_simple_bundle_edit(
                    format!("Deleting track `{node_id}`..."),
                    move |bundle, limits, base_plan| {
                        delete_track_from_project(bundle, &node_id, limits, Some(base_plan))
                    },
                )
            }

            Message::OpenNativeFxPicker(after_node_id) => {
                self.native_fx_picker_target = Some(after_node_id);
                self.show_track_picker = false;
                self.plugin_picker = None;
                self.show_sidebar = true;
                self.sidebar_tab = SidebarTab::Inspect;
                self.show_collab = false;
                Task::none()
            }

            Message::CloseNativeFxPicker => {
                self.native_fx_picker_target = None;
                Task::none()
            }

            Message::InsertNativeFx {
                after_node_id,
                preset,
            } => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.native_fx_picker_target = None;
                self.editing = true;
                self.edit_error = None;
                self.last_reload_note = Some(format!("Inserting {}...", preset.label()));
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, fx_id, summary) = insert_native_fx_after_node(
                                &bundle,
                                after_node_id.as_deref(),
                                preset,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), fx_id, summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("insert native FX worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, fx_id, summary)) => Message::NativeFxInserted {
                            project_gen,
                            prev_source: prev_source.clone(),
                            fx_id,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NativeFxInserted {
                            project_gen,
                            prev_source: prev_source.clone(),
                            fx_id: String::new(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::NativeFxInserted {
                project_gen,
                prev_source,
                fx_id,
                summary,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.edit_error = None;
                        self.undo_stack.push(prev_source);
                        self.redo_stack.clear();
                        self.selected_node_id = Some(fx_id);
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::RemoveNativeFx(fx_id) => {
                if self.selected_node_id.as_deref() == Some(fx_id.as_str()) {
                    self.selected_node_id = None;
                }
                self.spawn_simple_bundle_edit(
                    format!("Removing FX `{fx_id}`..."),
                    move |bundle, limits, base_plan| {
                        remove_native_fx_node(bundle, &fx_id, limits, Some(base_plan))
                    },
                )
            }

            Message::CommitRecordedMidiNotes => {
                let recorded = self.live_recorder.flush(self.playhead_frame);
                self.live_recorded_preview.clear();
                if recorded.is_empty() || self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let Some(track_name) = self.active_note_track_name() else {
                    self.edit_error = Some("No melodic track available for MIDI recording".into());
                    return Task::none();
                };
                let grid = self.quantize_grid;
                let batch: Vec<BatchInsertNote> = recorded
                    .into_iter()
                    .map(|rn| {
                        let raw_on = proj.frame_to_score_q(rn.start_frame);
                        let raw_off = proj.frame_to_score_q(rn.end_frame);
                        let q_on = grid.snap_score_q(raw_on);
                        let dur = (raw_off - raw_on).max(grid.min_dur_q());
                        BatchInsertNote {
                            score_q: q_on,
                            dur_q: dur,
                            midi_pitch: i32::from(rn.midi),
                            velocity: rn.velocity,
                        }
                    })
                    .collect();

                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                self.last_reload_note = Some(format!(
                    "Committing {} recorded MIDI note(s)...",
                    batch.len()
                ));
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, _paths, summary) = add_notes_batch_at_score_pos(
                                &bundle,
                                &track_name,
                                &batch,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("MIDI record commit worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::RecordedMidiNotesApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::RecordedMidiNotesApplied {
                            project_gen,
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::RecordedMidiNotesApplied {
                project_gen,
                prev_source,
                summary,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.edit_error = None;
                        self.undo_stack.push(prev_source);
                        self.redo_stack.clear();
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            _ => unreachable!("dispatched by update::editing"),
        }
    }
}
