//! Direct editing message dispatcher (notes/hits/automation/history vs song/arrangement/mixer/FX).

mod notes;
mod song_mixer;

use super::super::*;

impl StudioApp {
    pub(super) fn update_editing(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NodeParamDraft { .. }
            | Message::CommitNodeParam { .. }
            | Message::ResetNodeParam { .. }
            | Message::CopySelectedNotes
            | Message::PasteNotesAtPlayhead
            | Message::QuantizeSelectedNotes
            | Message::StepBpm(..)
            | Message::OpenBpmEditor
            | Message::BpmInputChanged(..)
            | Message::CancelBpmEditor
            | Message::CommitBpmInput
            | Message::RegionNameDraftChanged(..)
            | Message::AddRegionFromLoop
            | Message::DeleteRegion(..)
            | Message::ToggleTrackPicker
            | Message::AddStdlibTrack(..)
            | Message::TrackAdded { .. }
            | Message::EditPlacementAt { .. }
            | Message::EditPlacementCount { .. }
            | Message::DuplicatePlacement(..)
            | Message::DeletePlacement(..)
            | Message::EditPatternLength { .. }
            | Message::DeleteTrack(..)
            | Message::OpenNativeFxPicker(..)
            | Message::CloseNativeFxPicker
            | Message::InsertNativeFx { .. }
            | Message::NativeFxInserted { .. }
            | Message::RemoveNativeFx(..)
            | Message::CommitRecordedMidiNotes
            | Message::RecordedMidiNotesApplied { .. } => self.update_editing_song_mixer(message),
            other => self.update_editing_notes(other),
        }
    }

    pub(super) fn spawn_bpm_update(&mut self, target_bpm: f32) -> Task<Message> {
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

    pub(super) fn spawn_simple_bundle_edit<F>(
        &mut self,
        status_note: String,
        edit_fn: F,
    ) -> Task<Message>
    where
        F: FnOnce(
                &maac::bundle::SourceBundle,
                &maac::plan::PlanLimits,
                &maac::PlanArtifact,
            ) -> Result<(crate::project::EditedBundle, String), String>
            + Send
            + 'static,
    {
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
}
