//! Main Elm-architecture `iced` application for MaaC Studio.

mod message;
mod styles;
mod subscription;
#[cfg(test)]
mod tests;
mod update;
mod view_code;
mod view_collab;
mod view_mixer;
mod view_sidebar;
mod view_workspace;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iced::keyboard::{self, key::Named, Key};
use iced::widget::{
    button, canvas, container, row, scrollable, slider, space, text, text_input, Column, Row, Space,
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
    build_agent_prompt, compute_bundle_diff, copy_to_clipboard, detect_local_agents,
    diff_projects_for_highlight, load_collab_file, measure_region_audio, revert_ab_files_to_disk,
    run_agent_turn, save_collab_file, write_bundle_sources_to_disk, AbComparison, AbSide,
    AgentKind, AudioRegionSnapshot, ChatMessage, ChatRole, CollabFile, DetectedAgent, PinAuthor,
    ReviewPin, SharedFocusContext,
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
use crate::harmony::{
    create_starter_harmony, delete_harmony_chord, set_harmony_chord_name, split_harmony_chord_slot,
};
use crate::midi::{
    musical_typing_key_to_midi, LiveRecorder, MidiEvent, MidiInputManager, MidiRecordMode,
    QuantizeGrid, RecordedNote,
};
use crate::midi_file::{export_project_to_midi, midi_bytes_to_maac_source};
use crate::mixer::{
    apply_node_param_edit, apply_node_param_reset, format_param_value, insert_native_fx_after_node,
    remove_native_fx_node, MixerNodeInfo, NodeCategory, NodeParamInfo, NATIVE_FX_PRESETS,
};
use crate::plugins::freeze::freeze_target_to_maac;
use crate::plugins::rack_file::{load_rack_file, save_rack_file};
use crate::plugins::{
    scan_installed_plugins, HostRack, PluginDescriptor, PluginKind, PluginSlotSummary, SlotTarget,
};
use crate::preview::{AuditionMode, TrackPreviewService};
use crate::project::{
    export_stems_to_dir, format_time, load_and_compile, load_from_bundle, load_from_edited,
    plan_with_muted_for_export, ProjectData,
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
use crate::takes::{
    add_pcm_take_to_group, promote_clip_to_take_group, select_take_for_region, split_comp_region,
};
use crate::timeline::{track_color, ScaleGuide, TimelineAction, TimelineCache, TimelineView};
use crate::updater::{
    auto_check_enabled, check_for_updates, download_and_schedule_update, open_release_url,
    UpdateCheckOutcome, UpdateInfo, UpdateStatus, CURRENT_VERSION, RELEASES_PAGE_PREFIX,
};
use crate::watcher::ProjectWatcher;

const WATCH_DEBOUNCE: Duration = Duration::from_millis(120);
const PLAYBACK_EDIT_DEBOUNCE: Duration = Duration::from_millis(20);
const PLAYBACK_LEAD_FRAMES: u64 = 3_072; // ~64 ms @ 48 kHz for DAW-grade live responsiveness
const PLAYBACK_CHUNK_FRAMES: u64 = 512; // ~10.7 ms @ 48 kHz
const SELF_SAVE_SUPPRESS: Duration = Duration::from_millis(700);
const CHECKPOINT_SECONDS: u64 = 4;

pub use message::{CodeTab, HistoryRestoreKind, Message, SidebarTab};
use message::{CopiedNote, CountInState, ExternalChange};
use styles::{
    accent_button_style, card_style, chrome_bar_style, ghost_button_style, lcd_display_style,
    segment_tray_style, spectral_balance_view, stereo_meter_view, studio_button_style,
    sub_bar_style, tab_button_style, track_chip_style, ACCENT_AMBER, ACCENT_BLUE, ACCENT_CYAN,
    ACCENT_GREEN, ACCENT_RED, ACCENT_VIOLET, BG_CANVAS, BG_CARD, BG_DEEP, BG_PANEL,
    BORDER_HAIRLINE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};

pub struct StudioApp {
    audio: AudioEngine,
    project: Option<ProjectData>,
    session: Option<BackgroundSession>,
    playback: Option<Arc<Playback>>,
    watcher: Option<ProjectWatcher>,

    auto_watch: bool,
    pending_watch_at: Option<Instant>,
    pending_external_reload: bool,
    last_self_save: Option<Instant>,
    project_gen: u64,
    compiling: bool,
    compile_error: Option<String>,
    last_reload_note: Option<String>,

    // Direct editing & transactional history
    selected_note_address: Option<String>,
    selected_note_idx: Cell<Option<usize>>,
    selected_notes: HashSet<String>,
    selected_hit_address: Option<String>,
    selected_hit_idx: Cell<Option<usize>>,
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
    cached_code_view: view_code::CachedCodeView,
    external_change: Option<ExternalChange>,

    // AI + Human Live Collaboration (Chat, Review Pins, Shared Focus, Audio Telemetry, A/B)
    show_collab: bool,
    sidebar_tab: SidebarTab,
    show_daw_tools: bool,
    show_pins_drawer: bool,
    welcome_prompt: String,
    pending_ai_prompt: Option<String>,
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
    timeline_cache: TimelineCache,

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
    recent_exists_cache: RefCell<HashMap<PathBuf, bool>>,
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
    mic_target_take_group: Option<String>,
    selected_harmony_slot: Option<(String, usize)>,
    lfo_wave: LfoWave,

    // Self-updater (GitHub Releases + SHA-256 verification)
    available_update: Option<UpdateInfo>,
    update_status: UpdateStatus,
    update_banner_dismissed: bool,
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
        let recent_projects = load_recent_projects();
        let recent_exists_cache = RefCell::new(
            recent_projects
                .iter()
                .map(|entry| (entry.path.clone(), entry.path.is_file()))
                .collect(),
        );
        let mut app = Self {
            audio,
            project: None,
            session: None,
            playback: None,
            watcher: None,
            auto_watch: true,
            pending_watch_at: None,
            pending_external_reload: false,
            last_self_save: None,
            project_gen: 0,
            compiling: false,
            compile_error: None,
            last_reload_note: None,
            selected_note_address: None,
            selected_note_idx: Cell::new(None),
            selected_notes: HashSet::new(),
            selected_hit_address: None,
            selected_hit_idx: Cell::new(None),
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
            cached_code_view: view_code::CachedCodeView::default(),
            external_change: None,
            show_collab: true,
            sidebar_tab: SidebarTab::Ai,
            show_daw_tools: false,
            show_pins_drawer: false,
            welcome_prompt: String::new(),
            pending_ai_prompt: None,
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
            timeline_cache: TimelineCache::new(),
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
            recent_projects,
            recent_exists_cache,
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
            mic_target_take_group: None,
            selected_harmony_slot: None,
            lfo_wave: LfoWave::Sine,
            available_update: None,
            update_status: UpdateStatus::Idle,
            update_banner_dismissed: false,
        };

        let scan_task = Task::perform(
            async {
                run_blocking(scan_installed_plugins)
                    .await
                    .unwrap_or_default()
            },
            Message::PluginScanReady,
        );
        let mut startup_tasks = vec![scan_task];
        if !cfg!(test) && auto_check_enabled() {
            startup_tasks.push(Task::done(Message::CheckForUpdates { manual: false }));
        }
        if let Some(path) = initial_path {
            match classify_dropped_file(&path) {
                DroppedFileKind::MidiFile => {
                    startup_tasks.push(Task::done(Message::FileDropped(path)));
                }
                _ => {
                    app.project_gen = app.project_gen.wrapping_add(1);
                    app.compiling = true;
                    startup_tasks.push(spawn_compile(path, false, false, app.project_gen));
                }
            }
        }
        let task = Task::batch(startup_tasks);
        (app, task)
    }

    pub(super) const ACTIVE_TICK_INTERVAL: Duration = Duration::from_millis(16);
    pub(super) const IDLE_TICK_INTERVAL: Duration = Duration::from_millis(200);

    pub(super) fn has_open_plugin_ui(&self) -> bool {
        self.plugin_slots.iter().any(|s| s.native_ui_open)
    }

    /// Adaptive `Tick` cadence: run at 60 Hz (`16 ms`) only when actively
    /// playing, recording, animating count-in, receiving live MIDI input, or
    /// pumping an open native plugin UI window; drop to `200 ms` when idle.
    pub(super) fn tick_interval(&self) -> Duration {
        let active = self.audio.is_playing()
            || self.mic_recorder.is_some()
            || self.midi_record_mode != MidiRecordMode::Off
            || self.count_in.is_some()
            || self.has_open_plugin_ui()
            || self.midi.connected_port_name().is_some();
        if active {
            Self::ACTIVE_TICK_INTERVAL
        } else {
            Self::IDLE_TICK_INTERVAL
        }
    }

    /// Cached file-existence check for recent-project entries so `view()` does
    /// not issue repeated `stat()` syscalls at 60 Hz.
    pub(super) fn recent_entry_exists(&self, path: &Path) -> bool {
        if let Some(&exists) = self.recent_exists_cache.borrow().get(path) {
            return exists;
        }
        let exists = path.is_file();
        let mut cache = self.recent_exists_cache.borrow_mut();
        if cache.len() >= 64 {
            let active: HashSet<&Path> = self
                .recent_projects
                .iter()
                .map(|e| e.path.as_path())
                .collect();
            cache.retain(|p, _| active.contains(p.as_path()));
        }
        cache.insert(path.to_path_buf(), exists);
        exists
    }

    /// O(1) self-validating cached lookup for the currently selected note.
    pub(super) fn selected_note<'a>(
        &self,
        proj: &'a ProjectData,
    ) -> Option<&'a crate::project::RollNote> {
        let addr = self.selected_note_address.as_deref()?;
        if let Some(idx) = self.selected_note_idx.get() {
            if let Some(note) = proj.notes.get(idx) {
                if note.address == addr {
                    return Some(note);
                }
            }
        }
        let found = proj.notes.iter().position(|n| n.address == addr);
        self.selected_note_idx.set(found);
        found.map(|idx| &proj.notes[idx])
    }

    /// O(1) self-validating cached lookup for the currently selected drum hit.
    pub(super) fn selected_hit<'a>(
        &self,
        proj: &'a ProjectData,
    ) -> Option<&'a crate::project::RollHit> {
        let addr = self.selected_hit_address.as_deref()?;
        if let Some(idx) = self.selected_hit_idx.get() {
            if let Some(hit) = proj.hits.get(idx) {
                if hit.address == addr {
                    return Some(hit);
                }
            }
        }
        let found = proj.hits.iter().position(|h| h.address == addr);
        self.selected_hit_idx.set(found);
        found.map(|idx| &proj.hits[idx])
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
            if let Some((idx, hit)) = proj
                .hits
                .iter()
                .enumerate()
                .find(|(_, h)| h.address == hit_addr)
            {
                self.selected_hit_idx.set(Some(idx));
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
                self.selected_hit_idx.set(None);
            }
        } else {
            self.selected_hit_idx.set(None);
        }
        let Some(addr) = self.selected_note_address.as_deref() else {
            self.selected_note_idx.set(None);
            self.selected_note_info = None;
            self.velocity_draft = None;
            self.refresh_code_cache();
            return;
        };
        if let Some((idx, note)) = proj
            .notes
            .iter()
            .enumerate()
            .find(|(_, n)| n.address == addr)
        {
            self.selected_note_idx.set(Some(idx));
            let info = inspect_note_in_bundle(&proj.bundle, &note.source_path);
            self.velocity_draft = info
                .as_ref()
                .and_then(|i| i.velocity)
                .or(Some(note.velocity));
            self.selected_note_info = info;
        } else {
            self.selected_note_address = None;
            self.selected_note_idx.set(None);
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
            self.cached_code_view = view_code::CachedCodeView::default();
            return;
        };
        let Some(current) = proj.bundle.sources.get(&proj.bundle.entry) else {
            self.cached_highlight = None;
            self.cached_unsaved_diff = DiffSummary::default();
            self.cached_changed_lines.clear();
            self.cached_code_view = view_code::CachedCodeView::default();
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
        self.cached_code_view = view_code::CachedCodeView::build(
            current,
            self.cached_highlight.as_ref(),
            &self.cached_changed_lines,
            self.code_focused_only,
        );
    }

    fn begin_open_project(&mut self, path: PathBuf) -> Task<Message> {
        self.project_gen = self.project_gen.wrapping_add(1);
        self.compiling = true;
        self.compile_error = None;
        self.editing = false;
        self.freezing = false;
        self.agent_running = false;
        self.analyzing = false;
        self.audio_snapshot_busy = false;
        self.pending_watch_at = None;
        self.pending_external_reload = false;
        spawn_compile(path, false, false, self.project_gen)
    }

    fn is_edit_blocked(&mut self) -> bool {
        if self.editing {
            return true;
        }
        if self.agent_running {
            self.last_reload_note =
                Some("Wait for AI co-producer turn to finish before editing".into());
            return true;
        }
        false
    }

    fn spawn_history_restore(
        &mut self,
        kind: HistoryRestoreKind,
        target_source: String,
        target_files: Option<BTreeMap<String, String>>,
    ) -> Task<Message> {
        let Some(proj) = &self.project else {
            return Task::none();
        };
        let Some(prev_source) = proj.bundle.sources.get(&proj.bundle.entry).cloned() else {
            return Task::none();
        };
        let mut bundle = (*proj.bundle).clone();
        if let Some(files) = target_files {
            if !files.is_empty() {
                bundle.sources = files;
            }
        }
        bundle.sources.insert(bundle.entry.clone(), target_source);
        let entry_path = proj.entry_path.clone();
        let project_root = proj.project_root.clone();
        let project_gen = self.project_gen;
        self.editing = true;
        self.edit_error = None;
        Task::perform(
            async move {
                run_blocking(move || {
                    load_from_bundle(entry_path, project_root, bundle).map(Box::new)
                })
                .await
                .unwrap_or_else(|_| Err("history restore worker panicked".into()))
            },
            move |result| Message::HistoryRestored {
                project_gen,
                kind,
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
        if !self.solo_tracks.is_empty() {
            proj.tracks
                .iter()
                .map(|t| self.solo_tracks.contains(&t.name))
                .collect()
        } else if self.muted_tracks.is_empty() {
            vec![true; proj.tracks.len()]
        } else {
            proj.tracks
                .iter()
                .map(|t| !self.muted_tracks.contains(&t.name))
                .collect()
        }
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
        self.last_reload_note = Some("Importing SF2/SFZ instrument into MaaC library...".into());
        Task::perform(
            async move {
                run_blocking(move || {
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
                })
                .await
                .unwrap_or_else(|_| Err("sampler import worker panicked".into()))
            },
            move |res| match res {
                Ok((data, summary)) => Message::SamplerImported {
                    project_gen,
                    prev_source: prev_source.clone(),
                    summary,
                    result: Ok(data),
                },
                Err(err) => Message::SamplerImported {
                    project_gen,
                    prev_source: prev_source.clone(),
                    summary: String::new(),
                    result: Err(err),
                },
            },
        )
    }

    fn apply_compiled_project(
        &mut self,
        data: ProjectData,
        is_reload: bool,
        force_reload: bool,
    ) -> Task<Message> {
        if is_reload && !force_reload {
            if self.agent_running {
                return Task::none();
            }
            if self.is_dirty() {
                self.pending_external_reload = true;
                self.last_reload_note = Some(
                    "External disk change detected — unsaved edits preserved (Save or Reload from disk)"
                        .into(),
                );
                return Task::none();
            }
        }
        self.pending_external_reload = false;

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
            let mut prev_files = self
                .project
                .as_ref()
                .map(|p| p.bundle.sources.clone())
                .unwrap_or_default();
            if let Some(before) = prev_saved.clone() {
                prev_files.insert(data.bundle.entry.clone(), before);
            }
            let after_files = data.bundle.sources.clone();
            let diff = compute_bundle_diff(&data.bundle.entry, &prev_files, &after_files, 2);
            let source_changed = prev_saved != disk_source || !diff.is_empty();
            if !diff.is_empty() {
                let before_entry = prev_saved.clone().unwrap_or_default();
                let after_entry = disk_source.clone().unwrap_or_default();
                if let Some(prev_proj) = self.project.clone() {
                    let highlight =
                        diff_projects_for_highlight(&prev_proj, &data, &before_entry, &after_entry);
                    self.ab_comparison = Some(AbComparison {
                        label: "External / AI Edit".into(),
                        before_source: before_entry.clone(),
                        before_files: prev_files.clone(),
                        before_project: prev_proj,
                        after_source: after_entry,
                        after_files,
                        after_project: data.clone(),
                        active_side: AbSide::After,
                        highlight,
                    });
                }
                self.external_change = Some(ExternalChange {
                    prev_source: before_entry,
                    prev_files,
                    diff,
                });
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
            if source_changed {
                return self.update(Message::RefreshAudioSnapshot);
            }
            return Task::none();
        }

        // Fresh project open (or audio format changed): invalidate any in-flight tasks and
        // rebuild session, watcher, playback.
        self.project_gen = self.project_gen.wrapping_add(1);
        self.editing = false;
        self.freezing = false;
        self.agent_running = false;
        self.analyzing = false;
        self.pending_watch_at = None;
        self.pending_external_reload = false;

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
        self.sidebar_tab = SidebarTab::Ai;
        self.show_collab = true;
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
        self.show_pins_drawer = !self.collab_pins.is_empty();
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
        let measure_task = self.update(Message::RefreshAudioSnapshot);
        if let Some(prompt) = self.pending_ai_prompt.take() {
            if !self.detected_agents.is_empty() {
                let ai_task = self.update(Message::SendCollabPrompt(Some(prompt)));
                return Task::batch([measure_task, ai_task]);
            } else {
                self.collab_prompt_input = prompt;
                let copy_task = self.update(Message::CopyCollabContext);
                self.last_reload_note = Some(
                    "Created project & copied AI prompt context (no local CLI agent detected)"
                        .into(),
                );
                return Task::batch([measure_task, copy_task]);
            }
        }
        measure_task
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

impl Drop for StudioApp {
    fn drop(&mut self) {
        // Detach playback & audio threads, then close all native plugin UIs and
        // clear `host_rack` strictly on the UI main thread before `preview_service`
        // or background workers can drop their `Arc<Mutex<HostRack>>` clones off-thread.
        self.audio.set_playing(false);
        self.audio.set_playback(None, 48_000, 2);
        if let Some(pb) = self.playback.take() {
            pb.set_host_processor(None);
            drop(pb);
        }
        self.session = None;
        self.preview_service.invalidate_cache();
        let mut rack = self
            .host_rack
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rack.clear();
    }
}

/// Run CPU- or I/O-bound work on a dedicated OS thread and await its result
/// over an async `oneshot` channel so Tokio worker threads are never blocked
/// waiting on `JoinHandle::join()`.
pub(super) async fn run_blocking<T, F>(f: F) -> Result<T, ()>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (tx, rx) = iced::futures::channel::oneshot::channel();
    if std::thread::Builder::new()
        .name("maac-studio-worker".into())
        .spawn(move || {
            let value = f();
            let _ = tx.send(value);
        })
        .is_err()
    {
        return Err(());
    }
    rx.await.map_err(|_| ())
}

fn spawn_compile(
    path: PathBuf,
    is_reload: bool,
    force_reload: bool,
    project_gen: u64,
) -> Task<Message> {
    let target = path.clone();
    Task::perform(
        async move {
            run_blocking(move || load_and_compile(&target).map(Box::new))
                .await
                .unwrap_or_else(|_| Err("compiler thread panicked".into()))
        },
        move |result| Message::ProjectCompiled {
            path: path.clone(),
            is_reload,
            force_reload,
            project_gen,
            result,
        },
    )
}

#[cfg(test)]
mod drop_tests {
    use super::*;
    use crate::plugins::{PluginFormat, PluginInstance, PluginParamDescriptor};
    use maac::dsp::{HostBlockContext, HostNoteEvent};
    use std::thread::ThreadId;

    struct ThreadTrackedPlugin {
        desc: PluginDescriptor,
        ui_open: bool,
        closed_on: Arc<Mutex<Option<ThreadId>>>,
        dropped_on: Arc<Mutex<Option<ThreadId>>>,
    }

    impl PluginInstance for ThreadTrackedPlugin {
        fn descriptor(&self) -> &PluginDescriptor {
            &self.desc
        }
        fn activate(&mut self, _: f64, _: usize) -> Result<(), String> {
            Ok(())
        }
        fn reset(&mut self) {}
        fn params(&self) -> &[PluginParamDescriptor] {
            &[]
        }
        fn get_param(&self, _: u32) -> Option<f32> {
            None
        }
        fn set_param(&mut self, _: u32, _: f32) {}
        fn process_instrument(
            &mut self,
            _: HostBlockContext,
            _: &[HostNoteEvent],
            _: usize,
            _: &mut [f64],
        ) {
        }
        fn process_effect(&mut self, _: HostBlockContext, _: usize, _: &mut [f64]) {}
        fn save_state(&self) -> Result<Vec<u8>, String> {
            Ok(Vec::new())
        }
        fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn is_native_ui_open(&self) -> bool {
            self.ui_open
        }
        fn close_native_ui(&mut self) {
            if self.ui_open {
                self.ui_open = false;
                *self.closed_on.lock().unwrap() = Some(std::thread::current().id());
            }
        }
    }

    impl Drop for ThreadTrackedPlugin {
        fn drop(&mut self) {
            self.close_native_ui();
            *self.dropped_on.lock().unwrap() = Some(std::thread::current().id());
        }
    }

    #[test]
    fn studio_app_drop_closes_native_uis_and_drops_plugins_on_owner_thread() {
        let owner_thread = std::thread::current().id();
        let closed_on = Arc::new(Mutex::new(None));
        let dropped_on = Arc::new(Mutex::new(None));

        let (app, _) = StudioApp::new(None);
        {
            let mut rack = app
                .host_rack
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            rack.push_test_instance(
                SlotTarget::MasterInsert,
                Box::new(ThreadTrackedPlugin {
                    desc: PluginDescriptor {
                        id: "mock:ui".into(),
                        name: "Mock UI".into(),
                        vendor: "Test".into(),
                        format: PluginFormat::Clap,
                        kind: PluginKind::Effect,
                        path: None,
                    },
                    ui_open: true,
                    closed_on: Arc::clone(&closed_on),
                    dropped_on: Arc::clone(&dropped_on),
                }),
            );
        }

        // Hold an extra Arc<Mutex<HostRack>> on a background thread that outlives `app`,
        // mirroring `preview_service`'s background worker thread.
        let bg_rack = Arc::clone(&app.host_rack);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let bg = std::thread::spawn(move || {
            let _ = rx.recv();
            drop(bg_rack);
        });

        drop(app);

        assert_eq!(*closed_on.lock().unwrap(), Some(owner_thread));
        assert_eq!(*dropped_on.lock().unwrap(), Some(owner_thread));

        let _ = tx.send(());
        let _ = bg.join();
    }
}
