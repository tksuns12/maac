//! Lock-free audio tap queue, background streaming analyzer worker, multi-bus
//! IPC hub synchronization, reference WAV loading, and AI mixing advisor runner.

use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_queue::ArrayQueue;
use maac_workbench::agent::{
    detect_local_agents, run_cli_agent_prompt_cancellable, DetectedAgent, DEFAULT_CLI_AGENT_TIMEOUT,
};
use maac_workbench::listen::{
    analyze_reference_wav, build_mix_advisor_prompt_with_diff, compute_mix_diff,
    default_listen_dir, format_mix_diff_markdown, format_mix_report_markdown,
    remove_baseline_snapshot, remove_bus_snapshot, save_baseline_snapshot, BusRole,
    BusTelemetrySnapshot, ListenIpcCache, MixBaselineSnapshot, MixDiffReport, MixSessionReport,
    ReferencePreset, ReferenceProfile, StreamingMixMeter,
};

use crate::state::{claim_unique_bus_id, BusIdLease, ListenPluginState, PersistedListenSlot};

pub const TAP_CHUNK_FRAMES: usize = 128;
const TAP_QUEUE_CAPACITY: usize = 512;

/// Fixed-size stack-allocated audio chunk pushed from the real-time audio
/// thread into `ArrayQueue` with zero heap allocations and no tail zeroing.
pub struct AudioTapPacket {
    frames: usize,
    pub sample_rate: u32,
    pub playing: bool,
    pub start_beat_q: f64,
    pub bpm: f64,
    pub meter_num: u32,
    pub meter_den: u32,
    left: [MaybeUninit<f32>; TAP_CHUNK_FRAMES],
    right: [MaybeUninit<f32>; TAP_CHUNK_FRAMES],
}

impl AudioTapPacket {
    /// Construct a tap packet copying only `frames = left_src.len().min(right_src.len()).min(TAP_CHUNK_FRAMES)`
    /// without zero-initializing unused tail elements.
    #[allow(clippy::too_many_arguments)]
    pub fn from_slices(
        left_src: &[f32],
        right_src: &[f32],
        sample_rate: u32,
        playing: bool,
        start_beat_q: f64,
        bpm: f64,
        meter_num: u32,
        meter_den: u32,
    ) -> Self {
        let frames = left_src.len().min(right_src.len()).min(TAP_CHUNK_FRAMES);
        let mut left = [const { MaybeUninit::uninit() }; TAP_CHUNK_FRAMES];
        let mut right = [const { MaybeUninit::uninit() }; TAP_CHUNK_FRAMES];
        for (dst, &s) in left[..frames].iter_mut().zip(&left_src[..frames]) {
            dst.write(s);
        }
        for (dst, &s) in right[..frames].iter_mut().zip(&right_src[..frames]) {
            dst.write(s);
        }
        Self {
            frames,
            sample_rate,
            playing,
            start_beat_q,
            bpm,
            meter_num,
            meter_den,
            left,
            right,
        }
    }

    #[inline]
    pub fn frames(&self) -> usize {
        self.frames
    }

    #[inline]
    pub fn left_samples(&self) -> &[f32] {
        // SAFETY: `from_slices` initializes `self.left[..self.frames]` and clamps `self.frames <= TAP_CHUNK_FRAMES`.
        unsafe { std::slice::from_raw_parts(self.left.as_ptr().cast::<f32>(), self.frames) }
    }

    #[inline]
    pub fn right_samples(&self) -> &[f32] {
        // SAFETY: `from_slices` initializes `self.right[..self.frames]` and clamps `self.frames <= TAP_CHUNK_FRAMES`.
        unsafe { std::slice::from_raw_parts(self.right.as_ptr().cast::<f32>(), self.frames) }
    }
}

impl Default for AudioTapPacket {
    fn default() -> Self {
        Self {
            frames: 0,
            sample_rate: 48_000,
            playing: false,
            start_beat_q: 0.0,
            bpm: 120.0,
            meter_num: 4,
            meter_den: 4,
            left: [const { MaybeUninit::uninit() }; TAP_CHUNK_FRAMES],
            right: [const { MaybeUninit::uninit() }; TAP_CHUNK_FRAMES],
        }
    }
}

#[derive(Clone, Debug)]
pub struct UiListenSnapshot {
    pub state: ListenPluginState,
    pub own: BusTelemetrySnapshot,
    pub session: MixSessionReport,
    pub baseline: Option<MixBaselineSnapshot>,
    pub diff: Option<MixDiffReport>,
    pub session_dir: PathBuf,
    pub frozen: bool,
    pub status_line: String,
    pub error_banner: Option<String>,
    pub detected_agents: Vec<DetectedAgent>,
    pub ai_running: bool,
    pub ai_last_reply: Option<String>,
}

impl Default for UiListenSnapshot {
    fn default() -> Self {
        Self {
            state: ListenPluginState::placeholder(),
            own: BusTelemetrySnapshot::default(),
            session: MixSessionReport::default(),
            baseline: None,
            diff: None,
            session_dir: default_listen_dir(),
            frozen: false,
            status_line: "Ready — insert on Master or any bus and play your DAW.".into(),
            error_banner: None,
            detected_agents: Vec::new(),
            ai_running: false,
            ai_last_reply: None,
        }
    }
}

pub enum ListenCmd {
    SetBusIdentity { name: String, role: BusRole },
    SetReferencePreset(ReferencePreset),
    LoadReferenceWav(PathBuf),
    SetFrozen(bool),
    ResetMeters,
    SaveBaseline,
    ClearBaseline,
    SelectAgent(String),
    RunAiMixAdvice(String),
    ClearError,
    Shutdown,
}

struct AiReplyEvent {
    result: Result<String, String>,
}

struct RefWavResultEvent {
    request_id: u64,
    path: PathBuf,
    result: Result<ReferenceProfile, String>,
}

fn resolve_initial_state_with_hook(
    persist_slot: &PersistedListenSlot,
    before_write: impl FnOnce(),
) -> (ListenPluginState, u64, BusIdLease) {
    let (init_gen, init_json) = persist_slot.read_snapshot();
    let mut state = ListenPluginState::from_json(&init_json).unwrap_or_default();
    let bus_lease = claim_unique_bus_id(&state.bus_id);
    state.bus_id = bus_lease.bus_id().to_owned();
    before_write();
    let _ = persist_slot.write_if_gen_unchanged(init_gen, state.to_json());
    (state, init_gen, bus_lease)
}

pub struct ListenCoordinator {
    pub tap_queue: Arc<ArrayQueue<AudioTapPacket>>,
    pub frozen_flag: Arc<AtomicBool>,
    cmd_tx: Sender<ListenCmd>,
    ui_snapshot: Arc<Mutex<Arc<UiListenSnapshot>>>,
    ai_cancel: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl ListenCoordinator {
    pub fn start(persist_slot: Arc<PersistedListenSlot>) -> Arc<Self> {
        Self::start_in_dir(persist_slot, default_listen_dir())
    }

    pub fn start_in_dir(persist_slot: Arc<PersistedListenSlot>, session_dir: PathBuf) -> Arc<Self> {
        Self::start_in_dir_with_hook(persist_slot, session_dir, || {})
    }

    fn start_in_dir_with_hook(
        persist_slot: Arc<PersistedListenSlot>,
        session_dir: PathBuf,
        before_initial_write: impl FnOnce(),
    ) -> Arc<Self> {
        if std::env::var_os("NIH_LOG").is_none() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        let tap_queue = Arc::new(ArrayQueue::new(TAP_QUEUE_CAPACITY));
        let frozen_flag = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (initial_state, init_gen, bus_lease) =
            resolve_initial_state_with_hook(&persist_slot, before_initial_write);
        let ui_snapshot = Arc::new(Mutex::new(Arc::new(UiListenSnapshot {
            state: initial_state.clone(),
            session_dir: session_dir.clone(),
            ..UiListenSnapshot::default()
        })));
        let ai_cancel = Arc::new(AtomicBool::new(false));

        let coord = Arc::new(Self {
            tap_queue: Arc::clone(&tap_queue),
            frozen_flag: Arc::clone(&frozen_flag),
            cmd_tx,
            ui_snapshot: Arc::clone(&ui_snapshot),
            ai_cancel: Arc::clone(&ai_cancel),
            worker: Mutex::new(None),
        });

        let w_queue = Arc::clone(&tap_queue);
        let w_frozen = Arc::clone(&frozen_flag);
        let w_ui = Arc::clone(&ui_snapshot);
        let w_persist = Arc::clone(&persist_slot);
        let w_ai_cancel = Arc::clone(&ai_cancel);

        let handle = std::thread::Builder::new()
            .name("maac-listen-worker".into())
            .spawn(move || {
                let mut worker = ListenWorker::new(
                    cmd_rx,
                    w_queue,
                    w_frozen,
                    w_ui,
                    w_persist,
                    session_dir,
                    initial_state,
                    init_gen,
                    bus_lease,
                    w_ai_cancel,
                );
                worker.run();
            })
            .expect("spawn maac-listen worker");

        if let Ok(mut slot) = coord.worker.lock() {
            *slot = Some(handle);
        }
        coord
    }

    pub fn send(&self, cmd: ListenCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// O(1) `Arc::clone` of the latest immutable `UiListenSnapshot`.
    pub fn snapshot(&self) -> Arc<UiListenSnapshot> {
        self.ui_snapshot
            .lock()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|_| Arc::new(UiListenSnapshot::default()))
    }

    /// Format the latest live mix telemetry report as Markdown for clipboard copy.
    /// Appends the Before -> After diff section automatically when Baseline A is active.
    pub fn format_markdown_report(&self) -> String {
        let snap = self.snapshot();
        let mut md = format_mix_report_markdown(&snap.session, None);
        if let Some(diff) = &snap.diff {
            md.push_str("\n\n");
            md.push_str(&format_mix_diff_markdown(diff, None));
        }
        md
    }

    /// Format only the Before -> After mix diff report as Markdown, if Baseline A is pinned.
    pub fn format_diff_markdown(&self) -> Option<String> {
        let snap = self.snapshot();
        snap.diff
            .as_ref()
            .map(|diff| format_mix_diff_markdown(diff, None))
    }
}

impl Drop for ListenCoordinator {
    fn drop(&mut self) {
        self.ai_cancel.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(ListenCmd::Shutdown);
        if let Ok(mut slot) = self.worker.lock() {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
        }
    }
}

struct ListenWorker {
    cmd_rx: Receiver<ListenCmd>,
    ai_tx: Sender<AiReplyEvent>,
    ai_rx: Receiver<AiReplyEvent>,
    ref_tx: Sender<RefWavResultEvent>,
    ref_rx: Receiver<RefWavResultEvent>,
    ref_load_seq: u64,
    tap_queue: Arc<ArrayQueue<AudioTapPacket>>,
    frozen_flag: Arc<AtomicBool>,
    ui_snapshot: Arc<Mutex<Arc<UiListenSnapshot>>>,
    persist_slot: Arc<PersistedListenSlot>,
    last_host_load_gen: u64,
    session_dir: PathBuf,
    bus_lease: BusIdLease,
    published_bus_id: Option<String>,

    state: ListenPluginState,
    meter: StreamingMixMeter,
    ipc_cache: ListenIpcCache,
    detected_agents: Vec<DetectedAgent>,
    ai_cancel: Arc<AtomicBool>,
    ai_worker: Option<JoinHandle<()>>,
    ai_running: bool,
    ai_last_reply: Option<String>,
    status_line: String,
    error_banner: Option<String>,
    last_session: MixSessionReport,
    baseline: Option<MixBaselineSnapshot>,
    last_diff: Option<MixDiffReport>,
    dirty_audio: bool,
    dirty_ui: bool,
}

impl Drop for ListenWorker {
    fn drop(&mut self) {
        self.ai_cancel.store(true, Ordering::Relaxed);
        if let Some(handle) = self.ai_worker.take() {
            let _ = handle.join();
        }
    }
}

impl ListenWorker {
    #[allow(clippy::too_many_arguments)]
    fn new(
        cmd_rx: Receiver<ListenCmd>,
        tap_queue: Arc<ArrayQueue<AudioTapPacket>>,
        frozen_flag: Arc<AtomicBool>,
        ui_snapshot: Arc<Mutex<Arc<UiListenSnapshot>>>,
        persist_slot: Arc<PersistedListenSlot>,
        session_dir: PathBuf,
        mut state: ListenPluginState,
        last_host_load_gen: u64,
        bus_lease: BusIdLease,
        ai_cancel: Arc<AtomicBool>,
    ) -> Self {
        let (ai_tx, ai_rx) = mpsc::channel();
        let (ref_tx, ref_rx) = mpsc::channel();
        let detected_agents = detect_local_agents();
        if state.selected_agent_bin.is_none() {
            state.selected_agent_bin = detected_agents
                .first()
                .map(|a| a.kind.binary_name().to_owned());
            if state.selected_agent_bin.is_some() {
                let _ = persist_slot.write_if_gen_unchanged(last_host_load_gen, state.to_json());
            }
        }

        Self {
            cmd_rx,
            ai_tx,
            ai_rx,
            ref_tx,
            ref_rx,
            ref_load_seq: 0,
            tap_queue,
            frozen_flag,
            ui_snapshot,
            persist_slot,
            last_host_load_gen,
            session_dir,
            bus_lease,
            published_bus_id: None,
            state,
            meter: StreamingMixMeter::new(48_000),
            ipc_cache: ListenIpcCache::new(),
            detected_agents,
            ai_cancel,
            ai_worker: None,
            ai_running: false,
            ai_last_reply: None,
            status_line: "Listening — transparent 0-latency tap active.".into(),
            error_banner: None,
            last_session: MixSessionReport::default(),
            baseline: None,
            last_diff: None,
            dirty_audio: false,
            dirty_ui: true,
        }
    }

    fn run(&mut self) {
        if self.persist_slot.host_load_generation() != self.last_host_load_gen {
            self.reload_from_host_state();
        } else {
            self.publish_ipc_and_ui(true);
        }
        let mut last_ui_tick = Instant::now();
        let mut last_ipc_tick = Instant::now();

        loop {
            // 1. Check DAW host state reloads (e.g., project open or preset switch).
            if self.persist_slot.host_load_generation() != self.last_host_load_gen {
                self.reload_from_host_state();
            }

            // 2. Drain UI commands.
            let mut shutdown = false;
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                if matches!(cmd, ListenCmd::Shutdown) {
                    shutdown = true;
                    break;
                }
                self.handle_cmd(cmd);
            }
            if shutdown {
                break;
            }

            // 3. Drain background reference WAV analysis completions.
            while let Ok(ev) = self.ref_rx.try_recv() {
                if ev.request_id != self.ref_load_seq {
                    continue;
                }
                match ev.result {
                    Ok(profile) => {
                        self.status_line = format!(
                            "Loaded reference '{}' ({:.1} LUFS, {:.1} dB crest).",
                            profile.name, profile.target_lufs, profile.target_crest_db
                        );
                        self.state.custom_reference_path = Some(ev.path);
                        self.state.custom_reference_profile = Some(profile);
                        self.state.reference_preset = ReferencePreset::CustomWav;
                        self.error_banner = None;
                        self.persist_state();
                        self.publish_ipc_and_ui(true);
                    }
                    Err(err) => {
                        self.error_banner = Some(err);
                        self.push_ui_snapshot();
                    }
                }
            }

            // 4. Drain AI mix advisor completions.
            while let Ok(ev) = self.ai_rx.try_recv() {
                if let Some(handle) = self.ai_worker.take() {
                    let _ = handle.join();
                }
                self.ai_running = false;
                match ev.result {
                    Ok(reply) => {
                        self.ai_last_reply = Some(reply);
                        self.status_line = "AI Mix Advisor reply ready.".into();
                        self.error_banner = None;
                    }
                    Err(err) => {
                        self.error_banner = Some(err);
                    }
                }
                self.push_ui_snapshot();
                self.dirty_ui = false;
            }

            // 5. Drain lock-free audio tap queue.
            let frozen = self.frozen_flag.load(Ordering::Relaxed);
            let mut processed_packets = 0usize;
            while let Some(pkt) = self.tap_queue.pop() {
                processed_packets += 1;
                if !frozen && pkt.frames() > 0 {
                    if pkt.sample_rate >= 8_000 && pkt.sample_rate != self.meter.sample_rate() {
                        self.meter.set_sample_rate(pkt.sample_rate);
                    }
                    self.meter.push_block(
                        pkt.left_samples(),
                        pkt.right_samples(),
                        pkt.playing,
                        pkt.start_beat_q,
                        pkt.bpm,
                        pkt.meter_num,
                        pkt.meter_den,
                    );
                    self.dirty_audio = true;
                    self.dirty_ui = true;
                }
                if processed_packets >= 256 {
                    break;
                }
            }

            // 6. Publish GUI snapshot (~25 Hz while audio flows; skip when idle/unchanged).
            let now = Instant::now();
            if self.dirty_ui && now.duration_since(last_ui_tick) >= Duration::from_millis(40) {
                self.push_ui_snapshot();
                self.dirty_ui = false;
                last_ui_tick = now;
            }

            // 7. Publish multi-bus IPC hub (~250 ms while active, ~1.5 s heartbeat when idle).
            let ipc_interval = if self.dirty_audio {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(1500)
            };
            if now.duration_since(last_ipc_tick) >= ipc_interval {
                self.publish_ipc_and_ui(false);
                self.dirty_audio = false;
                self.dirty_ui = false;
                last_ipc_tick = now;
            }

            if processed_packets == 0 {
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        // Remove our bus file cleanly when the plugin unloads (while still holding `bus_lease`).
        if let Some(published_id) = self.published_bus_id.take() {
            remove_bus_snapshot(&self.session_dir, &published_id);
        }
    }

    fn reload_from_host_state(&mut self) {
        let (gen, raw) = self.persist_slot.read_snapshot();
        self.last_host_load_gen = gen;
        let Some(mut loaded) = ListenPluginState::from_json(&raw) else {
            return;
        };

        let keeping_same = self.bus_lease.matches_preferred(&loaded.bus_id);
        if !keeping_same {
            if let Some(prev_id) = self.published_bus_id.take() {
                remove_bus_snapshot(&self.session_dir, &prev_id);
            }
        }
        let claimed_id = self.bus_lease.reclaim(&loaded.bus_id);
        let id_changed = claimed_id != loaded.bus_id;
        loaded.bus_id = claimed_id;

        self.state = loaded;
        let mut need_persist = id_changed;
        if self.state.selected_agent_bin.is_none() {
            self.state.selected_agent_bin = self
                .detected_agents
                .first()
                .map(|a| a.kind.binary_name().to_owned());
            if self.state.selected_agent_bin.is_some() {
                need_persist = true;
            }
        }
        if need_persist {
            self.persist_state();
        }
        self.ref_load_seq = self.ref_load_seq.wrapping_add(1);
        self.status_line = format!(
            "Restored {} ({}) from DAW project state.",
            self.state.bus_name,
            self.state.role.label()
        );
        self.publish_ipc_and_ui(true);
    }

    fn handle_cmd(&mut self, cmd: ListenCmd) {
        match cmd {
            ListenCmd::SetBusIdentity { name, role } => {
                let clean_name = name.trim();
                self.state.bus_name = if clean_name.is_empty() {
                    match role {
                        BusRole::Master => "Master".into(),
                        BusRole::Bus => "Bus".into(),
                    }
                } else {
                    clean_name.chars().take(32).collect()
                };
                self.state.role = role;
                self.persist_state();
                self.status_line = format!(
                    "Bus set to {} ({}).",
                    self.state.bus_name,
                    self.state.role.label()
                );
                self.publish_ipc_and_ui(true);
            }
            ListenCmd::SetReferencePreset(preset) => {
                self.ref_load_seq = self.ref_load_seq.wrapping_add(1);
                self.state.reference_preset = preset;
                self.persist_state();
                self.status_line = format!("Reference target: {}", preset.label());
                self.publish_ipc_and_ui(true);
            }
            ListenCmd::LoadReferenceWav(path) => {
                self.ref_load_seq = self.ref_load_seq.wrapping_add(1);
                let request_id = self.ref_load_seq;
                let label = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("reference.wav")
                    .to_owned();
                self.status_line = format!("Analyzing reference '{label}'...");
                self.error_banner = None;
                self.push_ui_snapshot();

                let tx = self.ref_tx.clone();
                if let Err(err) = std::thread::Builder::new()
                    .name("maac-listen-refwav".into())
                    .spawn(move || {
                        let result = analyze_reference_wav(&path);
                        let _ = tx.send(RefWavResultEvent {
                            request_id,
                            path,
                            result,
                        });
                    })
                {
                    self.error_banner =
                        Some(format!("failed to start reference WAV analyzer: {err}"));
                    self.push_ui_snapshot();
                }
            }
            ListenCmd::SetFrozen(frozen) => {
                self.frozen_flag.store(frozen, Ordering::Relaxed);
                self.status_line = if frozen {
                    "Frozen — holding current mix measurements.".into()
                } else {
                    "Live metering resumed.".into()
                };
                self.publish_ipc_and_ui(true);
            }
            ListenCmd::ResetMeters => {
                self.meter.reset();
                self.status_line = "Meters & bar history reset.".into();
                self.publish_ipc_and_ui(true);
            }
            ListenCmd::SaveBaseline => {
                self.publish_ipc_and_ui(true);
                match save_baseline_snapshot(&self.session_dir, None, &self.last_session) {
                    Ok((_, snap)) => {
                        self.ipc_cache.invalidate_baseline();
                        let bus_cnt = snap.session.buses.len();
                        let finding_cnt = snap.session.findings.len();
                        self.last_diff = Some(compute_mix_diff(&snap, &self.last_session, None));
                        self.baseline = Some(snap);
                        self.error_banner = None;
                        self.status_line = format!(
                            "Pinned Baseline A ({bus_cnt} bus(es), {finding_cnt} finding(s))."
                        );
                    }
                    Err(err) => {
                        self.error_banner = Some(err);
                    }
                }
                self.push_ui_snapshot();
            }
            ListenCmd::ClearBaseline => {
                match remove_baseline_snapshot(&self.session_dir, None) {
                    Ok(_) => {
                        self.ipc_cache.invalidate_baseline();
                        self.baseline = None;
                        self.last_diff = None;
                        self.error_banner = None;
                        self.status_line = "Cleared Baseline A snapshot.".into();
                    }
                    Err(err) => {
                        self.error_banner = Some(err);
                    }
                }
                self.push_ui_snapshot();
            }
            ListenCmd::SelectAgent(bin) => {
                self.state.selected_agent_bin = Some(bin);
                self.persist_state();
                self.push_ui_snapshot();
            }
            ListenCmd::RunAiMixAdvice(question) => {
                if self.ai_running {
                    return;
                }
                let trimmed = question.trim();
                if trimmed.is_empty() {
                    return;
                }
                let selected_bin = self.state.selected_agent_bin.as_deref().unwrap_or("claude");
                let agent = self
                    .detected_agents
                    .iter()
                    .find(|a| a.kind.binary_name() == selected_bin)
                    .or_else(|| self.detected_agents.first())
                    .cloned();
                let Some(agent) = agent else {
                    self.error_banner = Some(
                        "No local AI CLI (claude/codex/gemini/agy) found. Use COPY REPORT instead."
                            .into(),
                    );
                    self.push_ui_snapshot();
                    return;
                };

                // Refresh merged session right before building prompt so all buses are fresh.
                self.publish_ipc_and_ui(true);
                let full_prompt = build_mix_advisor_prompt_with_diff(
                    &self.last_session,
                    self.last_diff.as_ref(),
                    trimmed,
                );
                let cwd = self.session_dir.clone();
                let tx = self.ai_tx.clone();
                let cancel = Arc::clone(&self.ai_cancel);
                if let Some(handle) = self.ai_worker.take() {
                    let _ = handle.join();
                }
                self.ai_running = true;
                self.error_banner = None;
                self.status_line = format!("Asking {} about live mix...", agent.kind.label());
                self.push_ui_snapshot();

                match std::thread::Builder::new()
                    .name("maac-listen-ai".into())
                    .spawn(move || {
                        let res = run_cli_agent_prompt_cancellable(
                            &agent,
                            &cwd,
                            &full_prompt,
                            DEFAULT_CLI_AGENT_TIMEOUT,
                            Some(cancel.as_ref()),
                        )
                        .map(|(reply, _)| reply);
                        let _ = tx.send(AiReplyEvent { result: res });
                    }) {
                    Ok(handle) => {
                        self.ai_worker = Some(handle);
                    }
                    Err(e) => {
                        self.ai_running = false;
                        self.error_banner = Some(format!("Failed to spawn AI worker thread: {e}"));
                        self.push_ui_snapshot();
                    }
                }
            }
            ListenCmd::ClearError => {
                self.error_banner = None;
                self.push_ui_snapshot();
            }
            ListenCmd::Shutdown => {}
        }
    }

    fn persist_state(&self) {
        let _ = self
            .persist_slot
            .write_if_gen_unchanged(self.last_host_load_gen, self.state.to_json());
    }

    fn current_bus_snapshot(&self) -> BusTelemetrySnapshot {
        self.meter.snapshot(
            &self.state.bus_id,
            &self.state.bus_name,
            self.state.role,
            self.frozen_flag.load(Ordering::Relaxed),
            self.state.active_reference(),
        )
    }

    fn publish_ipc_and_ui(&mut self, force_ui: bool) {
        let own = self.current_bus_snapshot();
        let mut ipc_changed = false;
        match self.ipc_cache.publish_and_merge(&self.session_dir, &own) {
            Ok((session, peers_changed)) => {
                self.published_bus_id = Some(self.state.bus_id.clone());
                self.last_session = session;
                ipc_changed |= peers_changed;
            }
            Err(err) => {
                self.error_banner = Some(err);
                ipc_changed = true;
            }
        }
        if let Ok((loaded_baseline, baseline_changed)) =
            self.ipc_cache.load_baseline(&self.session_dir, None)
        {
            if baseline_changed {
                self.baseline = loaded_baseline;
                ipc_changed = true;
            }
        }
        let needs_update = force_ui || self.dirty_audio || self.dirty_ui || ipc_changed;
        if needs_update {
            self.last_diff = self
                .baseline
                .as_ref()
                .map(|base| compute_mix_diff(base, &self.last_session, None));
            self.write_ui_snapshot(own);
        }
    }

    fn push_ui_snapshot(&self) {
        let own = self.current_bus_snapshot();
        self.write_ui_snapshot(own);
    }

    fn write_ui_snapshot(&self, own: BusTelemetrySnapshot) {
        let snap = Arc::new(UiListenSnapshot {
            state: self.state.clone(),
            own,
            session: self.last_session.clone(),
            baseline: self.baseline.clone(),
            diff: self.last_diff.clone(),
            session_dir: self.session_dir.clone(),
            frozen: self.frozen_flag.load(Ordering::Relaxed),
            status_line: self.status_line.clone(),
            error_banner: self.error_banner.clone(),
            detected_agents: self.detected_agents.clone(),
            ai_running: self.ai_running,
            ai_last_reply: self.ai_last_reply.clone(),
        });
        if let Ok(mut g) = self.ui_snapshot.lock() {
            *g = snap;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use nih_plug::params::persist::PersistentField;

    use super::*;
    use crate::state::{current_instance_seq_for_test, reset_instance_seq_for_test, TEST_SEQ_LOCK};

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("maac_listen_coord_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_wav(path: &std::path::Path, rate: u32, seconds: usize) {
        let frames = rate as usize * seconds;
        let data_bytes = (frames * 4) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames {
            let s = ((2.0 * PI * 1000.0 * i as f64 / f64::from(rate)).sin() * 14000.0) as i16;
            wav.extend_from_slice(&s.to_le_bytes());
            wav.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, &wav).unwrap();
    }

    #[test]
    fn first_coordinator_instance_is_master_and_subsequent_are_bus_1_and_2() {
        let _seq_guard = TEST_SEQ_LOCK.write().unwrap();
        reset_instance_seq_for_test();

        // Placeholder snapshots must NEVER consume INSTANCE_SEQ.
        let _p1 = UiListenSnapshot::default();
        let _p2 = UiListenSnapshot::default();
        assert_eq!(current_instance_seq_for_test(), 0);

        let dir = temp_test_dir("master_seq");
        let c1 = ListenCoordinator::start_in_dir(Arc::new(PersistedListenSlot::new()), dir.clone());
        let c2 = ListenCoordinator::start_in_dir(Arc::new(PersistedListenSlot::new()), dir.clone());
        let c3 = ListenCoordinator::start_in_dir(Arc::new(PersistedListenSlot::new()), dir.clone());

        assert_eq!(current_instance_seq_for_test(), 3);
        assert_eq!(c1.snapshot().state.bus_name, "Master");
        assert_eq!(c1.snapshot().state.role, BusRole::Master);
        assert_eq!(c2.snapshot().state.bus_name, "Bus 1");
        assert_eq!(c2.snapshot().state.role, BusRole::Bus);
        assert_eq!(c3.snapshot().state.bus_name, "Bus 2");
        assert_eq!(c3.snapshot().state.role, BusRole::Bus);

        // Wait until all 3 workers publish to IPC and verify identities remain intact.
        assert!(wait_until(Duration::from_secs(3), || {
            c1.snapshot().session.buses.len() == 3
        }));
        assert_eq!(c1.snapshot().state.bus_name, "Master");
        assert_eq!(c1.snapshot().state.role, BusRole::Master);
        assert_eq!(c2.snapshot().state.bus_name, "Bus 1");
        assert_eq!(c3.snapshot().state.bus_name, "Bus 2");
        assert_eq!(current_instance_seq_for_test(), 3);

        drop(c1);
        drop(c2);
        drop(c3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_toctou_preserves_host_restored_state_never_overwrites() {
        let _seq_guard = TEST_SEQ_LOCK.read().unwrap();
        let dir = temp_test_dir("startup_toctou");
        let slot = Arc::new(PersistedListenSlot::new());

        let restored = ListenPluginState {
            version: 1,
            bus_id: "toctou-restored-vox".into(),
            bus_name: "Vocal Bus".into(),
            role: BusRole::Bus,
            reference_preset: ReferencePreset::AcousticBallad,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: Some("claude".into()),
        };
        let restored_json = restored.to_json();
        let hook_slot = Arc::clone(&slot);

        // Simulate the DAW host calling PersistentField::set() between the initial
        // read_snapshot() and the coordinator's default write-back.
        let coord =
            ListenCoordinator::start_in_dir_with_hook(Arc::clone(&slot), dir.clone(), move || {
                hook_slot.set(restored_json);
            });

        // Persisted slot must NEVER be clobbered with defaults.
        let saved_now = ListenPluginState::from_json(&slot.read_json()).expect("saved json valid");
        assert_eq!(saved_now.bus_id, "toctou-restored-vox");
        assert_eq!(saved_now.bus_name, "Vocal Bus");

        // Worker must immediately pick up the DAW-restored state on startup.
        assert!(
            wait_until(Duration::from_secs(3), || {
                let snap = coord.snapshot();
                let st = &snap.state;
                st.bus_id == "toctou-restored-vox"
                    && st.bus_name == "Vocal Bus"
                    && st.role == BusRole::Bus
                    && st.reference_preset == ReferencePreset::AcousticBallad
            }),
            "expected worker to restore host state, got: {:?}",
            coord.snapshot().state
        );

        drop(coord);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_bus_id_instances_get_distinct_ipc_files_and_survive_sibling_drop() {
        let _seq_guard = TEST_SEQ_LOCK.read().unwrap();
        let dir = temp_test_dir("dup_bus_id");

        let saved = ListenPluginState {
            version: 1,
            bus_id: "dup-track-bass".into(),
            bus_name: "Bass".into(),
            role: BusRole::Bus,
            reference_preset: ReferencePreset::None,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: None,
        };
        let saved_json = saved.to_json();

        // Instance A owns "dup-track-bass".
        let slot_a = Arc::new(PersistedListenSlot::new());
        slot_a.set(saved_json.clone());
        let coord_a = ListenCoordinator::start_in_dir(Arc::clone(&slot_a), dir.clone());

        // Instance B starts fresh and then receives a duplicated track chunk via host set().
        let slot_b = Arc::new(PersistedListenSlot::new());
        let coord_b = ListenCoordinator::start_in_dir(Arc::clone(&slot_b), dir.clone());
        slot_b.set(saved_json.clone());

        // Instance C starts with the exact same duplicated chunk already in its slot.
        let slot_c = Arc::new(PersistedListenSlot::new());
        slot_c.set(saved_json);
        let coord_c = ListenCoordinator::start_in_dir(Arc::clone(&slot_c), dir.clone());

        assert!(
            wait_until(Duration::from_secs(4), || {
                let sa = coord_a.snapshot();
                let sb = coord_b.snapshot();
                let sc = coord_c.snapshot();
                sa.session.buses.len() == 3
                    && sa.state.bus_id == "dup-track-bass"
                    && sb.state.bus_name == "Bass"
                    && sb.state.bus_id != sa.state.bus_id
                    && sc.state.bus_id != sa.state.bus_id
                    && sc.state.bus_id != sb.state.bus_id
            }),
            "expected 3 distinct live bus IDs, got a={:?}, b={:?}, c={:?}, session={}",
            coord_a.snapshot().state.bus_id,
            coord_b.snapshot().state.bus_id,
            coord_c.snapshot().state.bus_id,
            coord_a.snapshot().session.buses.len()
        );

        let id_b = coord_b.snapshot().state.bus_id.clone();
        assert_eq!(
            ListenPluginState::from_json(&slot_b.read_json())
                .expect("slot_b json")
                .bus_id,
            id_b,
            "disambiguated bus_id should be persisted back for future project saves"
        );

        // Dropping duplicated siblings must NOT delete Instance A's live IPC file.
        drop(coord_b);
        drop(coord_c);
        assert!(
            dir.join("buses").join("dup-track-bass.json").is_file(),
            "Instance A's bus file must survive sibling drops"
        );
        assert!(!dir.join("buses").join(format!("{id_b}.json")).exists());

        drop(coord_a);
        assert!(!dir.join("buses").join("dup-track-bass.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn async_load_reference_wav_does_not_block_worker_tap_queue_or_commands() {
        let _seq_guard = TEST_SEQ_LOCK.read().unwrap();
        let dir = temp_test_dir("async_ref_wav");
        let wav_path = dir.join("long_ref.wav");
        // 10 seconds @ 48 kHz gives realistic decoding/filtering work on the background thread.
        write_test_wav(&wav_path, 48_000, 10);

        let slot = Arc::new(PersistedListenSlot::new());
        let init_state = ListenPluginState {
            version: 1,
            bus_id: "async-ref-master".into(),
            bus_name: "Master".into(),
            role: BusRole::Master,
            reference_preset: ReferencePreset::None,
            custom_reference_path: None,
            custom_reference_profile: None,
            selected_agent_bin: None,
        };
        slot.set(init_state.to_json());
        let coord = ListenCoordinator::start_in_dir(Arc::clone(&slot), dir.clone());

        // Wait until worker is running before dispatching LoadReferenceWav.
        assert!(wait_until(Duration::from_secs(3), || {
            dir.join("buses").join("async-ref-master.json").is_file()
        }));

        coord.send(ListenCmd::LoadReferenceWav(wav_path.clone()));
        coord.send(ListenCmd::SetBusIdentity {
            name: "MixBus".into(),
            role: BusRole::Master,
        });
        let samples = [0.1f32; TAP_CHUNK_FRAMES];
        for i in 0..32u32 {
            let mut pkt = AudioTapPacket::from_slices(
                &samples,
                &samples,
                48_000,
                true,
                f64::from(i) * (TAP_CHUNK_FRAMES as f64 / 24_000.0),
                120.0,
                4,
                4,
            );
            while let Err(returned) = coord.tap_queue.push(pkt) {
                pkt = returned;
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        // Worker must drain tap_queue and process SetBusIdentity promptly without stalling on WAV analysis.
        assert!(
            wait_until(Duration::from_millis(500), || {
                coord.tap_queue.is_empty() && coord.snapshot().state.bus_name == "MixBus"
            }),
            "worker stalled while analyzing reference WAV"
        );

        // Background WAV analysis must eventually complete and activate CustomWav.
        assert!(
            wait_until(Duration::from_secs(10), || {
                let snap = coord.snapshot();
                let st = &snap.state;
                st.reference_preset == ReferencePreset::CustomWav
                    && st
                        .custom_reference_profile
                        .as_ref()
                        .is_some_and(|p| p.name == "long_ref")
            }),
            "expected async reference WAV to finish loading, status={:?}, err={:?}",
            coord.snapshot().status_line,
            coord.snapshot().error_banner
        );

        // Missing WAV should surface an error banner asynchronously without wedging the worker.
        coord.send(ListenCmd::LoadReferenceWav(dir.join("does_not_exist.wav")));
        assert!(wait_until(Duration::from_secs(3), || {
            coord.snapshot().error_banner.is_some()
        }));

        drop(coord);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_tap_packet_copies_exact_slice_without_tail_zeroing() {
        let left: Vec<f32> = (0..64).map(|i| i as f32 * 0.01).collect();
        let right: Vec<f32> = (0..64).map(|i| -(i as f32) * 0.01).collect();
        let pkt = AudioTapPacket::from_slices(&left, &right, 48_000, true, 1.5, 124.0, 4, 4);
        assert_eq!(pkt.frames(), 64);
        assert_eq!(pkt.left_samples(), left.as_slice());
        assert_eq!(pkt.right_samples(), right.as_slice());

        // Oversized slices clamp cleanly to TAP_CHUNK_FRAMES.
        let big = vec![0.25f32; TAP_CHUNK_FRAMES + 32];
        let clamped = AudioTapPacket::from_slices(&big, &big, 48_000, true, 0.0, 120.0, 4, 4);
        assert_eq!(clamped.frames(), TAP_CHUNK_FRAMES);
        assert_eq!(clamped.left_samples().len(), TAP_CHUNK_FRAMES);
    }
}
