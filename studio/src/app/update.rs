//! Message handling (`StudioApp::update`) for MaaC Studio.

use super::*;

impl StudioApp {
    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenDialog => Task::perform(
                async {
                    rfd::FileDialog::new()
                        .add_filter("MaaC Score", &["maac"])
                        .pick_file()
                },
                Message::FilePicked,
            ),
            Message::FilePicked(Some(path)) => {
                self.compiling = true;
                self.compile_error = None;
                spawn_compile(path, false)
            }
            Message::FilePicked(None) => Task::none(),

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
                if self.project.is_none() {
                    return Task::none();
                }
                if self.audio.is_playing() {
                    self.audio.set_playing(false);
                } else {
                    self.ensure_playback_started();
                    self.audio.set_playing(true);
                }
                Task::none()
            }

            Message::StopToStart => {
                self.audio.set_playing(false);
                let target = self.loop_range.map_or(0, |r| r.start);
                self.seek_to(target);
                Task::none()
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

            Message::SelectNote(addr) => {
                self.selected_notes.clear();
                self.selected_hit_address = None;
                self.selected_auto_point = None;
                self.auto_value_draft = None;
                if let Some(a) = &addr {
                    self.selected_notes.insert(a.clone());
                }
                self.selected_note_address = addr;
                self.edit_error = None;
                self.refresh_selected_note_info();
                Task::none()
            }

            Message::SelectHit(addr) => {
                self.selected_notes.clear();
                self.selected_note_address = None;
                self.selected_auto_point = None;
                self.auto_value_draft = None;
                self.selected_hit_address = addr;
                self.edit_error = None;
                self.refresh_selected_note_info();
                Task::none()
            }

            Message::AddHitAt { frame, velocity } => {
                if self.editing {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let selected_hit = self
                    .selected_hit_address
                    .as_deref()
                    .and_then(|addr| proj.hits.iter().find(|h| h.address == addr));
                let target_track_idx = selected_hit
                    .map(|h| h.track_idx)
                    .or_else(|| proj.tracks.iter().position(|t| t.hit_count > 0));
                let Some(track_idx) = target_track_idx else {
                    self.edit_error = Some("No drum hit track available".into());
                    return Task::none();
                };
                let track_name = proj.tracks[track_idx].name.clone();
                let key = selected_hit
                    .map(|h| h.key.clone())
                    .or_else(|| {
                        proj.track_hit_keys
                            .get(&track_idx)
                            .and_then(|k| k.first().cloned())
                    })
                    .unwrap_or_else(|| "kick".into());
                let score_q = proj.frame_to_score_q(frame);
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, new_path, summary) = add_hit_at_score_pos(
                                &bundle,
                                &track_name,
                                score_q,
                                &key,
                                velocity,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), new_path, summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("add hit worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, new_source_path, summary)) => Message::HitAdded {
                            prev_source: prev_source.clone(),
                            new_source_path,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::HitAdded {
                            prev_source: prev_source.clone(),
                            new_source_path: Vec::new(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::HitAdded {
                prev_source,
                new_source_path,
                summary,
                result,
            } => {
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        if let Some(added) =
                            data.hits.iter().find(|h| h.source_path == new_source_path)
                        {
                            self.selected_notes.clear();
                            self.selected_note_address = None;
                            self.selected_hit_address = Some(added.address.clone());
                        }
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.param_drafts.clear();
                        if let Some(pb) = &self.playback {
                            pb.clear_live_params();
                        }
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::ToggleAutomation => {
                self.show_automation = !self.show_automation;
                Task::none()
            }

            Message::SelectAutoLane(idx) => {
                self.active_auto_lane = idx;
                self.selected_auto_point = Some((idx, 0));
                if let Some(val) = self
                    .project
                    .as_ref()
                    .and_then(|p| p.automations.get(idx))
                    .and_then(|l| l.points.first())
                    .map(|pt| pt.value)
                {
                    self.auto_value_draft = Some(val);
                }
                self.refresh_code_cache();
                Task::none()
            }

            Message::SelectAutoPoint {
                lane_idx,
                point_idx,
            } => {
                self.selected_notes.clear();
                self.selected_note_address = None;
                self.selected_hit_address = None;
                self.selected_note_info = None;
                self.active_auto_lane = lane_idx;
                self.selected_auto_point = Some((lane_idx, point_idx));
                self.auto_value_draft = self
                    .project
                    .as_ref()
                    .and_then(|p| p.automations.get(lane_idx))
                    .and_then(|l| l.points.iter().find(|pt| pt.index == point_idx))
                    .map(|pt| pt.value);
                self.edit_error = None;
                self.refresh_code_cache();
                Task::none()
            }

            Message::AutoValueSliderChanged(v) => {
                self.auto_value_draft = Some(v);
                Task::none()
            }

            Message::CommitAutoPointValue => {
                if let (Some((lane_idx, point_idx)), Some(val)) =
                    (self.selected_auto_point, self.auto_value_draft)
                {
                    return self.update(Message::ApplyAutoPointEdit {
                        lane_idx,
                        point_idx,
                        value: Some(val),
                        shape: None,
                    });
                }
                Task::none()
            }

            Message::ApplyAutoPointEdit {
                lane_idx,
                point_idx,
                value,
                shape,
            } => {
                if self.editing {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(curve_id) = proj
                    .automations
                    .get(lane_idx)
                    .and_then(|l| l.curve_id.clone())
                else {
                    self.edit_error = Some("Automation curve is not editable in entry file".into());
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
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = apply_curve_point_edit(
                                &bundle,
                                &curve_id,
                                point_idx,
                                value,
                                shape.as_deref(),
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
                            .unwrap_or_else(|_| Err("automation edit worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::AddAutoPoint {
                lane_idx,
                frame,
                value,
            } => {
                if self.editing {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(lane) = proj.automations.get(lane_idx) else {
                    return Task::none();
                };
                let Some(curve_id) = lane.curve_id.clone() else {
                    self.edit_error = Some("Automation curve is not editable in entry file".into());
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let clock_is_seconds = lane.clock_is_seconds;
                let pos_raw = if clock_is_seconds {
                    (frame as f64 / proj.sample_rate_hz.max(1) as f64 - lane.anchor_raw).max(0.0)
                } else {
                    (proj.frame_to_score_q(frame) - lane.anchor_raw).max(0.0)
                };
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, _idx, summary) = apply_curve_point_add(
                                &bundle,
                                &curve_id,
                                pos_raw,
                                value,
                                clock_is_seconds,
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
                            .unwrap_or_else(|_| Err("automation add worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::DeleteAutoPoint {
                lane_idx,
                point_idx,
            } => {
                if self.editing {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(curve_id) = proj
                    .automations
                    .get(lane_idx)
                    .and_then(|l| l.curve_id.clone())
                else {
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
                self.selected_auto_point = None;
                self.auto_value_draft = None;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = apply_curve_point_delete(
                                &bundle,
                                &curve_id,
                                point_idx,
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
                            .unwrap_or_else(|_| Err("automation delete worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::ToggleSelectNote(addr) => {
                if self.selected_notes.contains(&addr) {
                    self.selected_notes.remove(&addr);
                    if self.selected_note_address.as_deref() == Some(addr.as_str()) {
                        self.selected_note_address = self.selected_notes.iter().next().cloned();
                    }
                } else {
                    self.selected_notes.insert(addr.clone());
                    self.selected_note_address = Some(addr);
                }
                self.edit_error = None;
                self.refresh_selected_note_info();
                Task::none()
            }

            Message::SelectNotesBox(addrs) => {
                self.selected_notes = addrs.into_iter().collect();
                self.selected_note_address = self.selected_notes.iter().next().cloned();
                self.edit_error = None;
                self.refresh_selected_note_info();
                Task::none()
            }

            Message::ClearSelection => {
                self.selected_notes.clear();
                self.selected_note_address = None;
                self.selected_hit_address = None;
                self.selected_auto_point = None;
                self.auto_value_draft = None;
                self.selected_note_info = None;
                self.velocity_draft = None;
                self.edit_error = None;
                self.refresh_code_cache();
                Task::none()
            }

            Message::VelocitySliderChanged(v) => {
                self.velocity_draft = Some(v.clamp(0.05, 1.0));
                Task::none()
            }

            Message::CommitVelocity => {
                let Some(vel) = self.velocity_draft else {
                    return Task::none();
                };
                if self.selected_notes.len() > 1 {
                    return self
                        .update(Message::ApplyBatchNoteEdit(BatchNoteEdit::SetVelocity(vel)));
                }
                if let Some(info) = &self.selected_note_info {
                    let source_path = info.path.clone();
                    return self.update(Message::ApplyNoteEdit {
                        source_path,
                        edit: NoteEdit::SetVelocity(vel),
                    });
                }
                Task::none()
            }

            Message::ApplyBatchNoteEdit(edit) => {
                if self.editing || self.selected_notes.is_empty() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let source_paths: Vec<Vec<String>> = proj
                    .notes
                    .iter()
                    .filter(|n| self.selected_notes.contains(&n.address))
                    .map(|n| n.source_path.clone())
                    .collect();
                if source_paths.is_empty() {
                    return Task::none();
                }
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = apply_batch_note_edit(
                                &bundle,
                                &source_paths,
                                edit,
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
                            .unwrap_or_else(|_| Err("batch edit worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::MaterializeSelectedNote => {
                if self.editing {
                    return Task::none();
                }
                let target_addr = self
                    .selected_note_address
                    .clone()
                    .or_else(|| self.selected_hit_address.clone());
                let (Some(proj), Some(addr)) = (&self.project, target_addr) else {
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
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, remapped, summary) = materialize_note_placement(
                                &bundle,
                                &addr,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), remapped, summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("materialize worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, remapped_addr, summary)) => Message::MaterializedApplied {
                            prev_source: prev_source.clone(),
                            remapped_addr,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::MaterializedApplied {
                            prev_source: prev_source.clone(),
                            remapped_addr: None,
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::MaterializedApplied {
                prev_source,
                remapped_addr,
                summary,
                result,
            } => {
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        if let Some(new_addr) = remapped_addr {
                            if self.selected_hit_address.is_some() {
                                self.selected_hit_address = Some(new_addr);
                            } else {
                                self.selected_notes.clear();
                                self.selected_notes.insert(new_addr.clone());
                                self.selected_note_address = Some(new_addr);
                            }
                        }
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.param_drafts.clear();
                        if let Some(pb) = &self.playback {
                            pb.clear_live_params();
                        }
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::AddNoteAt { frame, midi_pitch } => {
                if self.editing {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                // Pick target track: selected note's track -> selected mixer track -> first visible audible melodic track.
                let audible = self.audible_track_flags(proj);
                let target_track = self
                    .selected_note_address
                    .as_deref()
                    .and_then(|addr| proj.notes.iter().find(|n| n.address == addr))
                    .and_then(|n| proj.tracks.get(n.track_idx))
                    .map(|t| t.name.clone())
                    .or_else(|| {
                        self.selected_node_id
                            .as_deref()
                            .filter(|id| {
                                proj.tracks
                                    .iter()
                                    .any(|t| t.name == *id && t.note_count > 0)
                            })
                            .map(str::to_owned)
                    })
                    .or_else(|| {
                        proj.tracks
                            .iter()
                            .enumerate()
                            .find(|(idx, t)| {
                                t.note_count > 0
                                    && self.visible_tracks.get(*idx).copied().unwrap_or(true)
                                    && audible.get(*idx).copied().unwrap_or(true)
                            })
                            .map(|(_, t)| t.name.clone())
                    })
                    .or_else(|| {
                        proj.tracks
                            .iter()
                            .find(|t| t.note_count > 0)
                            .map(|t| t.name.clone())
                    });
                let Some(track_name) = target_track else {
                    self.edit_error = Some("No melodic track available to insert a note".into());
                    return Task::none();
                };
                let score_q = proj.frame_to_score_q(frame);
                let bundle = proj.bundle.clone();
                let base_plan = proj.plan.clone();
                let entry_path = proj.entry_path.clone();
                let project_root = proj.project_root.clone();
                let limits = proj.limits;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, new_path, summary) = add_note_at_score_pos(
                                &bundle,
                                &track_name,
                                score_q,
                                midi_pitch,
                                &limits,
                                Some(&base_plan),
                            )?;
                            let mut recompiled =
                                load_from_edited(entry_path, project_root, edited)?;
                            recompiled.compile_ms = started.elapsed().as_millis() as u64;
                            Ok((Box::new(recompiled), new_path, summary))
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("add note worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, new_source_path, summary)) => Message::NoteAdded {
                            prev_source: prev_source.clone(),
                            new_source_path,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteAdded {
                            prev_source: prev_source.clone(),
                            new_source_path: Vec::new(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::NoteAdded {
                prev_source,
                new_source_path,
                summary,
                result,
            } => {
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        if let Some(added) =
                            data.notes.iter().find(|n| n.source_path == new_source_path)
                        {
                            self.selected_notes.clear();
                            self.selected_notes.insert(added.address.clone());
                            self.selected_note_address = Some(added.address.clone());
                        }
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.param_drafts.clear();
                        if let Some(pb) = &self.playback {
                            pb.clear_live_params();
                        }
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::ApplyNoteEdit { source_path, edit } => {
                if self.editing {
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
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            let started = Instant::now();
                            let (edited, summary) = apply_note_edit(
                                &bundle,
                                &source_path,
                                edit,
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
                            .unwrap_or_else(|_| Err("note edit worker panicked".into()))
                    },
                    move |res| match res {
                        Ok((data, summary)) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::NoteEditApplied {
                prev_source,
                summary,
                result,
            } => {
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.param_drafts.clear();
                        if let Some(pb) = &self.playback {
                            pb.clear_live_params();
                        }
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::Undo => {
                if self.editing {
                    return Task::none();
                }
                let Some(target_src) = self.undo_stack.pop() else {
                    return Task::none();
                };
                self.spawn_history_restore(true, target_src)
            }

            Message::Redo => {
                if self.editing {
                    return Task::none();
                }
                let Some(target_src) = self.redo_stack.pop() else {
                    return Task::none();
                };
                self.spawn_history_restore(false, target_src)
            }

            Message::HistoryRestored {
                is_undo,
                prev_source,
                result,
            } => {
                self.editing = false;
                match result {
                    Ok(data) => {
                        if is_undo {
                            self.redo_stack.push(prev_source);
                        } else {
                            self.undo_stack.push(prev_source);
                        }
                        self.edit_error = None;
                        let label = if is_undo { "Undo" } else { "Redo" };
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{label} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.edit_error = Some(format!("History restore failed: {err}"));
                    }
                }
                Task::none()
            }

            Message::SaveToDisk => {
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(src) = proj.bundle.sources.get(&proj.bundle.entry) else {
                    return Task::none();
                };
                let title = proj.title.clone();
                let saved = src.clone();
                match std::fs::write(&proj.entry_path, &saved) {
                    Ok(()) => {
                        let rack_file = self
                            .host_rack
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .to_rack_file();
                        let rack_err = save_rack_file(&proj.entry_path, &rack_file).err();
                        self.saved_source = Some(saved);
                        self.last_self_save = Some(Instant::now());
                        self.pending_watch_at = None;
                        self.edit_error = rack_err;
                        self.last_reload_note = Some(format!("Saved {title}"));
                        self.refresh_code_cache();
                    }
                    Err(err) => {
                        self.edit_error = Some(format!("Save failed: {err}"));
                    }
                }
                Task::none()
            }

            Message::KeyboardNoteNudge {
                pitch_semis,
                at_q16,
            } => {
                if self.selected_notes.len() > 1 {
                    if pitch_semis != 0 {
                        return self.update(Message::ApplyBatchNoteEdit(
                            BatchNoteEdit::ShiftPitchSemitones(pitch_semis),
                        ));
                    } else if at_q16 != 0 {
                        return self.update(Message::ApplyBatchNoteEdit(
                            BatchNoteEdit::ShiftAtQuarter16ths(at_q16),
                        ));
                    }
                    return Task::none();
                }
                let Some(info) = self.selected_note_info.clone() else {
                    return Task::none();
                };
                if pitch_semis != 0 {
                    if let Some(midi) = info.pitch_midi {
                        return self.update(Message::ApplyNoteEdit {
                            source_path: info.path,
                            edit: NoteEdit::SetPitchMidi(midi + pitch_semis),
                        });
                    }
                } else if at_q16 != 0 {
                    return self.update(Message::ApplyNoteEdit {
                        source_path: info.path,
                        edit: NoteEdit::ShiftAtQuarter16ths(at_q16),
                    });
                }
                Task::none()
            }

            Message::KeyboardDeleteNote => {
                if self.selected_notes.len() > 1 {
                    return self.update(Message::ApplyBatchNoteEdit(BatchNoteEdit::Delete));
                }
                let Some(info) = self.selected_note_info.clone() else {
                    return Task::none();
                };
                self.update(Message::ApplyNoteEdit {
                    source_path: info.path,
                    edit: NoteEdit::Delete,
                })
            }

            Message::KeyboardDuplicateNote => {
                let Some(info) = self.selected_note_info.clone() else {
                    return Task::none();
                };
                self.update(Message::ApplyNoteEdit {
                    source_path: info.path,
                    edit: NoteEdit::Duplicate,
                })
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

            Message::DiscardUnsavedEdits => {
                if self.editing {
                    return Task::none();
                }
                let Some(saved) = self.saved_source.clone() else {
                    return Task::none();
                };
                if !self.is_dirty() {
                    return Task::none();
                }
                // Treat discard as a restorable state (pushes discarded state onto redo_stack).
                self.spawn_history_restore(true, saved)
            }

            Message::RevertExternalEdit => {
                if self.editing {
                    return Task::none();
                }
                let Some(ext) = self.external_change.take() else {
                    return Task::none();
                };
                self.code_tab = CodeTab::UnsavedDiff;
                self.spawn_history_restore(true, ext.prev_source)
            }

            Message::DismissExternalChange => {
                self.external_change = None;
                if self.code_tab == CodeTab::ExternalDiff {
                    self.code_tab = CodeTab::LiveCode;
                }
                Task::none()
            }

            Message::ToggleCollabPanel => {
                if self.show_sidebar && self.show_collab {
                    self.show_collab = false;
                } else {
                    self.show_sidebar = true;
                    self.show_collab = true;
                    if self.audio_snapshot.is_none() && !self.audio_snapshot_busy {
                        return self.update(Message::RefreshAudioSnapshot);
                    }
                }
                Task::none()
            }

            Message::SetSidebarCollab(enable) => {
                self.show_sidebar = true;
                self.show_collab = enable;
                if enable && self.audio_snapshot.is_none() && !self.audio_snapshot_busy {
                    return self.update(Message::RefreshAudioSnapshot);
                }
                Task::none()
            }

            Message::SelectAgentBackend(kind) => {
                self.selected_agent = Some(kind);
                Task::none()
            }

            Message::ToggleAutoLoopAiEdit => {
                self.auto_loop_ai_edit = !self.auto_loop_ai_edit;
                Task::none()
            }

            Message::CollabPinDraftChanged(val) => {
                self.collab_pin_draft = val;
                Task::none()
            }

            Message::AddReviewPin => {
                let text = self.collab_pin_draft.trim().to_owned();
                if text.is_empty() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let (frame, end_frame) = match self.loop_range {
                    Some(lr) => (lr.start, Some(lr.end)),
                    None => (self.playhead_frame, None),
                };
                let bar_label = proj.format_bar_position(frame);
                let track = self
                    .selected_note_address
                    .as_deref()
                    .and_then(|addr| proj.notes.iter().find(|n| n.address == addr))
                    .and_then(|n| proj.tracks.get(n.track_idx).map(|t| t.name.clone()))
                    .or_else(|| self.selected_node_id.clone());
                let id = self.next_pin_id;
                self.next_pin_id += 1;
                self.collab_pins.push(ReviewPin {
                    id,
                    frame,
                    end_frame,
                    bar_label: bar_label.clone(),
                    track,
                    text,
                    resolved: false,
                    created_by: PinAuthor::Human,
                });
                self.collab_pin_draft.clear();
                self.persist_collab_file();
                self.last_reload_note = Some(format!("Pinned review note #{id} at {bar_label}"));
                Task::none()
            }

            Message::TogglePinResolved(id) => {
                if let Some(pin) = self.collab_pins.iter_mut().find(|p| p.id == id) {
                    pin.resolved = !pin.resolved;
                    self.persist_collab_file();
                }
                Task::none()
            }

            Message::DeleteReviewPin(id) => {
                self.collab_pins.retain(|p| p.id != id);
                self.persist_collab_file();
                Task::none()
            }

            Message::JumpToReviewPin(id) => {
                let Some(pin) = self.collab_pins.iter().find(|p| p.id == id).cloned() else {
                    return Task::none();
                };
                self.show_sidebar = true;
                self.show_collab = true;
                self.playhead_frame = pin.frame;
                if let Some(pb) = &self.playback {
                    pb.seek(pin.frame);
                }
                if let Some(end) = pin.end_frame {
                    if end > pin.frame + 256 {
                        self.apply_loop(Some(RenderSpan {
                            start: pin.frame,
                            end,
                        }));
                    }
                }
                self.last_reload_note =
                    Some(format!("Jumped to Pin #{} ({})", pin.id, pin.bar_label));
                Task::none()
            }

            Message::RefreshAudioSnapshot => {
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                if self.audio_snapshot_busy {
                    return Task::none();
                }
                self.audio_snapshot_busy = true;
                let lr = self.loop_range;
                let ph = self.playhead_frame;
                Task::perform(
                    async move {
                        let handle =
                            std::thread::spawn(move || measure_region_audio(&proj, lr, ph));
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("audio snapshot worker panicked".into()))
                    },
                    Message::AudioSnapshotReady,
                )
            }

            Message::AudioSnapshotReady(result) => {
                self.audio_snapshot_busy = false;
                match result {
                    Ok(snap) => {
                        self.last_reload_note = Some(format!(
                            "Audio snapshot ({}, {} ms)",
                            snap.bar_span_label, snap.elapsed_ms
                        ));
                        self.audio_snapshot = Some(snap);
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::CopyCollabContext => {
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let ctx = SharedFocusContext::capture(
                    proj,
                    self.playhead_frame,
                    self.loop_range,
                    &self.selected_notes,
                    self.selected_node_id.as_deref(),
                    &self.muted_tracks,
                    &self.solo_tracks,
                    &self.plugin_slots,
                    &self.collab_pins,
                    self.audio_snapshot.as_ref(),
                    self.analysis.as_ref(),
                    &self.collab_chat,
                );
                let draft = if self.collab_prompt_input.trim().is_empty() {
                    "(Describe what you want to change here)"
                } else {
                    self.collab_prompt_input.trim()
                };
                let prompt = build_agent_prompt(&ctx, draft);
                match copy_to_clipboard(&prompt) {
                    Ok(()) => {
                        self.last_reload_note = Some(
                            "Copied shared Studio context + audio telemetry to clipboard".into(),
                        );
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::CollabPromptChanged(val) => {
                self.collab_prompt_input = val;
                Task::none()
            }

            Message::SendCollabPrompt(preset) => {
                if self.agent_running || self.editing {
                    return Task::none();
                }
                let instruction = match preset {
                    Some(text) => text,
                    None => {
                        let t = self.collab_prompt_input.trim().to_owned();
                        if t.is_empty() {
                            return Task::none();
                        }
                        self.collab_prompt_input.clear();
                        t
                    }
                };
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                let Some(agent) = self
                    .selected_agent
                    .and_then(|k| self.detected_agents.iter().find(|a| a.kind == k).cloned())
                    .or_else(|| self.detected_agents.first().cloned())
                else {
                    self.edit_error = Some(
                        "No local agent CLI found (claude / agy / codex / gemini). Use 'Copy Context' to collaborate with an external agent.".into(),
                    );
                    return Task::none();
                };
                let Some(before_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned()
                else {
                    return Task::none();
                };

                let ctx = SharedFocusContext::capture(
                    &proj,
                    self.playhead_frame,
                    self.loop_range,
                    &self.selected_notes,
                    self.selected_node_id.as_deref(),
                    &self.muted_tracks,
                    &self.solo_tracks,
                    &self.plugin_slots,
                    &self.collab_pins,
                    self.audio_snapshot.as_ref(),
                    self.analysis.as_ref(),
                    &self.collab_chat,
                );
                let prompt = build_agent_prompt(&ctx, &instruction);
                let prompt_label: String = instruction.chars().take(48).collect();

                self.collab_chat.push(ChatMessage {
                    role: ChatRole::User,
                    text: instruction,
                    detail: Some(format!(
                        "{} · {}",
                        ctx.playhead_bar,
                        ctx.loop_label.as_deref().unwrap_or("No loop")
                    )),
                });
                self.persist_collab_file();
                self.agent_running = true;
                self.edit_error = None;
                self.last_reload_note = Some(format!(
                    "Running {} co-producer agent...",
                    agent.kind.label()
                ));

                // Suppress file watcher while our in-app agent is editing so we handle A/B cleanly.
                self.last_self_save = Some(Instant::now());
                let before_src_clone = before_source.clone();
                let before_proj_box = Box::new(proj.clone());
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            run_agent_turn(&agent, &proj, &before_src_clone, &prompt).map(Box::new)
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("agent runner thread panicked".into()))
                    },
                    move |result| Message::AgentTurnFinished {
                        before_source: before_source.clone(),
                        before_project: before_proj_box.clone(),
                        prompt_label: prompt_label.clone(),
                        result,
                    },
                )
            }

            Message::AgentTurnFinished {
                before_source,
                before_project,
                prompt_label,
                result,
            } => {
                self.agent_running = false;
                self.last_self_save = Some(Instant::now());
                self.pending_watch_at = None;
                match result {
                    Ok(outcome) => {
                        for pid in &outcome.resolved_pins {
                            if let Some(pin) = self.collab_pins.iter_mut().find(|p| p.id == *pid) {
                                pin.resolved = true;
                            }
                        }
                        if let Some(err) = outcome.compile_error {
                            self.edit_error = Some(format!("Agent edit compile error: {err}"));
                            self.collab_chat.push(ChatMessage {
                                role: ChatRole::Agent,
                                text: outcome.reply_text,
                                detail: Some(format!(
                                    "Compile error ({:.1}s) — file kept for review",
                                    outcome.elapsed_ms as f64 / 1000.0
                                )),
                            });
                            self.persist_collab_file();
                            return Task::none();
                        }

                        if let Some((after_source, after_project, highlight)) =
                            outcome.updated_project
                        {
                            let summary = highlight.summary_line(&after_project);
                            let jump_span = highlight.bounding_span;
                            self.collab_chat.push(ChatMessage {
                                role: ChatRole::Agent,
                                text: outcome.reply_text,
                                detail: Some(format!(
                                    "{summary} · {:.1}s",
                                    outcome.elapsed_ms as f64 / 1000.0
                                )),
                            });

                            let diff = compute_line_diff(&before_source, &after_source, 2);
                            if !diff.is_empty() {
                                self.external_change = Some(ExternalChange {
                                    prev_source: before_source.clone(),
                                    diff,
                                });
                            }

                            let ab = AbComparison {
                                label: prompt_label,
                                before_source,
                                before_project: *before_project,
                                after_source: after_source.clone(),
                                after_project: after_project.clone(),
                                active_side: AbSide::After,
                                highlight,
                            };
                            self.ab_comparison = Some(ab);
                            self.saved_source = Some(after_source);
                            self.apply_ab_project(after_project);
                            if self.auto_loop_ai_edit {
                                if let Some(span) = jump_span {
                                    self.apply_loop(Some(span));
                                    self.playhead_frame = span.start;
                                    if let Some(pb) = &self.playback {
                                        pb.seek(span.start);
                                    }
                                }
                            }
                            self.last_reload_note =
                                Some(format!("AI Edit ready (B: After) · {summary}"));
                            self.persist_collab_file();
                            return self.update(Message::RefreshAudioSnapshot);
                        } else {
                            self.collab_chat.push(ChatMessage {
                                role: ChatRole::Agent,
                                text: outcome.reply_text,
                                detail: Some(format!(
                                    "No file edits · {:.1}s",
                                    outcome.elapsed_ms as f64 / 1000.0
                                )),
                            });
                            self.last_reload_note = Some("Agent replied (no file changes)".into());
                            self.persist_collab_file();
                        }
                    }
                    Err(err) => {
                        self.edit_error = Some(err.clone());
                        self.collab_chat.push(ChatMessage {
                            role: ChatRole::System,
                            text: format!("Agent error: {err}"),
                            detail: None,
                        });
                        self.persist_collab_file();
                    }
                }
                Task::none()
            }

            Message::SwitchAbSide(side) => {
                let target_proj = if let Some(ab) = &mut self.ab_comparison {
                    if ab.active_side == side {
                        return Task::none();
                    }
                    ab.active_side = side;
                    match side {
                        AbSide::Before => Some(ab.before_project.clone()),
                        AbSide::After => Some(ab.after_project.clone()),
                    }
                } else {
                    None
                };
                if let Some(proj) = target_proj {
                    self.apply_ab_project(proj);
                    self.last_reload_note = Some(match side {
                        AbSide::Before => "Auditioning A: Before AI Edit (live)".into(),
                        AbSide::After => "Auditioning B: After AI Edit (live)".into(),
                    });
                }
                Task::none()
            }

            Message::JumpAndLoopAiEdit => {
                if let Some(span) = self
                    .ab_comparison
                    .as_ref()
                    .and_then(|ab| ab.highlight.bounding_span)
                {
                    self.apply_loop(Some(span));
                    self.playhead_frame = span.start;
                    if let Some(pb) = &self.playback {
                        pb.seek(span.start);
                    }
                    self.last_reload_note = Some("Looped AI-edited section".into());
                }
                Task::none()
            }

            Message::AcceptAiEdit => {
                let Some(ab) = self.ab_comparison.take() else {
                    return Task::none();
                };
                self.undo_stack.push(ab.before_source);
                self.redo_stack.clear();
                self.saved_source = Some(ab.after_source.clone());
                self.external_change = None;
                self.last_self_save = Some(Instant::now());
                let _ = std::fs::write(&ab.after_project.entry_path, &ab.after_source);
                if ab.active_side != AbSide::After {
                    self.apply_ab_project(ab.after_project);
                }
                self.last_reload_note = Some("Accepted AI edit (Cmd+Z still undoes)".into());
                Task::none()
            }

            Message::RejectAiEdit => {
                let Some(ab) = self.ab_comparison.take() else {
                    return Task::none();
                };
                self.last_self_save = Some(Instant::now());
                self.pending_watch_at = None;
                let _ = std::fs::write(&ab.before_project.entry_path, &ab.before_source);
                self.saved_source = Some(ab.before_source);
                self.external_change = None;
                self.apply_ab_project(ab.before_project);
                self.last_reload_note = Some("Reverted to A: Before AI Edit".into());
                Task::none()
            }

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
                if self.editing {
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
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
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
                if self.editing {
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
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NoteEditApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::PluginScanReady(catalog) => {
                self.plugin_catalog = catalog;
                if let Some(proj) = &self.project {
                    let is_empty = self
                        .host_rack
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_empty();
                    if is_empty {
                        if let Ok(Some(rf)) = load_rack_file(&proj.entry_path) {
                            let warnings = self
                                .host_rack
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .load_rack_file(&rf, &self.plugin_catalog);
                            self.refresh_plugin_slots();
                            if !warnings.is_empty() {
                                self.edit_error = Some(warnings.join("; "));
                            }
                        }
                    }
                }
                Task::none()
            }

            Message::OpenPluginPicker { target, kind } => {
                self.plugin_picker = Some((target, kind));
                self.plugin_search.clear();
                self.show_sidebar = true;
                Task::none()
            }

            Message::ClosePluginPicker => {
                self.plugin_picker = None;
                self.plugin_search.clear();
                Task::none()
            }

            Message::PluginSearchChanged(q) => {
                self.plugin_search = q;
                Task::none()
            }

            Message::AddPluginSlot { target, descriptor } => {
                let res = {
                    let mut rack = self
                        .host_rack
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rack.add_slot(target, &descriptor)
                };
                match res {
                    Ok(slot_id) => {
                        self.plugin_picker = None;
                        self.plugin_search.clear();
                        self.selected_plugin_slot = Some(slot_id);
                        self.edit_error = None;
                        self.refresh_plugin_slots();
                        self.last_reload_note = Some(format!(
                            "Loaded [{}] {} ({})",
                            descriptor.format.label(),
                            descriptor.name,
                            descriptor.kind.label()
                        ));
                    }
                    Err(err) => {
                        self.edit_error = Some(format!("Plugin load failed: {err}"));
                    }
                }
                Task::none()
            }

            Message::SelectPluginSlot(slot_id) => {
                self.selected_plugin_slot = slot_id;
                if slot_id.is_some() {
                    self.show_sidebar = true;
                }
                Task::none()
            }

            Message::TogglePluginNativeUi(slot_id) => {
                let res = self
                    .host_rack
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .toggle_native_ui(slot_id);
                match res {
                    Ok(opened) => {
                        self.edit_error = None;
                        self.selected_plugin_slot = Some(slot_id);
                        self.last_reload_note = Some(if opened {
                            "Opened native plugin UI window".into()
                        } else {
                            "Closed native plugin UI window".into()
                        });
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                self.refresh_plugin_slots();
                Task::none()
            }

            Message::TogglePluginBypass(slot_id) => {
                self.host_rack
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .toggle_bypass(slot_id);
                self.refresh_plugin_slots();
                Task::none()
            }

            Message::RemovePluginSlot(slot_id) => {
                self.host_rack
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove_slot(slot_id);
                if self.selected_plugin_slot == Some(slot_id) {
                    self.selected_plugin_slot = None;
                }
                self.refresh_plugin_slots();
                Task::none()
            }

            Message::PluginParamChanged {
                slot_id,
                param_id,
                value,
            } => {
                self.host_rack
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .set_param(slot_id, param_id, value);
                if let Some(slot) = self.plugin_slots.iter_mut().find(|s| s.slot_id == slot_id) {
                    if let Some(entry) =
                        slot.param_values.iter_mut().find(|(id, _)| *id == param_id)
                    {
                        entry.1 = value;
                    }
                }
                Task::none()
            }

            Message::FreezePluginTarget(target) => {
                if self.freezing || self.editing {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let rack_file = self
                    .host_rack
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .to_rack_file();
                let bundle = proj.bundle.clone();
                let plan = proj.plan.clone();
                let limits = proj.limits;
                let project_root = proj.project_root.clone();
                let catalog = self.plugin_catalog.clone();
                let span = self.loop_range;
                let target_clone = target.clone();
                self.freezing = true;
                self.edit_error = None;
                self.last_reload_note = Some("Freezing plugin to pure .maac PCM...".into());
                Task::perform(
                    async move {
                        let handle = std::thread::spawn(move || {
                            freeze_target_to_maac(
                                &bundle,
                                &plan,
                                &limits,
                                &project_root,
                                &rack_file,
                                &catalog,
                                &target_clone,
                                span,
                            )
                            .map(Box::new)
                        });
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("freeze worker panicked".into()))
                    },
                    move |result| Message::FreezeFinished {
                        prev_source: prev_source.clone(),
                        target: target.clone(),
                        result,
                    },
                )
            }

            Message::FreezeFinished {
                prev_source,
                target,
                result,
            } => {
                self.freezing = false;
                match result {
                    Ok(outcome) => {
                        let Some(proj) = &self.project else {
                            return Task::none();
                        };
                        let entry_path = proj.entry_path.clone();
                        let project_root = proj.project_root.clone();
                        let summary = format!(
                            "{} ({}, {} KiB)",
                            outcome.summary,
                            outcome.frozen_node_id,
                            outcome.bytes / 1024
                        );
                        match load_from_edited(entry_path, project_root, outcome.edited) {
                            Ok(recompiled) => {
                                {
                                    let mut rack = self
                                        .host_rack
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    for slot in rack.summaries() {
                                        let matches_target = match &target {
                                            SlotTarget::MasterInsert => true,
                                            SlotTarget::TrackInstrument(n)
                                            | SlotTarget::NodeInsert(n) => matches!(
                                                &slot.target,
                                                SlotTarget::TrackInstrument(id)
                                                    | SlotTarget::NodeInsert(id)
                                                    if id == n
                                            ),
                                        };
                                        if matches_target {
                                            rack.set_bypassed(slot.slot_id, true);
                                        }
                                    }
                                }
                                self.refresh_plugin_slots();
                                self.undo_stack.push(prev_source);
                                if self.undo_stack.len() > 100 {
                                    self.undo_stack.remove(0);
                                }
                                self.redo_stack.clear();
                                self.edit_error = None;
                                return self.apply_in_memory_project(recompiled, summary);
                            }
                            Err(err) => {
                                self.edit_error = Some(format!("Freeze load failed: {err}"));
                            }
                        }
                    }
                    Err(err) => {
                        self.edit_error = Some(format!("Freeze failed: {err}"));
                    }
                }
                Task::none()
            }

            Message::OpenSamplerImportDialog => {
                if self.editing || self.project.is_none() {
                    return Task::none();
                }
                let dir = self
                    .project
                    .as_ref()
                    .map(|p| p.project_root.clone())
                    .unwrap_or_else(|| PathBuf::from("."));
                Task::perform(
                    async move {
                        rfd::FileDialog::new()
                            .set_directory(dir)
                            .add_filter(
                                "Sample Instruments (SF2 / SFZ)",
                                &["sf2", "SF2", "sfz", "SFZ"],
                            )
                            .pick_file()
                    },
                    Message::SamplerFilePicked,
                )
            }

            Message::SamplerFilePicked(None) => Task::none(),

            Message::SamplerFilePicked(Some(path)) => {
                let default_track = self.selected_node_id.clone().or_else(|| {
                    self.project.as_ref().and_then(|p| {
                        p.tracks
                            .iter()
                            .find(|t| t.note_count > 0)
                            .map(|t| t.name.clone())
                    })
                });
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                if ext == "sf2" {
                    match list_sf2_presets(&path) {
                        Ok(presets) if presets.len() > 1 => {
                            self.sf2_picker = Some((path, presets, default_track));
                            self.show_sidebar = true;
                            Task::none()
                        }
                        Ok(presets) if presets.len() == 1 => {
                            let p = &presets[0];
                            self.spawn_sampler_import(
                                path,
                                Some((p.bank, p.program)),
                                default_track,
                            )
                        }
                        Ok(_) => {
                            self.edit_error = Some("SF2 file contains no presets".into());
                            Task::none()
                        }
                        Err(err) => {
                            self.edit_error = Some(err);
                            Task::none()
                        }
                    }
                } else {
                    self.spawn_sampler_import(path, None, default_track)
                }
            }

            Message::SelectSf2TargetTrack(track) => {
                if let Some((_, _, target)) = self.sf2_picker.as_mut() {
                    *target = track;
                }
                Task::none()
            }

            Message::ImportSf2Preset { bank, program } => {
                let Some((path, _, target)) = self.sf2_picker.take() else {
                    return Task::none();
                };
                self.spawn_sampler_import(path, Some((bank, program)), target)
            }

            Message::CloseSf2Picker => {
                self.sf2_picker = None;
                Task::none()
            }

            Message::SamplerImported {
                prev_source,
                summary,
                result,
            } => {
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        return self.apply_in_memory_project(*data, summary);
                    }
                    Err(err) => {
                        self.edit_error = Some(format!("Sampler import failed: {err}"));
                    }
                }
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
                TimelineAction::Zoom { delta, anchor } => {
                    self.update(Message::ZoomDelta { delta, anchor })
                }
                TimelineAction::Pan(delta) => self.update(Message::PanDelta(delta)),
                TimelineAction::JumpToPin(pin_id) => self.update(Message::JumpToReviewPin(pin_id)),
            },

            Message::Tick => {
                // 1. Poll session & playback status.
                if let Some(session) = &self.session {
                    let s = session.status();
                    self.checkpoint_frame = s.last_checkpoint;
                    self.checkpoint_count = s.checkpoints;
                    self.worker_busy = s.busy;
                }
                if let Some(playback) = &self.playback {
                    let st = playback.status();
                    self.playhead_frame = st.position;
                    self.underruns = st.underruns;
                    self.stale = st.stale;
                    self.approximate = st.approximate;
                    self.playback_error = st.last_error;
                    if st.ended && self.audio.is_playing() {
                        self.audio.set_playing(false);
                    }
                }
                self.peaks = self.audio.peaks();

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
        }
    }
}
