//! Domain-split message handling (`StudioApp::update`) for MaaC Studio.

mod collab;
mod editing;
mod playback;
mod plugins;
mod updater;

use super::*;

impl StudioApp {
    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SelectNote(..)
            | Message::SelectHit(..)
            | Message::AddHitAt { .. }
            | Message::HitAdded { .. }
            | Message::ToggleAutomation
            | Message::SelectAutoLane(..)
            | Message::SelectAutoPoint { .. }
            | Message::AutoValueSliderChanged(..)
            | Message::CommitAutoPointValue
            | Message::ApplyAutoPointEdit { .. }
            | Message::AddAutoPoint { .. }
            | Message::DeleteAutoPoint { .. }
            | Message::ToggleSelectNote(..)
            | Message::SelectNotesBox(..)
            | Message::ClearSelection
            | Message::VelocitySliderChanged(..)
            | Message::CommitVelocity
            | Message::ApplyBatchNoteEdit(..)
            | Message::MaterializeSelectedNote
            | Message::MaterializedApplied { .. }
            | Message::AddNoteAt { .. }
            | Message::NoteAdded { .. }
            | Message::ApplyNoteEdit { .. }
            | Message::NoteEditApplied { .. }
            | Message::Undo
            | Message::Redo
            | Message::HistoryRestored { .. }
            | Message::SaveToDisk
            | Message::KeyboardNoteNudge { .. }
            | Message::KeyboardDeleteNote
            | Message::KeyboardDuplicateNote
            | Message::CopySelectedNotes
            | Message::PasteNotesAtPlayhead
            | Message::QuantizeSelectedNotes
            | Message::DiscardUnsavedEdits
            | Message::RevertExternalEdit
            | Message::DismissExternalChange
            | Message::NodeParamDraft { .. }
            | Message::CommitNodeParam { .. }
            | Message::ResetNodeParam { .. }
            | Message::StepBpm(..)
            | Message::OpenBpmEditor
            | Message::BpmInputChanged(..)
            | Message::CommitBpmInput
            | Message::CancelBpmEditor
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
            | Message::RecordedMidiNotesApplied { .. } => self.update_editing(message),
            Message::PluginScanReady(..)
            | Message::OpenPluginPicker { .. }
            | Message::ClosePluginPicker
            | Message::PluginSearchChanged(..)
            | Message::AddPluginSlot { .. }
            | Message::SelectPluginSlot(..)
            | Message::TogglePluginNativeUi(..)
            | Message::TogglePluginBypass(..)
            | Message::RemovePluginSlot(..)
            | Message::PluginParamChanged { .. }
            | Message::FreezePluginTarget(..)
            | Message::FreezeFinished { .. }
            | Message::OpenSamplerImportDialog
            | Message::SamplerFilePicked(..)
            | Message::SelectSf2TargetTrack(..)
            | Message::ImportSf2Preset { .. }
            | Message::CloseSf2Picker
            | Message::SamplerImported { .. } => self.update_plugins(message),
            Message::ToggleCollabPanel
            | Message::SelectSidebarTab(..)
            | Message::ToggleDawTools
            | Message::TogglePinsDrawer
            | Message::OpenQuickPin
            | Message::OpenAiDiff
            | Message::WelcomePromptChanged(..)
            | Message::PickWelcomeStarter(..)
            | Message::StartAiComposeFromWelcome
            | Message::SelectAgentBackend(..)
            | Message::ToggleAutoLoopAiEdit
            | Message::CollabPinDraftChanged(..)
            | Message::AddReviewPin
            | Message::TogglePinResolved(..)
            | Message::DeleteReviewPin(..)
            | Message::JumpToReviewPin(..)
            | Message::RefreshAudioSnapshot
            | Message::AudioSnapshotReady(..)
            | Message::CopyCollabContext
            | Message::CollabPromptChanged(..)
            | Message::SendCollabPrompt(..)
            | Message::AgentTurnFinished { .. }
            | Message::SwitchAbSide(..)
            | Message::JumpAndLoopAiEdit
            | Message::AcceptAiEdit
            | Message::RejectAiEdit => self.update_collab(message),
            Message::CheckForUpdates { .. }
            | Message::UpdateCheckFinished { .. }
            | Message::InstallAvailableUpdate
            | Message::UpdateInstallFinished(..)
            | Message::OpenUpdateReleasePage(..)
            | Message::DismissUpdateBanner => self.update_updater(message),
            other => self.update_playback(other),
        }
    }
}
