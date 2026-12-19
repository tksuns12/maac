//! Playback, file I/O, audio/routing/takes/harmony, and transport update dispatcher.

mod audio_routing;
mod files_export;
mod transport;

use super::super::*;

impl StudioApp {
    pub(super) fn spawn_routing_edit<F>(&mut self, op: F) -> Task<Message>
    where
        F: FnOnce(&ProjectData) -> Result<(crate::project::EditedBundle, String), String>
            + Send
            + 'static,
    {
        if self.is_edit_blocked() {
            return Task::none();
        }
        let Some(proj) = self.project.clone() else {
            return Task::none();
        };
        let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
            return Task::none();
        };
        let project_gen = self.project_gen;
        self.editing = true;
        self.edit_error = None;
        Task::perform(
            async move {
                let handle = std::thread::spawn(move || {
                    let (edited, summary) = op(&proj)?;
                    let recompiled = load_from_edited(
                        proj.entry_path.clone(),
                        proj.project_root.clone(),
                        edited,
                    )?;
                    Ok((Box::new(recompiled), summary))
                });
                match handle.join() {
                    Ok(Ok((data, summary))) => Message::RoutingEditApplied {
                        project_gen,
                        prev_source,
                        summary,
                        result: Ok(data),
                    },
                    Ok(Err(err)) => Message::RoutingEditApplied {
                        project_gen,
                        prev_source,
                        summary: String::new(),
                        result: Err(err),
                    },
                    Err(_) => Message::RoutingEditApplied {
                        project_gen,
                        prev_source,
                        summary: String::new(),
                        result: Err("Routing edit worker panicked".into()),
                    },
                }
            },
            |m| m,
        )
    }

    pub(super) fn update_playback(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::OpenDialog
            | Message::FilePicked(..)
            | Message::ToggleRecentPicker
            | Message::OpenRecentProject(..)
            | Message::RemoveRecentProject(..)
            | Message::ClearRecentProjects
            | Message::FileDragHovered(..)
            | Message::FileDragLeft
            | Message::FileDropped(..)
            | Message::ImportMidiDialog
            | Message::ImportMidiPicked(..)
            | Message::NewProjectDialog
            | Message::NewProjectPathPicked(..)
            | Message::RecompileNow
            | Message::ProjectCompiled { .. }
            | Message::ExportWav { .. }
            | Message::ExportPathPicked { .. }
            | Message::ExportStems { .. }
            | Message::ExportStemsDirPicked { .. }
            | Message::ToggleAudioDevicePanel
            | Message::RefreshAudioDevices
            | Message::SelectOutputDevice(..)
            | Message::SelectInputDevice(..)
            | Message::ExportMidi
            | Message::ExportMidiPathPicked(..)
            | Message::ExportFinished(..) => self.update_files_export(message),
            Message::SelectAudioClip(..)
            | Message::ImportWavDialog
            | Message::ImportWavPicked(..)
            | Message::ToggleMicRecord
            | Message::AudioClipImported { .. }
            | Message::EditAudioClip { .. }
            | Message::AudioClipEdited { .. }
            | Message::SetMeterAt { .. }
            | Message::DeleteMeterPoint(..)
            | Message::AddTempoPointAtPlayhead(..)
            | Message::ToggleTempoShape(..)
            | Message::DeleteTempoPoint(..)
            | Message::CreateSendBus(..)
            | Message::ToggleTrackSend { .. }
            | Message::CreateSidechain { .. }
            | Message::AddLfoModulation { .. }
            | Message::DeleteModulation(..)
            | Message::CycleLfoWave
            | Message::SelectTakeRegion { .. }
            | Message::SplitCompRegion { .. }
            | Message::PromoteClipToTakeGroup(..)
            | Message::RecordMicTakeForGroup(..)
            | Message::ImportWavTakeDialog(..)
            | Message::ImportWavTakePicked { .. }
            | Message::SelectHarmonyChord { .. }
            | Message::SetHarmonyChord { .. }
            | Message::SplitHarmonyChord { .. }
            | Message::DeleteHarmonyChord { .. }
            | Message::CreateStarterHarmony
            | Message::RoutingEditApplied { .. } => self.update_audio_routing(message),
            other => self.update_transport(other),
        }
    }
}
