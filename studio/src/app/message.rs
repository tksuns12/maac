//! Application message enum and small UI state structs for MaaC Studio.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use maac::dsp::RenderSpan;

use crate::analysis::AnalysisSummary;
use crate::audio_clips::AudioClipEdit;
use crate::code_view::DiffSummary;
use crate::collab::{AbSide, AgentKind, AgentTurnOutcome, AudioRegionSnapshot};
use crate::editor::{BatchNoteEdit, NoteEdit, StdlibInstrumentPreset};
use crate::mixer::NativeFxPreset;
use crate::plugins::freeze::FreezeOutcome;
use crate::plugins::{PluginDescriptor, PluginKind, SlotTarget};
use crate::project::ProjectData;
use crate::routing::{LfoWave, SendBusKind};
use crate::timeline::TimelineAction;
use crate::updater::UpdateCheckOutcome;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeTab {
    LiveCode,
    UnsavedDiff,
    ExternalDiff,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SidebarTab {
    Inspect,
    Arrange,
    Audio,
    Ai,
}

#[derive(Clone, Debug)]
pub(super) struct ExternalChange {
    pub(super) prev_source: String,
    pub(super) prev_files: BTreeMap<String, String>,
    pub(super) diff: DiffSummary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryRestoreKind {
    Undo,
    Redo,
    DiscardUnsaved,
    RevertExternal,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CountInState {
    pub(super) beats_total: u32,
    pub(super) beats_fired: u32,
    pub(super) beat_duration: Duration,
    pub(super) next_beat_at: Instant,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CopiedNote {
    pub(super) offset_q: f64,
    pub(super) dur_q: f64,
    pub(super) midi: i32,
    pub(super) velocity: f32,
}

#[derive(Debug, Clone)]
pub enum Message {
    OpenDialog,
    FilePicked(Option<PathBuf>),
    ToggleRecentPicker,
    OpenRecentProject(PathBuf),
    RemoveRecentProject(PathBuf),
    ClearRecentProjects,
    FileDragHovered(PathBuf),
    FileDragLeft,
    FileDropped(PathBuf),
    NewProjectDialog,
    NewProjectPathPicked(Option<PathBuf>),
    ProjectCompiled {
        path: PathBuf,
        is_reload: bool,
        force_reload: bool,
        project_gen: u64,
        result: Result<Box<ProjectData>, String>,
    },
    TogglePlay,
    StopToStart,
    Seek(u64),
    SetLoop(Option<RenderSpan>),
    LoopRegion(RenderSpan),
    ToggleLoop,
    ToggleSnap,
    ToggleFollow,
    ToggleWatch(bool),
    ToggleTrackVisible(usize),
    ToggleTrackMute(usize),
    ToggleTrackSolo(usize),
    ClearSoloMute,
    SelectNote(Option<String>),
    ToggleSelectNote(String),
    SelectNotesBox(Vec<String>),
    ClearSelection,
    ApplyNoteEdit {
        source_path: Vec<String>,
        edit: NoteEdit,
    },
    ApplyBatchNoteEdit(BatchNoteEdit),
    MaterializeSelectedNote,
    MaterializedApplied {
        project_gen: u64,
        prev_source: String,
        remapped_addr: Option<String>,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    AddNoteAt {
        frame: u64,
        midi_pitch: i32,
    },
    NoteAdded {
        project_gen: u64,
        prev_source: String,
        new_source_path: Vec<String>,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    SelectHit(Option<String>),
    AddHitAt {
        frame: u64,
        velocity: f32,
    },
    HitAdded {
        project_gen: u64,
        prev_source: String,
        new_source_path: Vec<String>,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    ToggleAutomation,
    SelectAutoLane(usize),
    SelectAutoPoint {
        lane_idx: usize,
        point_idx: usize,
    },
    AutoValueSliderChanged(f32),
    CommitAutoPointValue,
    ApplyAutoPointEdit {
        lane_idx: usize,
        point_idx: usize,
        value: Option<f32>,
        shape: Option<String>,
    },
    AddAutoPoint {
        lane_idx: usize,
        frame: u64,
        value: f32,
    },
    DeleteAutoPoint {
        lane_idx: usize,
        point_idx: usize,
    },
    VelocitySliderChanged(f32),
    CommitVelocity,
    NoteEditApplied {
        project_gen: u64,
        prev_source: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    Undo,
    Redo,
    HistoryRestored {
        project_gen: u64,
        kind: HistoryRestoreKind,
        prev_source: String,
        result: Result<Box<ProjectData>, String>,
    },
    SaveToDisk,
    KeyboardNoteNudge {
        pitch_semis: i32,
        at_q16: i64,
    },
    KeyboardDeleteNote,
    KeyboardDuplicateNote,
    CopySelectedNotes,
    PasteNotesAtPlayhead,
    QuantizeSelectedNotes,
    ToggleMusicalTyping,
    MusicalKeyDown(char),
    MusicalKeyUp(char),
    ShiftTypingOctave(i32),
    CycleScaleKind,
    CycleScaleRoot,
    ToggleMixer,
    SelectMixerNode(Option<String>),
    NodeParamDraft {
        node_id: String,
        param_name: String,
        value: f32,
    },
    CommitNodeParam {
        node_id: String,
        param_name: String,
    },
    ResetNodeParam {
        node_id: String,
        param_name: String,
    },
    PluginScanReady(Vec<PluginDescriptor>),
    OpenPluginPicker {
        target: SlotTarget,
        kind: PluginKind,
    },
    ClosePluginPicker,
    PluginSearchChanged(String),
    AddPluginSlot {
        target: SlotTarget,
        descriptor: PluginDescriptor,
    },
    SelectPluginSlot(Option<u64>),
    TogglePluginNativeUi(u64),
    TogglePluginBypass(u64),
    RemovePluginSlot(u64),
    PluginParamChanged {
        slot_id: u64,
        param_id: u32,
        value: f32,
    },
    FreezePluginTarget(SlotTarget),
    FreezeFinished {
        project_gen: u64,
        prev_source: String,
        target: SlotTarget,
        result: Result<Box<FreezeOutcome>, String>,
    },
    OpenSamplerImportDialog,
    SamplerFilePicked(Option<PathBuf>),
    SelectSf2TargetTrack(Option<String>),
    ImportSf2Preset {
        bank: u16,
        program: u16,
    },
    CloseSf2Picker,
    SamplerImported {
        project_gen: u64,
        prev_source: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    ToggleCodePanel,
    SelectCodeTab(CodeTab),
    ToggleCodeFocused,
    DiscardUnsavedEdits,
    RevertExternalEdit,
    DismissExternalChange,
    DismissPendingExternalReload,
    // AI + Human Live Collaboration
    ToggleCollabPanel,
    SelectSidebarTab(SidebarTab),
    SelectAgentBackend(AgentKind),
    ToggleAutoLoopAiEdit,
    CollabPinDraftChanged(String),
    AddReviewPin,
    TogglePinResolved(u64),
    DeleteReviewPin(u64),
    JumpToReviewPin(u64),
    RefreshAudioSnapshot,
    AudioSnapshotReady(u64, Result<AudioRegionSnapshot, String>),
    CopyCollabContext,
    CollabPromptChanged(String),
    SendCollabPrompt(Option<String>),
    AgentTurnFinished {
        project_gen: u64,
        before_source: String,
        before_project: Box<ProjectData>,
        prompt_label: String,
        result: Result<Box<AgentTurnOutcome>, String>,
    },
    SwitchAbSide(AbSide),
    JumpAndLoopAiEdit,
    AcceptAiEdit,
    RejectAiEdit,
    GainChanged(f32),
    ZoomDelta {
        delta: f32,
        anchor: f32,
    },
    ZoomFit,
    PanDelta(f32),
    ScrollChanged(f32),
    RecompileNow,
    ExportWav {
        loop_only: bool,
    },
    ExportPathPicked {
        loop_only: bool,
        path: Option<PathBuf>,
    },
    ExportStems {
        loop_only: bool,
    },
    ExportStemsDirPicked {
        loop_only: bool,
        dir: Option<PathBuf>,
    },
    ToggleAudioDevicePanel,
    RefreshAudioDevices,
    SelectOutputDevice(Option<String>),
    SelectInputDevice(Option<String>),
    SelectAudioClip(Option<String>),
    ImportWavDialog,
    ImportWavPicked(Option<PathBuf>),
    ToggleMicRecord,
    AudioClipImported {
        project_gen: u64,
        prev_source: String,
        clip_id: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    EditAudioClip {
        clip_id: String,
        edit: AudioClipEdit,
    },
    AudioClipEdited {
        project_gen: u64,
        prev_source: String,
        clear_selection: bool,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    SetMeterAt {
        at_playhead: bool,
        num: u32,
        den: u32,
    },
    DeleteMeterPoint(usize),
    AddTempoPointAtPlayhead(f32),
    ToggleTempoShape(usize),
    DeleteTempoPoint(usize),
    CreateSendBus(SendBusKind),
    ToggleTrackSend {
        source_node: String,
        send_bus: String,
    },
    CreateSidechain {
        key_node: String,
        target_node: String,
    },
    AddLfoModulation {
        target_node: String,
        target_param: String,
        amount_num: i64,
        amount_den: i64,
        amount_unit: Option<String>,
        period_q: (i64, i64),
        wave: LfoWave,
    },
    DeleteModulation(String),
    CycleLfoWave,
    SelectTakeRegion {
        group: String,
        region: String,
        take: String,
    },
    SplitCompRegion {
        group: String,
        region: String,
    },
    PromoteClipToTakeGroup(String),
    RecordMicTakeForGroup(String),
    ImportWavTakeDialog(String),
    ImportWavTakePicked {
        group: String,
        path: Option<PathBuf>,
    },
    SelectHarmonyChord {
        harmony_id: String,
        entry_index: usize,
    },
    SetHarmonyChord {
        harmony_id: String,
        entry_index: usize,
        chord_name: String,
    },
    SplitHarmonyChord {
        harmony_id: String,
        entry_index: usize,
        chord_name: String,
    },
    DeleteHarmonyChord {
        harmony_id: String,
        entry_index: usize,
    },
    CreateStarterHarmony,
    RoutingEditApplied {
        project_gen: u64,
        prev_source: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    ExportMidi,
    ExportMidiPathPicked(Option<PathBuf>),
    ImportMidiDialog,
    ImportMidiPicked(Option<PathBuf>),
    ExportFinished(Result<String, String>),
    RunAnalysis,
    AnalysisFinished(u64, Result<AnalysisSummary, String>),
    ToggleSidebar,
    ToggleDawTools,
    TogglePinsDrawer,
    OpenQuickPin,
    OpenAiDiff,
    WelcomePromptChanged(String),
    PickWelcomeStarter(String),
    StartAiComposeFromWelcome,
    ToggleMetronome,
    ToggleCountIn,
    ToggleVelocityLane,
    StepBpm(f32),
    OpenBpmEditor,
    BpmInputChanged(String),
    CommitBpmInput,
    CancelBpmEditor,
    RegionNameDraftChanged(String),
    AddRegionFromLoop,
    DeleteRegion(String),
    ToggleTrackPicker,
    AddStdlibTrack(StdlibInstrumentPreset),
    TrackAdded {
        project_gen: u64,
        prev_source: String,
        node_id: String,
        preset: StdlibInstrumentPreset,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    EditPlacementAt {
        place_id: String,
        delta_q: (i64, i64),
    },
    EditPlacementCount {
        place_id: String,
        delta: i32,
    },
    DuplicatePlacement(String),
    DeletePlacement(String),
    EditPatternLength {
        pattern_id: String,
        delta_q: (i64, i64),
    },
    DeleteTrack(String),
    OpenNativeFxPicker(Option<String>),
    CloseNativeFxPicker,
    InsertNativeFx {
        after_node_id: Option<String>,
        preset: NativeFxPreset,
    },
    NativeFxInserted {
        project_gen: u64,
        prev_source: String,
        fx_id: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    RemoveNativeFx(String),
    CycleAuditionMode,
    CycleMidiPort,
    CycleMidiRecordMode,
    CycleQuantizeGrid,
    CommitRecordedMidiNotes,
    RecordedMidiNotesApplied {
        project_gen: u64,
        prev_source: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    CheckForUpdates {
        manual: bool,
    },
    UpdateCheckFinished {
        manual: bool,
        result: Result<UpdateCheckOutcome, String>,
    },
    InstallAvailableUpdate,
    UpdateInstallFinished(Result<String, String>),
    OpenUpdateReleasePage(String),
    DismissUpdateBanner,
    Tick,
    Timeline(TimelineAction),
}
