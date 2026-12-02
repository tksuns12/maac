//! Note, hit, automation, mixer parameter, and history edit handlers.

use super::super::*;

impl StudioApp {
    pub(super) fn update_editing(&mut self, message: Message) -> Task<Message> {
        match message {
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
                if let (Some(proj), Some(a)) = (&self.project, &self.selected_note_address) {
                    if let Some(note) = proj.notes.iter().find(|n| &n.address == a) {
                        let midi = note.midi_pitch.round().clamp(0.0, 127.0) as u8;
                        let track_name = proj.tracks.get(note.track_idx).map(|t| t.name.clone());
                        self.audition_note_on_track(track_name, midi, note.velocity, false);
                    }
                }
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
                if let (Some(proj), Some(a)) = (&self.project, &self.selected_hit_address) {
                    if let Some(hit) = proj.hits.iter().find(|h| &h.address == a) {
                        if let Some(track) = proj.tracks.get(hit.track_idx) {
                            self.audition_hit_on_track(
                                track.name.clone(),
                                hit.key.clone(),
                                hit.velocity,
                            );
                        }
                    }
                }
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
                self.audition_hit_on_track(track_name.clone(), key.clone(), velocity);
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
                self.bpm_edit_draft = None;
                self.show_track_picker = false;
                self.native_fx_picker_target = None;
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
                let target_track = self.active_note_track_name();
                self.audition_note_on_track(
                    target_track.clone(),
                    midi_pitch.clamp(0, 127) as u8,
                    0.8,
                    false,
                );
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
                        let next_midi = (midi + pitch_semis).clamp(0, 127);
                        self.audition_note_on_track(None, next_midi as u8, 0.8, false);
                        return self.update(Message::ApplyNoteEdit {
                            source_path: info.path,
                            edit: NoteEdit::SetPitchMidi(next_midi),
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
                if self.editing || self.note_clipboard.is_empty() {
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
                            prev_source: prev_source.clone(),
                            summary: summary.replace("Recorded", "Pasted"),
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

            Message::QuantizeSelectedNotes => {
                if self.editing || self.selected_notes.is_empty() {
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
                if self.editing {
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
                if self.editing {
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

            Message::DeleteRegion(region_id) => {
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

            Message::ToggleTrackPicker => {
                self.show_track_picker = !self.show_track_picker;
                if self.show_track_picker {
                    self.show_sidebar = true;
                    self.show_collab = false;
                }
                Task::none()
            }

            Message::AddStdlibTrack(preset) => {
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
                            prev_source: prev_source.clone(),
                            node_id,
                            preset,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::TrackAdded {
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
                prev_source,
                node_id,
                preset,
                summary,
                result,
            } => {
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
                            prev_source: prev_source.clone(),
                            fx_id,
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::NativeFxInserted {
                            prev_source: prev_source.clone(),
                            fx_id: String::new(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::NativeFxInserted {
                prev_source,
                fx_id,
                summary,
                result,
            } => {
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
                if recorded.is_empty() || self.editing {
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
                            prev_source: prev_source.clone(),
                            summary,
                            result: Ok(data),
                        },
                        Err(err) => Message::RecordedMidiNotesApplied {
                            prev_source: prev_source.clone(),
                            summary: String::new(),
                            result: Err(err),
                        },
                    },
                )
            }

            Message::RecordedMidiNotesApplied {
                prev_source,
                summary,
                result,
            } => {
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

            _ => unreachable!("dispatched by update::mod"),
        }
    }

    fn spawn_bpm_update(&mut self, target_bpm: f32) -> Task<Message> {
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
                    let (edited, summary) =
                        set_project_bpm(&bundle, target_bpm, &limits, Some(&base_plan))?;
                    let mut recompiled = load_from_edited(entry_path, project_root, edited)?;
                    recompiled.compile_ms = started.elapsed().as_millis() as u64;
                    Ok((Box::new(recompiled), summary))
                });
                handle
                    .join()
                    .unwrap_or_else(|_| Err("BPM edit worker panicked".into()))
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

    fn spawn_simple_bundle_edit<F>(&mut self, status_note: String, edit_fn: F) -> Task<Message>
    where
        F: FnOnce(
                &maac::bundle::SourceBundle,
                &maac::plan::PlanLimits,
                &maac::PlanArtifact,
            ) -> Result<(crate::project::EditedBundle, String), String>
            + Send
            + 'static,
    {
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
        self.last_reload_note = Some(status_note);
        Task::perform(
            async move {
                let handle = std::thread::spawn(move || {
                    let started = Instant::now();
                    let (edited, summary) = edit_fn(&bundle, &limits, &base_plan)?;
                    let mut recompiled = load_from_edited(entry_path, project_root, edited)?;
                    recompiled.compile_ms = started.elapsed().as_millis() as u64;
                    Ok((Box::new(recompiled), summary))
                });
                handle
                    .join()
                    .unwrap_or_else(|_| Err("bundle edit worker panicked".into()))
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
}
