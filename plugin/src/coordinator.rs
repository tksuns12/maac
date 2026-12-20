//! Background coordinator for `MaaC Arranger`:
//! - Manages `.maac` loading, compilation, file watching, and debounced host-BPM sync
//! - Publishes lock-free updates to the audio preview engine (`BackgroundSession::update`)
//!   and the beat-synced MIDI Out scheduler (`MidiTimeline`)
//! - Handles live DAW MIDI input capture (`Capture MIDI -> melody` via Protocol-2)
//! - Runs local CLI AI agents (`claude`/`agy`/`codex`/`gemini`), diffs edits, checks
//!   the Melody Preservation Guard, and drives instant zero-stop A/B review.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use maac::articulation::{
    sidecar_articulation_path, ArticulationMapFile, TrackArticulationBinding,
};
use maac::bundle::SourceBundle;
use maac::dsp::{BackgroundSession, Playback, PlaybackConfig, SessionPolicy};
use maac::plan::PlanLimits;
use maac_workbench::agent::{
    copy_to_clipboard, detect_local_agents, run_cli_agent_prompt_cancellable, DetectedAgent,
    DEFAULT_CLI_AGENT_TIMEOUT,
};
use maac_workbench::code_view::{compute_line_diff, DiffSummary};
use maac_workbench::midi::midi_bytes_to_maac_source;
use maac_workbench::score::{
    build_plugin_agent_prompt, check_melody_guard, compile_score_from_bundle,
    create_starter_project_source, export_score_to_midi_full_with_options,
    insert_captured_melody_into_source, load_and_compile_score, summarize_analysis_for_prompt,
    sync_bpm_to_source, CompiledScore, MelodyGuardStatus, ScoreTrackInfo,
};
use maac_workbench::watcher::ProjectWatcher;

use crate::audio_engine::{BoundedQueue, PlaybackHandle, PlaybackMailbox};
use crate::capture::{CaptureAssembler, MidiCaptureBridge, RawCapturedMidiEvent};
use crate::midi_out::MidiTimeline;
use crate::state::{PersistedSessionSlot, PluginSessionState};

/// Compact normalized note bar for rendering a track's miniature MIDI clip preview.
#[derive(Clone, Copy, Debug)]
pub struct MiniClipNote {
    pub start_frac: f32,
    pub end_frac: f32,
    pub pitch_norm: f32,
    pub velocity: f32,
}

#[derive(Clone, Debug, Default)]
pub struct TrackClipPreview {
    pub notes: Vec<MiniClipNote>,
}

/// Read-only snapshot read by the `egui` editor every UI frame.
#[derive(Clone, Debug)]
pub struct UiSnapshot {
    pub entry_path: Option<PathBuf>,
    pub title: String,
    pub using_embedded_snapshot: bool,
    pub watcher_active: bool,
    pub authored_bpm: f64,
    pub effective_bpm: f64,
    pub host_bpm: f64,
    pub host_playing: bool,
    pub host_beat_q: f64,
    pub meter_num: u32,
    pub meter_den: u32,
    pub total_bars: u32,
    pub score_start_q: f64,
    pub score_end_q: f64,
    pub tracks: Vec<ScoreTrackInfo>,
    pub track_previews: Arc<Vec<TrackClipPreview>>,
    pub session: PluginSessionState,
    pub status_badge: String,
    pub status_message: String,
    pub compile_error: Option<String>,
    pub capture_armed: bool,
    pub capture_note_count: usize,
    pub ab_review: Option<AbReviewUi>,
    pub detected_agents: Vec<DetectedAgent>,
    pub ai_running: bool,
    pub ai_last_reply: Option<String>,
    pub peak_l: f32,
    pub peak_r: f32,
    pub generation: u64,
    /// Monotonic counter incremented whenever a new immutable `UiSnapshot` is published.
    pub snapshot_ver: u64,
}

/// Lock-free live transport/meter/capture values sampled directly from atomics
/// on every UI frame without cloning `UiSnapshot`.
#[derive(Clone, Copy, Debug)]
pub struct LiveUiTelemetry {
    pub host_bpm: f64,
    pub host_playing: bool,
    pub host_beat_q: f64,
    pub peak_l: f32,
    pub peak_r: f32,
    pub capture_armed: bool,
    pub capture_note_count: usize,
}

#[derive(Clone, Debug)]
pub struct AbReviewUi {
    pub showing_after: bool,
    pub diff: DiffSummary,
    pub melody_guard: MelodyGuardStatus,
    pub summary: String,
}

impl Default for UiSnapshot {
    fn default() -> Self {
        Self {
            entry_path: None,
            title: "No Score Loaded".into(),
            using_embedded_snapshot: false,
            watcher_active: false,
            authored_bpm: 120.0,
            effective_bpm: 120.0,
            host_bpm: 120.0,
            host_playing: false,
            host_beat_q: 0.0,
            meter_num: 4,
            meter_den: 4,
            total_bars: 4,
            score_start_q: 0.0,
            score_end_q: 16.0,
            tracks: Vec::new(),
            track_previews: Arc::new(Vec::new()),
            session: PluginSessionState::default(),
            status_badge: "IDLE".into(),
            status_message: "Open a .maac file, click New, or drop a .mid file to start.".into(),
            compile_error: None,
            capture_armed: false,
            capture_note_count: 0,
            ab_review: None,
            detected_agents: Vec::new(),
            ai_running: false,
            ai_last_reply: None,
            peak_l: 0.0,
            peak_r: 0.0,
            generation: 0,
            snapshot_ver: 0,
        }
    }
}

pub enum CoordinatorCmd {
    RestoreState(Box<PluginSessionState>),
    OpenFile(PathBuf),
    NewStarterFile(PathBuf),
    ImportMidiFile(PathBuf),
    ReloadFromDisk,
    SyncBpmToFile,
    ToggleMute(String),
    ToggleSolo(String),
    SetTrackChannel(String, Option<u8>),
    SetTrackArticulation(String, Option<TrackArticulationBinding>),
    LoadArticulationMapFile(PathBuf),
    ClearCustomArticulationMaps,
    StartCapture,
    StopCaptureAndSave,
    SetCaptureGrid(i64),
    ClearMelodyLock,
    SetProtectMelodyOnAi(bool),
    SetEmitMidiExpression(bool),
    SetSelectedAgent(Option<String>),
    SetAbVariant(bool),
    AcceptAb,
    RejectAb,
    RunAiPrompt {
        agent: DetectedAgent,
        instruction: String,
    },
    CopyAiContext(String),
    Shutdown,
}

struct AiFinishedEvent {
    result: Result<(String, u64), String>,
}

/// Shared atomics updated from the DAW audio thread (`process()`).
pub struct SharedAudioMetrics {
    pub host_bpm_bits: AtomicU64,
    pub host_beat_bits: AtomicU64,
    pub host_playing: AtomicBool,
    pub follow_daw_tempo: AtomicBool,
    pub peak_l_bits: AtomicU32,
    pub peak_r_bits: AtomicU32,
    /// Published effective BPM & total frames so the audio thread stays in sync
    /// across in-place `BackgroundSession::update` reloads.
    pub effective_bpm_bits: AtomicU64,
    pub total_frames: AtomicU64,
    /// Local beat clock used when MIDI capture is armed while DAW transport is stopped.
    capture_local_beat_bits: AtomicU64,
    capture_clock_active: AtomicBool,
    /// Monotonic generation bumped after each `MidiTimeline` publish so the audio
    /// thread skips `try_lock()` and `Arc` refcount churn when unchanged.
    pub midi_timeline_gen: AtomicU64,
}

impl Default for SharedAudioMetrics {
    fn default() -> Self {
        Self {
            host_bpm_bits: AtomicU64::new(120.0f64.to_bits()),
            host_beat_bits: AtomicU64::new(0.0f64.to_bits()),
            host_playing: AtomicBool::new(false),
            follow_daw_tempo: AtomicBool::new(true),
            peak_l_bits: AtomicU32::new(0),
            peak_r_bits: AtomicU32::new(0),
            effective_bpm_bits: AtomicU64::new(120.0f64.to_bits()),
            total_frames: AtomicU64::new(0),
            capture_local_beat_bits: AtomicU64::new(0.0f64.to_bits()),
            capture_clock_active: AtomicBool::new(false),
            midi_timeline_gen: AtomicU64::new(0),
        }
    }
}

impl SharedAudioMetrics {
    pub fn reset_capture_clock(&self) {
        self.capture_clock_active.store(false, Ordering::Relaxed);
        self.capture_local_beat_bits
            .store(0.0f64.to_bits(), Ordering::Relaxed);
    }

    /// Compute the block start beat for live MIDI capture.
    ///
    /// While DAW transport is running, stamps use the host transport beat and
    /// keep the local clock synced to `transport_block_start_q + block_beats`.
    /// While DAW transport is stopped (`!playing`), advances a monotonic local
    /// capture beat clock (`block_beats = num_samples * active_bpm / (60 * sr)`)
    /// so notes played with transport stopped keep real rhythmic spacing instead
    /// of collapsing onto a single frozen timestamp.
    pub fn next_capture_block_start_q(
        &self,
        capture_armed: bool,
        playing: bool,
        transport_block_start_q: f64,
        block_beats: f64,
    ) -> f64 {
        let transport_q = if transport_block_start_q.is_finite() && transport_block_start_q >= 0.0 {
            transport_block_start_q
        } else {
            0.0
        };
        if !capture_armed {
            self.capture_clock_active.store(false, Ordering::Relaxed);
            return transport_q;
        }
        let step_q = if block_beats.is_finite() && block_beats > 0.0 {
            block_beats
        } else {
            0.0
        };
        if playing {
            self.capture_local_beat_bits
                .store((transport_q + step_q).to_bits(), Ordering::Relaxed);
            self.capture_clock_active.store(true, Ordering::Relaxed);
            transport_q
        } else {
            let start_q = if self.capture_clock_active.swap(true, Ordering::Relaxed) {
                let prev = f64::from_bits(self.capture_local_beat_bits.load(Ordering::Relaxed));
                if prev.is_finite() && prev >= 0.0 {
                    prev
                } else {
                    transport_q
                }
            } else {
                transport_q
            };
            self.capture_local_beat_bits
                .store((start_q + step_q).to_bits(), Ordering::Relaxed);
            start_q
        }
    }
    pub fn host_bpm(&self) -> f64 {
        let v = f64::from_bits(self.host_bpm_bits.load(Ordering::Relaxed));
        if v.is_finite() && (20.0..=360.0).contains(&v) {
            v
        } else {
            120.0
        }
    }

    pub fn set_host_bpm(&self, bpm: f64) {
        if bpm.is_finite() && (20.0..=360.0).contains(&bpm) {
            self.host_bpm_bits.store(bpm.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn set_peaks(&self, l: f32, r: f32) {
        self.peak_l_bits.store(l.to_bits(), Ordering::Relaxed);
        self.peak_r_bits.store(r.to_bits(), Ordering::Relaxed);
    }

    pub fn peaks(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak_l_bits.load(Ordering::Relaxed)),
            f32::from_bits(self.peak_r_bits.load(Ordering::Relaxed)),
        )
    }
}

const RETIRED_TIMELINE_CAP: usize = 64;

pub struct PluginCoordinator {
    cmd_tx: Sender<CoordinatorCmd>,
    pub metrics: Arc<SharedAudioMetrics>,
    pub playback_mailbox: Arc<PlaybackMailbox>,
    pub midi_timeline: Arc<Mutex<Option<Arc<MidiTimeline>>>>,
    retired_timelines: Arc<BoundedQueue<Arc<MidiTimeline>>>,
    pub capture_bridge: Arc<MidiCaptureBridge>,
    ui_snapshot: Arc<Mutex<Arc<UiSnapshot>>>,
    /// Kept in sync with the active `CompiledScore` so UI MIDI drag-out works synchronously.
    active_score_for_export: Arc<Mutex<Option<Arc<CompiledScore>>>>,
    ai_cancel: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl PluginCoordinator {
    pub fn start(persist_slot: Arc<PersistedSessionSlot>) -> Arc<Self> {
        // `nih_plug` installs a Trace logger in dev/test builds via a library constructor,
        // which causes Cranelift JIT to flood stderr with millions of trace lines per compile
        // unless capped here (including when unit tests construct `PluginCoordinator` directly).
        if std::env::var_os("NIH_LOG").is_none() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        crate::drag_out::cleanup_stale_drag_files(Duration::from_secs(3600));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let metrics = Arc::new(SharedAudioMetrics::default());
        let playback_mailbox = Arc::new(PlaybackMailbox::new());
        let midi_timeline = Arc::new(Mutex::new(None));
        let retired_timelines = Arc::new(BoundedQueue::new(RETIRED_TIMELINE_CAP));
        let capture_bridge = Arc::new(MidiCaptureBridge::new());
        let ui_snapshot = Arc::new(Mutex::new(Arc::new(UiSnapshot::default())));
        let active_score_for_export = Arc::new(Mutex::new(None));
        let ai_cancel = Arc::new(AtomicBool::new(false));

        let coord = Arc::new(Self {
            cmd_tx,
            metrics: Arc::clone(&metrics),
            playback_mailbox: Arc::clone(&playback_mailbox),
            midi_timeline: Arc::clone(&midi_timeline),
            retired_timelines: Arc::clone(&retired_timelines),
            capture_bridge: Arc::clone(&capture_bridge),
            ui_snapshot: Arc::clone(&ui_snapshot),
            active_score_for_export: Arc::clone(&active_score_for_export),
            ai_cancel: Arc::clone(&ai_cancel),
            worker: Mutex::new(None),
        });

        let w_metrics = Arc::clone(&metrics);
        let w_mailbox = Arc::clone(&playback_mailbox);
        let w_timeline = Arc::clone(&midi_timeline);
        let w_retired_timelines = Arc::clone(&retired_timelines);
        let w_capture = Arc::clone(&capture_bridge);
        let w_ui = Arc::clone(&ui_snapshot);
        let w_export = Arc::clone(&active_score_for_export);
        let w_persist = Arc::clone(&persist_slot);
        let w_ai_cancel = Arc::clone(&ai_cancel);

        let handle = std::thread::Builder::new()
            .name("maac-arranger-coord".into())
            .spawn(move || {
                let mut runner = WorkerState::new(
                    cmd_rx,
                    w_metrics,
                    w_mailbox,
                    w_timeline,
                    w_retired_timelines,
                    w_capture,
                    w_ui,
                    w_export,
                    w_persist,
                    w_ai_cancel,
                );
                runner.run();
            })
            .expect("spawn maac-arranger coordinator thread");

        if let Ok(mut slot) = coord.worker.lock() {
            *slot = Some(handle);
        }
        coord
    }

    pub fn send(&self, cmd: CoordinatorCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// O(1) `Arc::clone` of the latest immutable `UiSnapshot`.
    pub fn snapshot_arc(&self) -> Arc<UiSnapshot> {
        self.ui_snapshot
            .lock()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|_| Arc::new(UiSnapshot::default()))
    }

    /// Sample lock-free live DAW transport, stereo peak meters, and MIDI capture counters.
    pub fn live_telemetry(&self, fallback_capture_count: usize) -> LiveUiTelemetry {
        let (peak_l, peak_r) = self.metrics.peaks();
        let capture_armed = self.capture_bridge.is_armed();
        let capture_note_count = if capture_armed {
            self.capture_bridge.live_note_on_count()
        } else {
            fallback_capture_count
        };
        LiveUiTelemetry {
            host_bpm: self.metrics.host_bpm(),
            host_playing: self.metrics.host_playing.load(Ordering::Relaxed),
            host_beat_q: f64::from_bits(self.metrics.host_beat_bits.load(Ordering::Relaxed)),
            peak_l,
            peak_r,
            capture_armed,
            capture_note_count,
        }
    }

    pub fn snapshot(&self) -> UiSnapshot {
        let mut snap = (*self.snapshot_arc()).clone();
        let live = self.live_telemetry(snap.capture_note_count);
        snap.host_bpm = live.host_bpm;
        snap.host_playing = live.host_playing;
        snap.host_beat_q = live.host_beat_q;
        snap.peak_l = live.peak_l;
        snap.peak_r = live.peak_r;
        snap.capture_armed = live.capture_armed;
        snap.capture_note_count = live.capture_note_count;
        snap
    }

    /// Audio thread non-blocking poll of latest `MidiTimeline`.
    pub fn try_clone_timeline(&self) -> Option<Arc<MidiTimeline>> {
        self.midi_timeline
            .try_lock()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// Published `MidiTimeline` generation (`0` until first timeline install).
    pub fn timeline_generation(&self) -> u64 {
        self.metrics.midi_timeline_gen.load(Ordering::Acquire)
    }

    /// Audio-thread generation-guarded poll: skips `try_lock()` and `Arc` refcount
    /// churn completely when the published generation matches `last_seen_gen`.
    pub fn try_clone_timeline_if_changed(&self, last_seen_gen: u64) -> Option<Arc<MidiTimeline>> {
        if self.timeline_generation() == last_seen_gen {
            return None;
        }
        self.try_clone_timeline_if_newer(last_seen_gen)
    }

    /// Audio thread non-blocking poll of latest `MidiTimeline`, cloning only
    /// when the published generation differs from `current_generation`.
    pub fn try_clone_timeline_if_newer(
        &self,
        current_generation: u64,
    ) -> Option<Arc<MidiTimeline>> {
        self.midi_timeline.try_lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .filter(|tl| tl.generation != current_generation)
                .cloned()
        })
    }

    /// Audio thread non-blocking handoff of a replaced `Arc<MidiTimeline>` so
    /// its heap allocations are freed on the coordinator thread, never inside
    /// `process()`.
    pub fn try_retire_timeline(&self, old: Arc<MidiTimeline>) -> Result<(), Arc<MidiTimeline>> {
        self.retired_timelines.push(old)
    }

    /// Coordinator thread drops any `Arc<MidiTimeline>` retired by the audio thread.
    pub fn drain_retired_timelines(&self) {
        while let Some(old) = self.retired_timelines.pop() {
            drop(old);
        }
    }

    /// Headless coordinator without a background poll thread so unit tests can
    /// deterministically verify retirement before and after draining.
    #[cfg(test)]
    pub(crate) fn new_headless_for_test() -> Arc<Self> {
        let (cmd_tx, _cmd_rx) = mpsc::channel();
        Arc::new(Self {
            cmd_tx,
            metrics: Arc::new(SharedAudioMetrics::default()),
            playback_mailbox: Arc::new(PlaybackMailbox::new()),
            midi_timeline: Arc::new(Mutex::new(None)),
            retired_timelines: Arc::new(BoundedQueue::new(RETIRED_TIMELINE_CAP)),
            capture_bridge: Arc::new(MidiCaptureBridge::new()),
            ui_snapshot: Arc::new(Mutex::new(Arc::new(UiSnapshot::default()))),
            active_score_for_export: Arc::new(Mutex::new(None)),
            ai_cancel: Arc::new(AtomicBool::new(false)),
            worker: Mutex::new(None),
        })
    }

    /// Synchronously export either one track (`Some(track_name)`) or the entire
    /// song (`None`) to a clean temporary `.mid` file ready for OS drag-and-drop
    /// or `Save .mid...`.
    pub fn export_midi_to_temp(&self, track_filter: Option<&str>) -> Result<PathBuf, String> {
        let score = self
            .active_score_for_export
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| "no compiled score loaded".to_string())?;
        let snap = self.snapshot_arc();
        let mut overrides: BTreeMap<String, Option<u8>> = BTreeMap::new();
        for tr in &score.tracks {
            let ch = if track_filter.is_none() && !snap.session.is_track_audible(&tr.name) {
                None
            } else {
                snap.session.channel_for_track(tr)
            };
            overrides.insert(tr.name.clone(), ch);
        }
        let summary = export_score_to_midi_full_with_options(
            &score,
            track_filter,
            Some(&overrides),
            snap.session.emit_midi_expression,
            Some(&snap.session.track_articulations),
            &snap.session.custom_articulation_maps,
            false,
        )?;
        let dir = crate::drag_out::drag_temp_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create drag temp dir: {e}"))?;
        let pid = std::process::id();
        let seq = crate::drag_out::next_drag_file_seq();
        if seq.is_multiple_of(32) {
            crate::drag_out::cleanup_stale_drag_files(Duration::from_secs(3600));
        }
        let safe_title = sanitize_filename(&score.title);
        let file_name = match track_filter {
            Some(tr) => format!("{safe_title}-{}-p{pid}-{seq}.mid", sanitize_filename(tr)),
            None => format!("{safe_title}-all-p{pid}-{seq}.mid"),
        };
        let path = dir.join(file_name);
        std::fs::write(&path, &summary.bytes)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        crate::drag_out::record_drag_out_path(&path);
        Ok(path)
    }
}

impl Drop for PluginCoordinator {
    fn drop(&mut self) {
        self.ai_cancel.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(CoordinatorCmd::Shutdown);
        if let Ok(mut slot) = self.worker.lock() {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProjectOverridePolicy {
    Preserve,
    ResetIfDifferentPath,
    AlwaysReset,
}

struct AbReviewActive {
    before: Arc<CompiledScore>,
    after: Arc<CompiledScore>,
    showing_after: bool,
    diff: DiffSummary,
    melody_guard: MelodyGuardStatus,
    summary: String,
}

struct WorkerState {
    cmd_rx: Receiver<CoordinatorCmd>,
    ai_tx: Sender<AiFinishedEvent>,
    ai_rx: Receiver<AiFinishedEvent>,
    metrics: Arc<SharedAudioMetrics>,
    playback_mailbox: Arc<PlaybackMailbox>,
    midi_timeline: Arc<Mutex<Option<Arc<MidiTimeline>>>>,
    retired_timelines: Arc<BoundedQueue<Arc<MidiTimeline>>>,
    capture_bridge: Arc<MidiCaptureBridge>,
    ui_snapshot: Arc<Mutex<Arc<UiSnapshot>>>,
    active_score_for_export: Arc<Mutex<Option<Arc<CompiledScore>>>>,
    persist_slot: Arc<PersistedSessionSlot>,
    last_host_load_gen: u64,

    session_state: PluginSessionState,
    active_score: Option<Arc<CompiledScore>>,
    active_track_previews: Arc<Vec<TrackClipPreview>>,
    bg_session: Option<BackgroundSession>,
    live_playback: Weak<Playback>,
    watcher: Option<ProjectWatcher>,
    watcher_scope: Option<(PathBuf, Vec<PathBuf>)>,
    using_embedded_snapshot: bool,
    generation: u64,
    snapshot_ver: u64,
    ui_dirty: bool,

    // Debounce state for file watching & host BPM changes.
    pending_disk_reload: Option<Instant>,
    suppress_watch_until: Option<Instant>,
    last_file_stamps: BTreeMap<PathBuf, Option<(Option<SystemTime>, u64)>>,
    last_stat_poll: Instant,
    last_compiled_follow: bool,
    last_compiled_host_bpm: f64,
    pending_bpm_change: Option<(f64, Instant)>,
    last_playback_rate_hz: Option<u32>,
    last_playback_channels: Option<usize>,
    last_muted_nodes: HashSet<String>,

    // Capture & A/B & AI state.
    capture_assembler: CaptureAssembler,
    ab_review: Option<AbReviewActive>,
    ai_cancel: Arc<AtomicBool>,
    ai_worker: Option<JoinHandle<()>>,
    ai_running: bool,
    ai_last_reply: Option<String>,
    status_badge: String,
    status_message: String,
    compile_error: Option<String>,
    detected_agents: Vec<DetectedAgent>,
}

impl Drop for WorkerState {
    fn drop(&mut self) {
        self.ai_cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.ai_worker.take() {
            let _ = handle.join();
        }
    }
}

impl WorkerState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cmd_rx: Receiver<CoordinatorCmd>,
        metrics: Arc<SharedAudioMetrics>,
        playback_mailbox: Arc<PlaybackMailbox>,
        midi_timeline: Arc<Mutex<Option<Arc<MidiTimeline>>>>,
        retired_timelines: Arc<BoundedQueue<Arc<MidiTimeline>>>,
        capture_bridge: Arc<MidiCaptureBridge>,
        ui_snapshot: Arc<Mutex<Arc<UiSnapshot>>>,
        active_score_for_export: Arc<Mutex<Option<Arc<CompiledScore>>>>,
        persist_slot: Arc<PersistedSessionSlot>,
        ai_cancel: Arc<AtomicBool>,
    ) -> Self {
        let (ai_tx, ai_rx) = mpsc::channel();
        let detected_agents = detect_local_agents();
        Self {
            cmd_rx,
            ai_tx,
            ai_rx,
            metrics,
            playback_mailbox,
            midi_timeline,
            retired_timelines,
            capture_bridge,
            ui_snapshot,
            active_score_for_export,
            persist_slot,
            last_host_load_gen: 0,
            session_state: PluginSessionState::default(),
            active_score: None,
            active_track_previews: Arc::new(Vec::new()),
            bg_session: None,
            live_playback: Weak::new(),
            watcher: None,
            watcher_scope: None,
            using_embedded_snapshot: false,
            generation: 0,
            snapshot_ver: 0,
            ui_dirty: true,
            pending_disk_reload: None,
            suppress_watch_until: None,
            last_file_stamps: BTreeMap::new(),
            last_stat_poll: Instant::now(),
            last_compiled_follow: true,
            last_compiled_host_bpm: 120.0,
            pending_bpm_change: None,
            last_playback_rate_hz: None,
            last_playback_channels: None,
            last_muted_nodes: HashSet::new(),
            capture_assembler: CaptureAssembler::default(),
            ab_review: None,
            ai_cancel,
            ai_worker: None,
            ai_running: false,
            ai_last_reply: None,
            status_badge: "IDLE".into(),
            status_message: "Open a .maac file, click New, or drop a .mid file to start.".into(),
            compile_error: None,
            detected_agents,
        }
    }

    fn run(&mut self) {
        self.publish_ui_snapshot();
        self.ui_dirty = false;
        let mut raw_capture_buf: Vec<RawCapturedMidiEvent> = Vec::with_capacity(256);
        loop {
            match self.cmd_rx.recv_timeout(Duration::from_millis(40)) {
                Ok(CoordinatorCmd::Shutdown) => break,
                Ok(cmd) => {
                    self.handle_cmd(cmd);
                    self.ui_dirty = true;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }

            // Drain any additional queued commands immediately.
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if matches!(cmd, CoordinatorCmd::Shutdown) {
                    return;
                }
                self.handle_cmd(cmd);
                self.ui_dirty = true;
            }

            // Drop any `Playback` and `Arc<MidiTimeline>` objects retired by
            // the audio thread safely here on the coordinator thread.
            self.playback_mailbox.drain_retired();
            self.drain_retired_timelines();

            // Detect host DAW `load_state` calls (whether before or after `initialize()`).
            let host_gen = self.persist_slot.host_load_generation();
            if host_gen != self.last_host_load_gen {
                self.last_host_load_gen = host_gen;
                let raw = self.persist_slot.read_json();
                let restored = PluginSessionState::from_json(&raw);
                self.handle_cmd(CoordinatorCmd::RestoreState(Box::new(restored)));
                self.ui_dirty = true;
            }

            // Drain live captured MIDI notes while armed.
            if self.capture_bridge.is_armed() {
                raw_capture_buf.clear();
                self.capture_bridge.drain_into(&mut raw_capture_buf);
                if !raw_capture_buf.is_empty() {
                    self.capture_assembler.feed(&raw_capture_buf);
                    self.ui_dirty = true;
                }
            }

            // Check completed AI CLI turns.
            while let Ok(ev) = self.ai_rx.try_recv() {
                self.handle_ai_finished(ev);
                self.ui_dirty = true;
            }

            // Poll filesystem watcher with 150 ms debounce and self-save suppression.
            let suppressed = self
                .suppress_watch_until
                .is_some_and(|until| Instant::now() < until);
            if let Some(w) = &self.watcher {
                if let Some(at) = w.poll_latest() {
                    if !suppressed {
                        self.pending_disk_reload = Some(at);
                    }
                }
            }
            // Lightweight metadata fallback (every 400 ms) so live reloads still
            // work reliably on DAW-sandboxed hosts or filesystems where FSEvents/
            // inotify drops notifications — checks ALL watched local `.maac`
            // modules, assets, and the `.maac-artic.json` sidecar.
            if !suppressed
                && !self.using_embedded_snapshot
                && self.pending_disk_reload.is_none()
                && self.last_stat_poll.elapsed() >= Duration::from_millis(400)
            {
                self.last_stat_poll = Instant::now();
                let watched = self.watched_paths_for_polling();
                if !watched.is_empty() {
                    let stamps = collect_file_stamps(&watched);
                    if stamps != self.last_file_stamps {
                        self.pending_disk_reload = Some(Instant::now());
                    }
                }
            }
            if let Some(at) = self.pending_disk_reload {
                if at.elapsed() >= Duration::from_millis(150) {
                    self.pending_disk_reload = None;
                    self.reload_from_disk(true);
                    self.ui_dirty = true;
                }
            }

            // Check `Follow DAW Tempo` toggle and debounced host BPM changes.
            self.check_tempo_sync();

            if self.ui_dirty {
                self.publish_ui_snapshot();
                self.ui_dirty = false;
            }
        }
    }

    fn current_bpm_override(&self) -> Option<f64> {
        let follow = self.metrics.follow_daw_tempo.load(Ordering::Relaxed);
        if follow {
            Some(self.metrics.host_bpm())
        } else {
            None
        }
    }

    fn check_tempo_sync(&mut self) {
        if self.active_score.is_none() {
            return;
        }
        let follow = self.metrics.follow_daw_tempo.load(Ordering::Relaxed);
        let host_bpm = self.metrics.host_bpm();

        let should_recompile = if follow != self.last_compiled_follow {
            self.pending_bpm_change = None;
            true
        } else if follow && (host_bpm - self.last_compiled_host_bpm).abs() > 0.05 {
            match self.pending_bpm_change {
                Some((pending_bpm, _)) if (pending_bpm - host_bpm).abs() > 0.05 => {
                    self.pending_bpm_change = Some((host_bpm, Instant::now()));
                    false
                }
                Some((_, since)) if since.elapsed() >= Duration::from_millis(250) => {
                    self.pending_bpm_change = None;
                    true
                }
                None => {
                    self.pending_bpm_change = Some((host_bpm, Instant::now()));
                    false
                }
                _ => false,
            }
        } else {
            self.pending_bpm_change = None;
            false
        };

        if !should_recompile {
            return;
        }

        // Only clone the minimal fields needed for recompilation when tempo actually changed.
        let Some((entry_path, project_root, authored_bundle)) =
            self.active_score.as_deref().map(|s| {
                (
                    s.entry_path.clone(),
                    s.project_root.clone(),
                    s.authored_bundle.clone(),
                )
            })
        else {
            return;
        };
        self.recompile_for_tempo_change(
            entry_path,
            project_root,
            authored_bundle,
            follow,
            host_bpm,
        );
    }

    fn recompile_for_tempo_change(
        &mut self,
        entry_path: PathBuf,
        project_root: PathBuf,
        authored_bundle: SourceBundle,
        follow: bool,
        host_bpm: f64,
    ) {
        let bpm_override = follow.then_some(host_bpm);
        match compile_score_from_bundle(entry_path, project_root, authored_bundle, bpm_override) {
            Ok(updated) => {
                self.last_compiled_follow = follow;
                self.last_compiled_host_bpm = host_bpm;
                self.install_score(Arc::new(updated), false, false);
                self.status_badge = if follow {
                    "SYNC".into()
                } else {
                    "SCORE".into()
                };
                self.status_message = if follow {
                    format!("Tempo synced to DAW ({host_bpm:.1} BPM)")
                } else {
                    format!(
                        "Using score tempo ({:.1} BPM)",
                        self.active_score.as_ref().map_or(120.0, |s| s.authored_bpm)
                    )
                };
                self.ui_dirty = true;
            }
            Err(err) => {
                self.compile_error = Some(err);
                self.status_badge = "ERROR".into();
                self.ui_dirty = true;
            }
        }
    }

    fn handle_cmd(&mut self, cmd: CoordinatorCmd) {
        match cmd {
            CoordinatorCmd::RestoreState(st) => {
                let st = *st;
                self.session_state = st.clone();
                if let Some(path) = st.entry_path.clone() {
                    if path.is_file() {
                        self.open_disk_file(path, ProjectOverridePolicy::Preserve);
                        return;
                    }
                }
                if let Some(src) = st.source_snapshot.clone() {
                    self.watcher = None;
                    self.watcher_scope = None;
                    self.ab_review = None;
                    self.compile_error = None;
                    self.pending_disk_reload = None;
                    self.pending_bpm_change = None;
                    self.last_file_stamps.clear();

                    let title = st
                        .source_title
                        .clone()
                        .unwrap_or_else(|| "embedded_snapshot".into());
                    let entry = st
                        .entry_path
                        .clone()
                        .unwrap_or_else(|| PathBuf::from(format!("{title}.maac")));
                    let bundle = SourceBundle::new(
                        entry
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "snapshot.maac".into()),
                        src,
                    );
                    let bpm_override = self.current_bpm_override();
                    match compile_score_from_bundle(entry, PathBuf::from("."), bundle, bpm_override)
                    {
                        Ok(score) => {
                            self.using_embedded_snapshot = true;
                            self.last_compiled_follow = bpm_override.is_some();
                            self.last_compiled_host_bpm = self.metrics.host_bpm();
                            self.install_score(Arc::new(score), true, false);
                            self.status_badge = "SNAPSHOT".into();
                            self.status_message =
                                "Original .maac not found on disk — playing embedded DAW snapshot."
                                    .into();
                        }
                        Err(err) => {
                            self.clear_active_project();
                            self.compile_error = Some(err);
                            self.status_badge = "ERROR".into();
                            self.status_message = "Failed to compile embedded DAW snapshot.".into();
                        }
                    }
                } else {
                    self.clear_active_project();
                    if st.entry_path.is_some() {
                        self.status_message =
                            "Restored .maac file not found on disk and no embedded snapshot available."
                                .into();
                    }
                }
            }
            CoordinatorCmd::OpenFile(path) => {
                self.open_disk_file(path, ProjectOverridePolicy::ResetIfDifferentPath);
            }
            CoordinatorCmd::NewStarterFile(path) => {
                let title = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "maac_song".into());
                let bpm = self.metrics.host_bpm();
                let src = create_starter_project_source(&title, bpm);
                self.suppress_watch_until = Some(Instant::now() + Duration::from_millis(600));
                match std::fs::write(&path, &src) {
                    Ok(()) => {
                        self.open_disk_file(path, ProjectOverridePolicy::AlwaysReset);
                        self.status_message = format!("Created starter .maac at {bpm:.0} BPM.");
                    }
                    Err(e) => {
                        self.compile_error =
                            Some(format!("Failed to write {}: {e}", path.display()));
                        self.status_badge = "ERROR".into();
                    }
                }
            }
            CoordinatorCmd::ImportMidiFile(mid_path) => self.import_midi_file(mid_path),
            CoordinatorCmd::ReloadFromDisk => self.reload_from_disk(false),
            CoordinatorCmd::SyncBpmToFile => self.sync_bpm_to_file(),
            CoordinatorCmd::ToggleMute(name) => {
                if !self.session_state.muted_tracks.remove(&name) {
                    self.session_state.muted_tracks.insert(name);
                }
                self.refresh_mute_solo_and_persist();
            }
            CoordinatorCmd::ToggleSolo(name) => {
                if !self.session_state.solo_tracks.remove(&name) {
                    self.session_state.solo_tracks.insert(name);
                }
                self.refresh_mute_solo_and_persist();
            }
            CoordinatorCmd::SetTrackChannel(name, ch) => {
                self.session_state.track_channels.insert(name, ch);
                self.refresh_midi_routing_and_persist();
            }
            CoordinatorCmd::SetTrackArticulation(name, binding) => {
                match binding {
                    Some(b) => {
                        let desc = match &b.fixed_articulation {
                            Some(art) => format!("{}:{art}", b.map_id),
                            None => format!("{} (auto)", b.map_id),
                        };
                        self.session_state
                            .track_articulations
                            .insert(name.clone(), b);
                        self.status_message = format!("Articulation for '{name}' -> {desc}");
                    }
                    None => {
                        self.session_state.track_articulations.remove(&name);
                        self.status_message = format!("Articulation for '{name}' -> Off");
                    }
                }
                self.refresh_midi_routing_and_persist();
            }
            CoordinatorCmd::LoadArticulationMapFile(path) => {
                match ArticulationMapFile::load_from_path(&path) {
                    Ok(file) => {
                        let map_count = file.maps.len();
                        let track_bindings = file.track_bindings();
                        let bind_count = track_bindings.len();
                        for custom in file.maps {
                            if let Some(existing) = self
                                .session_state
                                .custom_articulation_maps
                                .iter_mut()
                                .find(|m| m.id.eq_ignore_ascii_case(&custom.id))
                            {
                                *existing = custom;
                            } else {
                                self.session_state.custom_articulation_maps.push(custom);
                            }
                        }
                        for (tr, b) in track_bindings {
                            self.session_state.track_articulations.insert(tr, b);
                        }
                        self.refresh_midi_routing_and_persist();
                        self.status_message = format!(
                            "Loaded articulation map {} ({map_count} custom maps, {bind_count} track bindings).",
                            path.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string()),
                        );
                    }
                    Err(err) => {
                        self.status_message = err;
                    }
                }
            }
            CoordinatorCmd::ClearCustomArticulationMaps => {
                self.session_state.custom_articulation_maps.clear();
                self.refresh_midi_routing_and_persist();
                self.status_message = "Cleared custom articulation maps.".into();
            }
            CoordinatorCmd::StartCapture => {
                self.capture_assembler.reset();
                self.metrics.reset_capture_clock();
                self.capture_bridge.start();
                self.status_badge = "REC".into();
                self.status_message =
                    "Listening for DAW MIDI input — play your melody, then click Stop & Save."
                        .into();
            }
            CoordinatorCmd::StopCaptureAndSave => self.finish_capture_and_save(),
            CoordinatorCmd::SetCaptureGrid(subdiv) => {
                self.session_state.capture_grid_subdiv = subdiv.clamp(1, 48);
                self.persist_session_state();
            }
            CoordinatorCmd::ClearMelodyLock => {
                self.session_state.protected_melody = None;
                self.persist_session_state();
                self.status_message = "Cleared melody protection lock.".into();
            }
            CoordinatorCmd::SetProtectMelodyOnAi(on) => {
                self.session_state.protect_melody_on_ai = on;
                self.persist_session_state();
            }
            CoordinatorCmd::SetEmitMidiExpression(on) => {
                self.session_state.emit_midi_expression = on;
                self.refresh_midi_routing_and_persist();
                self.status_message = if on {
                    "MIDI expression enabled (CC1 / CC11 / CC74 / Pitch Bend).".into()
                } else {
                    "MIDI expression disabled (notes only).".into()
                };
            }
            CoordinatorCmd::SetSelectedAgent(bin) => {
                self.session_state.selected_agent_bin = bin;
                self.persist_session_state();
            }
            CoordinatorCmd::SetAbVariant(show_after) => {
                if let Some(ab) = &mut self.ab_review {
                    ab.showing_after = show_after;
                    let chosen = if show_after {
                        Arc::clone(&ab.after)
                    } else {
                        Arc::clone(&ab.before)
                    };
                    self.install_score(chosen, false, false);
                    self.status_message = if show_after {
                        "Auditioning B: After (AI/External edit)".into()
                    } else {
                        "Auditioning A: Before (original)".into()
                    };
                }
            }
            CoordinatorCmd::AcceptAb => {
                if let Some(ab) = self.ab_review.take() {
                    if !ab.showing_after {
                        self.install_score(ab.after, false, false);
                    }
                    self.status_badge = "EXACT".into();
                    self.status_message = "Accepted edit.".into();
                }
            }
            CoordinatorCmd::RejectAb => {
                if let Some(ab) = self.ab_review.take() {
                    if self.can_write_score_to_disk(&ab.before) {
                        self.suppress_watch_until =
                            Some(Instant::now() + Duration::from_millis(600));
                        let entry = ab.before.entry_path.clone();
                        let before_src = ab.before.authored_source().to_owned();
                        if let Err(e) = std::fs::write(&entry, &before_src) {
                            self.compile_error =
                                Some(format!("Failed to restore {}: {e}", entry.display()));
                        }
                        for (rel, content) in &ab.before.authored_bundle.sources {
                            if rel == &ab.before.authored_bundle.entry {
                                continue;
                            }
                            if ab.after.authored_bundle.sources.get(rel) != Some(content) {
                                let target = ab.before.project_root.join(rel);
                                if let Err(e) = std::fs::write(&target, content) {
                                    self.compile_error = Some(format!(
                                        "Failed to restore {}: {e}",
                                        target.display()
                                    ));
                                }
                            }
                        }
                        self.last_file_stamps =
                            collect_file_stamps(&ab.before.watched_local_paths());
                        self.ensure_watcher_for_score(&ab.before);
                    }
                    self.install_score(ab.before, false, false);
                    self.status_badge = "EXACT".into();
                    self.status_message = "Reverted to A: Before.".into();
                }
            }
            CoordinatorCmd::RunAiPrompt { agent, instruction } => {
                self.start_ai_prompt(agent, instruction);
            }
            CoordinatorCmd::CopyAiContext(instruction) => {
                if let Some(score) = &self.active_score {
                    let analysis = summarize_analysis_for_prompt(score);
                    let guard = if self.session_state.protect_melody_on_ai {
                        self.session_state
                            .protected_melody
                            .as_ref()
                            .map(|(n, p)| (n.as_str(), p.as_str()))
                    } else {
                        None
                    };
                    let prompt = build_plugin_agent_prompt(
                        score,
                        &instruction,
                        guard,
                        self.metrics.host_bpm(),
                        analysis.as_deref(),
                    );
                    match copy_to_clipboard(&prompt) {
                        Ok(()) => {
                            self.status_message =
                                "Copied MaaC AI context + melody rules to clipboard.".into();
                        }
                        Err(e) => {
                            self.status_message = format!("Clipboard error: {e}");
                        }
                    }
                }
            }
            CoordinatorCmd::Shutdown => {}
        }
    }

    fn clear_active_project(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;

        // Publish a 0-frame silent handle before dropping `bg_session` so the
        // audio thread retires the previous `Playback` and fades cleanly to 0.
        if let Some(session) = &self.bg_session {
            let cfg = PlaybackConfig {
                lead_frames: 64,
                chunk_frames: 64,
                preview_preroll_frames: 0,
                approximate_start: true,
                render_threads: Some(1),
                ..Default::default()
            };
            if let Ok(playback) = session.play(0, cfg) {
                if let Some(score) = &self.active_score {
                    let all_muted: HashSet<String> =
                        score.tracks.iter().map(|t| t.name.clone()).collect();
                    playback.set_muted_nodes(all_muted);
                }
                self.playback_mailbox.publish(PlaybackHandle {
                    playback: Arc::new(playback),
                    score_rate_hz: 48_000.0,
                    total_frames: 0,
                    effective_bpm: 120.0,
                    generation: gen,
                });
            }
        }
        self.bg_session = None;
        self.live_playback = Weak::new();
        self.active_score = None;
        self.active_track_previews = Arc::new(Vec::new());
        if let Ok(mut export_slot) = self.active_score_for_export.lock() {
            *export_slot = None;
        }
        self.publish_timeline(Arc::new(MidiTimeline {
            generation: gen,
            ..MidiTimeline::default()
        }));
        self.metrics.total_frames.store(0, Ordering::Relaxed);
        self.watcher = None;
        self.watcher_scope = None;
        self.using_embedded_snapshot = false;
        self.pending_disk_reload = None;
        self.pending_bpm_change = None;
        self.last_file_stamps.clear();
        self.last_playback_rate_hz = None;
        self.last_playback_channels = None;
        self.last_muted_nodes.clear();
        self.ab_review = None;
        self.compile_error = None;
        self.capture_bridge.stop();
        self.capture_assembler.reset();
        self.metrics.reset_capture_clock();
        self.status_badge = "IDLE".into();
        self.status_message = "Open a .maac file, click New, or drop a .mid file to start.".into();
    }

    fn can_write_score_to_disk(&self, score: &CompiledScore) -> bool {
        !self.using_embedded_snapshot
            && score.entry_path.is_absolute()
            && score.entry_path.is_file()
    }

    fn watched_paths_for_polling(&self) -> Vec<PathBuf> {
        if let Some(score) = &self.active_score {
            return score.watched_local_paths();
        }
        let Some(entry_path) = &self.session_state.entry_path else {
            return Vec::new();
        };
        let mut paths = vec![entry_path.clone()];
        if let (Some(parent), Some(stem)) = (
            entry_path.parent(),
            entry_path.file_stem().and_then(|s| s.to_str()),
        ) {
            paths.push(parent.join(format!("{stem}.maac-artic.json")));
        }
        paths
    }

    fn open_disk_file(&mut self, path: PathBuf, override_policy: ProjectOverridePolicy) {
        let bpm_override = self.current_bpm_override();
        match load_and_compile_score(&path, bpm_override) {
            Ok(score) => {
                let should_reset_overrides = match override_policy {
                    ProjectOverridePolicy::Preserve => false,
                    ProjectOverridePolicy::AlwaysReset => true,
                    ProjectOverridePolicy::ResetIfDifferentPath => {
                        let prev_canon = self
                            .active_score
                            .as_ref()
                            .map(|s| s.entry_path.clone())
                            .or_else(|| self.session_state.entry_path.clone())
                            .map(|p| std::fs::canonicalize(&p).unwrap_or(p));
                        self.using_embedded_snapshot
                            || prev_canon.as_ref() != Some(&score.entry_path)
                    }
                };
                if should_reset_overrides {
                    self.session_state.muted_tracks.clear();
                    self.session_state.solo_tracks.clear();
                    self.session_state.track_channels.clear();
                    self.session_state.track_articulations.clear();
                    self.session_state.protected_melody = None;
                }

                self.using_embedded_snapshot = false;
                self.ab_review = None;
                self.compile_error = None;
                self.pending_disk_reload = None;
                self.pending_bpm_change = None;
                self.session_state.entry_path = Some(score.entry_path.clone());
                self.session_state.source_title = Some(score.title.clone());
                let mut sidecar_note: Option<String> = None;
                if let Some(sidecar_path) = sidecar_articulation_path(&score.entry_path) {
                    if let Ok(file) = ArticulationMapFile::load_from_path(&sidecar_path) {
                        let applied = self.apply_articulation_map_file(file, false);
                        if applied > 0 {
                            sidecar_note = Some(format!(" + {applied} artic maps"));
                        }
                    }
                }
                self.last_compiled_follow = bpm_override.is_some();
                self.last_compiled_host_bpm = self.metrics.host_bpm();
                self.last_file_stamps = collect_file_stamps(&score.watched_local_paths());
                self.ensure_watcher_for_score(&score);
                self.install_score(Arc::new(score), true, true);
                self.status_badge = if bpm_override.is_some() {
                    "SYNC".into()
                } else {
                    "EXACT".into()
                };
                self.status_message = format!(
                    "Loaded {} ({} tracks, {} bars{})",
                    self.active_score.as_ref().map_or("", |s| s.title.as_str()),
                    self.active_score.as_ref().map_or(0, |s| s.tracks.len()),
                    self.active_score.as_ref().map_or(0, |s| s.total_bars()),
                    sidecar_note.as_deref().unwrap_or(""),
                );
            }
            Err(err) => {
                self.compile_error = Some(err);
                self.status_badge = "ERROR".into();
                self.status_message = format!("Failed to compile {}", path.display());
            }
        }
    }

    fn apply_articulation_map_file(
        &mut self,
        file: ArticulationMapFile,
        overwrite_bindings: bool,
    ) -> usize {
        let track_bindings = file.track_bindings();
        for custom in file.maps {
            if let Some(existing) = self
                .session_state
                .custom_articulation_maps
                .iter_mut()
                .find(|m| m.id.eq_ignore_ascii_case(&custom.id))
            {
                *existing = custom;
            } else {
                self.session_state.custom_articulation_maps.push(custom);
            }
        }
        let mut applied = 0usize;
        for (tr, b) in track_bindings {
            if overwrite_bindings {
                self.session_state.track_articulations.insert(tr, b);
                applied += 1;
            } else {
                self.session_state
                    .track_articulations
                    .entry(tr)
                    .or_insert_with(|| {
                        applied += 1;
                        b
                    });
            }
        }
        applied
    }

    fn import_midi_file(&mut self, mid_path: PathBuf) {
        if crate::drag_out::is_own_drag_out_path(&mid_path) {
            return;
        }
        let bytes = match std::fs::read(&mid_path) {
            Ok(b) => b,
            Err(e) => {
                self.compile_error = Some(format!("Cannot read {}: {e}", mid_path.display()));
                self.status_badge = "ERROR".into();
                return;
            }
        };
        let title = mid_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "imported_midi".into());
        match midi_bytes_to_maac_source(&bytes, &title) {
            Ok(res) => {
                let out_maac = mid_path.with_extension("maac");
                self.suppress_watch_until = Some(Instant::now() + Duration::from_millis(600));
                if let Err(e) = std::fs::write(&out_maac, &res.source) {
                    self.compile_error =
                        Some(format!("Failed to write {}: {e}", out_maac.display()));
                    self.status_badge = "ERROR".into();
                    return;
                }
                self.open_disk_file(out_maac, ProjectOverridePolicy::AlwaysReset);
                self.status_message = format!(
                    "Imported MIDI ({} tracks, {} notes @ {:.0} BPM) -> .maac",
                    res.track_count, res.note_count, res.bpm
                );
            }
            Err(err) => {
                self.compile_error = Some(format!("MIDI import failed: {err}"));
                self.status_badge = "ERROR".into();
            }
        }
    }

    fn reload_from_disk(&mut self, trigger_ab_if_changed: bool) {
        let Some(entry_path) = self
            .active_score
            .as_ref()
            .map(|s| s.entry_path.clone())
            .or_else(|| self.session_state.entry_path.clone())
        else {
            return;
        };
        if !entry_path.is_file() {
            return;
        }
        let sidecar_changed = sidecar_articulation_path(&entry_path).is_some_and(|sidecar_path| {
            let cur = file_stamp(&sidecar_path);
            let prev = self.last_file_stamps.get(&sidecar_path).copied().flatten();
            cur != prev
        });
        let had_compile_error = self.compile_error.is_some();
        let bpm_override = self.current_bpm_override();
        let prev = self.active_score.clone();
        match load_and_compile_score(&entry_path, bpm_override) {
            Ok(next) => {
                let next = Arc::new(next);
                self.compile_error = None;
                self.using_embedded_snapshot = false;
                let mut sidecar_reloaded = false;
                if sidecar_changed {
                    if let Some(sidecar_path) = sidecar_articulation_path(&next.entry_path) {
                        if let Ok(file) = ArticulationMapFile::load_from_path(&sidecar_path) {
                            self.apply_articulation_map_file(file, true);
                            sidecar_reloaded = true;
                        }
                    }
                }
                self.last_file_stamps = collect_file_stamps(&next.watched_local_paths());
                self.ensure_watcher_for_score(&next);

                let latest_disk = self
                    .ab_review
                    .as_ref()
                    .map(|ab| &ab.after)
                    .or(prev.as_ref());
                let bundle_changed =
                    latest_disk.is_none_or(|cur| cur.authored_bundle_differs_from(&next));

                if !bundle_changed {
                    if sidecar_reloaded {
                        self.refresh_midi_routing_and_persist();
                        self.status_message =
                            "Reloaded articulation sidecar (.maac-artic.json).".into();
                    }
                    if had_compile_error {
                        self.status_badge = if bpm_override.is_some() {
                            "SYNC".into()
                        } else {
                            "EXACT".into()
                        };
                        if !sidecar_reloaded {
                            self.status_message = "Reloaded .maac cleanly.".into();
                        }
                    }
                    return;
                }

                if trigger_ab_if_changed {
                    // Preserve the original A/B baseline when a second reload fires
                    // while an A/B review is already open!
                    let baseline = self.ab_review.as_ref().map(|ab| ab.before.clone()).or(prev);
                    if let Some(before) = baseline {
                        if !before.authored_bundle_differs_from(&next) {
                            self.ab_review = None;
                            self.status_message =
                                "Disk .maac matches original A: Before — cleared A/B review."
                                    .into();
                        } else {
                            let (diff, summary) = compute_bundle_diff(&before, &next);
                            let melody_guard = self
                                .session_state
                                .protected_melody
                                .as_ref()
                                .map(|(n, p)| check_melody_guard(&before, &next, n, p))
                                .unwrap_or(MelodyGuardStatus::Intact);
                            self.ab_review = Some(AbReviewActive {
                                before,
                                after: next.clone(),
                                showing_after: true,
                                diff,
                                melody_guard,
                                summary,
                            });
                            self.status_message =
                                "Detected live .maac edit — A/B review ready (zero-stop reload)."
                                    .into();
                        }
                    }
                } else {
                    self.ab_review = None;
                }
                self.install_score(next, false, true);
                self.status_badge = if bpm_override.is_some() {
                    "SYNC".into()
                } else {
                    "EXACT".into()
                };
            }
            Err(err) => {
                self.compile_error = Some(err);
                self.status_badge = "ERROR".into();
                self.status_message =
                    "Reload compile error — keeping previous audio playing.".into();
            }
        }
    }

    fn sync_bpm_to_file(&mut self) {
        let Some(score) = self.active_score.clone() else {
            return;
        };
        if !self.can_write_score_to_disk(&score) {
            self.status_badge = if self.using_embedded_snapshot {
                "SNAPSHOT".into()
            } else {
                "IDLE".into()
            };
            self.status_message =
                "Playing embedded DAW snapshot — open or save a .maac file on disk before syncing BPM."
                    .into();
            return;
        }
        let host_bpm = self.metrics.host_bpm();
        match sync_bpm_to_source(&score.authored_bundle, host_bpm, &score.limits) {
            Ok(updated_src) => {
                self.suppress_watch_until = Some(Instant::now() + Duration::from_millis(600));
                if let Err(e) = std::fs::write(&score.entry_path, &updated_src) {
                    self.compile_error = Some(format!(
                        "Failed to write {}: {e}",
                        score.entry_path.display()
                    ));
                    self.status_badge = "ERROR".into();
                    return;
                }
                self.reload_from_disk(false);
                self.status_message = format!("Wrote {host_bpm:.1} BPM into {}.", score.title);
            }
            Err(err) => {
                self.compile_error = Some(format!("BPM sync failed: {err}"));
                self.status_badge = "ERROR".into();
            }
        }
    }

    fn finish_capture_and_save(&mut self) {
        self.capture_bridge.stop();
        self.metrics.reset_capture_clock();
        let mut raw = Vec::new();
        self.capture_bridge.drain_into(&mut raw);
        self.capture_assembler.feed(&raw);
        let captured = self.capture_assembler.finish();

        if captured.is_empty() {
            self.status_badge = if self.using_embedded_snapshot {
                "SNAPSHOT".into()
            } else if self.active_score.is_some() {
                "EXACT".into()
            } else {
                "IDLE".into()
            };
            self.status_message = "Capture stopped (no MIDI notes received).".into();
            return;
        }

        // If no `.maac` project is loaded yet, create a clean starter in temp dir first!
        if self.active_score.is_none() {
            let dir = std::env::temp_dir().join("maac-arranger");
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join("captured_idea.maac");
            let src = create_starter_project_source("captured_idea", self.metrics.host_bpm());
            let _ = std::fs::write(&path, src);
            self.open_disk_file(path, ProjectOverridePolicy::AlwaysReset);
        }

        let Some(score) = self.active_score.clone() else {
            return;
        };
        if !self.can_write_score_to_disk(&score) {
            self.status_badge = if self.using_embedded_snapshot {
                "SNAPSHOT".into()
            } else {
                "ERROR".into()
            };
            self.status_message =
                "Playing embedded DAW snapshot — open or save a .maac file on disk before saving captured MIDI."
                    .into();
            return;
        }

        let grid = self.session_state.capture_grid_subdiv;
        match insert_captured_melody_into_source(
            &score.authored_bundle,
            &captured,
            grid,
            score.meter_num,
            score.meter_den,
            &PlanLimits::song(),
        ) {
            Ok((updated_src, node_id, pat_id, count)) => {
                self.suppress_watch_until = Some(Instant::now() + Duration::from_millis(600));
                if let Err(e) = std::fs::write(&score.entry_path, &updated_src) {
                    self.compile_error = Some(format!(
                        "Failed to write {}: {e}",
                        score.entry_path.display()
                    ));
                    self.status_badge = "ERROR".into();
                    return;
                }
                self.session_state.protected_melody = Some((node_id.clone(), pat_id.clone()));
                self.reload_from_disk(false);
                self.status_message = format!(
                    "Captured {count} notes into `{node_id}` (`{pat_id}`) — melody locked!"
                );
            }
            Err(err) => {
                self.compile_error = Some(format!("Capture insert failed: {err}"));
                self.status_badge = "ERROR".into();
            }
        }
    }

    fn start_ai_prompt(&mut self, agent: DetectedAgent, instruction: String) {
        if self.ai_running {
            return;
        }
        let Some(score) = self.active_score.clone() else {
            self.status_message = "Open or create a .maac file before running AI.".into();
            return;
        };
        if !self.can_write_score_to_disk(&score) {
            self.status_message =
                "Save or open a disk .maac file so the AI CLI agent can edit it.".into();
            return;
        }

        let guard = if self.session_state.protect_melody_on_ai {
            self.session_state.protected_melody.clone()
        } else {
            None
        };
        let host_bpm = self.metrics.host_bpm();
        let project_root = score.project_root.clone();
        let score_title = score.title.clone();
        let tx = self.ai_tx.clone();
        let cancel = Arc::clone(&self.ai_cancel);
        if let Some(handle) = self.ai_worker.take() {
            let _ = handle.join();
        }
        self.ai_running = true;
        self.status_badge = "AI...".into();
        self.status_message = format!("Running {} on {}...", agent.kind.label(), score_title);

        match std::thread::Builder::new()
            .name("maac-arranger-ai".into())
            .spawn(move || {
                let result = match summarize_analysis_cancellable(Arc::clone(&score), &cancel) {
                    None => Err(format!("{} cancelled before launch", agent.kind.label())),
                    Some(analysis) => {
                        let guard_ref = guard.as_ref().map(|(n, p)| (n.as_str(), p.as_str()));
                        let prompt = build_plugin_agent_prompt(
                            &score,
                            &instruction,
                            guard_ref,
                            host_bpm,
                            analysis.as_deref(),
                        );
                        run_cli_agent_prompt_cancellable(
                            &agent,
                            &project_root,
                            &prompt,
                            DEFAULT_CLI_AGENT_TIMEOUT,
                            Some(cancel.as_ref()),
                        )
                    }
                };
                let _ = tx.send(AiFinishedEvent { result });
            }) {
            Ok(handle) => {
                self.ai_worker = Some(handle);
            }
            Err(e) => {
                self.ai_running = false;
                self.status_badge = "ERROR".into();
                self.status_message = format!("Failed to spawn AI worker thread: {e}");
            }
        }
    }

    fn handle_ai_finished(&mut self, ev: AiFinishedEvent) {
        if let Some(handle) = self.ai_worker.take() {
            let _ = handle.join();
        }
        self.ai_running = false;
        match ev.result {
            Ok((reply, elapsed_ms)) => {
                self.ai_last_reply = Some(reply);
                self.status_message =
                    format!("AI completed in {:.1}s.", elapsed_ms as f64 / 1000.0);
                // Immediately check disk for edits (triggers A/B review + MelodyGuard!).
                self.pending_disk_reload = None;
                self.reload_from_disk(true);
            }
            Err(err) => {
                self.ai_last_reply = Some(format!("Error: {err}"));
                self.status_badge = "ERROR".into();
                self.status_message = format!("AI failed: {err}");
            }
        }
    }

    fn ensure_watcher_for_score(&mut self, score: &CompiledScore) {
        let watched_files = score.watched_local_paths();
        let scope = (score.project_root.clone(), watched_files.clone());
        if self.watcher_scope.as_ref() == Some(&scope) && self.watcher.is_some() {
            return;
        }
        match ProjectWatcher::watch_scoped(&score.project_root, &watched_files) {
            Ok(w) => {
                self.watcher = Some(w);
                self.watcher_scope = Some(scope);
            }
            Err(_) => {
                self.watcher = None;
                self.watcher_scope = None;
            }
        }
    }

    /// Install a compiled score into the audio engine (`BackgroundSession::update`
    /// for zero-stop reload, or fresh `BackgroundSession` + `Playback` on first load
    /// / new project) and publish a fresh `MidiTimeline`.
    fn install_score(&mut self, score: Arc<CompiledScore>, rebuild_session: bool, persist: bool) {
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;

        self.metrics
            .effective_bpm_bits
            .store(score.effective_bpm.to_bits(), Ordering::Relaxed);
        self.metrics
            .total_frames
            .store(score.total_frames, Ordering::Relaxed);

        let muted_nodes = self.session_state.effective_muted_nodes(&score.tracks);
        let format_changed = self.last_playback_rate_hz != Some(score.sample_rate_hz)
            || self.last_playback_channels != Some(score.channels);

        let can_update_in_place = !rebuild_session && self.bg_session.is_some() && !format_changed;
        if can_update_in_place {
            if let Some(pb) = self.live_playback.upgrade() {
                pb.set_muted_nodes(muted_nodes.clone());
            }
            self.last_muted_nodes = muted_nodes;
            if let Some(session) = &self.bg_session {
                session.update(&score.plan);
            }
        } else {
            let mut policy = SessionPolicy::new(48_000 * 4);
            policy.render_threads = Some(2);
            match BackgroundSession::new(&score.plan, &score.limits, policy) {
                Ok(session) => {
                    let cfg = PlaybackConfig {
                        lead_frames: 32_768,
                        chunk_frames: 1_024,
                        preview_preroll_frames: 12_000,
                        approximate_start: true,
                        render_threads: Some(2),
                        ..Default::default()
                    };
                    match session.play(0, cfg) {
                        Ok(playback) => {
                            if !muted_nodes.is_empty() {
                                playback.set_muted_nodes(muted_nodes.clone());
                            }
                            let playback = Arc::new(playback);
                            self.live_playback = Arc::downgrade(&playback);
                            self.playback_mailbox.publish(PlaybackHandle {
                                playback,
                                score_rate_hz: f64::from(score.sample_rate_hz),
                                total_frames: score.total_frames,
                                effective_bpm: score.effective_bpm,
                                generation: gen,
                            });
                            self.bg_session = Some(session);
                            self.last_playback_rate_hz = Some(score.sample_rate_hz);
                            self.last_playback_channels = Some(score.channels);
                            self.last_muted_nodes = muted_nodes;
                        }
                        Err(e) => {
                            self.compile_error = Some(format!("Audio playback init error: {e}"));
                        }
                    }
                }
                Err(e) => {
                    self.compile_error = Some(format!("Audio session init error: {e}"));
                }
            }
        }

        // Publish updated lock-free MIDI timeline (dropping any superseded ref
        // outside the mutex and draining audio-thread retirements).
        let timeline = Arc::new(MidiTimeline::build(&score, &self.session_state, gen));
        self.publish_timeline(timeline);

        if let Ok(mut export_slot) = self.active_score_for_export.lock() {
            *export_slot = Some(Arc::clone(&score));
        }

        if persist {
            self.session_state.source_snapshot = Some(score.authored_source().to_owned());
            self.session_state.source_title = Some(score.title.clone());
            self.persist_session_state();
        }

        self.active_track_previews = Arc::new(build_track_clip_previews(&score));
        self.active_score = Some(score);
        self.ui_dirty = true;
    }

    /// Update the MIDI Out timeline and persisted state without touching audio
    /// preview `Playback` (used for MIDI-only routing/expression/articulation edits).
    fn refresh_midi_routing_and_persist(&mut self) {
        if let Some(score) = &self.active_score {
            self.generation = self.generation.wrapping_add(1);
            let timeline = Arc::new(MidiTimeline::build(
                score,
                &self.session_state,
                self.generation,
            ));
            self.publish_timeline(timeline);
        }
        self.persist_session_state();
        self.ui_dirty = true;
    }

    /// Update the MIDI Out timeline, live audio preview mute mask in-place
    /// (5 ms smooth fade without rebuilding `Playback`), and persisted state.
    fn refresh_mute_solo_and_persist(&mut self) {
        if let Some(score) = &self.active_score {
            self.generation = self.generation.wrapping_add(1);
            let timeline = Arc::new(MidiTimeline::build(
                score,
                &self.session_state,
                self.generation,
            ));
            self.publish_timeline(timeline);
            let muted = self.session_state.effective_muted_nodes(&score.tracks);
            if let Some(playback) = self.live_playback.upgrade() {
                playback.set_muted_nodes(muted.clone());
            }
            self.last_muted_nodes = muted;
        }
        self.persist_session_state();
        self.ui_dirty = true;
    }

    fn publish_timeline(&self, timeline: Arc<MidiTimeline>) {
        let gen = timeline.generation;
        let old = self
            .midi_timeline
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(timeline));
        self.metrics.midi_timeline_gen.store(gen, Ordering::Release);
        drop(old);
        self.drain_retired_timelines();
    }

    fn drain_retired_timelines(&self) {
        while let Some(old) = self.retired_timelines.pop() {
            drop(old);
        }
    }

    fn persist_session_state(&self) {
        self.persist_slot
            .write_from_coordinator(self.session_state.to_json());
    }

    fn publish_ui_snapshot(&mut self) {
        self.snapshot_ver = self.snapshot_ver.wrapping_add(1);
        let session_for_ui = PluginSessionState {
            version: self.session_state.version,
            entry_path: self.session_state.entry_path.clone(),
            // Drop full `.maac` source text from UI snapshots — the editor never reads it.
            source_snapshot: None,
            source_title: self.session_state.source_title.clone(),
            track_channels: self.session_state.track_channels.clone(),
            muted_tracks: self.session_state.muted_tracks.clone(),
            solo_tracks: self.session_state.solo_tracks.clone(),
            protected_melody: self.session_state.protected_melody.clone(),
            capture_grid_subdiv: self.session_state.capture_grid_subdiv,
            selected_agent_bin: self.session_state.selected_agent_bin.clone(),
            protect_melody_on_ai: self.session_state.protect_melody_on_ai,
            emit_midi_expression: self.session_state.emit_midi_expression,
            track_articulations: self.session_state.track_articulations.clone(),
            custom_articulation_maps: self.session_state.custom_articulation_maps.clone(),
        };
        let capture_armed = self.capture_bridge.is_armed();
        let capture_note_count = if capture_armed {
            self.capture_bridge.live_note_on_count()
        } else {
            self.capture_assembler.note_count()
        };
        let (peak_l, peak_r) = self.metrics.peaks();
        let (
            entry_path,
            title,
            authored_bpm,
            effective_bpm,
            meter_num,
            meter_den,
            total_bars,
            score_start_q,
            score_end_q,
            tracks,
            track_previews,
        ) = if let Some(score) = &self.active_score {
            (
                Some(score.entry_path.clone()),
                score.title.clone(),
                score.authored_bpm,
                score.effective_bpm,
                score.meter_num,
                score.meter_den,
                score.total_bars(),
                score.score_start_q,
                score.score_end_q,
                score.tracks.clone(),
                Arc::clone(&self.active_track_previews),
            )
        } else {
            (
                self.session_state.entry_path.clone(),
                "No Score Loaded".into(),
                120.0,
                120.0,
                4,
                4,
                4,
                0.0,
                16.0,
                Vec::new(),
                Arc::new(Vec::new()),
            )
        };

        let next = Arc::new(UiSnapshot {
            entry_path,
            title,
            using_embedded_snapshot: self.using_embedded_snapshot,
            watcher_active: self.watcher.is_some(),
            authored_bpm,
            effective_bpm,
            host_bpm: self.metrics.host_bpm(),
            host_playing: self.metrics.host_playing.load(Ordering::Relaxed),
            host_beat_q: f64::from_bits(self.metrics.host_beat_bits.load(Ordering::Relaxed)),
            meter_num,
            meter_den,
            total_bars,
            score_start_q,
            score_end_q,
            tracks,
            track_previews,
            session: session_for_ui,
            status_badge: self.status_badge.clone(),
            status_message: self.status_message.clone(),
            compile_error: self.compile_error.clone(),
            capture_armed,
            capture_note_count,
            ab_review: self.ab_review.as_ref().map(|ab| AbReviewUi {
                showing_after: ab.showing_after,
                diff: ab.diff.clone(),
                melody_guard: ab.melody_guard.clone(),
                summary: ab.summary.clone(),
            }),
            detected_agents: self.detected_agents.clone(),
            ai_running: self.ai_running,
            ai_last_reply: self.ai_last_reply.clone(),
            peak_l,
            peak_r,
            generation: self.generation,
            snapshot_ver: self.snapshot_ver,
        });
        if let Ok(mut slot) = self.ui_snapshot.lock() {
            *slot = next;
        }
    }
}

fn build_track_clip_previews(score: &CompiledScore) -> Vec<TrackClipPreview> {
    let start_q = score.score_start_q;
    let span_q = (score.score_end_q - start_q).max(1.0);
    let n_tracks = score.tracks.len();
    let mut min_pitch = vec![127u8; n_tracks];
    let mut max_pitch = vec![0u8; n_tracks];
    for ev in &score.events {
        if ev.track_idx < n_tracks {
            min_pitch[ev.track_idx] = min_pitch[ev.track_idx].min(ev.midi_note);
            max_pitch[ev.track_idx] = max_pitch[ev.track_idx].max(ev.midi_note);
        }
    }

    let mut previews = vec![TrackClipPreview::default(); n_tracks];
    for ev in &score.events {
        let tidx = ev.track_idx;
        if tidx >= n_tracks {
            continue;
        }
        let s = ((ev.start_q - start_q) / span_q).clamp(0.0, 0.996) as f32;
        let min_e = (f64::from(s) + 0.004).min(1.0);
        let e = ((ev.end_q - start_q) / span_q).clamp(min_e, 1.0) as f32;
        let lo = f32::from(min_pitch[tidx]);
        let hi = f32::from(max_pitch[tidx]);
        let pitch_norm = if hi > lo {
            ((f32::from(ev.midi_note) - lo) / (hi - lo)).clamp(0.0, 1.0)
        } else {
            0.5
        };
        previews[tidx].notes.push(MiniClipNote {
            start_frac: s,
            end_frac: e,
            pitch_norm,
            velocity: ev.velocity.clamp(0.15, 1.0),
        });
    }
    previews
}

fn file_stamp(path: &Path) -> Option<(Option<SystemTime>, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn collect_file_stamps(paths: &[PathBuf]) -> BTreeMap<PathBuf, Option<(Option<SystemTime>, u64)>> {
    paths.iter().map(|p| (p.clone(), file_stamp(p))).collect()
}

fn compute_bundle_diff(before: &CompiledScore, after: &CompiledScore) -> (DiffSummary, String) {
    let mut non_entry_changed = false;
    let mut keys: Vec<&String> = before
        .authored_bundle
        .sources
        .keys()
        .chain(after.authored_bundle.sources.keys())
        .collect();
    keys.sort();
    keys.dedup();
    for k in &keys {
        if *k == &before.authored_bundle.entry && *k == &after.authored_bundle.entry {
            continue;
        }
        if before.authored_bundle.sources.get(*k) != after.authored_bundle.sources.get(*k) {
            non_entry_changed = true;
            break;
        }
    }

    if !non_entry_changed {
        if before.authored_source() != after.authored_source() {
            let diff = compute_line_diff(before.authored_source(), after.authored_source(), 2);
            let summary = format!("+{} / -{} lines", diff.added, diff.removed);
            return (diff, summary);
        }
        let diff = compute_line_diff("", "", 0);
        return (diff, "assets updated".into());
    }

    let mut before_joined = String::new();
    let mut after_joined = String::new();
    for k in keys {
        let b_src = before
            .authored_bundle
            .sources
            .get(k)
            .map(String::as_str)
            .unwrap_or("");
        let a_src = after
            .authored_bundle
            .sources
            .get(k)
            .map(String::as_str)
            .unwrap_or("");
        if b_src == a_src {
            continue;
        }
        before_joined.push_str(&format!("// --- {k} ---\n{b_src}\n"));
        after_joined.push_str(&format!("// --- {k} ---\n{a_src}\n"));
    }
    let diff = compute_line_diff(&before_joined, &after_joined, 2);
    let summary = format!("+{} / -{} lines", diff.added, diff.removed);
    (diff, summary)
}

/// Run `summarize_analysis_for_prompt` on a short-lived helper thread while
/// polling `cancel` so plugin unload (`Drop`) never blocks waiting for a full
/// song analysis render. Returns `None` if cancelled before completion.
fn summarize_analysis_cancellable(
    score: Arc<CompiledScore>,
    cancel: &AtomicBool,
) -> Option<Option<String>> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let (tx, rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("maac-arranger-ai-analyze".into())
        .spawn(move || {
            let _ = tx.send(summarize_analysis_for_prompt(&score));
        })
        .is_err()
    {
        return Some(None);
    }
    loop {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(summary) => return Some(summary),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Some(None),
        }
    }
}

fn sanitize_filename(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "track".into()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_engine::AudioPreviewEngine;
    use crate::midi_out::MidiOutScheduler;
    use maac_workbench::midi::parse_smf;

    /// Serialize heavy `PluginCoordinator` integration tests so they don't spawn
    /// dozens of simultaneous DSP render threads and starve audio-buffer timeouts
    /// in sibling tests.
    static COORD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_coord_test() -> std::sync::MutexGuard<'static, ()> {
        COORD_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wait_until<F: Fn() -> bool>(timeout: Duration, cond: F) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        cond()
    }

    #[test]
    fn build_track_clip_previews_handles_notes_at_score_end_without_panicking() {
        let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("examples/homeward/homeward.maac");
        let score = load_and_compile_score(&entry, Some(96.0)).expect("compile homeward");
        let previews = build_track_clip_previews(&score);
        assert_eq!(previews.len(), score.tracks.len());
        assert!(previews.iter().any(|p| !p.notes.is_empty()));
        for p in &previews {
            for n in &p.notes {
                assert!((0.0..=1.0).contains(&n.start_frac));
                assert!((0.0..=1.0).contains(&n.end_frac));
                assert!(n.end_frac >= n.start_frac);
            }
        }
    }

    #[test]
    fn drag_out_unique_temp_paths_off_channel_exclusion_and_self_import_guard() {
        let _guard = lock_coord_test();
        let tmp = std::env::temp_dir().join("maac_arranger_drag_guard_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("drag_demo.maac");
        std::fs::write(&entry, create_starter_project_source("drag_demo", 120.0)).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.send(CoordinatorCmd::OpenFile(entry.clone()));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1 && coord.snapshot().tracks.len() == 2
        }));

        // 1. Consecutive drags must produce distinct unique temp file paths.
        let p1 = coord.export_midi_to_temp(None).expect("export drag 1");
        let p2 = coord.export_midi_to_temp(None).expect("export drag 2");
        assert_ne!(p1, p2, "consecutive drag-out files must not collide");
        assert!(p1.is_file() && p2.is_file());
        assert!(crate::drag_out::is_own_drag_out_path(&p1));
        assert!(crate::drag_out::is_own_drag_out_path(&p2));

        // 2. Dropping our own drag-out temp .mid back into ImportMidiFile must be ignored!
        let before_entry = coord.snapshot().entry_path.clone();
        let before_gen = coord.snapshot().generation;
        coord.send(CoordinatorCmd::ImportMidiFile(p1.clone()));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(coord.snapshot().entry_path, before_entry);
        assert_eq!(coord.snapshot().generation, before_gen);
        assert!(
            !p1.with_extension("maac").exists(),
            "self-import guard must not write .maac into drag temp dir"
        );

        // 3. Setting `drums` MIDI channel to OFF (`None`) must exclude it from drag-out export.
        coord.send(CoordinatorCmd::SetTrackChannel("drums".into(), None));
        assert!(wait_until(Duration::from_secs(10), || {
            coord.snapshot().generation > before_gen
        }));
        let filtered_mid = coord
            .export_midi_to_temp(None)
            .expect("export without drums");
        let bytes = std::fs::read(&filtered_mid).unwrap();
        let parsed = parse_smf(&bytes).expect("parse filtered smf");
        assert_eq!(
            parsed.tracks.len(),
            1,
            "OFF-channel drums track must be excluded from drag-out MIDI"
        );
        assert!(coord.export_midi_to_temp(Some("drums")).is_err());

        drop(coord);
        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
        let _ = std::fs::remove_file(&filtered_mid);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn restore_state_clears_stale_project_and_snapshot_write_guard_blocks_cwd_writes() {
        let _guard = lock_coord_test();
        let tmp = std::env::temp_dir().join("maac_arranger_restore_clear_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("loaded_song.maac");
        let src = create_starter_project_source("loaded_song", 120.0);
        std::fs::write(&entry, &src).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        let mut audio = AudioPreviewEngine::new(Arc::clone(&coord.playback_mailbox));
        audio.set_host_sample_rate(48_000.0);
        let mut midi_sched = MidiOutScheduler::new();

        coord.send(CoordinatorCmd::OpenFile(entry.clone()));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1 && coord.snapshot().watcher_active
        }));

        // Prime audio & MIDI with loaded project.
        let tl1 = coord.try_clone_timeline().expect("initial timeline");
        assert!(!tl1.events.is_empty());
        midi_sched.set_timeline(Some(tl1));

        // 1. Restore an empty state (neither entry_path nor source_snapshot) -> must clear all!
        let g_before_clear = coord.snapshot().generation;
        coord.send(CoordinatorCmd::RestoreState(Box::default()));
        assert!(wait_until(Duration::from_secs(10), || {
            let s = coord.snapshot();
            s.generation > g_before_clear && s.tracks.is_empty()
        }));
        let cleared = coord.snapshot();
        assert!(cleared.entry_path.is_none());
        assert!(!cleared.watcher_active);
        assert!(cleared.ab_review.is_none());
        assert!(cleared.compile_error.is_none());
        assert_eq!(cleared.status_badge, "IDLE");
        assert!(coord.export_midi_to_temp(None).is_err());

        // MIDI timeline published on clear has zero events so scheduler stops emitting.
        let tl_cleared = coord.try_clone_timeline().expect("cleared timeline");
        assert!(tl_cleared.events.is_empty());
        midi_sched.set_timeline(Some(tl_cleared));
        let mut emitted = Vec::new();
        midi_sched.process_block(true, 0.0, 2.0, 512, |ev| emitted.push(ev));
        assert!(emitted.is_empty());

        // Audio preview must fade to pure silence after clear.
        let mut out_l = vec![0.0f32; 512];
        let mut out_r = vec![0.0f32; 512];
        let (pl, pr) = audio.process_stereo(true, true, 1.0, 0.0, &mut out_l, &mut out_r);
        assert_eq!((pl, pr), (0.0, 0.0));

        // 2. Restore embedded snapshot with a relative fallback name (no disk file!).
        let unique_snap_title = format!("maac_snap_no_cwd_write_{}", std::process::id());
        let cwd_candidate = std::env::current_dir()
            .unwrap()
            .join(format!("{unique_snap_title}.maac"));
        let _ = std::fs::remove_file(&cwd_candidate);

        let snap_state = PluginSessionState {
            entry_path: None,
            source_snapshot: Some(src),
            source_title: Some(unique_snap_title),
            ..Default::default()
        };
        let g_before_snap = coord.snapshot().generation;
        coord.send(CoordinatorCmd::RestoreState(Box::new(snap_state)));
        assert!(wait_until(Duration::from_secs(5), || {
            let s = coord.snapshot();
            s.generation > g_before_snap && s.using_embedded_snapshot
        }));
        let snap_gen = coord.snapshot().generation;
        assert!(!coord.snapshot().watcher_active);
        assert!(coord.snapshot().ab_review.is_none());
        assert!(coord.snapshot().compile_error.is_none());
        // Wait past tempo-sync tick to verify no redundant recompile fires.
        std::thread::sleep(Duration::from_millis(350));
        assert_eq!(coord.snapshot().generation, snap_gen);

        // 3. Snapshot write guard must block SyncBpmToFile and StopCaptureAndSave without touching CWD.
        coord.metrics.set_host_bpm(136.0);
        coord.send(CoordinatorCmd::SyncBpmToFile);
        assert!(wait_until(Duration::from_secs(10), || {
            coord
                .snapshot()
                .status_message
                .contains("embedded DAW snapshot")
        }));
        assert!(
            !cwd_candidate.exists(),
            "SyncBpmToFile must never write snapshot into CWD"
        );

        coord.send(CoordinatorCmd::StartCapture);
        assert!(wait_until(Duration::from_secs(10), || {
            coord.capture_bridge.is_armed()
        }));
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 0.0,
            note: 60,
            velocity: 0.8,
            is_note_on: true,
        });
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 1.0,
            note: 60,
            velocity: 0.0,
            is_note_on: false,
        });
        coord.send(CoordinatorCmd::StopCaptureAndSave);
        assert!(wait_until(Duration::from_secs(10), || {
            !coord.capture_bridge.is_armed()
                && coord
                    .snapshot()
                    .status_message
                    .contains("embedded DAW snapshot")
        }));
        assert!(
            !cwd_candidate.exists(),
            "StopCaptureAndSave must never write snapshot into CWD"
        );

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn open_file_clears_previous_project_track_overrides() {
        let _guard = lock_coord_test();
        let tmp = std::env::temp_dir().join("maac_arranger_open_reset_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let proj_a = tmp.join("proj_a.maac");
        let proj_b = tmp.join("proj_b.maac");
        std::fs::write(&proj_a, create_starter_project_source("proj_a", 120.0)).unwrap();
        std::fs::write(&proj_b, create_starter_project_source("proj_b", 112.0)).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.send(CoordinatorCmd::OpenFile(proj_a));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1
        }));

        // Apply per-project mute, solo, channel, articulation, and melody lock on Project A.
        coord.send(CoordinatorCmd::ToggleMute("piano".into()));
        coord.send(CoordinatorCmd::ToggleSolo("drums".into()));
        coord.send(CoordinatorCmd::SetTrackChannel("piano".into(), Some(7)));
        coord.send(CoordinatorCmd::SetTrackArticulation(
            "piano".into(),
            Some(TrackArticulationBinding {
                map_id: "bbcso_strings".into(),
                fixed_articulation: Some("long".into()),
            }),
        ));
        // Also create a melody lock via capture.
        coord.send(CoordinatorCmd::StartCapture);
        assert!(wait_until(Duration::from_secs(10), || {
            coord.capture_bridge.is_armed()
        }));
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 0.0,
            note: 60,
            velocity: 0.8,
            is_note_on: true,
        });
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 1.0,
            note: 60,
            velocity: 0.0,
            is_note_on: false,
        });
        coord.send(CoordinatorCmd::StopCaptureAndSave);
        assert!(wait_until(Duration::from_secs(5), || {
            let s = coord.snapshot();
            s.session.muted_tracks.contains("piano")
                && s.session.solo_tracks.contains("drums")
                && s.session.track_channels.get("piano") == Some(&Some(7))
                && s.session.track_articulations.contains_key("piano")
                && s.session.protected_melody.is_some()
        }));

        // Now open Project B -> all previous per-project overrides must be cleared!
        let g_before_b = coord.snapshot().generation;
        coord.send(CoordinatorCmd::OpenFile(proj_b));
        assert!(wait_until(Duration::from_secs(5), || {
            let s = coord.snapshot();
            s.generation > g_before_b && s.title == "proj_b"
        }));
        let s = coord.snapshot();
        assert!(s.session.muted_tracks.is_empty());
        assert!(s.session.solo_tracks.is_empty());
        assert!(s.session.track_channels.is_empty());
        assert!(s.session.track_articulations.is_empty());
        assert!(s.session.protected_melody.is_none());

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ab_review_preserves_original_before_across_two_consecutive_reloads() {
        let _guard = lock_coord_test();
        let tmp = std::env::temp_dir().join("maac_arranger_ab_two_reloads_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("ab_two.maac");
        let v0 = create_starter_project_source("ab_two", 120.0);
        std::fs::write(&entry, &v0).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.send(CoordinatorCmd::OpenFile(entry.clone()));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1
        }));

        // Wait past initial self-save suppression window.
        std::thread::sleep(Duration::from_millis(700));

        // Edit 1: C4 -> D4
        let v1 = v0.replacen("pitch = C4;", "pitch = D4;", 1);
        std::fs::write(&entry, &v1).unwrap();
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().ab_review.is_some()
        }));
        let g1 = coord.snapshot().generation;

        // Edit 2: also change G4 -> A4 while A/B review is already open!
        let v2 = v1.replacen("pitch = G4;", "pitch = A4;", 1);
        std::fs::write(&entry, &v2).unwrap();
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation > g1
        }));

        // Diff must still compare against original V0 (2 modified lines, not 1)!
        let ab = coord.snapshot().ab_review.expect("ab review still active");
        assert_eq!(ab.diff.added, 2);
        assert_eq!(ab.diff.removed, 2);

        // RejectAb must revert disk ALL THE WAY back to original V0 (not intermediate V1)!
        coord.send(CoordinatorCmd::RejectAb);
        assert!(wait_until(Duration::from_secs(10), || {
            coord.snapshot().ab_review.is_none()
        }));
        let restored = std::fs::read_to_string(&entry).unwrap();
        assert_eq!(restored, v0);

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn stopped_transport_capture_clock_advances_beats_without_collapsing_notes() {
        let metrics = SharedAudioMetrics::default();
        let sr = 48_000.0;
        let bpm = 120.0; // 2 beats/sec -> 24_000 samples per beat
        let block_samples = 4_800usize; // 0.2 beats per block
        let beats_per_sample = bpm / (60.0 * sr);
        let block_beats = (block_samples as f64) * beats_per_sample;
        let frozen_transport_q = 4.0;

        let mut asm = CaptureAssembler::default();
        let mut raw = Vec::new();

        // Simulate 10 blocks (~2.0 beats) while DAW transport is STOPPED (`!playing`).
        for blk in 0..10 {
            let start_q =
                metrics.next_capture_block_start_q(true, false, frozen_transport_q, block_beats);
            if blk == 0 {
                raw.push(RawCapturedMidiEvent {
                    beat_q: start_q,
                    note: 60,
                    velocity: 0.85,
                    is_note_on: true,
                });
            }
            if blk == 5 {
                // 1.0 beat later: release C4, press E4
                raw.push(RawCapturedMidiEvent {
                    beat_q: start_q,
                    note: 60,
                    velocity: 0.0,
                    is_note_on: false,
                });
                raw.push(RawCapturedMidiEvent {
                    beat_q: start_q,
                    note: 64,
                    velocity: 0.80,
                    is_note_on: true,
                });
            }
            if blk == 9 {
                // 0.8 beats later: release E4
                raw.push(RawCapturedMidiEvent {
                    beat_q: start_q,
                    note: 64,
                    velocity: 0.0,
                    is_note_on: false,
                });
            }
        }

        // Disarming resets the local clock so the next capture starts cleanly from transport_q.
        let _ = metrics.next_capture_block_start_q(false, false, frozen_transport_q, block_beats);
        let next_take_start = metrics.next_capture_block_start_q(true, false, 8.0, block_beats);
        assert!((next_take_start - 8.0).abs() < 1e-9);

        asm.feed(&raw);
        let notes = asm.finish();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0].midi, 60);
        assert!((notes[0].start_q - 4.0).abs() < 1e-6);
        assert!((notes[0].dur_q - 1.0).abs() < 1e-6);
        assert_eq!(notes[1].midi, 64);
        assert!((notes[1].start_q - 5.0).abs() < 1e-6);
        assert!((notes[1].dur_q - 0.8).abs() < 1e-6);
    }

    #[test]
    fn sidecar_articulation_edit_triggers_reload_and_updates_bindings() {
        let _guard = lock_coord_test();
        let tmp = std::env::temp_dir().join("maac_arranger_sidecar_reload_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("sidecar_song.maac");
        let sidecar = tmp.join("sidecar_song.maac-artic.json");
        std::fs::write(&entry, create_starter_project_source("sidecar_song", 120.0)).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.send(CoordinatorCmd::OpenFile(entry));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1
        }));
        assert!(coord.snapshot().session.track_articulations.is_empty());

        std::thread::sleep(Duration::from_millis(700));
        std::fs::write(
            &sidecar,
            r#"{"maps":[],"tracks":{"piano":{"map":"bbcso_strings","articulation":"spiccato"}}}"#,
        )
        .unwrap();

        assert!(
            wait_until(Duration::from_secs(5), || {
                coord
                    .snapshot()
                    .session
                    .track_articulations
                    .get("piano")
                    .is_some_and(|b| {
                        b.map_id == "bbcso_strings"
                            && b.fixed_articulation.as_deref() == Some("spiccato")
                    })
            }),
            "creating/editing .maac-artic.json sidecar must trigger reload and apply bindings"
        );

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn inplace_reload_syncs_muted_nodes_when_new_track_added_under_solo() {
        let _guard = lock_coord_test();
        let tmp = std::env::temp_dir().join("maac_arranger_inplace_mute_sync_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("solo_sync.maac");

        // `piano` is silent during beats 0..2q and plays at 2q..8q.
        let base_src = r#"maac 1;

project solo_sync {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
}

tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import studio { builtin = "std/studio/1.2.0"; }

node piano { instrument = &studio.piano; config = { voices = 8; }; }
node drums { instrument = &studio.drums; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }

connect piano_mix { from = &piano:out; to = &mix:in; }
connect drums_mix { from = &drums:out; to = &mix:in; }

pattern keys_late { length = 16q;
  note n1 { at = 2q; dur = 6q; pitch = C4; velocity = 80/100; }
}

pattern beat { length = 4q;
  hit kick1 { at = 0q; key = "kick"; velocity = 90/100; }
}

track keys { target = &piano:events; }
track kit { target = &drums:events; }

place main_keys { pattern = &keys_late; track = &keys; at = 0q; count = 1; }
place main_kit  { pattern = &beat;      track = &kit;  at = 0q; count = 4; }
"#;
        std::fs::write(&entry, base_src).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        let mut audio = AudioPreviewEngine::new(Arc::clone(&coord.playback_mailbox));
        audio.set_host_sample_rate(48_000.0);

        coord.send(CoordinatorCmd::OpenFile(entry.clone()));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1
        }));

        // Solo `piano` so `drums` is muted.
        let g_solo = coord.snapshot().generation;
        coord.send(CoordinatorCmd::ToggleSolo("piano".into()));
        assert!(wait_until(Duration::from_secs(10), || {
            coord.snapshot().generation > g_solo
        }));
        // Consume the solo PlaybackHandle into AudioPreviewEngine.
        let mut out_l = vec![0.0f32; 512];
        let mut out_r = vec![0.0f32; 512];
        audio.process_stereo(true, true, 1.0, 0.0, &mut out_l, &mut out_r);

        // Wait past suppression, then add a loud `bass` track starting at 0q.
        std::thread::sleep(Duration::from_millis(700));
        let edited_src = format!(
            "{base_src}\n\
             node bass {{ instrument = &studio.piano; config = {{ voices = 8; }}; }}\n\
             connect bass_mix {{ from = &bass:out; to = &mix:in; }}\n\
             pattern bass_part {{ length = 4q;\n\
               note b1 {{ at = 0q; dur = 2q; pitch = C3; velocity = 95/100; }}\n\
             }}\n\
             track bass_trk {{ target = &bass:events; }}\n\
             place main_bass {{ pattern = &bass_part; track = &bass_trk; at = 0q; count = 4; }}\n"
        );
        std::fs::write(&entry, edited_src).unwrap();
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().tracks.len() == 3
        }));

        // Confirm MIDI timeline contains only soloed `piano` (at 2q), not `drums` or `bass` (at 0q).
        let tl = coord.try_clone_timeline().expect("timeline after reload");
        assert!(
            !tl.events.is_empty() && tl.events.iter().all(|e| e.start_q >= 1.9),
            "only soloed piano (at 2q) should appear in MIDI timeline: {:?}",
            tl.events
        );

        // Advance sequentially from 0q across [0q..3.5q]:
        // - During [0q..1.9q], newly added `bass` plays loudly at 0q while `piano` is silent,
        //   so audio MUST stay silent (proving `bass` is muted under solo).
        // - Once playhead reaches 2.0q (where soloed `piano` plays), audio MUST become audible
        //   (proving the newly published Playback actually rendered real audio!).
        let beats_per_block = (120.0 / (60.0 * 48_000.0)) * 512.0;
        let mut bass_peak = 0.0f32;
        let mut piano_peak = 0.0f32;
        // Let the freshly published Playback producer buffer from frame 0 first.
        audio.poll_swap();
        std::thread::sleep(Duration::from_millis(300));
        for blk in 0..160 {
            let beat = blk as f64 * beats_per_block;
            let (pl, pr) = audio.process_stereo(true, true, 1.0, beat, &mut out_l, &mut out_r);
            let peak = pl.max(pr);
            if beat + beats_per_block < 1.95 {
                bass_peak = bass_peak.max(peak);
            } else if beat >= 2.0 {
                piano_peak = piano_peak.max(peak);
                if piano_peak > 1e-4 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            piano_peak > 1e-4,
            "soloed piano at 2q must be audible after reload, got peak={piano_peak}"
        );
        assert!(
            bass_peak < 1e-4,
            "newly added bass track at 0q must stay muted when piano is soloed, got peak={bass_peak}"
        );

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn multi_file_bundle_diff_and_stat_polling_detect_imported_module_edits() {
        let tmp = std::env::temp_dir().join("maac_arranger_multifile_diff_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("parts")).unwrap();
        let entry = tmp.join("main.maac");
        let imported = tmp.join("parts").join("harmony.maac");
        let src = create_starter_project_source("multi_diff", 120.0);
        std::fs::write(&entry, &src).unwrap();
        std::fs::write(&imported, "maac 1;\n// module v1\n").unwrap();

        let mut b1 = SourceBundle::new("main.maac", src.clone());
        b1.sources.insert(
            "parts/harmony.maac".into(),
            "maac 1;\n// module v1\n".into(),
        );
        let mut b2 = SourceBundle::new("main.maac", src);
        b2.sources.insert(
            "parts/harmony.maac".into(),
            "maac 1;\n// module v2\n".into(),
        );

        let s1 = compile_score_from_bundle(entry.clone(), tmp.clone(), b1, None).unwrap();
        let s2 = compile_score_from_bundle(entry.clone(), tmp.clone(), b2, None).unwrap();

        assert_eq!(s1.authored_source(), s2.authored_source());
        assert!(s1.authored_bundle_differs_from(&s2));
        let (diff, summary) = compute_bundle_diff(&s1, &s2);
        assert_eq!(diff.added, 1);
        assert_eq!(diff.removed, 1);
        assert_eq!(summary, "+1 / -1 lines");

        // Stat polling across `watched_local_paths()` detects edits to `parts/harmony.maac`
        // even though `main.maac` itself was untouched.
        let watched = s1.watched_local_paths();
        let stamps_before = collect_file_stamps(&watched);
        std::fs::write(&imported, "maac 1;\n// module v2 with extra length\n").unwrap();
        let stamps_after = collect_file_stamps(&watched);
        assert_ne!(stamps_before, stamps_after);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn midi_routing_edits_do_not_rebuild_playback_and_mute_solo_updates_in_place() {
        let _guard = lock_coord_test();
        // Default UiSnapshot must not scan $PATH synchronously on the DAW main thread.
        assert!(UiSnapshot::default().detected_agents.is_empty());

        let tmp = std::env::temp_dir().join("maac_arranger_routing_perf_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("routing_demo.maac");
        let src = create_starter_project_source("routing_demo", 120.0);
        std::fs::write(&entry, &src).unwrap();

        let (_cmd_tx, cmd_rx) = mpsc::channel();
        let metrics = Arc::new(SharedAudioMetrics::default());
        let playback_mailbox = Arc::new(PlaybackMailbox::new());
        let midi_timeline = Arc::new(Mutex::new(None));
        let retired_timelines = Arc::new(BoundedQueue::new(64));
        let capture_bridge = Arc::new(MidiCaptureBridge::new());
        let ui_snapshot = Arc::new(Mutex::new(Arc::new(UiSnapshot::default())));
        let active_score_for_export = Arc::new(Mutex::new(None));
        let persist_slot = Arc::new(PersistedSessionSlot::new());
        let ai_cancel = Arc::new(AtomicBool::new(false));

        let mut worker = WorkerState::new(
            cmd_rx,
            Arc::clone(&metrics),
            Arc::clone(&playback_mailbox),
            Arc::clone(&midi_timeline),
            Arc::clone(&retired_timelines),
            Arc::clone(&capture_bridge),
            Arc::clone(&ui_snapshot),
            Arc::clone(&active_score_for_export),
            Arc::clone(&persist_slot),
            Arc::clone(&ai_cancel),
        );

        worker.handle_cmd(CoordinatorCmd::OpenFile(entry.clone()));
        worker.publish_ui_snapshot();

        // Published UiSnapshot drops the full `.maac` source text while DAW persistence keeps it.
        let snap = Arc::clone(&ui_snapshot.lock().unwrap());
        assert!(snap.session.source_snapshot.is_none());
        let persisted = PluginSessionState::from_json(&persist_slot.read_json());
        assert!(persisted.source_snapshot.is_some());

        let pb_initial = worker
            .live_playback
            .upgrade()
            .expect("live playback initialized on OpenFile");

        let mut engine = AudioPreviewEngine::new(Arc::clone(&playback_mailbox));
        engine.set_host_sample_rate(48_000.0);

        // Wait deterministically for the background Playback producer to buffer initial frames.
        let wait_start = Instant::now();
        while pb_initial.status().buffered_frames < 4_096
            && wait_start.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(10));
        }

        // 1. MIDI-only routing edits must update MidiTimeline and generation WITHOUT rebuilding Playback.
        let gen_before = worker.generation;
        worker.handle_cmd(CoordinatorCmd::SetTrackChannel("piano".into(), Some(4)));
        worker.handle_cmd(CoordinatorCmd::SetTrackArticulation(
            "piano".into(),
            Some(TrackArticulationBinding::auto("bbcso_strings")),
        ));
        worker.handle_cmd(CoordinatorCmd::SetEmitMidiExpression(false));
        worker.handle_cmd(CoordinatorCmd::ClearCustomArticulationMaps);

        assert!(worker.generation >= gen_before + 4);
        let pb_after_midi = worker
            .live_playback
            .upgrade()
            .expect("playback still alive after MIDI routing edits");
        assert!(
            Arc::ptr_eq(&pb_initial, &pb_after_midi),
            "MIDI-only routing edits must never recreate Playback"
        );

        // 2. ToggleMute updates muted_nodes in place without recreating Playback.
        let mut out_l = vec![0.0f32; 512];
        let mut out_r = vec![0.0f32; 512];
        let beats_per_block = (120.0 / (60.0 * 48_000.0)) * 512.0;
        let mut blk = 0usize;
        let mut audible_peak = 0.0f32;
        while blk < 40 && audible_peak <= 1e-4 {
            let (pl, pr) = engine.process_stereo(
                true,
                true,
                1.0,
                blk as f64 * beats_per_block,
                &mut out_l,
                &mut out_r,
            );
            audible_peak = audible_peak.max(pl).max(pr);
            blk += 1;
            if audible_peak <= 1e-4 {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(audible_peak > 1e-4, "expected audible preview before mute");

        worker.handle_cmd(CoordinatorCmd::ToggleMute("piano".into()));
        worker.handle_cmd(CoordinatorCmd::ToggleMute("drums".into()));
        let pb_after_mute = worker
            .live_playback
            .upgrade()
            .expect("playback still alive after ToggleMute");
        assert!(
            Arc::ptr_eq(&pb_initial, &pb_after_mute),
            "ToggleMute must update muted_nodes in place without recreating Playback"
        );

        // Drain pre-buffered chunks (lead_frames = 32_768 = 64 blocks) until the muted chunks arrive.
        let mut silent_blocks = 0usize;
        let mute_deadline = Instant::now() + Duration::from_secs(5);
        while blk < 300 && silent_blocks < 4 && Instant::now() < mute_deadline {
            while pb_initial.status().buffered_frames < 512 && Instant::now() < mute_deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let (pl, pr) = engine.process_stereo(
                true,
                true,
                1.0,
                blk as f64 * beats_per_block,
                &mut out_l,
                &mut out_r,
            );
            if pl.max(pr) < 1e-4 {
                silent_blocks += 1;
            } else {
                silent_blocks = 0;
            }
            blk += 1;
        }
        assert!(
            silent_blocks >= 4,
            "expected muted Playback to fade to silence in place (blk={blk})"
        );

        // 3. ToggleSolo overrides mute in place without recreating Playback.
        worker.handle_cmd(CoordinatorCmd::ToggleSolo("piano".into()));
        let pb_after_solo = worker
            .live_playback
            .upgrade()
            .expect("playback still alive after ToggleSolo");
        assert!(
            Arc::ptr_eq(&pb_initial, &pb_after_solo),
            "ToggleSolo must update muted_nodes in place without recreating Playback"
        );

        let mut solo_peak = 0.0f32;
        let solo_deadline = Instant::now() + Duration::from_secs(5);
        while blk < 600 && solo_peak <= 1e-4 && Instant::now() < solo_deadline {
            while pb_initial.status().buffered_frames < 512 && Instant::now() < solo_deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let (pl, pr) = engine.process_stereo(
                true,
                true,
                1.0,
                blk as f64 * beats_per_block,
                &mut out_l,
                &mut out_r,
            );
            solo_peak = solo_peak.max(pl).max(pr);
            blk += 1;
        }
        assert!(
            solo_peak > 1e-4,
            "expected soloed piano to become audible again in place, got solo_peak={solo_peak}"
        );

        drop(engine);
        drop(worker);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn timeline_generation_guard_skips_try_lock_when_unchanged_and_picks_up_updates() {
        let _guard = lock_coord_test();
        let tmp =
            std::env::temp_dir().join(format!("maac_arranger_tl_gen_guard_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("gen_guard_demo.maac");
        let src = create_starter_project_source("gen_guard_demo", 120.0);
        std::fs::write(&entry, &src).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));

        // Before any timeline is published, generation is 0 and poll skips the mutex entirely.
        {
            let _lock = coord.midi_timeline.lock().unwrap();
            assert_eq!(coord.timeline_generation(), 0);
            assert!(coord.try_clone_timeline_if_changed(0).is_none());
        }

        // Open a score so coordinator installs generation 1.
        coord.send(CoordinatorCmd::OpenFile(entry.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while coord.timeline_generation() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            coord.timeline_generation() >= 1,
            "expected coordinator to publish initial timeline"
        );

        let mut last_seen = 0u64;
        let tl1 = coord
            .try_clone_timeline_if_changed(last_seen)
            .expect("must pick up initial published timeline");
        assert_eq!(tl1.generation, coord.timeline_generation());
        last_seen = tl1.generation;

        // When unchanged, guarded poll skips try_lock and does not clone the Arc.
        let count_before = Arc::strong_count(&tl1);
        assert!(coord.try_clone_timeline_if_changed(last_seen).is_none());
        assert_eq!(Arc::strong_count(&tl1), count_before);

        // Even if the mutex is locked, unchanged generation still returns None immediately.
        {
            let _lock = coord.midi_timeline.lock().unwrap();
            assert!(coord.try_clone_timeline_if_changed(last_seen).is_none());
        }

        // Trigger a routing update to bump the timeline generation.
        let first_track = coord
            .snapshot()
            .tracks
            .first()
            .expect("starter score has tracks")
            .name
            .clone();
        coord.send(CoordinatorCmd::ToggleMute(first_track));
        let deadline = Instant::now() + Duration::from_secs(5);
        while coord.timeline_generation() == last_seen && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            coord.timeline_generation() > last_seen,
            "expected ToggleMute to bump timeline generation"
        );

        // Contended try_lock returns None without advancing caller's last_seen.
        {
            let _lock = coord.midi_timeline.lock().unwrap();
            assert!(coord.try_clone_timeline_if_changed(last_seen).is_none());
        }

        // Once unlocked, guarded poll picks up the updated timeline.
        let tl2 = coord
            .try_clone_timeline_if_changed(last_seen)
            .expect("must pick up bumped timeline after lock is released");
        assert!(tl2.generation > last_seen);
        last_seen = tl2.generation;
        assert!(coord.try_clone_timeline_if_changed(last_seen).is_none());

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn coordinator_drop_cancels_in_flight_ai_subprocess_promptly() {
        let _guard = lock_coord_test();
        use std::os::unix::fs::PermissionsExt;

        let tmp = std::env::temp_dir().join(format!(
            "maac_arranger_ai_cancel_drop_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("cancel_demo.maac");
        let src = create_starter_project_source("cancel_demo", 120.0);
        std::fs::write(&entry, &src).unwrap();

        let fake_agent_path = tmp.join("fake_agent.sh");
        std::fs::write(&fake_agent_path, "#!/bin/sh\nexec sleep 30\n").unwrap();
        let mut perms = std::fs::metadata(&fake_agent_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_agent_path, perms).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.send(CoordinatorCmd::OpenFile(entry));
        let deadline = Instant::now() + Duration::from_secs(5);
        while coord.snapshot().generation == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(coord.snapshot().generation >= 1);

        coord.send(CoordinatorCmd::RunAiPrompt {
            agent: DetectedAgent {
                kind: maac_workbench::agent::AgentKind::Claude,
                path: fake_agent_path,
            },
            instruction: "add drums".into(),
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !coord.snapshot().ai_running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(coord.snapshot().ai_running, "AI task should be in flight");

        let drop_started = Instant::now();
        drop(coord);
        let drop_elapsed = drop_started.elapsed();
        let _ = std::fs::remove_dir_all(&tmp);

        assert!(
            drop_elapsed < Duration::from_secs(3),
            "dropping coordinator with sleeping AI subprocess took {drop_elapsed:?}"
        );
    }
}
