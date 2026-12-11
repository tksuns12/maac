//! Lock-free audio tap queue, background streaming analyzer worker, multi-bus
//! IPC hub synchronization, reference WAV loading, and AI mixing advisor runner.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_queue::ArrayQueue;
use maac_workbench::agent::{detect_local_agents, run_cli_agent_prompt, DetectedAgent};
use maac_workbench::listen::{
    analyze_reference_wav, build_mix_advisor_prompt_with_diff, compute_mix_diff,
    default_listen_dir, format_mix_diff_markdown, format_mix_report_markdown,
    load_baseline_snapshot, publish_and_merge_session, remove_baseline_snapshot,
    remove_bus_snapshot, save_baseline_snapshot, BusRole, BusTelemetrySnapshot,
    MixBaselineSnapshot, MixDiffReport, MixSessionReport, ReferencePreset, StreamingMixMeter,
};

use crate::state::{ListenPluginState, PersistedListenSlot};

pub const TAP_CHUNK_FRAMES: usize = 512;
const TAP_QUEUE_CAPACITY: usize = 128;

/// Fixed-size stack-allocated audio chunk pushed from the real-time audio
/// thread into `ArrayQueue` with zero heap allocations.
pub struct AudioTapPacket {
    pub frames: usize,
    pub sample_rate: u32,
    pub playing: bool,
    pub start_beat_q: f64,
    pub bpm: f64,
    pub meter_num: u32,
    pub meter_den: u32,
    pub left: [f32; TAP_CHUNK_FRAMES],
    pub right: [f32; TAP_CHUNK_FRAMES],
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
            left: [0.0; TAP_CHUNK_FRAMES],
            right: [0.0; TAP_CHUNK_FRAMES],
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
            state: ListenPluginState::default(),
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

pub struct ListenCoordinator {
    pub tap_queue: Arc<ArrayQueue<AudioTapPacket>>,
    pub frozen_flag: Arc<AtomicBool>,
    cmd_tx: Sender<ListenCmd>,
    ui_snapshot: Arc<Mutex<UiListenSnapshot>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl ListenCoordinator {
    pub fn start(persist_slot: Arc<PersistedListenSlot>) -> Arc<Self> {
        Self::start_in_dir(persist_slot, default_listen_dir())
    }

    pub fn start_in_dir(persist_slot: Arc<PersistedListenSlot>, session_dir: PathBuf) -> Arc<Self> {
        if std::env::var_os("NIH_LOG").is_none() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        let tap_queue = Arc::new(ArrayQueue::new(TAP_QUEUE_CAPACITY));
        let frozen_flag = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let ui_snapshot = Arc::new(Mutex::new(UiListenSnapshot {
            session_dir: session_dir.clone(),
            ..UiListenSnapshot::default()
        }));

        let coord = Arc::new(Self {
            tap_queue: Arc::clone(&tap_queue),
            frozen_flag: Arc::clone(&frozen_flag),
            cmd_tx,
            ui_snapshot: Arc::clone(&ui_snapshot),
            worker: Mutex::new(None),
        });

        let w_queue = Arc::clone(&tap_queue);
        let w_frozen = Arc::clone(&frozen_flag);
        let w_ui = Arc::clone(&ui_snapshot);
        let w_persist = Arc::clone(&persist_slot);

        let handle = std::thread::Builder::new()
            .name("maac-listen-worker".into())
            .spawn(move || {
                let mut worker =
                    ListenWorker::new(cmd_rx, w_queue, w_frozen, w_ui, w_persist, session_dir);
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

    pub fn snapshot(&self) -> UiListenSnapshot {
        self.ui_snapshot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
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
    tap_queue: Arc<ArrayQueue<AudioTapPacket>>,
    frozen_flag: Arc<AtomicBool>,
    ui_snapshot: Arc<Mutex<UiListenSnapshot>>,
    persist_slot: Arc<PersistedListenSlot>,
    last_host_load_gen: u64,
    session_dir: PathBuf,

    state: ListenPluginState,
    meter: StreamingMixMeter,
    detected_agents: Vec<DetectedAgent>,
    ai_running: bool,
    ai_last_reply: Option<String>,
    status_line: String,
    error_banner: Option<String>,
    last_session: MixSessionReport,
    baseline: Option<MixBaselineSnapshot>,
    last_diff: Option<MixDiffReport>,
    dirty_audio: bool,
}

impl ListenWorker {
    fn new(
        cmd_rx: Receiver<ListenCmd>,
        tap_queue: Arc<ArrayQueue<AudioTapPacket>>,
        frozen_flag: Arc<AtomicBool>,
        ui_snapshot: Arc<Mutex<UiListenSnapshot>>,
        persist_slot: Arc<PersistedListenSlot>,
        session_dir: PathBuf,
    ) -> Self {
        let (ai_tx, ai_rx) = mpsc::channel();
        let detected_agents = detect_local_agents();
        let mut state = ListenPluginState::from_json(&persist_slot.read_json()).unwrap_or_default();
        if state.selected_agent_bin.is_none() {
            state.selected_agent_bin = detected_agents
                .first()
                .map(|a| a.kind.binary_name().to_owned());
        }
        let last_host_load_gen = persist_slot.host_load_generation();
        persist_slot.write_from_coordinator(state.to_json());

        Self {
            cmd_rx,
            ai_tx,
            ai_rx,
            tap_queue,
            frozen_flag,
            ui_snapshot,
            persist_slot,
            last_host_load_gen,
            session_dir,
            state,
            meter: StreamingMixMeter::new(48_000),
            detected_agents,
            ai_running: false,
            ai_last_reply: None,
            status_line: "Listening — transparent 0-latency tap active.".into(),
            error_banner: None,
            last_session: MixSessionReport::default(),
            baseline: None,
            last_diff: None,
            dirty_audio: false,
        }
    }

    fn run(&mut self) {
        self.publish_ipc_and_ui();
        let mut last_ui_tick = Instant::now();
        let mut last_ipc_tick = Instant::now();

        loop {
            // 1. Check DAW host state reloads (e.g., project open or preset switch).
            let gen = self.persist_slot.host_load_generation();
            if gen != self.last_host_load_gen {
                self.last_host_load_gen = gen;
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

            // 3. Drain AI mix advisor completions.
            while let Ok(ev) = self.ai_rx.try_recv() {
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
            }

            // 4. Drain lock-free audio tap queue.
            let frozen = self.frozen_flag.load(Ordering::Relaxed);
            let mut processed_packets = 0usize;
            while let Some(pkt) = self.tap_queue.pop() {
                processed_packets += 1;
                if !frozen && pkt.frames > 0 {
                    let frames = pkt.frames.min(TAP_CHUNK_FRAMES);
                    if pkt.sample_rate >= 8_000 && pkt.sample_rate != self.meter.sample_rate() {
                        self.meter.set_sample_rate(pkt.sample_rate);
                    }
                    self.meter.push_block(
                        &pkt.left[..frames],
                        &pkt.right[..frames],
                        pkt.playing,
                        pkt.start_beat_q,
                        pkt.bpm,
                        pkt.meter_num,
                        pkt.meter_den,
                    );
                    self.dirty_audio = true;
                }
                if processed_packets >= 64 {
                    break;
                }
            }

            // 5. Publish GUI snapshot (~25 Hz while audio flows, ~4 Hz idle).
            let now = Instant::now();
            let ui_interval = if self.dirty_audio {
                Duration::from_millis(40)
            } else {
                Duration::from_millis(220)
            };
            if now.duration_since(last_ui_tick) >= ui_interval {
                self.push_ui_snapshot();
                last_ui_tick = now;
            }

            // 6. Publish multi-bus IPC hub (~250 ms while active, ~1.5 s heartbeat when idle).
            let ipc_interval = if self.dirty_audio {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(1500)
            };
            if now.duration_since(last_ipc_tick) >= ipc_interval {
                self.publish_ipc_and_ui();
                self.dirty_audio = false;
                last_ipc_tick = now;
            }

            if processed_packets == 0 {
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        // Remove our bus file cleanly when the plugin unloads.
        remove_bus_snapshot(&self.session_dir, &self.state.bus_id);
    }

    fn reload_from_host_state(&mut self) {
        let prev_id = self.state.bus_id.clone();
        if let Some(loaded) = ListenPluginState::from_json(&self.persist_slot.read_json()) {
            if loaded.bus_id != prev_id {
                remove_bus_snapshot(&self.session_dir, &prev_id);
            }
            self.state = loaded;
            if self.state.selected_agent_bin.is_none() {
                self.state.selected_agent_bin = self
                    .detected_agents
                    .first()
                    .map(|a| a.kind.binary_name().to_owned());
            }
            self.status_line = format!(
                "Restored {} ({}) from DAW project state.",
                self.state.bus_name,
                self.state.role.label()
            );
            self.publish_ipc_and_ui();
        }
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
                self.publish_ipc_and_ui();
            }
            ListenCmd::SetReferencePreset(preset) => {
                self.state.reference_preset = preset;
                self.persist_state();
                self.status_line = format!("Reference target: {}", preset.label());
                self.publish_ipc_and_ui();
            }
            ListenCmd::LoadReferenceWav(path) => match analyze_reference_wav(&path) {
                Ok(profile) => {
                    self.status_line = format!(
                        "Loaded reference '{}' ({:.1} LUFS, {:.1} dB crest).",
                        profile.name, profile.target_lufs, profile.target_crest_db
                    );
                    self.state.custom_reference_path = Some(path);
                    self.state.custom_reference_profile = Some(profile);
                    self.state.reference_preset = ReferencePreset::CustomWav;
                    self.error_banner = None;
                    self.persist_state();
                    self.publish_ipc_and_ui();
                }
                Err(err) => {
                    self.error_banner = Some(err);
                    self.push_ui_snapshot();
                }
            },
            ListenCmd::SetFrozen(frozen) => {
                self.frozen_flag.store(frozen, Ordering::Relaxed);
                self.status_line = if frozen {
                    "Frozen — holding current mix measurements.".into()
                } else {
                    "Live metering resumed.".into()
                };
                self.publish_ipc_and_ui();
            }
            ListenCmd::ResetMeters => {
                self.meter.reset();
                self.status_line = "Meters & bar history reset.".into();
                self.publish_ipc_and_ui();
            }
            ListenCmd::SaveBaseline => {
                self.publish_ipc_and_ui();
                match save_baseline_snapshot(&self.session_dir, None, &self.last_session) {
                    Ok((_, snap)) => {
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
                self.publish_ipc_and_ui();
                let full_prompt = build_mix_advisor_prompt_with_diff(
                    &self.last_session,
                    self.last_diff.as_ref(),
                    trimmed,
                );
                let cwd = self.session_dir.clone();
                let tx = self.ai_tx.clone();
                self.ai_running = true;
                self.error_banner = None;
                self.status_line = format!("Asking {} about live mix...", agent.kind.label());
                self.push_ui_snapshot();

                std::thread::spawn(move || {
                    let res =
                        run_cli_agent_prompt(&agent, &cwd, &full_prompt).map(|(reply, _)| reply);
                    let _ = tx.send(AiReplyEvent { result: res });
                });
            }
            ListenCmd::ClearError => {
                self.error_banner = None;
                self.push_ui_snapshot();
            }
            ListenCmd::Shutdown => {}
        }
    }

    fn persist_state(&self) {
        self.persist_slot
            .write_from_coordinator(self.state.to_json());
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

    fn publish_ipc_and_ui(&mut self) {
        let own = self.current_bus_snapshot();
        match publish_and_merge_session(&self.session_dir, &own) {
            Ok(session) => {
                self.last_session = session;
            }
            Err(err) => {
                self.error_banner = Some(err);
            }
        }
        if let Ok(loaded_baseline) = load_baseline_snapshot(&self.session_dir, None) {
            self.baseline = loaded_baseline;
        }
        self.last_diff = self
            .baseline
            .as_ref()
            .map(|base| compute_mix_diff(base, &self.last_session, None));
        self.write_ui_snapshot(own);
    }

    fn push_ui_snapshot(&self) {
        let own = self.current_bus_snapshot();
        self.write_ui_snapshot(own);
    }

    fn write_ui_snapshot(&self, own: BusTelemetrySnapshot) {
        let snap = UiListenSnapshot {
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
        };
        if let Ok(mut g) = self.ui_snapshot.lock() {
            *g = snap;
        }
    }
}
