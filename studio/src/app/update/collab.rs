//! AI co-producer collaboration, review pin, telemetry, and A/B handlers.

use super::super::*;

impl StudioApp {
    pub(super) fn update_collab(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ToggleCollabPanel => {
                if self.show_sidebar && self.sidebar_tab == SidebarTab::Ai {
                    self.sidebar_tab = SidebarTab::Inspect;
                    self.show_collab = false;
                } else {
                    self.show_sidebar = true;
                    self.sidebar_tab = SidebarTab::Ai;
                    self.show_collab = true;
                    if self.audio_snapshot.is_none() && !self.audio_snapshot_busy {
                        return self.update(Message::RefreshAudioSnapshot);
                    }
                }
                Task::none()
            }

            Message::SelectSidebarTab(tab) => {
                self.show_sidebar = true;
                self.sidebar_tab = tab;
                self.show_collab = tab == SidebarTab::Ai;
                if tab == SidebarTab::Ai
                    && self.audio_snapshot.is_none()
                    && !self.audio_snapshot_busy
                {
                    return self.update(Message::RefreshAudioSnapshot);
                }
                Task::none()
            }

            Message::ToggleDawTools => {
                self.show_daw_tools = !self.show_daw_tools;
                Task::none()
            }

            Message::TogglePinsDrawer => {
                self.show_pins_drawer = !self.show_pins_drawer;
                Task::none()
            }

            Message::OpenQuickPin => {
                self.show_sidebar = true;
                self.sidebar_tab = SidebarTab::Ai;
                self.show_collab = true;
                self.show_pins_drawer = true;
                Task::none()
            }

            Message::OpenAiDiff => {
                self.show_code = true;
                self.code_tab = if self.external_change.is_some() {
                    CodeTab::ExternalDiff
                } else {
                    CodeTab::LiveCode
                };
                self.refresh_code_cache();
                Task::none()
            }

            Message::WelcomePromptChanged(val) => {
                self.welcome_prompt = val;
                Task::none()
            }

            Message::PickWelcomeStarter(prompt) => {
                self.welcome_prompt = prompt;
                Task::none()
            }

            Message::StartAiComposeFromWelcome => {
                let prompt = self.welcome_prompt.trim().to_owned();
                let effective = if prompt.is_empty() {
                    "Compose a warm, expressive 16-bar lo-fi Rhodes and acoustic drum groove at 92 BPM with clear chord changes and balanced mix.".to_owned()
                } else {
                    prompt
                };
                self.pending_ai_prompt = Some(effective);
                self.welcome_prompt.clear();
                self.update(Message::NewProjectDialog)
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
                self.sidebar_tab = SidebarTab::Ai;
                self.show_collab = true;
                self.show_pins_drawer = true;
                if let Some(end) = pin.end_frame {
                    if end > pin.frame + 256 {
                        self.apply_loop(Some(RenderSpan {
                            start: pin.frame,
                            end,
                        }));
                    }
                }
                self.seek_to(pin.frame);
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
                let project_gen = self.project_gen;
                Task::perform(
                    async move {
                        let handle =
                            std::thread::spawn(move || measure_region_audio(&proj, lr, ph));
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("audio snapshot worker panicked".into()))
                    },
                    move |res| Message::AudioSnapshotReady(project_gen, res),
                )
            }

            Message::AudioSnapshotReady(project_gen, result) => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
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
                if self.agent_running || self.editing || self.freezing {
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
                self.pending_watch_at = None;
                let project_gen = self.project_gen;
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
                        project_gen,
                        before_source: before_source.clone(),
                        before_project: before_proj_box.clone(),
                        prompt_label: prompt_label.clone(),
                        result,
                    },
                )
            }

            Message::AgentTurnFinished {
                project_gen,
                before_source,
                before_project,
                prompt_label,
                result,
            } => {
                if project_gen != self.project_gen {
                    return Task::none();
                }
                self.agent_running = false;
                self.last_self_save = Some(Instant::now());
                self.pending_watch_at = None;
                self.pending_external_reload = false;
                if let Some(watcher) = &self.watcher {
                    let _ = watcher.poll_latest();
                }
                match result {
                    Ok(outcome) => {
                        for pid in &outcome.resolved_pins {
                            if let Some(pin) = self.collab_pins.iter_mut().find(|p| p.id == *pid) {
                                pin.resolved = true;
                            }
                        }
                        if let Some(err) = outcome.compile_error {
                            self.edit_error = Some(format!("Agent edit compile error: {err}"));
                            if !outcome.diff.is_empty() {
                                self.external_change = Some(ExternalChange {
                                    prev_source: before_source,
                                    prev_files: outcome.before_files,
                                    diff: outcome.diff,
                                });
                            }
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

                            let diff = if !outcome.diff.is_empty() {
                                outcome.diff
                            } else {
                                compute_line_diff(&before_source, &after_source, 2)
                            };
                            if !diff.is_empty() {
                                self.external_change = Some(ExternalChange {
                                    prev_source: before_source.clone(),
                                    prev_files: outcome.before_files.clone(),
                                    diff,
                                });
                            }

                            let ab = AbComparison {
                                label: prompt_label,
                                before_source,
                                before_files: outcome.before_files,
                                before_project: *before_project,
                                after_source: after_source.clone(),
                                after_files: outcome.after_files,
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
                                    self.seek_to(span.start);
                                }
                            }
                            self.last_reload_note =
                                Some(format!("AI Edit ready (B: After) · {summary}"));
                            self.persist_collab_file();
                            return self.update(Message::RefreshAudioSnapshot);
                        } else {
                            self.saved_source = Some(before_source);
                            self.refresh_code_cache();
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
                if self.agent_running {
                    return Task::none();
                }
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
                    self.seek_to(span.start);
                    self.last_reload_note = Some("Looped AI-edited section".into());
                }
                Task::none()
            }

            Message::AcceptAiEdit => {
                if self.agent_running {
                    return Task::none();
                }
                let Some(ab) = self.ab_comparison.take() else {
                    return Task::none();
                };
                if let Err(err) = write_bundle_sources_to_disk(&ab.after_project, &ab.after_files) {
                    self.ab_comparison = Some(ab);
                    self.edit_error = Some(format!("Failed to write AI edit: {err}"));
                    self.last_reload_note = Some(format!("Accept AI edit failed: {err}"));
                    return Task::none();
                }
                self.undo_stack.push(ab.before_source);
                self.redo_stack.clear();
                self.saved_source = Some(ab.after_source.clone());
                self.external_change = None;
                self.edit_error = None;
                self.last_self_save = Some(Instant::now());
                self.pending_watch_at = None;
                self.pending_external_reload = false;
                if ab.active_side != AbSide::After {
                    self.apply_ab_project(ab.after_project);
                } else {
                    self.refresh_code_cache();
                }
                self.last_reload_note = Some("Accepted AI edit (Cmd+Z still undoes)".into());
                Task::none()
            }

            Message::RejectAiEdit => {
                if self.agent_running {
                    return Task::none();
                }
                let Some(ab) = self.ab_comparison.take() else {
                    return Task::none();
                };
                if let Err(err) = revert_ab_files_to_disk(&ab) {
                    self.ab_comparison = Some(ab);
                    self.edit_error = Some(format!("Failed to revert AI edit: {err}"));
                    self.last_reload_note = Some(format!("Reject AI edit failed: {err}"));
                    return Task::none();
                }
                self.last_self_save = Some(Instant::now());
                self.pending_watch_at = None;
                self.pending_external_reload = false;
                self.saved_source = Some(ab.before_source);
                self.external_change = None;
                self.edit_error = None;
                self.apply_ab_project(ab.before_project);
                self.last_reload_note = Some("Reverted to A: Before AI Edit".into());
                Task::none()
            }

            _ => unreachable!("dispatched by update::mod"),
        }
    }
}
