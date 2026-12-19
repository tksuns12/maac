//! External plugin hosting, Freeze, and SF2/SFZ sampler import handlers.

use super::super::*;

impl StudioApp {
    pub(super) fn update_plugins(&mut self, message: Message) -> Task<Message> {
        match message {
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
                self.sidebar_tab = SidebarTab::Inspect;
                self.show_collab = false;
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
                // Instantiate and activate the plugin completely outside `host_rack.lock()`
                // so slow DLL / AU / VST3 COM initialization never blocks audio rendering.
                let (sample_rate, max_block_frames) = {
                    let rack = self
                        .host_rack
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rack.format()
                };
                let res =
                    crate::plugins::instantiate_plugin(&descriptor, sample_rate, max_block_frames)
                        .and_then(|mut instance| {
                            let (cur_rate, cur_block) = {
                                let rack = self
                                    .host_rack
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                rack.format()
                            };
                            if (cur_rate - sample_rate).abs() >= 1e-6
                                || cur_block != max_block_frames
                            {
                                instance.activate(cur_rate, cur_block)?;
                            }
                            let (slot_id, replaced) = {
                                let mut rack = self
                                    .host_rack
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                rack.insert_instance(target, instance)
                            };
                            if let Some(mut old) = replaced {
                                old.close_native_ui();
                                drop(old);
                            }
                            Ok(slot_id)
                        });
                match res {
                    Ok(slot_id) => {
                        self.plugin_picker = None;
                        self.plugin_search.clear();
                        self.selected_plugin_slot = Some(slot_id);
                        self.edit_error = None;
                        self.refresh_plugin_slots();
                        self.preview_service.invalidate_cache();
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
                if let Some(id) = slot_id {
                    if let Ok(rack) = self.host_rack.try_lock() {
                        rack.sync_slot_params(&mut self.plugin_slots, id);
                    }
                    self.show_sidebar = true;
                    self.sidebar_tab = SidebarTab::Inspect;
                    self.show_collab = false;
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
                self.preview_service.invalidate_cache();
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
                self.preview_service.invalidate_cache();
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
                self.preview_service.invalidate_cache();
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
                if self.freezing || self.is_edit_blocked() {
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
                let project_gen = self.project_gen;
                self.freezing = true;
                self.edit_error = None;
                self.last_reload_note = Some("Freezing plugin to pure .maac PCM...".into());
                Task::perform(
                    async move {
                        run_blocking(move || {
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
                        })
                        .await
                        .unwrap_or_else(|_| Err("freeze worker panicked".into()))
                    },
                    move |result| Message::FreezeFinished {
                        project_gen,
                        prev_source: prev_source.clone(),
                        target: target.clone(),
                        result,
                    },
                )
            }

            Message::FreezeFinished {
                project_gen,
                prev_source,
                target,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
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
                if self.project.is_none() || self.is_edit_blocked() {
                    return Task::none();
                }
                let dir = self
                    .project
                    .as_ref()
                    .map(|p| p.project_root.clone())
                    .unwrap_or_else(|| PathBuf::from("."));
                Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .set_directory(dir)
                            .add_filter(
                                "Sample Instruments (SF2 / SFZ)",
                                &["sf2", "SF2", "sfz", "SFZ"],
                            )
                            .pick_file()
                            .await
                            .map(|f| f.path().to_path_buf())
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
                            self.sidebar_tab = SidebarTab::Inspect;
                            self.show_collab = false;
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
                        return self.apply_in_memory_project(*data, summary);
                    }
                    Err(err) => {
                        self.edit_error = Some(format!("Sampler import failed: {err}"));
                    }
                }
                Task::none()
            }

            _ => unreachable!("dispatched by update::mod"),
        }
    }
}
