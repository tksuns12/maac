//! Native MaaC audio clips, mic capture, timing/routing, takes & comping, and harmony chord track handlers.

use super::super::super::*;

impl StudioApp {
    pub(super) fn update_audio_routing(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SelectAudioClip(clip_id) => {
                self.selected_audio_clip_id = clip_id;
                if self.selected_audio_clip_id.is_some() {
                    self.selected_note_address = None;
                    self.selected_notes.clear();
                    self.selected_hit_address = None;
                    self.sidebar_tab = SidebarTab::Audio;
                    self.show_collab = false;
                }
                Task::none()
            }

            Message::ImportWavDialog => {
                let dir = self.project.as_ref().map(|p| p.project_root.clone());
                Task::perform(
                    async move {
                        let mut dlg =
                            rfd::AsyncFileDialog::new().add_filter("WAV Audio", &["wav", "WAV"]);
                        if let Some(d) = dir {
                            dlg = dlg.set_directory(d);
                        }
                        dlg.pick_file().await.map(|f| f.path().to_path_buf())
                    },
                    Message::ImportWavPicked,
                )
            }

            Message::ImportWavPicked(Some(wav_path)) => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let at_frame = self.playhead_frame;
                let label = wav_path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "wav_clip".into());
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                self.last_reload_note = Some(format!("Importing WAV {label}..."));
                Task::perform(
                    async move {
                        match run_blocking(move || {
                            let (rate, ch, samples) = read_wav_to_pcm_f32(&wav_path)?;
                            let (edited, _pcm_path, clip_id, summary) = import_pcm_as_audio_clip(
                                &proj.bundle,
                                &proj.project_root,
                                &label,
                                rate,
                                ch,
                                &samples,
                                at_frame,
                                proj.sample_rate_hz,
                                &proj.limits,
                                Some(&proj.plan),
                            )?;
                            let recompiled = load_from_edited(
                                proj.entry_path.clone(),
                                proj.project_root.clone(),
                                edited,
                            )?;
                            Ok((Box::new(recompiled), clip_id, summary))
                        })
                        .await
                        {
                            Ok(Ok((recompiled, clip_id, summary))) => Message::AudioClipImported {
                                project_gen,
                                prev_source,
                                clip_id,
                                summary,
                                result: Ok(recompiled),
                            },
                            Ok(Err(err)) => Message::AudioClipImported {
                                project_gen,
                                prev_source,
                                clip_id: String::new(),
                                summary: String::new(),
                                result: Err(err),
                            },
                            Err(()) => Message::AudioClipImported {
                                project_gen,
                                prev_source,
                                clip_id: String::new(),
                                summary: String::new(),
                                result: Err("WAV import worker panicked".into()),
                            },
                        }
                    },
                    |m| m,
                )
            }
            Message::ImportWavPicked(None) => Task::none(),

            Message::ToggleMicRecord => {
                if let Some(recorder) = self.mic_recorder.take() {
                    self.audio.set_playing(false);
                    let recorded = recorder.stop();
                    if recorded.frame_count() == 0 {
                        self.last_reload_note = Some("Mic recording empty — discarded".into());
                        return Task::none();
                    }
                    if self.is_edit_blocked() {
                        return Task::none();
                    }
                    let Some(proj) = self.project.clone() else {
                        return Task::none();
                    };
                    let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned()
                    else {
                        return Task::none();
                    };
                    let at_frame = self.mic_rec_start_frame;
                    let target_take_group = self.mic_target_take_group.take();
                    let project_gen = self.project_gen;
                    self.editing = true;
                    self.edit_error = None;
                    self.last_reload_note = Some(format!(
                        "Encoding mic take ({:.1}s from {})...",
                        recorded.frame_count() as f64 / f64::from(recorded.sample_rate.max(1)),
                        recorded.device_name
                    ));
                    return Task::perform(
                        async move {
                            match run_blocking(move || {
                                let (edited, clip_id, summary) =
                                    if let Some(group) = target_take_group {
                                        let (ed, _p, _tk, sum) = add_pcm_take_to_group(
                                            &proj.bundle,
                                            &proj.project_root,
                                            &group,
                                            "mic_take",
                                            recorded.sample_rate,
                                            recorded.channels,
                                            &recorded.samples,
                                            &proj.limits,
                                            Some(&proj.plan),
                                        )?;
                                        (ed, String::new(), sum)
                                    } else {
                                        let (ed, _p, cid, sum) = import_pcm_as_audio_clip(
                                            &proj.bundle,
                                            &proj.project_root,
                                            "mic_take",
                                            recorded.sample_rate,
                                            recorded.channels,
                                            &recorded.samples,
                                            at_frame,
                                            proj.sample_rate_hz,
                                            &proj.limits,
                                            Some(&proj.plan),
                                        )?;
                                        (ed, cid, sum)
                                    };
                                let recompiled = load_from_edited(
                                    proj.entry_path.clone(),
                                    proj.project_root.clone(),
                                    edited,
                                )?;
                                Ok((Box::new(recompiled), clip_id, summary))
                            })
                            .await
                            {
                                Ok(Ok((recompiled, clip_id, summary))) => {
                                    Message::AudioClipImported {
                                        project_gen,
                                        prev_source,
                                        clip_id,
                                        summary,
                                        result: Ok(recompiled),
                                    }
                                }
                                Ok(Err(err)) => Message::AudioClipImported {
                                    project_gen,
                                    prev_source,
                                    clip_id: String::new(),
                                    summary: String::new(),
                                    result: Err(err),
                                },
                                Err(()) => Message::AudioClipImported {
                                    project_gen,
                                    prev_source,
                                    clip_id: String::new(),
                                    summary: String::new(),
                                    result: Err("Mic recording worker panicked".into()),
                                },
                            }
                        },
                        |m| m,
                    );
                }

                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                match AudioInputRecorder::start(
                    self.selected_input_device.as_deref(),
                    proj.sample_rate_hz,
                ) {
                    Ok(rec) => {
                        let dev = rec.device_name().to_owned();
                        self.mic_rec_start_frame = self.playhead_frame;
                        self.mic_recorder = Some(rec);
                        self.ensure_playback_started();
                        self.audio.sync_transport(
                            self.playhead_frame,
                            self.loop_range.map(|r| (r.start, r.end)),
                        );
                        self.audio.set_playing(true);
                        self.last_reload_note =
                            Some(format!("Recording mic ({dev})... click Mic ■ to finish"));
                    }
                    Err(err) => {
                        self.playback_error = Some(format!("Mic input unavailable: {err}"));
                    }
                }
                Task::none()
            }

            Message::AudioClipImported {
                project_gen,
                prev_source,
                clip_id,
                summary,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        self.selected_audio_clip_id = Some(clip_id);
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::EditAudioClip { clip_id, edit } => {
                if self.is_edit_blocked() {
                    return Task::none();
                }
                let Some(proj) = self.project.clone() else {
                    return Task::none();
                };
                let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
                    return Task::none();
                };
                let clear_selection = matches!(edit, AudioClipEdit::Delete);
                let project_gen = self.project_gen;
                self.editing = true;
                self.edit_error = None;
                Task::perform(
                    async move {
                        match run_blocking(move || {
                            let (edited, summary) = apply_audio_clip_edit(
                                &proj.bundle,
                                &clip_id,
                                edit,
                                &proj.limits,
                                Some(&proj.plan),
                            )?;
                            let recompiled = load_from_edited(
                                proj.entry_path.clone(),
                                proj.project_root.clone(),
                                edited,
                            )?;
                            Ok((Box::new(recompiled), summary))
                        })
                        .await
                        {
                            Ok(Ok((recompiled, summary))) => Message::AudioClipEdited {
                                project_gen,
                                prev_source,
                                clear_selection,
                                summary,
                                result: Ok(recompiled),
                            },
                            Ok(Err(err)) => Message::AudioClipEdited {
                                project_gen,
                                prev_source,
                                clear_selection,
                                summary: String::new(),
                                result: Err(err),
                            },
                            Err(()) => Message::AudioClipEdited {
                                project_gen,
                                prev_source,
                                clear_selection,
                                summary: String::new(),
                                result: Err("Audio clip edit worker panicked".into()),
                            },
                        }
                    },
                    |m| m,
                )
            }

            Message::AudioClipEdited {
                project_gen,
                prev_source,
                clear_selection,
                summary,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.editing = false;
                match result {
                    Ok(data) => {
                        self.undo_stack.push(prev_source);
                        if self.undo_stack.len() > 100 {
                            self.undo_stack.remove(0);
                        }
                        self.redo_stack.clear();
                        self.edit_error = None;
                        if clear_selection {
                            self.selected_audio_clip_id = None;
                        }
                        let ms = data.compile_ms;
                        return self.apply_in_memory_project(*data, format!("{summary} ({ms} ms)"));
                    }
                    Err(err) => {
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            Message::SetMeterAt {
                at_playhead,
                num,
                den,
            } => {
                let at_q = if at_playhead {
                    self.project
                        .as_ref()
                        .map(|p| {
                            let q = p.frame_to_score_q(self.playhead_frame).round().max(0.0) as i64;
                            (q, 1)
                        })
                        .unwrap_or((0, 1))
                } else {
                    (0, 1)
                };
                self.spawn_routing_edit(move |proj| {
                    set_project_meter(&proj.bundle, at_q, num, den, &proj.limits, Some(&proj.plan))
                })
            }
            Message::DeleteMeterPoint(idx) => self.spawn_routing_edit(move |proj| {
                delete_meter_point(&proj.bundle, idx, &proj.limits, Some(&proj.plan))
            }),
            Message::AddTempoPointAtPlayhead(delta_bpm) => {
                let Some(proj) = &self.project else {
                    return Task::none();
                };
                let q = proj.frame_to_score_q(self.playhead_frame).round().max(4.0) as i64;
                let target_bpm = (proj.tempo_bpm + delta_bpm).clamp(30.0, 280.0);
                self.spawn_routing_edit(move |p| {
                    upsert_tempo_point(
                        &p.bundle,
                        (q, 1),
                        target_bpm,
                        "step",
                        &p.limits,
                        Some(&p.plan),
                    )
                })
            }
            Message::ToggleTempoShape(idx) => self.spawn_routing_edit(move |proj| {
                toggle_tempo_point_shape(&proj.bundle, idx, &proj.limits, Some(&proj.plan))
            }),
            Message::DeleteTempoPoint(idx) => self.spawn_routing_edit(move |proj| {
                delete_tempo_point(&proj.bundle, idx, &proj.limits, Some(&proj.plan))
            }),
            Message::CreateSendBus(kind) => self.spawn_routing_edit(move |proj| {
                create_send_fx_bus(&proj.bundle, kind, &proj.limits, Some(&proj.plan))
                    .map(|(ed, _, summary)| (ed, summary))
            }),
            Message::ToggleTrackSend {
                source_node,
                send_bus,
            } => self.spawn_routing_edit(move |proj| {
                toggle_track_send_connection(
                    &proj.bundle,
                    &source_node,
                    &send_bus,
                    &proj.limits,
                    Some(&proj.plan),
                )
            }),
            Message::CreateSidechain {
                key_node,
                target_node,
            } => self.spawn_routing_edit(move |proj| {
                create_sidechain_duck(
                    &proj.bundle,
                    &key_node,
                    &target_node,
                    &proj.limits,
                    Some(&proj.plan),
                )
                .map(|(ed, _, summary)| (ed, summary))
            }),
            Message::AddLfoModulation {
                target_node,
                target_param,
                amount_num,
                amount_den,
                amount_unit,
                period_q,
                wave,
            } => self.spawn_routing_edit(move |proj| {
                add_lfo_modulation(
                    &proj.bundle,
                    &target_node,
                    &target_param,
                    amount_num,
                    amount_den,
                    amount_unit.as_deref(),
                    period_q,
                    wave,
                    &proj.limits,
                    Some(&proj.plan),
                )
                .map(|(ed, _, summary)| (ed, summary))
            }),
            Message::DeleteModulation(mod_id) => self.spawn_routing_edit(move |proj| {
                delete_modulation(&proj.bundle, &mod_id, &proj.limits, Some(&proj.plan))
            }),
            Message::CycleLfoWave => {
                self.lfo_wave = self.lfo_wave.next();
                Task::none()
            }
            Message::SelectTakeRegion {
                group,
                region,
                take,
            } => self.spawn_routing_edit(move |proj| {
                select_take_for_region(
                    &proj.bundle,
                    &group,
                    &region,
                    &take,
                    &proj.limits,
                    Some(&proj.plan),
                )
            }),
            Message::SplitCompRegion { group, region } => self.spawn_routing_edit(move |proj| {
                split_comp_region(
                    &proj.bundle,
                    &group,
                    &region,
                    &proj.limits,
                    Some(&proj.plan),
                )
            }),
            Message::PromoteClipToTakeGroup(clip_id) => self.spawn_routing_edit(move |proj| {
                promote_clip_to_take_group(&proj.bundle, &clip_id, &proj.limits, Some(&proj.plan))
                    .map(|(ed, _, summary)| (ed, summary))
            }),
            Message::RecordMicTakeForGroup(group) => {
                if self.mic_recorder.is_some() {
                    return self.update(Message::ToggleMicRecord);
                }
                self.mic_target_take_group = Some(group);
                self.update(Message::ToggleMicRecord)
            }
            Message::ImportWavTakeDialog(group) => {
                let start_dir = self
                    .project
                    .as_ref()
                    .and_then(|p| p.entry_path.parent())
                    .map(std::path::Path::to_path_buf);
                Task::perform(
                    async move {
                        let mut dlg = rfd::AsyncFileDialog::new()
                            .set_title("Import WAV as Alternate Take")
                            .add_filter("WAV Audio", &["wav"]);
                        if let Some(dir) = start_dir {
                            dlg = dlg.set_directory(dir);
                        }
                        dlg.pick_file().await.map(|f| f.path().to_path_buf())
                    },
                    move |path| Message::ImportWavTakePicked {
                        group: group.clone(),
                        path,
                    },
                )
            }
            Message::ImportWavTakePicked {
                group,
                path: Some(path),
            } => {
                let label = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("take")
                    .to_owned();
                self.spawn_routing_edit(move |proj| {
                    let (rate, ch, samples) = read_wav_to_pcm_f32(&path)?;
                    add_pcm_take_to_group(
                        &proj.bundle,
                        &proj.project_root,
                        &group,
                        &label,
                        rate,
                        ch,
                        &samples,
                        &proj.limits,
                        Some(&proj.plan),
                    )
                    .map(|(ed, _, _, summary)| (ed, summary))
                })
            }
            Message::ImportWavTakePicked { path: None, .. } => Task::none(),
            Message::SelectHarmonyChord {
                harmony_id,
                entry_index,
            } => {
                self.selected_harmony_slot = Some((harmony_id, entry_index));
                self.sidebar_tab = SidebarTab::Arrange;
                self.show_collab = false;
                Task::none()
            }
            Message::SetHarmonyChord {
                harmony_id,
                entry_index,
                chord_name,
            } => {
                self.selected_harmony_slot = Some((harmony_id.clone(), entry_index));
                self.spawn_routing_edit(move |proj| {
                    set_harmony_chord_name(
                        &proj.bundle,
                        &harmony_id,
                        entry_index,
                        &chord_name,
                        &proj.limits,
                        Some(&proj.plan),
                    )
                })
            }
            Message::SplitHarmonyChord {
                harmony_id,
                entry_index,
                chord_name,
            } => {
                self.selected_harmony_slot = Some((harmony_id.clone(), entry_index + 1));
                self.spawn_routing_edit(move |proj| {
                    split_harmony_chord_slot(
                        &proj.bundle,
                        &harmony_id,
                        entry_index,
                        &chord_name,
                        &proj.limits,
                        Some(&proj.plan),
                    )
                })
            }
            Message::DeleteHarmonyChord {
                harmony_id,
                entry_index,
            } => {
                self.selected_harmony_slot =
                    Some((harmony_id.clone(), entry_index.saturating_sub(1)));
                self.spawn_routing_edit(move |proj| {
                    delete_harmony_chord(
                        &proj.bundle,
                        &harmony_id,
                        entry_index,
                        &proj.limits,
                        Some(&proj.plan),
                    )
                })
            }
            Message::CreateStarterHarmony => self.spawn_routing_edit(|proj| {
                create_starter_harmony(&proj.bundle, &proj.limits, Some(&proj.plan))
                    .map(|(ed, _, summary)| (ed, summary))
            }),
            Message::RoutingEditApplied {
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
                        self.edit_error = Some(err);
                    }
                }
                Task::none()
            }

            _ => unreachable!("dispatched by update::playback"),
        }
    }
}
