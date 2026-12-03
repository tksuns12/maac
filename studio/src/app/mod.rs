//! Main Elm-architecture `iced` application for MaaC Studio.

mod update;
mod view_code;
mod view_collab;
mod view_mixer;
mod view_sidebar;
mod view_workspace;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::keyboard::{self, key::Named, Key};
use iced::widget::{
    button, canvas, container, row, scrollable, slider, space, text, text_input, toggler, Column,
    Row, Space,
};
use iced::{
    window, Alignment, Background, Border, Color, Element, Font, Length, Subscription, Task, Theme,
};
use maac::dsp::{BackgroundSession, Playback, PlaybackConfig, RenderSpan, SessionPolicy};
use maac::export::{
    render_wav_to_path_artifact_range_with_limits, render_wav_to_path_artifact_with_limits,
    FrameRange, WavFormat,
};

use crate::analysis::{run_analysis, AnalysisSummary};
use crate::audio::{AudioEngine, AudioInputRecorder};
use crate::audio_clips::{
    apply_audio_clip_edit, import_pcm_as_audio_clip, read_wav_to_pcm_f32, AudioClipEdit,
};
use crate::automation::{apply_curve_point_add, apply_curve_point_delete, apply_curve_point_edit};
use crate::code_view::{
    changed_new_lines, compute_line_diff, locate_object_lines, DiffLineKind, DiffSummary,
    SourceHighlight,
};
use crate::collab::{
    build_agent_prompt, copy_to_clipboard, detect_local_agents, diff_projects_for_highlight,
    load_collab_file, measure_region_audio, run_agent_turn, save_collab_file, AbComparison, AbSide,
    AgentKind, AgentTurnOutcome, AudioRegionSnapshot, ChatMessage, ChatRole, CollabFile,
    DetectedAgent, PinAuthor, ReviewPin, SharedFocusContext,
};
use crate::editor::{
    add_hit_at_score_pos, add_note_at_score_pos, add_notes_batch_at_score_pos,
    add_region_to_project, add_stdlib_track_to_project, apply_batch_note_edit, apply_note_edit,
    create_starter_project_source, delete_placement, delete_region_from_project,
    delete_track_from_project, duplicate_placement_after, edit_pattern_length_q,
    edit_placement_at_q, edit_placement_count, format_q, inspect_note_in_bundle,
    materialize_note_placement, midi_to_pitch_symbol, set_project_bpm, BatchInsertNote,
    BatchNoteEdit, ExpressionPreset, NoteEdit, NoteSourceInfo, StdlibInstrumentPreset,
    STDLIB_TRACK_PRESETS,
};
use crate::midi::{
    musical_typing_key_to_midi, LiveRecorder, MidiEvent, MidiInputManager, MidiRecordMode,
    QuantizeGrid, RecordedNote,
};
use crate::midi_file::{export_project_to_midi, midi_bytes_to_maac_source};
use crate::mixer::{
    apply_node_param_edit, apply_node_param_reset, format_param_value, insert_native_fx_after_node,
    remove_native_fx_node, MixerNodeInfo, NativeFxPreset, NodeCategory, NodeParamInfo,
    NATIVE_FX_PRESETS,
};
use crate::plugins::freeze::{freeze_target_to_maac, FreezeOutcome};
use crate::plugins::rack_file::{load_rack_file, save_rack_file};
use crate::plugins::{
    scan_installed_plugins, HostRack, PluginDescriptor, PluginKind, PluginSlotSummary, SlotTarget,
};
use crate::preview::{AuditionMode, TrackPreviewService};
use crate::project::{
    export_stems_to_dir, format_time, load_and_compile, load_from_bundle, load_from_edited,
    ProjectData,
};
use crate::recent::{
    classify_dropped_file, clear_recent_projects, display_short_parent, drop_action_label,
    load_recent_projects, record_recent_project, remove_recent_project, DroppedFileKind,
    RecentProject,
};
use crate::routing::{
    add_lfo_modulation, create_send_fx_bus, create_sidechain_duck, delete_meter_point,
    delete_modulation, delete_tempo_point, format_q_short, set_project_meter,
    toggle_tempo_point_shape, toggle_track_send_connection, upsert_tempo_point, LfoWave,
    SendBusKind,
};
use crate::sampler_import::emit_maac::{emit_maac_library, wire_imported_library_into_bundle};
use crate::sampler_import::sf2::{list_sf2_presets, parse_sf2_preset, Sf2PresetInfo};
use crate::sampler_import::sfz::parse_sfz;
use crate::timeline::{track_color, ScaleGuide, TimelineAction, TimelineView};
use crate::watcher::ProjectWatcher;

const WATCH_DEBOUNCE: Duration = Duration::from_millis(120);
const PLAYBACK_EDIT_DEBOUNCE: Duration = Duration::from_millis(20);
const PLAYBACK_LEAD_FRAMES: u64 = 3_072; // ~64 ms @ 48 kHz for DAW-grade live responsiveness
const PLAYBACK_CHUNK_FRAMES: u64 = 512; // ~10.7 ms @ 48 kHz
const SELF_SAVE_SUPPRESS: Duration = Duration::from_millis(700);
const CHECKPOINT_SECONDS: u64 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeTab {
    LiveCode,
    UnsavedDiff,
    ExternalDiff,
}

#[derive(Clone, Debug)]
struct ExternalChange {
    prev_source: String,
    diff: DiffSummary,
}

#[derive(Clone, Copy, Debug)]
struct CountInState {
    beats_total: u32,
    beats_fired: u32,
    beat_duration: Duration,
    next_beat_at: Instant,
}

#[derive(Clone, Copy, Debug)]
struct CopiedNote {
    offset_q: f64,
    dur_q: f64,
    midi: i32,
    velocity: f32,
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
        prev_source: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    Undo,
    Redo,
    HistoryRestored {
        is_undo: bool,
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
    // AI + Human Live Collaboration
    ToggleCollabPanel,
    SetSidebarCollab(bool),
    SelectAgentBackend(AgentKind),
    ToggleAutoLoopAiEdit,
    CollabPinDraftChanged(String),
    AddReviewPin,
    TogglePinResolved(u64),
    DeleteReviewPin(u64),
    JumpToReviewPin(u64),
    RefreshAudioSnapshot,
    AudioSnapshotReady(Result<AudioRegionSnapshot, String>),
    CopyCollabContext,
    CollabPromptChanged(String),
    SendCollabPrompt(Option<String>),
    AgentTurnFinished {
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
    RoutingEditApplied {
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
    AnalysisFinished(Result<AnalysisSummary, String>),
    ToggleSidebar,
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
        prev_source: String,
        summary: String,
        result: Result<Box<ProjectData>, String>,
    },
    Tick,
    Timeline(TimelineAction),
}

pub struct StudioApp {
    audio: AudioEngine,
    project: Option<ProjectData>,
    session: Option<BackgroundSession>,
    playback: Option<Arc<Playback>>,
    watcher: Option<ProjectWatcher>,

    auto_watch: bool,
    pending_watch_at: Option<Instant>,
    last_self_save: Option<Instant>,
    compiling: bool,
    compile_error: Option<String>,
    last_reload_note: Option<String>,

    // Direct editing & transactional history
    selected_note_address: Option<String>,
    selected_notes: HashSet<String>,
    selected_hit_address: Option<String>,
    selected_note_info: Option<NoteSourceInfo>,
    velocity_draft: Option<f32>,

    // Automation lane state
    show_automation: bool,
    active_auto_lane: usize,
    selected_auto_point: Option<(usize, usize)>,
    auto_value_draft: Option<f32>,
    saved_source: Option<String>,
    undo_stack: Vec<String>,
    redo_stack: Vec<String>,
    editing: bool,
    edit_error: Option<String>,

    // Live Mixer & Node/FX Parameter Editor
    show_mixer: bool,
    selected_node_id: Option<String>,
    param_drafts: HashMap<(String, String), f32>,

    // External DAW Plugins (AU / CLAP) + Freeze + SF2/SFZ Importer
    host_rack: Arc<Mutex<HostRack>>,
    plugin_catalog: Vec<PluginDescriptor>,
    plugin_slots: Vec<PluginSlotSummary>,
    selected_plugin_slot: Option<u64>,
    plugin_ui_sync_tick: u8,
    plugin_picker: Option<(SlotTarget, PluginKind)>,
    plugin_search: String,
    freezing: bool,
    sf2_picker: Option<(PathBuf, Vec<Sf2PresetInfo>, Option<String>)>,

    // Live .maac Code & Diff Collaboration Panel
    show_code: bool,
    code_tab: CodeTab,
    code_focused_only: bool,
    cached_highlight: Option<SourceHighlight>,
    cached_unsaved_diff: DiffSummary,
    cached_changed_lines: HashSet<usize>,
    external_change: Option<ExternalChange>,

    // AI + Human Live Collaboration (Chat, Review Pins, Shared Focus, Audio Telemetry, A/B)
    show_collab: bool,
    detected_agents: Vec<DetectedAgent>,
    selected_agent: Option<AgentKind>,
    auto_loop_ai_edit: bool,
    collab_pins: Vec<ReviewPin>,
    next_pin_id: u64,
    collab_pin_draft: String,
    collab_chat: Vec<ChatMessage>,
    collab_prompt_input: String,
    agent_running: bool,
    audio_snapshot: Option<AudioRegionSnapshot>,
    audio_snapshot_busy: bool,
    ab_comparison: Option<AbComparison>,

    // Transport & view state
    playhead_frame: u64,
    checkpoint_frame: u64,
    checkpoint_count: usize,
    worker_busy: bool,
    underruns: u64,
    stale: bool,
    approximate: bool,
    playback_error: Option<String>,
    loop_range: Option<RenderSpan>,
    last_loop_range: Option<RenderSpan>,
    snap_to_bar: bool,
    auto_follow: bool,
    visible_tracks: Vec<bool>,
    muted_tracks: HashSet<String>,
    solo_tracks: HashSet<String>,
    zoom: f32,
    scroll: f32,
    peaks: (f32, f32),

    // Export
    exporting: bool,

    // Audition, Metronome, Velocity Lane, & MIDI keyboard input / Live Recording
    audition_mode: AuditionMode,
    preview_service: TrackPreviewService,
    preview_plan_id: u64,
    show_velocity: bool,
    bpm_edit_draft: Option<String>,
    region_name_draft: String,
    show_track_picker: bool,
    native_fx_picker_target: Option<Option<String>>,
    count_in_enabled: bool,
    count_in: Option<CountInState>,
    midi: MidiInputManager,
    midi_ports: Vec<String>,
    midi_port_idx: Option<usize>,
    midi_record_mode: MidiRecordMode,
    quantize_grid: QuantizeGrid,
    midi_last_note: Option<u8>,
    live_recorder: LiveRecorder,
    live_recorded_preview: Vec<RecordedNote>,
    note_clipboard: Vec<CopiedNote>,
    musical_typing: bool,
    typing_octave: i32,
    typing_held_keys: HashMap<char, u8>,
    scale_guide: ScaleGuide,

    // Analysis sidebar & desktop UX
    show_sidebar: bool,
    analyzing: bool,
    analysis: Option<AnalysisSummary>,
    analysis_error: Option<String>,
    recent_projects: Vec<RecentProject>,
    show_recent_picker: bool,
    drag_hover_path: Option<PathBuf>,
    show_audio_devices: bool,
    output_devices: Vec<String>,
    selected_output_device: Option<String>,
    input_devices: Vec<String>,
    selected_input_device: Option<String>,
    selected_audio_clip_id: Option<String>,
    mic_recorder: Option<AudioInputRecorder>,
    mic_rec_start_frame: u64,
    lfo_wave: LfoWave,
}

impl StudioApp {
    pub fn new(initial_path: Option<PathBuf>) -> (Self, Task<Message>) {
        let detected_agents = detect_local_agents();
        let selected_agent = detected_agents.first().map(|a| a.kind);
        let midi_ports = MidiInputManager::list_ports().unwrap_or_default();
        let audio = AudioEngine::new(48_000);
        let host_rack = Arc::new(Mutex::new(HostRack::new(
            48_000.0,
            PLAYBACK_CHUNK_FRAMES as usize,
        )));
        let preview_service =
            TrackPreviewService::new(audio.preview_handle(), Arc::clone(&host_rack));
        let app = Self {
            audio,
            project: None,
            session: None,
            playback: None,
            watcher: None,
            auto_watch: true,
            pending_watch_at: None,
            last_self_save: None,
            compiling: false,
            compile_error: None,
            last_reload_note: None,
            selected_note_address: None,
            selected_notes: HashSet::new(),
            selected_hit_address: None,
            selected_note_info: None,
            velocity_draft: None,
            show_automation: true,
            active_auto_lane: 0,
            selected_auto_point: None,
            auto_value_draft: None,
            saved_source: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            editing: false,
            edit_error: None,
            show_mixer: false,
            selected_node_id: None,
            param_drafts: HashMap::new(),
            host_rack,
            plugin_catalog: Vec::new(),
            plugin_slots: Vec::new(),
            selected_plugin_slot: None,
            plugin_ui_sync_tick: 0,
            plugin_picker: None,
            plugin_search: String::new(),
            freezing: false,
            sf2_picker: None,
            show_code: false,
            code_tab: CodeTab::LiveCode,
            code_focused_only: true,
            cached_highlight: None,
            cached_unsaved_diff: DiffSummary::default(),
            cached_changed_lines: HashSet::new(),
            external_change: None,
            show_collab: false,
            detected_agents,
            selected_agent,
            auto_loop_ai_edit: true,
            collab_pins: Vec::new(),
            next_pin_id: 1,
            collab_pin_draft: String::new(),
            collab_chat: Vec::new(),
            collab_prompt_input: String::new(),
            agent_running: false,
            audio_snapshot: None,
            audio_snapshot_busy: false,
            ab_comparison: None,
            playhead_frame: 0,
            checkpoint_frame: 0,
            checkpoint_count: 0,
            worker_busy: false,
            underruns: 0,
            stale: false,
            approximate: false,
            playback_error: None,
            loop_range: None,
            last_loop_range: None,
            snap_to_bar: true,
            auto_follow: true,
            visible_tracks: Vec::new(),
            muted_tracks: HashSet::new(),
            solo_tracks: HashSet::new(),
            zoom: 1.0,
            scroll: 0.0,
            peaks: (0.0, 0.0),
            exporting: false,
            audition_mode: AuditionMode::TrackTimbre,
            preview_service,
            preview_plan_id: 0,
            show_velocity: false,
            bpm_edit_draft: None,
            region_name_draft: String::new(),
            show_track_picker: false,
            native_fx_picker_target: None,
            count_in_enabled: true,
            count_in: None,
            midi: MidiInputManager::new(),
            midi_ports,
            midi_port_idx: None,
            midi_record_mode: MidiRecordMode::Off,
            quantize_grid: QuantizeGrid::Sixteenth,
            midi_last_note: None,
            live_recorder: LiveRecorder::new(),
            live_recorded_preview: Vec::new(),
            note_clipboard: Vec::new(),
            musical_typing: false,
            typing_octave: 4,
            typing_held_keys: HashMap::new(),
            scale_guide: ScaleGuide::default(),
            show_sidebar: true,
            analyzing: false,
            analysis: None,
            analysis_error: None,
            recent_projects: load_recent_projects(),
            show_recent_picker: false,
            drag_hover_path: None,
            show_audio_devices: false,
            output_devices: AudioEngine::list_output_devices(),
            selected_output_device: None,
            input_devices: AudioEngine::list_input_devices(),
            selected_input_device: None,
            selected_audio_clip_id: None,
            mic_recorder: None,
            mic_rec_start_frame: 0,
            lfo_wave: LfoWave::Sine,
        };

        let scan_task = Task::perform(
            async {
                let handle = std::thread::spawn(scan_installed_plugins);
                handle.join().unwrap_or_default()
            },
            Message::PluginScanReady,
        );
        let task = match initial_path {
            Some(path) => match classify_dropped_file(&path) {
                DroppedFileKind::MidiFile => {
                    Task::batch([scan_task, Task::done(Message::FileDropped(path))])
                }
                _ => Task::batch([scan_task, spawn_compile(path, false)]),
            },
            None => scan_task,
        };
        (app, task)
    }

    fn is_dirty(&self) -> bool {
        match (&self.project, &self.saved_source) {
            (Some(proj), Some(saved)) => proj
                .bundle
                .sources
                .get(&proj.bundle.entry)
                .is_some_and(|cur| cur != saved),
            _ => false,
        }
    }

    pub fn title(&self) -> String {
        match &self.project {
            Some(proj) => {
                let star = if self.is_dirty() { " *" } else { "" };
                format!("MaaC Studio — {}{star}", proj.title)
            }
            None => "MaaC Studio".into(),
        }
    }

    pub fn theme(&self) -> Theme {
        Theme::Dark
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let tick = iced::time::every(Duration::from_millis(16)).map(|_| Message::Tick);
        let text_input_open =
            self.show_collab || self.plugin_picker.is_some() || self.bpm_edit_draft.is_some();
        let keys = if text_input_open {
            iced::event::listen_with(|event, status, _id| {
                if status == iced::event::Status::Captured {
                    return None;
                }
                let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) =
                    event
                else {
                    return None;
                };
                if modifiers.command() || modifiers.control() {
                    return match key {
                        Key::Character(ref c) if c.eq_ignore_ascii_case("z") => {
                            if modifiers.shift() {
                                Some(Message::Redo)
                            } else {
                                Some(Message::Undo)
                            }
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("y") => Some(Message::Redo),
                        Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                            Some(Message::SaveToDisk)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                            Some(Message::ToggleCollabPanel)
                        }
                        _ => None,
                    };
                }
                match key {
                    Key::Named(Named::Escape) => Some(Message::ClearSelection),
                    _ => None,
                }
            })
        } else if self.musical_typing {
            iced::event::listen_with(|event, status, _id| {
                if status == iced::event::Status::Captured {
                    return None;
                }
                match event {
                    iced::Event::Keyboard(keyboard::Event::KeyPressed {
                        key, modifiers, ..
                    }) => {
                        if modifiers.alt() {
                            return None;
                        }
                        if modifiers.command() || modifiers.control() {
                            return match key {
                                Key::Character(ref c) if c.eq_ignore_ascii_case("z") => {
                                    if modifiers.shift() {
                                        Some(Message::Redo)
                                    } else {
                                        Some(Message::Undo)
                                    }
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("y") => {
                                    Some(Message::Redo)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                                    Some(Message::SaveToDisk)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                                    Some(Message::CopySelectedNotes)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                                    Some(Message::PasteNotesAtPlayhead)
                                }
                                Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                                    Some(Message::ToggleCollabPanel)
                                }
                                _ => None,
                            };
                        }
                        match key {
                            Key::Named(Named::Space) => Some(Message::TogglePlay),
                            Key::Named(Named::Home) => Some(Message::StopToStart),
                            Key::Named(Named::Escape) => Some(Message::ToggleMusicalTyping),
                            Key::Character(ref c) => {
                                let ch = c.chars().next()?;
                                match ch.to_ascii_lowercase() {
                                    'z' => Some(Message::ShiftTypingOctave(-1)),
                                    'x' => Some(Message::ShiftTypingOctave(1)),
                                    other if musical_typing_key_to_midi(other, 4).is_some() => {
                                        Some(Message::MusicalKeyDown(other))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                    }
                    iced::Event::Keyboard(keyboard::Event::KeyReleased { key, .. }) => {
                        let Key::Character(ref c) = key else {
                            return None;
                        };
                        let ch = c.chars().next()?.to_ascii_lowercase();
                        musical_typing_key_to_midi(ch, 4).map(|_| Message::MusicalKeyUp(ch))
                    }
                    _ => None,
                }
            })
        } else {
            iced::event::listen_with(|event, status, _id| {
                if status == iced::event::Status::Captured {
                    return None;
                }
                let iced::Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) =
                    event
                else {
                    return None;
                };
                if modifiers.alt() {
                    return None;
                }
                if modifiers.command() || modifiers.control() {
                    return match key {
                        Key::Character(ref c) if c.eq_ignore_ascii_case("z") => {
                            if modifiers.shift() {
                                Some(Message::Redo)
                            } else {
                                Some(Message::Undo)
                            }
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("y") => Some(Message::Redo),
                        Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                            Some(Message::SaveToDisk)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                            Some(Message::CopySelectedNotes)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                            Some(Message::PasteNotesAtPlayhead)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("d") => {
                            Some(Message::KeyboardDuplicateNote)
                        }
                        Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                            Some(Message::ToggleCollabPanel)
                        }
                        _ => None,
                    };
                }
                match key {
                    Key::Named(Named::Space) => Some(Message::TogglePlay),
                    Key::Named(Named::Home) => Some(Message::StopToStart),
                    Key::Named(Named::Escape) => Some(Message::ClearSelection),
                    Key::Named(Named::Delete | Named::Backspace) => {
                        Some(Message::KeyboardDeleteNote)
                    }
                    Key::Named(Named::ArrowUp) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: if modifiers.shift() { 12 } else { 1 },
                        at_q16: 0,
                    }),
                    Key::Named(Named::ArrowDown) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: if modifiers.shift() { -12 } else { -1 },
                        at_q16: 0,
                    }),
                    Key::Named(Named::ArrowRight) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: 0,
                        at_q16: if modifiers.shift() { 4 } else { 1 },
                    }),
                    Key::Named(Named::ArrowLeft) => Some(Message::KeyboardNoteNudge {
                        pitch_semis: 0,
                        at_q16: if modifiers.shift() { -4 } else { -1 },
                    }),
                    Key::Character(ref c) if c.eq_ignore_ascii_case("q") => {
                        Some(Message::QuantizeSelectedNotes)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("l") => {
                        Some(Message::ToggleLoop)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("m") => {
                        Some(Message::ToggleMixer)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("c") => {
                        Some(Message::ToggleCodePanel)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("g") => {
                        Some(Message::ToggleCollabPanel)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("s") => {
                        Some(Message::ToggleSnap)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("f") => {
                        Some(Message::ToggleFollow)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("r") => {
                        Some(Message::RecompileNow)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("a") => {
                        Some(Message::RunAnalysis)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("k") => {
                        Some(Message::ToggleMetronome)
                    }
                    Key::Character(ref c) if c.eq_ignore_ascii_case("v") => {
                        Some(Message::ToggleVelocityLane)
                    }
                    _ => None,
                }
            })
        };
        let file_drop = iced::event::listen_with(|event, _status, _id| match event {
            iced::Event::Window(window::Event::FileHovered(path)) => {
                Some(Message::FileDragHovered(path))
            }
            iced::Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FileDragLeft),
            iced::Event::Window(window::Event::FileDropped(path)) => {
                Some(Message::FileDropped(path))
            }
            _ => None,
        });
        Subscription::batch([tick, keys, file_drop])
    }

    fn refresh_selected_note_info(&mut self) {
        let Some(proj) = &self.project else {
            self.selected_notes.clear();
            self.selected_note_address = None;
            self.selected_hit_address = None;
            self.selected_auto_point = None;
            self.auto_value_draft = None;
            self.selected_note_info = None;
            self.velocity_draft = None;
            return;
        };
        let valid: HashSet<&str> = proj.notes.iter().map(|n| n.address.as_str()).collect();
        self.selected_notes.retain(|a| valid.contains(a.as_str()));
        if self
            .selected_note_address
            .as_deref()
            .is_some_and(|a| !valid.contains(a))
        {
            self.selected_note_address = self.selected_notes.iter().next().cloned();
        }
        if let Some((li, pi)) = self.selected_auto_point {
            if let Some(pt) = proj
                .automations
                .get(li)
                .and_then(|l| l.points.iter().find(|p| p.index == pi))
            {
                self.auto_value_draft = Some(pt.value);
            } else {
                self.selected_auto_point = None;
                self.auto_value_draft = None;
            }
        }
        if let Some(hit_addr) = self.selected_hit_address.as_deref() {
            if let Some(hit) = proj.hits.iter().find(|h| h.address == hit_addr) {
                let info = inspect_note_in_bundle(&proj.bundle, &hit.source_path);
                self.velocity_draft = info
                    .as_ref()
                    .and_then(|i| i.velocity)
                    .or(Some(hit.velocity));
                self.selected_note_info = info;
                self.refresh_code_cache();
                return;
            } else {
                self.selected_hit_address = None;
            }
        }
        let Some(addr) = self.selected_note_address.as_deref() else {
            self.selected_note_info = None;
            self.velocity_draft = None;
            self.refresh_code_cache();
            return;
        };
        if let Some(note) = proj.notes.iter().find(|n| n.address == addr) {
            let info = inspect_note_in_bundle(&proj.bundle, &note.source_path);
            self.velocity_draft = info
                .as_ref()
                .and_then(|i| i.velocity)
                .or(Some(note.velocity));
            self.selected_note_info = info;
        } else {
            self.selected_note_address = None;
            self.selected_note_info = None;
            self.velocity_draft = None;
        }
        self.refresh_code_cache();
    }

    fn refresh_code_cache(&mut self) {
        let Some(proj) = &self.project else {
            self.cached_highlight = None;
            self.cached_unsaved_diff = DiffSummary::default();
            self.cached_changed_lines.clear();
            return;
        };
        let Some(current) = proj.bundle.sources.get(&proj.bundle.entry) else {
            self.cached_highlight = None;
            self.cached_unsaved_diff = DiffSummary::default();
            self.cached_changed_lines.clear();
            return;
        };

        let auto_curve_path = self.selected_auto_point.and_then(|(li, _)| {
            proj.automations
                .get(li)
                .and_then(|l| l.curve_id.clone())
                .map(|cid| vec![cid])
        });

        // Highlight priority: selected note/hit -> selected automation curve -> selected mixer/FX node.
        let target_path: Option<Vec<String>> = if !self.show_mixer {
            self.selected_note_info
                .as_ref()
                .map(|i| i.path.clone())
                .or(auto_curve_path)
                .or_else(|| self.selected_node_id.clone().map(|id| vec![id]))
        } else {
            self.selected_node_id
                .clone()
                .map(|id| vec![id])
                .or_else(|| self.selected_note_info.as_ref().map(|i| i.path.clone()))
                .or(auto_curve_path)
        };
        self.cached_highlight = target_path
            .as_deref()
            .and_then(|path| locate_object_lines(current, path));

        if let Some(saved) = self.saved_source.as_deref() {
            self.cached_unsaved_diff = compute_line_diff(saved, current, 2);
            self.cached_changed_lines = changed_new_lines(saved, current);
        } else {
            self.cached_unsaved_diff = DiffSummary::default();
            self.cached_changed_lines.clear();
        }
    }

    fn spawn_history_restore(&mut self, is_undo: bool, target_source: String) -> Task<Message> {
        let Some(proj) = &self.project else {
            return Task::none();
        };
        let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
            return Task::none();
        };
        let mut bundle = proj.bundle.clone();
        bundle.sources.insert(bundle.entry.clone(), target_source);
        let entry_path = proj.entry_path.clone();
        let project_root = proj.project_root.clone();
        self.editing = true;
        self.edit_error = None;
        Task::perform(
            async move {
                let handle = std::thread::spawn(move || {
                    load_from_bundle(entry_path, project_root, bundle).map(Box::new)
                });
                handle
                    .join()
                    .unwrap_or_else(|_| Err("history restore worker panicked".into()))
            },
            move |result| Message::HistoryRestored {
                is_undo,
                prev_source: prev_source.clone(),
                result,
            },
        )
    }

    fn apply_in_memory_project(&mut self, data: ProjectData, status_msg: String) -> Task<Message> {
        self.param_drafts.clear();
        let track_count = data.tracks.len();
        if self.visible_tracks.len() != track_count {
            self.visible_tracks = vec![true; track_count];
        }
        self.last_reload_note = Some(status_msg);
        if let Some(session) = &self.session {
            session.update(&data.plan);
            let target_gen = session.status().generation;
            if let Some(pb) = &self.playback {
                pb.clear_live_params_from_generation(target_gen);
            }
        }
        self.project = Some(data);
        self.sync_preview_project();
        self.apply_live_mutes();
        self.refresh_selected_note_info();
        Task::none()
    }

    fn sync_preview_project(&mut self) {
        self.preview_plan_id = self.preview_plan_id.wrapping_add(1);
        if let Some(proj) = &self.project {
            self.preview_service.update_project(
                self.preview_plan_id,
                proj.plan_json.clone(),
                proj.limits,
                proj.sample_rate_hz,
            );
            self.audio.set_metronome_beats(proj.build_metronome_beats());
        } else {
            self.preview_service.update_project(
                self.preview_plan_id,
                None,
                maac::plan::PlanLimits::song(),
                48_000,
            );
            self.audio.set_metronome_beats(Vec::new());
        }
    }

    fn active_note_track_name(&self) -> Option<String> {
        let proj = self.project.as_ref()?;
        let audible = self.audible_track_flags(proj);
        self.selected_note_address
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
            })
    }

    fn effective_muted_nodes(&self, proj: &ProjectData) -> HashSet<String> {
        if !self.solo_tracks.is_empty() {
            proj.tracks
                .iter()
                .filter(|t| !self.solo_tracks.contains(&t.name))
                .map(|t| t.name.clone())
                .collect()
        } else {
            self.muted_tracks.clone()
        }
    }

    fn audible_track_flags(&self, proj: &ProjectData) -> Vec<bool> {
        let muted = self.effective_muted_nodes(proj);
        proj.tracks
            .iter()
            .map(|t| !muted.contains(&t.name))
            .collect()
    }

    fn apply_live_mutes(&self) {
        let (Some(proj), Some(pb)) = (&self.project, &self.playback) else {
            return;
        };
        pb.set_muted_nodes(self.effective_muted_nodes(proj));
    }

    fn audition_note_on_track(
        &self,
        track_name: Option<String>,
        midi: u8,
        velocity: f32,
        sustained: bool,
    ) {
        match self.audition_mode {
            AuditionMode::Off => {}
            AuditionMode::BuiltinSynth => {
                if sustained {
                    self.audio.preview_handle().midi_note_on(midi, velocity);
                } else {
                    self.audio.audition_note(midi, velocity, 220);
                }
            }
            AuditionMode::TrackTimbre => {
                let target = track_name.or_else(|| self.active_note_track_name());
                if let Some(tr) = target {
                    self.preview_service
                        .audition_note(tr, midi, velocity, sustained, true);
                } else if sustained {
                    self.audio.preview_handle().midi_note_on(midi, velocity);
                } else {
                    self.audio.audition_note(midi, velocity, 220);
                }
            }
        }
    }

    fn audition_hit_on_track(&self, track_name: String, key: String, velocity: f32) {
        if self.audition_mode.is_enabled() {
            self.preview_service.audition_hit(track_name, key, velocity);
        }
    }

    fn refresh_plugin_slots(&mut self) {
        self.plugin_slots = self
            .host_rack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .summaries();
    }

    fn spawn_sampler_import(
        &mut self,
        path: PathBuf,
        sf2_preset: Option<(u16, u16)>,
        target_track: Option<String>,
    ) -> Task<Message> {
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
        self.last_reload_note = Some("Importing SF2/SFZ instrument into MaaC library...".into());
        Task::perform(
            async move {
                let handle = std::thread::spawn(move || {
                    let started = Instant::now();
                    let inst = match sf2_preset {
                        Some((bank, program)) => parse_sf2_preset(&path, bank, program)?,
                        None => parse_sfz(&path)?,
                    };
                    let (summary, lib_src, lib_assets) =
                        emit_maac_library(inst, &project_root, &limits)?;
                    let (edited, action_desc) = wire_imported_library_into_bundle(
                        &bundle,
                        &summary,
                        lib_src,
                        lib_assets,
                        target_track.as_deref(),
                        &limits,
                        Some(&base_plan),
                    )?;
                    let mut recompiled = load_from_edited(entry_path, project_root, edited)?;
                    recompiled.compile_ms = started.elapsed().as_millis() as u64;
                    let warn_suffix = if summary.warnings.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", summary.warnings.join("; "))
                    };
                    let note = format!(
                        "{action_desc} ({} smp / {}/{} zones, {} vals, {} ms){warn_suffix}",
                        summary.emitted_samples,
                        summary.emitted_zones,
                        summary.original_zones,
                        summary.total_values,
                        recompiled.compile_ms
                    );
                    Ok((Box::new(recompiled), note))
                });
                handle
                    .join()
                    .unwrap_or_else(|_| Err("sampler import worker panicked".into()))
            },
            move |res| match res {
                Ok((data, summary)) => Message::SamplerImported {
                    prev_source: prev_source.clone(),
                    summary,
                    result: Ok(data),
                },
                Err(err) => Message::SamplerImported {
                    prev_source: prev_source.clone(),
                    summary: String::new(),
                    result: Err(err),
                },
            },
        )
    }

    fn apply_compiled_project(&mut self, data: ProjectData, is_reload: bool) -> Task<Message> {
        if !is_reload {
            record_recent_project(&mut self.recent_projects, data.entry_path.clone());
            self.show_recent_picker = false;
        }
        let same_format = self.project.as_ref().is_some_and(|prev| {
            prev.sample_rate_hz == data.sample_rate_hz && prev.channels == data.channels
        });

        let disk_source = data.bundle.sources.get(&data.bundle.entry).cloned();
        let compile_ms = data.compile_ms;
        let track_count = data.tracks.len();
        if self.visible_tracks.len() != track_count {
            self.visible_tracks = vec![true; track_count];
        }

        if is_reload && same_format && self.session.is_some() {
            self.param_drafts.clear();
            let prev_saved = self.saved_source.clone();
            let source_changed = prev_saved != disk_source;
            if let (Some(before), Some(after)) = (prev_saved, disk_source.as_deref()) {
                if before != after {
                    let diff = compute_line_diff(&before, after, 2);
                    if !diff.is_empty() {
                        if let Some(prev_proj) = self.project.clone() {
                            let highlight =
                                diff_projects_for_highlight(&prev_proj, &data, &before, after);
                            self.ab_comparison = Some(AbComparison {
                                label: "External / AI Edit".into(),
                                before_source: before.clone(),
                                before_project: prev_proj,
                                after_source: after.to_owned(),
                                after_project: data.clone(),
                                active_side: AbSide::After,
                                highlight,
                            });
                        }
                        self.external_change = Some(ExternalChange {
                            prev_source: before,
                            diff,
                        });
                    }
                }
            }
            self.saved_source = disk_source;
            if source_changed {
                self.undo_stack.clear();
                self.redo_stack.clear();
            }
            self.edit_error = None;
            self.last_reload_note = Some(format!("Reloaded in {compile_ms} ms — live update sent"));
            if let Some(session) = &self.session {
                session.update(&data.plan);
                let target_gen = session.status().generation;
                if let Some(pb) = &self.playback {
                    pb.clear_live_params_from_generation(target_gen);
                }
            }
            self.project = Some(data);
            self.sync_preview_project();
            self.apply_live_mutes();
            self.refresh_selected_note_info();
            return Task::none();
        }

        // Fresh project open (or audio format changed): rebuild session, watcher, playback.
        let was_playing = self.audio.is_playing();
        self.audio.set_playing(false);
        self.audio
            .set_playback(None, data.sample_rate_hz, data.channels);
        self.playback = None;
        self.muted_tracks.clear();
        self.solo_tracks.clear();
        self.saved_source = disk_source;
        self.external_change = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.selected_notes.clear();
        self.selected_note_address = None;
        self.selected_hit_address = None;
        self.selected_auto_point = None;
        self.auto_value_draft = None;
        self.active_auto_lane = 0;
        self.selected_note_info = None;
        self.velocity_draft = None;
        self.selected_node_id = None;
        self.param_drafts.clear();
        self.selected_plugin_slot = None;
        self.plugin_picker = None;
        self.sf2_picker = None;
        self.edit_error = None;
        self.ab_comparison = None;
        self.audio_snapshot = None;
        self.audio_snapshot_busy = false;
        if let Ok(Some(cf)) = load_collab_file(&data.entry_path) {
            self.collab_pins = cf.pins;
            self.next_pin_id = cf
                .next_pin_id
                .max(self.collab_pins.iter().map(|p| p.id + 1).max().unwrap_or(1));
            self.collab_chat = cf.chat;
        } else {
            self.collab_pins.clear();
            self.next_pin_id = 1;
            self.collab_chat.clear();
        }
        {
            let mut rack = self
                .host_rack
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rack.clear();
            rack.set_format(
                f64::from(data.sample_rate_hz),
                PLAYBACK_CHUNK_FRAMES as usize,
            );
            if !self.plugin_catalog.is_empty() {
                if let Ok(Some(rf)) = load_rack_file(&data.entry_path) {
                    let warnings = rack.load_rack_file(&rf, &self.plugin_catalog);
                    if !warnings.is_empty() {
                        self.edit_error = Some(warnings.join("; "));
                    }
                }
            }
        }
        self.refresh_plugin_slots();

        let spacing = (data.sample_rate_hz as u64 * CHECKPOINT_SECONDS).max(4_096);
        let policy = SessionPolicy::new(spacing)
            .with_render_threads(4)
            .with_prerender_threads(1);

        match BackgroundSession::new(&data.plan, &data.limits, policy) {
            Ok(session) => {
                self.session = Some(session);
                self.playback_error = None;
            }
            Err(err) => {
                self.session = None;
                self.playback_error = Some(format!("{err:?}"));
            }
        }

        self.watcher = ProjectWatcher::watch(&data.project_root).ok();
        self.playhead_frame = 0;
        self.checkpoint_frame = 0;
        self.checkpoint_count = 0;
        self.loop_range = None;
        self.last_loop_range = None;
        self.zoom = 1.0;
        self.scroll = 0.0;
        self.analysis = None;
        self.analysis_error = None;
        self.last_reload_note = Some(format!("Loaded in {compile_ms} ms"));
        self.project = Some(data);
        self.live_recorder.clear();
        self.live_recorded_preview.clear();
        self.count_in = None;
        self.bpm_edit_draft = None;
        self.show_track_picker = false;
        self.native_fx_picker_target = None;
        self.sync_preview_project();
        self.refresh_code_cache();

        self.ensure_playback_started();
        self.audio.sync_transport(0, None);
        if was_playing {
            self.audio.set_playing(true);
        }
        Task::none()
    }

    fn persist_collab_file(&self) {
        let Some(proj) = &self.project else {
            return;
        };
        let file = CollabFile {
            version: 1,
            next_pin_id: self.next_pin_id,
            pins: self.collab_pins.clone(),
            chat: self.collab_chat.clone(),
        };
        let _ = save_collab_file(&proj.entry_path, &file);
    }

    fn apply_ab_project(&mut self, data: ProjectData) {
        if self.visible_tracks.len() != data.tracks.len() {
            self.visible_tracks = vec![true; data.tracks.len()];
        }
        if let Some(session) = &self.session {
            session.update(&data.plan);
            let target_gen = session.status().generation;
            if let Some(pb) = &self.playback {
                pb.clear_live_params_from_generation(target_gen);
            }
        }
        self.project = Some(data);
        self.sync_preview_project();
        self.apply_live_mutes();
        self.refresh_selected_note_info();
        self.refresh_code_cache();
    }

    fn ensure_playback_started(&mut self) {
        if self.playback.is_some() {
            return;
        }
        let (Some(session), Some(proj)) = (&self.session, &self.project) else {
            return;
        };
        let start = self.playhead_frame.min(proj.total_frames.saturating_sub(1));
        let config = PlaybackConfig {
            lead_frames: PLAYBACK_LEAD_FRAMES,
            chunk_frames: PLAYBACK_CHUNK_FRAMES,
            pause_prerender: false,
            preview_preroll_frames: proj.sample_rate_hz as u64 / 4,
            approximate_start: true,
            render_threads: Some(4),
            loop_range: self.loop_range,
            edit_debounce: PLAYBACK_EDIT_DEBOUNCE,
        };
        match session.play(start, config) {
            Ok(pb) => {
                pb.set_muted_nodes(self.effective_muted_nodes(proj));
                pb.set_host_processor(Some(self.host_rack.clone()));
                let pb = Arc::new(pb);
                self.audio
                    .set_playback(Some(Arc::clone(&pb)), proj.sample_rate_hz, proj.channels);
                self.audio
                    .sync_transport(start, self.loop_range.map(|r| (r.start, r.end)));
                self.playback = Some(pb);
                self.playback_error = None;
            }
            Err(err) => {
                self.playback_error = Some(format!("{err:?}"));
            }
        }
    }

    fn seek_to(&mut self, frame: u64) {
        let Some(proj) = &self.project else {
            return;
        };
        let clamped = frame.min(proj.total_frames.saturating_sub(1));
        self.playhead_frame = clamped;
        self.audio
            .sync_transport(clamped, self.loop_range.map(|r| (r.start, r.end)));
        if let Some(pb) = &self.playback {
            pb.seek(clamped);
        } else {
            self.ensure_playback_started();
        }
    }

    fn apply_loop(&mut self, range: Option<RenderSpan>) {
        if let Some(span) = range {
            self.last_loop_range = Some(span);
        }
        self.loop_range = range;
        self.audio.set_loop_bounds(range.map(|r| (r.start, r.end)));
        if let Some(pb) = &self.playback {
            if let Err(err) = pb.set_loop(range) {
                self.playback_error = Some(format!("{err:?}"));
            }
        }
    }
}

fn spawn_compile(path: PathBuf, is_reload: bool) -> Task<Message> {
    let target = path.clone();
    Task::perform(
        async move {
            let handle = std::thread::spawn(move || load_and_compile(&target).map(Box::new));
            handle
                .join()
                .unwrap_or_else(|_| Err("compiler thread panicked".into()))
        },
        move |result| Message::ProjectCompiled {
            path: path.clone(),
            is_reload,
            result,
        },
    )
}

fn studio_button_style(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_color) = match status {
        button::Status::Active => (
            Color::from_rgb(0.145, 0.165, 0.210),
            Color::from_rgb(0.235, 0.270, 0.340),
            Color::from_rgb(0.86, 0.90, 0.95),
        ),
        button::Status::Hovered => (
            Color::from_rgb(0.200, 0.228, 0.290),
            Color::from_rgb(0.340, 0.390, 0.490),
            Color::WHITE,
        ),
        button::Status::Pressed => (
            Color::from_rgb(0.120, 0.138, 0.178),
            Color::from_rgb(0.280, 0.320, 0.400),
            Color::from_rgb(0.82, 0.86, 0.92),
        ),
        button::Status::Disabled => (
            Color::from_rgb(0.105, 0.118, 0.148),
            Color::from_rgb(0.165, 0.185, 0.230),
            Color::from_rgb(0.45, 0.49, 0.56),
        ),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color,
        border: Border {
            color: border,
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

fn accent_button_style(base: Color, _theme: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Active => base,
        button::Status::Hovered => Color::from_rgb(
            (base.r + 0.08).min(1.0),
            (base.g + 0.08).min(1.0),
            (base.b + 0.08).min(1.0),
        ),
        button::Status::Pressed => Color::from_rgb(
            (base.r * 0.85).max(0.0),
            (base.g * 0.85).max(0.0),
            (base.b * 0.85).max(0.0),
        ),
        button::Status::Disabled => Color::from_rgb(0.15, 0.17, 0.21),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: Color::WHITE,
        border: Border {
            color: Color::from_rgba(1.0, 1.0, 1.0, 0.16),
            width: 1.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

fn track_chip_style(
    color: Color,
    visible: bool,
    _theme: &Theme,
    status: button::Status,
) -> button::Style {
    let hovered = matches!(status, button::Status::Hovered);
    let bg = if visible {
        Color::from_rgba(color.r, color.g, color.b, if hovered { 0.22 } else { 0.13 })
    } else if hovered {
        Color::from_rgb(0.15, 0.17, 0.21)
    } else {
        Color::from_rgb(0.10, 0.115, 0.145)
    };
    let border = if visible {
        Color::from_rgba(color.r, color.g, color.b, 0.65)
    } else {
        Color::from_rgb(0.22, 0.25, 0.30)
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: if visible {
            color
        } else {
            Color::from_rgb(0.45, 0.49, 0.56)
        },
        border: Border {
            color: border,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn studio_app_mute_solo_precedence_and_dirty_title() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("compile hello");
        assert!(
            proj.tracks.len() >= 2,
            "expected at least 2 tracks in hello"
        );
        let first = proj.tracks[0].name.clone();
        let second = proj.tracks[1].name.clone();

        let (mut app, _) = StudioApp::new(None);
        app.saved_source = proj.bundle.sources.get(&proj.bundle.entry).cloned();
        let proj_title = proj.title.clone();
        app.project = Some(proj);

        assert!(!app.is_dirty());
        assert_eq!(app.title(), format!("MaaC Studio — {proj_title}"));

        // Changing saved baseline marks the document dirty in both flag and window title.
        app.saved_source = Some("// older\n".into());
        assert!(app.is_dirty());
        assert_eq!(app.title(), format!("MaaC Studio — {proj_title} *"));

        let proj_ref = app.project.as_ref().unwrap();
        // Muting track 0 silences only track 0.
        app.muted_tracks.insert(first.clone());
        assert_eq!(
            app.effective_muted_nodes(proj_ref),
            HashSet::from([first.clone()])
        );
        assert!(!app.audible_track_flags(proj_ref)[0]);
        assert!(app.audible_track_flags(proj_ref)[1]);

        // Soloing track 0 overrides mute and mutes track 1 instead.
        app.solo_tracks.insert(first.clone());
        let muted_under_solo = app.effective_muted_nodes(proj_ref);
        assert!(!muted_under_solo.contains(&first));
        assert!(muted_under_solo.contains(&second));
        assert!(app.audible_track_flags(proj_ref)[0]);
        assert!(!app.audible_track_flags(proj_ref)[1]);
    }
}
