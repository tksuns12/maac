//! Background coordinator for `MaaC Arranger`:
//! - Manages `.maac` loading, compilation, file watching, and debounced host-BPM sync
//! - Publishes lock-free updates to the audio preview engine (`BackgroundSession::update`)
//!   and the beat-synced MIDI Out scheduler (`MidiTimeline`)
//! - Handles live DAW MIDI input capture (`Capture MIDI -> melody` via Protocol-2)
//! - Runs local CLI AI agents (`claude`/`agy`/`codex`/`gemini`), diffs edits, checks
//!   the Melody Preservation Guard, and drives instant zero-stop A/B review.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use maac::articulation::{
    sidecar_articulation_path, ArticulationMapFile, TrackArticulationBinding,
};
use maac::bundle::SourceBundle;
use maac::dsp::{BackgroundSession, PlaybackConfig, SessionPolicy};
use maac::plan::PlanLimits;
use maac_workbench::agent::{
    copy_to_clipboard, detect_local_agents, run_cli_agent_prompt, DetectedAgent,
};
use maac_workbench::code_view::{compute_line_diff, DiffSummary};
use maac_workbench::midi::midi_bytes_to_maac_source;
use maac_workbench::score::{
    build_plugin_agent_prompt, check_melody_guard, compile_score_from_bundle,
    create_starter_project_source, export_score_to_midi_full, insert_captured_melody_into_source,
    load_and_compile_score, summarize_analysis_for_prompt, sync_bpm_to_source, CompiledScore,
    MelodyGuardStatus, ScoreTrackInfo,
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
            detected_agents: detect_local_agents(),
            ai_running: false,
            ai_last_reply: None,
            peak_l: 0.0,
            peak_r: 0.0,
            generation: 0,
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
        }
    }
}

impl SharedAudioMetrics {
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
    ui_snapshot: Arc<Mutex<UiSnapshot>>,
    /// Kept in sync with the active `CompiledScore` so UI MIDI drag-out works synchronously.
    active_score_for_export: Arc<Mutex<Option<CompiledScore>>>,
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
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let metrics = Arc::new(SharedAudioMetrics::default());
        let playback_mailbox = Arc::new(PlaybackMailbox::new());
        let midi_timeline = Arc::new(Mutex::new(None));
        let retired_timelines = Arc::new(BoundedQueue::new(RETIRED_TIMELINE_CAP));
        let capture_bridge = Arc::new(MidiCaptureBridge::new());
        let ui_snapshot = Arc::new(Mutex::new(UiSnapshot::default()));
        let active_score_for_export = Arc::new(Mutex::new(None));

        let coord = Arc::new(Self {
            cmd_tx,
            metrics: Arc::clone(&metrics),
            playback_mailbox: Arc::clone(&playback_mailbox),
            midi_timeline: Arc::clone(&midi_timeline),
            retired_timelines: Arc::clone(&retired_timelines),
            capture_bridge: Arc::clone(&capture_bridge),
            ui_snapshot: Arc::clone(&ui_snapshot),
            active_score_for_export: Arc::clone(&active_score_for_export),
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

    pub fn snapshot(&self) -> UiSnapshot {
        let mut snap = self
            .ui_snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        snap.host_bpm = self.metrics.host_bpm();
        snap.host_playing = self.metrics.host_playing.load(Ordering::Relaxed);
        snap.host_beat_q = f64::from_bits(self.metrics.host_beat_bits.load(Ordering::Relaxed));
        let (pl, pr) = self.metrics.peaks();
        snap.peak_l = pl;
        snap.peak_r = pr;
        snap.capture_armed = self.capture_bridge.is_armed();
        if snap.capture_armed {
            snap.capture_note_count = self.capture_bridge.live_note_on_count();
        }
        snap
    }

    /// Audio thread non-blocking poll of latest `MidiTimeline`.
    pub fn try_clone_timeline(&self) -> Option<Arc<MidiTimeline>> {
        self.midi_timeline
            .try_lock()
            .ok()
            .and_then(|guard| guard.clone())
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
            ui_snapshot: Arc::new(Mutex::new(UiSnapshot::default())),
            active_score_for_export: Arc::new(Mutex::new(None)),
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
        let snap = self.snapshot();
        let mut overrides: BTreeMap<String, u8> = BTreeMap::new();
        for tr in &score.tracks {
            if let Some(ch) = snap.session.channel_for_track(tr) {
                overrides.insert(tr.name.clone(), ch);
            }
        }
        let summary = export_score_to_midi_full(
            &score,
            track_filter,
            Some(&overrides),
            snap.session.emit_midi_expression,
            Some(&snap.session.track_articulations),
            &snap.session.custom_articulation_maps,
        )?;
        let dir = std::env::temp_dir().join("maac-arranger-drag");
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create drag temp dir: {e}"))?;
        let safe_title = sanitize_filename(&score.title);
        let file_name = match track_filter {
            Some(tr) => format!("{safe_title}-{}.mid", sanitize_filename(tr)),
            None => format!("{safe_title}-all.mid"),
        };
        let path = dir.join(file_name);
        std::fs::write(&path, &summary.bytes)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        Ok(path)
    }
}

impl Drop for PluginCoordinator {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(CoordinatorCmd::Shutdown);
        if let Ok(mut slot) = self.worker.lock() {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
        }
    }
}

struct AbReviewActive {
    before: CompiledScore,
    after: CompiledScore,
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
    ui_snapshot: Arc<Mutex<UiSnapshot>>,
    active_score_for_export: Arc<Mutex<Option<CompiledScore>>>,
    persist_slot: Arc<PersistedSessionSlot>,
    last_host_load_gen: u64,

    session_state: PluginSessionState,
    active_score: Option<CompiledScore>,
    active_track_previews: Arc<Vec<TrackClipPreview>>,
    bg_session: Option<BackgroundSession>,
    watcher: Option<ProjectWatcher>,
    watcher_root: Option<PathBuf>,
    using_embedded_snapshot: bool,
    generation: u64,

    // Debounce state for file watching & host BPM changes.
    pending_disk_reload: Option<Instant>,
    suppress_watch_until: Option<Instant>,
    last_file_stamp: Option<(Option<SystemTime>, u64)>,
    last_stat_poll: Instant,
    last_compiled_follow: bool,
    last_compiled_host_bpm: f64,
    pending_bpm_change: Option<(f64, Instant)>,

    // Capture & A/B & AI state.
    capture_assembler: CaptureAssembler,
    ab_review: Option<AbReviewActive>,
    ai_running: bool,
    ai_last_reply: Option<String>,
    status_badge: String,
    status_message: String,
    compile_error: Option<String>,
    detected_agents: Vec<DetectedAgent>,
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
        ui_snapshot: Arc<Mutex<UiSnapshot>>,
        active_score_for_export: Arc<Mutex<Option<CompiledScore>>>,
        persist_slot: Arc<PersistedSessionSlot>,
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
            watcher: None,
            watcher_root: None,
            using_embedded_snapshot: false,
            generation: 0,
            pending_disk_reload: None,
            suppress_watch_until: None,
            last_file_stamp: None,
            last_stat_poll: Instant::now(),
            last_compiled_follow: true,
            last_compiled_host_bpm: 120.0,
            pending_bpm_change: None,
            capture_assembler: CaptureAssembler::default(),
            ab_review: None,
            ai_running: false,
            ai_last_reply: None,
            status_badge: "IDLE".into(),
            status_message: "Open a .maac file, click New, or drop a .mid file to start.".into(),
            compile_error: None,
            detected_agents,
        }
    }

    fn run(&mut self) {
        let mut raw_capture_buf: Vec<RawCapturedMidiEvent> = Vec::with_capacity(256);
        loop {
            match self.cmd_rx.recv_timeout(Duration::from_millis(40)) {
                Ok(CoordinatorCmd::Shutdown) => break,
                Ok(cmd) => self.handle_cmd(cmd),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }

            // Drain any additional queued commands immediately.
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if matches!(cmd, CoordinatorCmd::Shutdown) {
                    return;
                }
                self.handle_cmd(cmd);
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
            }

            // Drain live captured MIDI notes while armed.
            if self.capture_bridge.is_armed() {
                raw_capture_buf.clear();
                self.capture_bridge.drain_into(&mut raw_capture_buf);
                if !raw_capture_buf.is_empty() {
                    self.capture_assembler.feed(&raw_capture_buf);
                }
            }

            // Check completed AI CLI turns.
            while let Ok(ev) = self.ai_rx.try_recv() {
                self.handle_ai_finished(ev);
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
            // inotify drops notifications.
            if !suppressed
                && !self.using_embedded_snapshot
                && self.pending_disk_reload.is_none()
                && self.last_stat_poll.elapsed() >= Duration::from_millis(400)
            {
                self.last_stat_poll = Instant::now();
                if let Some(entry_path) = self
                    .active_score
                    .as_ref()
                    .map(|s| s.entry_path.clone())
                    .or_else(|| self.session_state.entry_path.clone())
                {
                    if let Some(stamp) = file_stamp(&entry_path) {
                        if self.last_file_stamp != Some(stamp) {
                            self.pending_disk_reload = Some(Instant::now());
                        }
                    }
                }
            }
            if let Some(at) = self.pending_disk_reload {
                if at.elapsed() >= Duration::from_millis(150) {
                    self.pending_disk_reload = None;
                    self.reload_from_disk(true);
                }
            }

            // Check `Follow DAW Tempo` toggle and debounced host BPM changes.
            self.check_tempo_sync();

            self.publish_ui_snapshot();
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
        let Some(score) = self.active_score.clone() else {
            return;
        };
        let follow = self.metrics.follow_daw_tempo.load(Ordering::Relaxed);
        let host_bpm = self.metrics.host_bpm();

        if follow != self.last_compiled_follow {
            self.pending_bpm_change = None;
            self.recompile_for_tempo_change(&score, follow, host_bpm);
            return;
        }
        if follow && (host_bpm - self.last_compiled_host_bpm).abs() > 0.05 {
            match self.pending_bpm_change {
                Some((pending_bpm, _)) if (pending_bpm - host_bpm).abs() > 0.05 => {
                    self.pending_bpm_change = Some((host_bpm, Instant::now()));
                }
                Some((_, since)) if since.elapsed() >= Duration::from_millis(250) => {
                    self.pending_bpm_change = None;
                    self.recompile_for_tempo_change(&score, true, host_bpm);
                }
                None => {
                    self.pending_bpm_change = Some((host_bpm, Instant::now()));
                }
                _ => {}
            }
        }
    }

    fn recompile_for_tempo_change(&mut self, current: &CompiledScore, follow: bool, host_bpm: f64) {
        let bpm_override = follow.then_some(host_bpm);
        match compile_score_from_bundle(
            current.entry_path.clone(),
            current.project_root.clone(),
            current.authored_bundle.clone(),
            bpm_override,
        ) {
            Ok(updated) => {
                self.last_compiled_follow = follow;
                self.last_compiled_host_bpm = host_bpm;
                self.install_score(updated, false, false);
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
            }
            Err(err) => {
                self.compile_error = Some(err);
                self.status_badge = "ERROR".into();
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
                        self.open_disk_file(path);
                        return;
                    }
                }
                if let Some(src) = st.source_snapshot.clone() {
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
                            self.install_score(score, true, false);
                            self.status_badge = "SNAPSHOT".into();
                            self.status_message =
                                "Original .maac not found on disk — playing embedded DAW snapshot."
                                    .into();
                        }
                        Err(err) => {
                            self.compile_error = Some(err);
                            self.status_badge = "ERROR".into();
                        }
                    }
                }
            }
            CoordinatorCmd::OpenFile(path) => self.open_disk_file(path),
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
                        self.open_disk_file(path);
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
                self.refresh_routing_and_persist();
            }
            CoordinatorCmd::ToggleSolo(name) => {
                if !self.session_state.solo_tracks.remove(&name) {
                    self.session_state.solo_tracks.insert(name);
                }
                self.refresh_routing_and_persist();
            }
            CoordinatorCmd::SetTrackChannel(name, ch) => {
                self.session_state.track_channels.insert(name, ch);
                self.refresh_routing_and_persist();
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
                self.refresh_routing_and_persist();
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
                        self.refresh_routing_and_persist();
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
                self.refresh_routing_and_persist();
                self.status_message = "Cleared custom articulation maps.".into();
            }
            CoordinatorCmd::StartCapture => {
                self.capture_assembler.reset();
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
                self.refresh_routing_and_persist();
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
                        ab.after.clone()
                    } else {
                        ab.before.clone()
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
                    let before_src = ab.before.authored_source().to_owned();
                    let entry = ab.before.entry_path.clone();
                    self.suppress_watch_until = Some(Instant::now() + Duration::from_millis(600));
                    if let Err(e) = std::fs::write(&entry, &before_src) {
                        self.compile_error =
                            Some(format!("Failed to restore {}: {e}", entry.display()));
                    }
                    self.last_file_stamp = file_stamp(&entry);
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

    fn open_disk_file(&mut self, path: PathBuf) {
        let bpm_override = self.current_bpm_override();
        match load_and_compile_score(&path, bpm_override) {
            Ok(score) => {
                self.using_embedded_snapshot = false;
                self.ab_review = None;
                self.compile_error = None;
                self.session_state.entry_path = Some(score.entry_path.clone());
                self.session_state.source_title = Some(score.title.clone());
                let mut sidecar_note: Option<String> = None;
                if let Some(sidecar_path) = sidecar_articulation_path(&score.entry_path) {
                    if let Ok(file) = ArticulationMapFile::load_from_path(&sidecar_path) {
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
                            self.session_state
                                .track_articulations
                                .entry(tr)
                                .or_insert_with(|| {
                                    applied += 1;
                                    b
                                });
                        }
                        if applied > 0 {
                            sidecar_note = Some(format!(" + {applied} artic maps"));
                        }
                    }
                }
                self.last_compiled_follow = bpm_override.is_some();
                self.last_compiled_host_bpm = self.metrics.host_bpm();
                self.last_file_stamp = file_stamp(&score.entry_path);
                self.ensure_watcher(&score.project_root);
                self.install_score(score, true, true);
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

    fn import_midi_file(&mut self, mid_path: PathBuf) {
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
                self.open_disk_file(out_maac);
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
        let bpm_override = self.current_bpm_override();
        let prev = self.active_score.clone();
        match load_and_compile_score(&entry_path, bpm_override) {
            Ok(next) => {
                self.compile_error = None;
                self.using_embedded_snapshot = false;
                self.last_file_stamp = file_stamp(&next.entry_path);
                if let Some(before) = prev {
                    if before.authored_source() == next.authored_source() {
                        return;
                    }
                    if trigger_ab_if_changed {
                        let diff =
                            compute_line_diff(before.authored_source(), next.authored_source(), 2);
                        let melody_guard = self
                            .session_state
                            .protected_melody
                            .as_ref()
                            .map(|(n, p)| check_melody_guard(&before, &next, n, p))
                            .unwrap_or(MelodyGuardStatus::Intact);
                        let summary = format!("+{} / -{} lines", diff.added, diff.removed);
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
        let mut raw = Vec::new();
        self.capture_bridge.drain_into(&mut raw);
        self.capture_assembler.feed(&raw);
        let captured = self.capture_assembler.finish();

        if captured.is_empty() {
            self.status_badge = "EXACT".into();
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
            self.open_disk_file(path);
        }

        let Some(score) = self.active_score.clone() else {
            return;
        };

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
        if self.using_embedded_snapshot || !score.entry_path.is_file() {
            self.status_message =
                "Save or open a disk .maac file so the AI CLI agent can edit it.".into();
            return;
        }

        let analysis = summarize_analysis_for_prompt(&score);
        let guard = if self.session_state.protect_melody_on_ai {
            self.session_state
                .protected_melody
                .as_ref()
                .map(|(n, p)| (n.as_str(), p.as_str()))
        } else {
            None
        };
        let prompt = build_plugin_agent_prompt(
            &score,
            &instruction,
            guard,
            self.metrics.host_bpm(),
            analysis.as_deref(),
        );
        let project_root = score.project_root.clone();
        let tx = self.ai_tx.clone();
        self.ai_running = true;
        self.status_badge = "AI...".into();
        self.status_message = format!("Running {} on {}...", agent.kind.label(), score.title);

        let _ = std::thread::Builder::new()
            .name("maac-arranger-ai".into())
            .spawn(move || {
                let result = run_cli_agent_prompt(&agent, &project_root, &prompt);
                let _ = tx.send(AiFinishedEvent { result });
            });
    }

    fn handle_ai_finished(&mut self, ev: AiFinishedEvent) {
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

    fn ensure_watcher(&mut self, project_root: &Path) {
        if self.watcher_root.as_deref() == Some(project_root) && self.watcher.is_some() {
            return;
        }
        match ProjectWatcher::watch(project_root) {
            Ok(w) => {
                self.watcher = Some(w);
                self.watcher_root = Some(project_root.to_path_buf());
            }
            Err(_) => {
                self.watcher = None;
                self.watcher_root = None;
            }
        }
    }

    /// Install a compiled score into the audio engine (`BackgroundSession::update`
    /// for zero-stop reload, or fresh `BackgroundSession` + `Playback` on first load
    /// / new project) and publish a fresh `MidiTimeline`.
    fn install_score(&mut self, score: CompiledScore, rebuild_session: bool, persist: bool) {
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;

        self.metrics
            .effective_bpm_bits
            .store(score.effective_bpm.to_bits(), Ordering::Relaxed);
        self.metrics
            .total_frames
            .store(score.total_frames, Ordering::Relaxed);

        let muted_nodes = self.session_state.effective_muted_nodes(&score.tracks);

        let can_update_in_place = !rebuild_session && self.bg_session.is_some();
        if can_update_in_place {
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
                                playback.set_muted_nodes(muted_nodes);
                            }
                            self.playback_mailbox.publish(PlaybackHandle {
                                playback,
                                score_rate_hz: f64::from(score.sample_rate_hz),
                                total_frames: score.total_frames,
                                effective_bpm: score.effective_bpm,
                                generation: gen,
                            });
                            self.bg_session = Some(session);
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
            *export_slot = Some(score.clone());
        }

        if persist {
            self.session_state.source_snapshot = Some(score.authored_source().to_owned());
            self.session_state.source_title = Some(score.title.clone());
            self.persist_session_state();
        }

        self.active_track_previews = Arc::new(build_track_clip_previews(&score));
        self.active_score = Some(score);
    }

    fn refresh_routing_and_persist(&mut self) {
        if let Some(score) = self.active_score.clone() {
            self.generation = self.generation.wrapping_add(1);
            let timeline = Arc::new(MidiTimeline::build(
                &score,
                &self.session_state,
                self.generation,
            ));
            self.publish_timeline(timeline);
            // Rebuild `Playback` with updated live muted nodes (takes <2 ms and
            // seamlessly hands off to audio thread on the next block!).
            if let Some(session) = &self.bg_session {
                let cfg = PlaybackConfig {
                    lead_frames: 32_768,
                    chunk_frames: 1_024,
                    preview_preroll_frames: 12_000,
                    approximate_start: true,
                    render_threads: Some(2),
                    ..Default::default()
                };
                if let Ok(playback) = session.play(0, cfg) {
                    playback
                        .set_muted_nodes(self.session_state.effective_muted_nodes(&score.tracks));
                    self.playback_mailbox.publish(PlaybackHandle {
                        playback,
                        score_rate_hz: f64::from(score.sample_rate_hz),
                        total_frames: score.total_frames,
                        effective_bpm: score.effective_bpm,
                        generation: self.generation,
                    });
                }
            }
        }
        self.persist_session_state();
    }

    fn publish_timeline(&self, timeline: Arc<MidiTimeline>) {
        let old = self
            .midi_timeline
            .lock()
            .ok()
            .and_then(|mut slot| slot.replace(timeline));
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

    fn publish_ui_snapshot(&self) {
        let Ok(mut snap) = self.ui_snapshot.lock() else {
            return;
        };
        if let Some(score) = &self.active_score {
            snap.entry_path = Some(score.entry_path.clone());
            snap.title = score.title.clone();
            snap.authored_bpm = score.authored_bpm;
            snap.effective_bpm = score.effective_bpm;
            snap.meter_num = score.meter_num;
            snap.meter_den = score.meter_den;
            snap.total_bars = score.total_bars();
            snap.score_start_q = score.score_start_q;
            snap.score_end_q = score.score_end_q;
            snap.tracks = score.tracks.clone();
            snap.track_previews = Arc::clone(&self.active_track_previews);
        } else {
            snap.entry_path = self.session_state.entry_path.clone();
            snap.title = "No Score Loaded".into();
            snap.tracks.clear();
            snap.track_previews = Arc::new(Vec::new());
        }
        snap.using_embedded_snapshot = self.using_embedded_snapshot;
        snap.watcher_active = self.watcher.is_some();
        snap.session = self.session_state.clone();
        snap.status_badge = self.status_badge.clone();
        snap.status_message = self.status_message.clone();
        snap.compile_error = self.compile_error.clone();
        snap.capture_armed = self.capture_bridge.is_armed();
        snap.capture_note_count = if snap.capture_armed {
            self.capture_bridge.live_note_on_count()
        } else {
            self.capture_assembler.note_count()
        };
        snap.ab_review = self.ab_review.as_ref().map(|ab| AbReviewUi {
            showing_after: ab.showing_after,
            diff: ab.diff.clone(),
            melody_guard: ab.melody_guard.clone(),
            summary: ab.summary.clone(),
        });
        snap.detected_agents = self.detected_agents.clone();
        snap.ai_running = self.ai_running;
        snap.ai_last_reply = self.ai_last_reply.clone();
        snap.generation = self.generation;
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
}
