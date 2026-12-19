//! Tactile studio-hardware `egui` interface (780x520) for `MaaC Arranger`.
//!
//! Designed as a compact DAW instrument utility rather than a dashboard:
//! - Warm matte graphite chassis (`#18181a`), recessed display wells (`#111113`),
//!   single warm studio-amber accent (`#e68639`), and macOS native SF Pro / SF Mono fonts.
//! - Zero emojis or generic stock sliders: custom vector icons, segmented hardware switches,
//!   flat recessed dB fader, 14-segment stereo LED meter, and live custom-painted miniature
//!   MIDI piano-roll clips per track that drag directly onto DAW timelines.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use maac::articulation::{all_articulation_maps, ArticulationMap, TrackArticulationBinding};
use maac_workbench::code_view::DiffLineKind;
use nih_plug::prelude::*;
use nih_plug_egui::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText,
    Sense, Stroke, StrokeKind, Vec2,
};
use nih_plug_egui::{create_egui_editor, EguiState};

use crate::coordinator::{
    AbReviewUi, CoordinatorCmd, LiveUiTelemetry, PluginCoordinator, TrackClipPreview, UiSnapshot,
};
use crate::drag_out::start_native_file_drag;
use crate::MaacArrangerParams;

// Warm matte studio-hardware palette (Ableton / Teenage Engineering / SSL inspired).
const CHASSIS: Color32 = Color32::from_rgb(24, 24, 27);
const BAR_BG: Color32 = Color32::from_rgb(30, 30, 34);
const WELL_BG: Color32 = Color32::from_rgb(16, 16, 19);
const ROW_EVEN: Color32 = Color32::from_rgb(27, 27, 31);
const ROW_ODD: Color32 = Color32::from_rgb(23, 23, 26);
const KEYCAP: Color32 = Color32::from_rgb(39, 39, 44);
const KEYCAP_HOVER: Color32 = Color32::from_rgb(49, 49, 56);
const HAIRLINE: Color32 = Color32::from_rgb(45, 45, 51);
const HAIRLINE_SOFT: Color32 = Color32::from_rgb(35, 35, 40);

const TEXT_HI: Color32 = Color32::from_rgb(236, 235, 232);
const TEXT_MID: Color32 = Color32::from_rgb(158, 158, 165);
const TEXT_LO: Color32 = Color32::from_rgb(104, 104, 112);

const AMBER: Color32 = Color32::from_rgb(230, 134, 57);
const RED: Color32 = Color32::from_rgb(217, 78, 78);
const GREEN: Color32 = Color32::from_rgb(83, 181, 122);

// Muted earthy studio lane colors (cohesive, never neon).
const LANE_COLORS: [Color32; 7] = [
    Color32::from_rgb(217, 119, 66),  // terracotta
    Color32::from_rgb(207, 160, 68),  // ochre
    Color32::from_rgb(94, 168, 126),  // sage
    Color32::from_rgb(92, 142, 196),  // slate blue
    Color32::from_rgb(196, 102, 123), // dusty rose
    Color32::from_rgb(84, 158, 155),  // muted teal
    Color32::from_rgb(158, 149, 124), // warm sand
];

#[derive(Clone, Debug, Eq, PartialEq)]
enum DialogNotice {
    Clear,
    Set(String),
}

struct DialogOpenGuard(Arc<AtomicBool>);

impl Drop for DialogOpenGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Runs OS file dialogs off the `baseview`/`egui` frame callback so modal
/// panels (`NSOpenPanel`/`NSSavePanel` on macOS, `IFileDialog` on Windows,
/// `xdg-desktop-portal` on Linux) never execute while `baseview`'s
/// `window_handler` `RefCell` is mutably borrowed.
///
/// On macOS, calling `rfd::FileDialog` (v0.15.4) from a spawned thread
/// dispatches `NSOpenPanel`/`NSSavePanel` onto the main GCD queue via
/// `dispatch2::run_on_main`, which runs on the main runloop only after
/// `baseview::WindowState::trigger_frame()` has returned and released its
/// `RefCell` borrow. On Windows and Linux, the dialog runs directly on the
/// background thread without blocking or re-entering the plugin UI thread.
struct FileDialogDispatcher {
    in_flight: Arc<AtomicBool>,
    notices: Arc<Mutex<VecDeque<DialogNotice>>>,
}

impl Default for FileDialogDispatcher {
    fn default() -> Self {
        Self {
            in_flight: Arc::new(AtomicBool::new(false)),
            notices: Arc::new(Mutex::new(VecDeque::new())),
        }
    }
}

impl FileDialogDispatcher {
    #[cfg(test)]
    fn is_open(&self) -> bool {
        self.in_flight.load(Ordering::Acquire)
    }

    /// Spawn a background worker to run `run_dialog` and, if a path is chosen,
    /// pass it to `on_pick`. Returns `false` if another dialog is already in
    /// flight or if the worker thread could not be spawned.
    fn launch<D, H>(&self, egui_ctx: Option<egui::Context>, run_dialog: D, on_pick: H) -> bool
    where
        D: FnOnce() -> Option<PathBuf> + Send + 'static,
        H: FnOnce(PathBuf) -> Option<DialogNotice> + Send + 'static,
    {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }

        let guard = DialogOpenGuard(Arc::clone(&self.in_flight));
        let notices = Arc::clone(&self.notices);

        let spawn_res = std::thread::Builder::new()
            .name("maac-file-dialog".into())
            .spawn(move || {
                // Guarantees `in_flight` resets to `false` on normal return or unwind.
                let _guard = guard;
                let dialog_result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_dialog));
                let notice =
                    match dialog_result {
                        Ok(Some(path)) => match std::panic::catch_unwind(
                            std::panic::AssertUnwindSafe(move || on_pick(path)),
                        ) {
                            Ok(n) => n,
                            Err(_) => {
                                log::error!("file dialog result handler panicked");
                                Some(DialogNotice::Set("File action failed unexpectedly.".into()))
                            }
                        },
                        Ok(None) => None,
                        Err(_) => {
                            log::error!("OS file dialog panicked on background thread");
                            Some(DialogNotice::Set(
                                "File dialog is unavailable in this host environment.".into(),
                            ))
                        }
                    };

                if let Some(update) = notice {
                    if let Ok(mut q) = notices.lock() {
                        q.push_back(update);
                    }
                }
                if let Some(ctx) = egui_ctx {
                    ctx.request_repaint();
                }
            });

        match spawn_res {
            Ok(_) => true,
            Err(err) => {
                // `spawn` dropped the closure (and `guard`) before returning `Err`,
                // so `in_flight` has already been reset to `false`.
                log::error!("failed to spawn file dialog thread: {err}");
                if let Ok(mut q) = self.notices.lock() {
                    q.push_back(DialogNotice::Set(format!("Cannot open file dialog: {err}")));
                }
                false
            }
        }
    }

    fn apply_pending_notices(&self, local_notice: &mut Option<String>) {
        if let Ok(mut q) = self.notices.lock() {
            while let Some(update) = q.pop_front() {
                match update {
                    DialogNotice::Clear => *local_notice = None,
                    DialogNotice::Set(msg) => *local_notice = Some(msg),
                }
            }
        }
    }
}

struct EditorUiState {
    prompt_text: String,
    show_diff: bool,
    show_ai_reply: bool,
    local_notice: Option<String>,
    selected_agent_idx: usize,
    file_dialogs: FileDialogDispatcher,
    cached_artic_ver: u64,
    cached_artic_maps: Arc<Vec<ArticulationMap>>,
    pending_agent_selection: Option<usize>,
}

impl Default for EditorUiState {
    fn default() -> Self {
        Self {
            prompt_text: String::new(),
            show_diff: false,
            show_ai_reply: true,
            local_notice: None,
            selected_agent_idx: 0,
            file_dialogs: FileDialogDispatcher::default(),
            cached_artic_ver: u64::MAX,
            cached_artic_maps: Arc::new(Vec::new()),
            pending_agent_selection: None,
        }
    }
}

impl EditorUiState {
    fn select_agent(&mut self, idx: usize) {
        self.selected_agent_idx = idx;
        self.pending_agent_selection = Some(idx);
    }

    fn sync_selected_agent(
        &mut self,
        snap_selected_bin: Option<&str>,
        detected_agents: &[maac_workbench::agent::DetectedAgent],
    ) {
        let snap_pos = snap_selected_bin.and_then(|pref| {
            detected_agents
                .iter()
                .position(|a| a.kind.binary_name() == pref)
        });
        if let Some(pending) = self.pending_agent_selection {
            if pending >= detected_agents.len() {
                self.pending_agent_selection = None;
            } else if snap_pos == Some(pending) {
                self.pending_agent_selection = None;
                self.selected_agent_idx = pending;
            }
        } else if let Some(pos) = snap_pos {
            self.selected_agent_idx = pos;
        }
        if self.selected_agent_idx >= detected_agents.len() {
            self.selected_agent_idx = 0;
        }
    }
}

pub fn create_editor(
    params: Arc<MaacArrangerParams>,
    coordinator: Arc<PluginCoordinator>,
    editor_state: Arc<EguiState>,
) -> Option<Box<dyn Editor>> {
    create_egui_editor(
        editor_state,
        EditorUiState::default(),
        |egui_ctx, _| {
            install_studio_fonts(egui_ctx);
            apply_hardware_theme(egui_ctx);
        },
        move |egui_ctx, setter, ui_state| {
            ui_state
                .file_dialogs
                .apply_pending_notices(&mut ui_state.local_notice);

            let snap = coordinator.snapshot_arc();
            let live = coordinator.live_telemetry(snap.capture_note_count);
            let active_ui = live.host_playing
                || live.capture_armed
                || snap.ai_running
                || live.peak_l > 1e-4
                || live.peak_r > 1e-4;
            let repaint_ms = if active_ui { 40 } else { 200 };
            egui_ctx.request_repaint_after(std::time::Duration::from_millis(repaint_ms));

            ui_state.sync_selected_agent(
                snap.session.selected_agent_bin.as_deref(),
                &snap.detected_agents,
            );

            // Accept dropped `.maac` or `.mid` files anywhere on the plugin window.
            let dropped: Vec<PathBuf> = egui_ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });
            for path in dropped {
                if crate::drag_out::is_own_drag_out_path(&path) {
                    continue;
                }
                match path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("maac") => {
                        coordinator.send(CoordinatorCmd::OpenFile(path));
                        ui_state.local_notice = None;
                    }
                    Some("mid" | "midi") => {
                        coordinator.send(CoordinatorCmd::ImportMidiFile(path));
                        ui_state.local_notice = None;
                    }
                    Some("json") => {
                        coordinator.send(CoordinatorCmd::LoadArticulationMapFile(path));
                        ui_state.local_notice = None;
                    }
                    _ => {
                        ui_state.local_notice =
                            Some("Drop a .maac, .mid, or .maac-artic.json file.".into());
                    }
                }
            }

            // 1. Top Hardware Console Bar
            egui::TopBottomPanel::top("top_console")
                .exact_height(46.0)
                .frame(
                    egui::Frame::new()
                        .fill(BAR_BG)
                        .inner_margin(Margin::symmetric(14, 0)),
                )
                .show(egui_ctx, |ui| {
                    render_top_console(ui, &snap, &live, &params, setter, &coordinator, ui_state);
                    draw_bottom_hairline(ui, HAIRLINE);
                });

            // 2. Capture & Export Utility Strip
            egui::TopBottomPanel::top("utility_strip")
                .exact_height(34.0)
                .frame(
                    egui::Frame::new()
                        .fill(CHASSIS)
                        .inner_margin(Margin::symmetric(14, 0)),
                )
                .show(egui_ctx, |ui| {
                    render_utility_strip(ui, &snap, &live, &coordinator, ui_state);
                    draw_bottom_hairline(ui, HAIRLINE_SOFT);
                });

            // 3. Bottom Command Console + Quiet Status Rail
            egui::TopBottomPanel::bottom("bottom_console")
                .frame(egui::Frame::new().fill(BAR_BG).inner_margin(Margin {
                    left: 14,
                    right: 14,
                    top: 8,
                    bottom: 7,
                }))
                .show(egui_ctx, |ui| {
                    draw_top_hairline(ui, HAIRLINE);
                    render_bottom_console(ui, &snap, &live, &coordinator, ui_state);
                });

            // 4. Center Track Clips Deck (fills all remaining space cleanly)
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(CHASSIS).inner_margin(Margin {
                    left: 14,
                    right: 14,
                    top: 8,
                    bottom: 6,
                }))
                .show(egui_ctx, |ui| {
                    if let Some(ab) = &snap.ab_review {
                        render_ab_strip(ui, ab, &coordinator, ui_state);
                        ui.add_space(6.0);
                    }

                    if let Some(err) = &snap.compile_error {
                        render_error_strip(ui, err);
                        ui.add_space(6.0);
                    }

                    render_track_deck(ui, &snap, &live, &coordinator, ui_state);
                });
        },
    )
}

fn render_top_console(
    ui: &mut egui::Ui,
    snap: &UiSnapshot,
    live: &LiveUiTelemetry,
    params: &Arc<MaacArrangerParams>,
    setter: &ParamSetter,
    coord: &Arc<PluginCoordinator>,
    ui_state: &EditorUiState,
) {
    ui.centered_and_justified(|ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;

            // Geometric 3-bar studio logo mark + wordmark
            paint_logo_mark(ui);
            ui.label(
                RichText::new("MAAC")
                    .strong()
                    .size(12.5)
                    .color(TEXT_HI),
            );
            ui.add_space(2.0);
            paint_v_divider(ui, 16.0);
            ui.add_space(2.0);

            // Recessed score file indicator (fixed 22px height, never stretches)
            let file_label = snap
                .entry_path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| snap.title.clone());
            let (file_rect, file_resp) =
                ui.allocate_exact_size(vec2(106.0, 22.0), Sense::hover());
            {
                let p = ui.painter();
                p.rect_filled(file_rect, 3.0, WELL_BG);
                p.rect_stroke(
                    file_rect,
                    3.0,
                    Stroke::new(1.0_f32, HAIRLINE),
                    StrokeKind::Inside,
                );
                let clipped = if file_label.chars().count() > 14 {
                    format!("{}…", file_label.chars().take(13).collect::<String>())
                } else {
                    file_label.clone()
                };
                p.text(
                    pos2(file_rect.left() + 8.0, file_rect.center().y),
                    Align2::LEFT_CENTER,
                    clipped,
                    FontId::monospace(11.0),
                    TEXT_HI,
                );
            }
            if let Some(p) = &snap.entry_path {
                file_resp.on_hover_text(p.display().to_string());
            }

            if flat_button(ui, "Open", false, 44.0).clicked() {
                let coord = Arc::clone(coord);
                ui_state.file_dialogs.launch(
                    Some(ui.ctx().clone()),
                    || {
                        rfd::FileDialog::new()
                            .add_filter("MaaC Score", &["maac"])
                            .pick_file()
                    },
                    move |path| {
                        coord.send(CoordinatorCmd::OpenFile(path));
                        Some(DialogNotice::Clear)
                    },
                );
            }
            if flat_button(ui, "New", false, 40.0).clicked() {
                let coord = Arc::clone(coord);
                ui_state.file_dialogs.launch(
                    Some(ui.ctx().clone()),
                    || {
                        rfd::FileDialog::new()
                            .add_filter("MaaC Score", &["maac"])
                            .set_file_name("arrangement.maac")
                            .save_file()
                    },
                    move |path| {
                        coord.send(CoordinatorCmd::NewStarterFile(path));
                        Some(DialogNotice::Clear)
                    },
                );
            }

            // Right side: Tempo LCD + Audio Preview fader + 14-seg LED meter + Watch LED
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 7.0;

                // Watch / Status LED indicator (minimal dot + micro-label)
                let (led_col, led_lbl, tip) = if snap.compile_error.is_some() {
                    (RED, "ERR", "Compile error — previous audio remains active")
                } else if snap.ai_running {
                    (AMBER, "BUSY", "AI agent running on project")
                } else if snap.using_embedded_snapshot {
                    (
                        AMBER,
                        "BACKUP",
                        "Disk .maac not found — playing embedded DAW snapshot",
                    )
                } else if snap.watcher_active {
                    (GREEN, "LIVE", "Watching .maac on disk for live reloads")
                } else {
                    (TEXT_LO, "IDLE", "Open or create a .maac file")
                };
                let (led_rect, led_resp) =
                    ui.allocate_exact_size(vec2(46.0, 20.0), Sense::hover());
                let p = ui.painter();
                p.circle_filled(
                    pos2(led_rect.left() + 6.0, led_rect.center().y),
                    3.0,
                    led_col,
                );
                p.text(
                    pos2(led_rect.left() + 14.0, led_rect.center().y),
                    Align2::LEFT_CENTER,
                    led_lbl,
                    FontId::monospace(9.5),
                    if led_col == TEXT_LO { TEXT_LO } else { TEXT_MID },
                );
                led_resp.on_hover_text(tip);

                // 14-segment stereo LED peak meter
                paint_led_meter(ui, live.peak_l, live.peak_r);

                // Flat recessed dB gain fader bar (replaces stock egui ball slider).
                // Open one DAW automation/undo gesture per drag (`drag_started`..`drag_stopped`)
                // instead of emitting begin/end on every frame.
                let cur_db = util::gain_to_db(params.preview_gain.value()).clamp(-48.0, 6.0);
                let (new_db, fader_resp) =
                    flat_gain_fader(ui, cur_db, params.audio_preview.value());
                let is_drag = fader_resp.drag_started()
                    || fader_resp.dragged()
                    || fader_resp.drag_stopped();
                if fader_resp.drag_started() {
                    setter.begin_set_parameter(&params.preview_gain);
                }
                if is_drag {
                    if let Some(db) = new_db {
                        let norm = params
                            .preview_gain
                            .preview_normalized(util::db_to_gain(db));
                        setter.set_parameter_normalized(&params.preview_gain, norm);
                    }
                } else if fader_resp.double_clicked() || fader_resp.clicked() {
                    if let Some(db) = new_db {
                        let norm = params
                            .preview_gain
                            .preview_normalized(util::db_to_gain(db));
                        setter.begin_set_parameter(&params.preview_gain);
                        setter.set_parameter_normalized(&params.preview_gain, norm);
                        setter.end_set_parameter(&params.preview_gain);
                    }
                }
                if fader_resp.drag_stopped() {
                    setter.end_set_parameter(&params.preview_gain);
                }

                // Audio preview monitor hardware LED switch
                let preview_on = params.audio_preview.value();
                if led_toggle_pad(ui, "MON", preview_on, AMBER, 50.0)
                    .on_hover_text(
                        "Toggle built-in MaaC stereo audio preview (turn off when routing MIDI Out to external synths)",
                    )
                    .clicked()
                {
                    setter.begin_set_parameter(&params.audio_preview);
                    setter.set_parameter(&params.audio_preview, !preview_on);
                    setter.end_set_parameter(&params.audio_preview);
                }

                paint_v_divider(ui, 16.0);

                // Sync BPM -> file button
                if flat_button(ui, "Sync", false, 40.0)
                    .on_hover_text("Write host DAW BPM permanently into the .maac file via Protocol-2")
                    .clicked()
                {
                    coord.send(CoordinatorCmd::SyncBpmToFile);
                }

                // Segmented DAW | SCORE clock switch + recessed BPM LCD readout
                let follow = params.follow_daw_tempo.value();
                if let Some(choice) = segmented_switch(
                    ui,
                    &["DAW", "SCR"],
                    if follow { 0 } else { 1 },
                    34.0,
                ) {
                    let next = choice == 0;
                    if next != follow {
                        setter.begin_set_parameter(&params.follow_daw_tempo);
                        setter.set_parameter(&params.follow_daw_tempo, next);
                        setter.end_set_parameter(&params.follow_daw_tempo);
                    }
                }

                let shown_bpm = if follow {
                    live.host_bpm
                } else {
                    snap.authored_bpm
                };
                let (bpm_rect, _) = ui.allocate_exact_size(vec2(52.0, 22.0), Sense::hover());
                {
                    let p = ui.painter();
                    p.rect_filled(bpm_rect, 3.0, WELL_BG);
                    p.rect_stroke(
                        bpm_rect,
                        3.0,
                        Stroke::new(1.0_f32, HAIRLINE),
                        StrokeKind::Inside,
                    );
                    p.text(
                        bpm_rect.center(),
                        Align2::CENTER_CENTER,
                        format!("{shown_bpm:.1}"),
                        FontId::monospace(11.0),
                        if follow { AMBER } else { TEXT_HI },
                    );
                }
            });
        });
    });
}

fn render_utility_strip(
    ui: &mut egui::Ui,
    snap: &UiSnapshot,
    live: &LiveUiTelemetry,
    coord: &Arc<PluginCoordinator>,
    ui_state: &mut EditorUiState,
) {
    ui.centered_and_justified(|ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            // Tactile REC MELODY hardware button
            let (rec_rect, rec_resp) = ui.allocate_exact_size(
                vec2(if live.capture_armed { 142.0 } else { 126.0 }, 22.0),
                Sense::click(),
            );
            {
                let p = ui.painter();
                let bg = if live.capture_armed {
                    RED
                } else if rec_resp.hovered() {
                    KEYCAP_HOVER
                } else {
                    KEYCAP
                };
                let stroke_col = if live.capture_armed { RED } else { HAIRLINE };
                p.rect_filled(rec_rect, 3.0, bg);
                p.rect_stroke(
                    rec_rect,
                    3.0,
                    Stroke::new(1.0_f32, stroke_col),
                    StrokeKind::Inside,
                );
                let icon_c = pos2(rec_rect.left() + 12.0, rec_rect.center().y);
                if live.capture_armed {
                    p.rect_filled(
                        Rect::from_center_size(icon_c, vec2(6.5, 6.5)),
                        1.0,
                        Color32::WHITE,
                    );
                    p.text(
                        pos2(rec_rect.left() + 22.0, rec_rect.center().y),
                        Align2::LEFT_CENTER,
                        format!("STOP & SAVE ({})", live.capture_note_count),
                        FontId::proportional(10.5),
                        Color32::WHITE,
                    );
                } else {
                    p.circle_filled(icon_c, 3.5, RED);
                    p.text(
                        pos2(rec_rect.left() + 22.0, rec_rect.center().y),
                        Align2::LEFT_CENTER,
                        "CAPTURE MELODY",
                        FontId::proportional(10.5),
                        TEXT_HI,
                    );
                }
            }
            if rec_resp
                .on_hover_text(
                    "Record incoming DAW MIDI notes directly into a locked melody track in .maac",
                )
                .clicked()
            {
                if live.capture_armed {
                    coord.send(CoordinatorCmd::StopCaptureAndSave);
                } else {
                    coord.send(CoordinatorCmd::StartCapture);
                }
            }

            // Segmented quantize grid switch
            ui.label(RichText::new("GRID").size(9.5).color(TEXT_LO));
            let grid_idx = match snap.session.capture_grid_subdiv {
                4 => 0,
                2 => 1,
                _ => 2,
            };
            if let Some(choice) = segmented_switch(ui, &["1/16", "1/8", "RAW"], grid_idx, 34.0) {
                let subdiv = match choice {
                    0 => 4,
                    1 => 2,
                    _ => 48,
                };
                coord.send(CoordinatorCmd::SetCaptureGrid(subdiv));
            }

            // Protected melody lock chip (with custom vector padlock)
            if let Some((node_id, _)) = &snap.session.protected_melody {
                paint_v_divider(ui, 14.0);
                let (l_rect, l_resp) = ui.allocate_exact_size(vec2(98.0, 20.0), Sense::click());
                let p = ui.painter();
                p.rect_filled(l_rect, 3.0, WELL_BG);
                p.rect_stroke(
                    l_rect,
                    3.0,
                    Stroke::new(1.0_f32, AMBER.linear_multiply(0.55)),
                    StrokeKind::Inside,
                );
                paint_lock_icon(
                    p,
                    Rect::from_min_size(
                        pos2(l_rect.left() + 6.0, l_rect.top() + 4.0),
                        vec2(10.0, 12.0),
                    ),
                    AMBER,
                );
                p.text(
                    pos2(l_rect.left() + 20.0, l_rect.center().y),
                    Align2::LEFT_CENTER,
                    node_id,
                    FontId::monospace(10.5),
                    AMBER,
                );
                p.text(
                    pos2(l_rect.right() - 8.0, l_rect.center().y),
                    Align2::CENTER_CENTER,
                    "x",
                    FontId::monospace(10.0),
                    TEXT_LO,
                );
                if l_resp
                    .on_hover_text("Locked melody track — click to unlock")
                    .clicked()
                {
                    coord.send(CoordinatorCmd::ClearMelodyLock);
                }
            }

            // Right side: Import .mid + Protect toggle + Drag All MIDI + Export .mid
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                if !snap.tracks.is_empty() {
                    if flat_button(ui, "Export .mid", false, 70.0)
                        .on_hover_text("Save all tracks as a Format 1 multi-track MIDI file")
                        .clicked()
                    {
                        save_midi_with_dialog(ui.ctx(), coord, None, &snap.title, ui_state);
                    }

                    // Tactile DRAG ALL handle with 6-dot vector grip
                    let (d_rect, d_resp) =
                        ui.allocate_exact_size(vec2(84.0, 22.0), Sense::click_and_drag());
                    {
                        let p = ui.painter();
                        let hovered = d_resp.hovered();
                        p.rect_filled(d_rect, 3.0, if hovered { KEYCAP_HOVER } else { KEYCAP });
                        p.rect_stroke(
                            d_rect,
                            3.0,
                            Stroke::new(1.0_f32, if hovered { AMBER } else { HAIRLINE }),
                            StrokeKind::Inside,
                        );
                        paint_drag_grip(
                            p,
                            Rect::from_min_size(
                                pos2(d_rect.left() + 8.0, d_rect.top() + 5.0),
                                vec2(8.0, 12.0),
                            ),
                            if hovered { AMBER } else { TEXT_MID },
                        );
                        p.text(
                            pos2(d_rect.left() + 22.0, d_rect.center().y),
                            Align2::LEFT_CENTER,
                            "DRAG ALL",
                            FontId::proportional(10.0),
                            if hovered { TEXT_HI } else { TEXT_MID },
                        );
                    }
                    if d_resp.drag_started() {
                        trigger_drag_out(coord, None, ui_state);
                    }
                    d_resp.on_hover_text("Drag directly onto your DAW timeline (all tracks)");
                }

                if flat_button(ui, "Import .mid", false, 70.0)
                    .on_hover_text("Import a Standard MIDI File (.mid) into a new .maac score")
                    .clicked()
                {
                    let coord = Arc::clone(coord);
                    ui_state.file_dialogs.launch(
                        Some(ui.ctx().clone()),
                        || {
                            rfd::FileDialog::new()
                                .add_filter("MIDI File", &["mid", "midi"])
                                .pick_file()
                        },
                        move |path| {
                            coord.send(CoordinatorCmd::ImportMidiFile(path));
                            Some(DialogNotice::Clear)
                        },
                    );
                }

                let guard_on = snap.session.protect_melody_on_ai;
                if led_toggle_pad(ui, "GUARD", guard_on, AMBER, 62.0)
                    .on_hover_text("Instruct AI to preserve locked melody notes and warn on edits")
                    .clicked()
                {
                    coord.send(CoordinatorCmd::SetProtectMelodyOnAi(!guard_on));
                }

                let expr_on = snap.session.emit_midi_expression;
                if led_toggle_pad(ui, "EXPR", expr_on, GREEN, 56.0)
                    .on_hover_text(
                        "Emit MIDI expression curves (CC1 Dynamics, CC11 Expression, CC74 Timbre, 14-bit Pitch Bend) to live MIDI Out and exported .mid files",
                    )
                    .clicked()
                {
                    coord.send(CoordinatorCmd::SetEmitMidiExpression(!expr_on));
                }
            });
        });
    });
}

fn render_ab_strip(
    ui: &mut egui::Ui,
    ab: &AbReviewUi,
    coord: &Arc<PluginCoordinator>,
    ui_state: &mut EditorUiState,
) {
    let melody_warn = ab.melody_guard.warning_badge();
    let accent = if melody_warn.is_some() { RED } else { AMBER };

    egui::Frame::new()
        .fill(BAR_BG)
        .stroke(Stroke::new(1.0_f32, accent.linear_multiply(0.65)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 7.0;

                if let Some(choice) = segmented_switch(
                    ui,
                    &["A  BEFORE", "B  AFTER"],
                    if ab.showing_after { 1 } else { 0 },
                    68.0,
                ) {
                    coord.send(CoordinatorCmd::SetAbVariant(choice == 1));
                }

                ui.label(
                    RichText::new(&ab.summary)
                        .monospace()
                        .size(10.5)
                        .color(TEXT_MID),
                );

                if let Some(warn) = &melody_warn {
                    egui::Frame::new()
                        .fill(RED.linear_multiply(0.18))
                        .stroke(Stroke::new(1.0_f32, RED.linear_multiply(0.8)))
                        .corner_radius(CornerRadius::same(3))
                        .inner_margin(Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            let clean = warn.trim_start_matches("⚠ ");
                            ui.label(RichText::new(clean).size(10.0).color(RED));
                        });
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if flat_button(ui, "Revert", false, 52.0).clicked() {
                        coord.send(CoordinatorCmd::RejectAb);
                    }
                    if accent_button(ui, "Accept", GREEN, 54.0).clicked() {
                        coord.send(CoordinatorCmd::AcceptAb);
                    }
                    if flat_button(
                        ui,
                        if ui_state.show_diff { "Hide" } else { "Diff" },
                        ui_state.show_diff,
                        42.0,
                    )
                    .clicked()
                    {
                        ui_state.show_diff = !ui_state.show_diff;
                    }
                });
            });

            if ui_state.show_diff && !ab.diff.hunks.is_empty() {
                ui.add_space(5.0);
                egui::Frame::new()
                    .fill(WELL_BG)
                    .stroke(Stroke::new(1.0_f32, HAIRLINE_SOFT))
                    .corner_radius(CornerRadius::same(3))
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("ab_diff_scroll")
                            .max_height(104.0)
                            .show(ui, |ui| {
                                for hunk in &ab.diff.hunks {
                                    ui.label(
                                        RichText::new(&hunk.header)
                                            .monospace()
                                            .size(10.0)
                                            .color(AMBER),
                                    );
                                    for line in &hunk.lines {
                                        let (prefix, col) = match line.kind {
                                            DiffLineKind::Added => ("+", GREEN),
                                            DiffLineKind::Removed => ("-", RED),
                                            DiffLineKind::Context => (" ", TEXT_LO),
                                        };
                                        ui.label(
                                            RichText::new(format!("{prefix} {}", line.text))
                                                .monospace()
                                                .size(10.0)
                                                .color(col),
                                        );
                                    }
                                }
                            });
                    });
            }
        });
}

fn render_error_strip(ui: &mut egui::Ui, err: &str) {
    egui::Frame::new()
        .fill(Color32::from_rgb(38, 22, 24))
        .stroke(Stroke::new(1.0_f32, RED.linear_multiply(0.75)))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(8, 5))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("COMPILE ERROR")
                        .size(10.0)
                        .strong()
                        .color(RED),
                );
                let short: String = err.replace('\n', "  ").chars().take(190).collect();
                ui.label(RichText::new(short).monospace().size(10.5).color(TEXT_HI));
            });
        });
}

fn render_track_deck(
    ui: &mut egui::Ui,
    snap: &UiSnapshot,
    live: &LiveUiTelemetry,
    coord: &Arc<PluginCoordinator>,
    ui_state: &mut EditorUiState,
) {
    // Column micro-header row
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_space(10.0);
        ui.allocate_ui_with_layout(
            vec2(114.0, 14.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(114.0);
                ui.label(RichText::new("TRACK").size(9.5).color(TEXT_LO));
            },
        );
        ui.allocate_ui_with_layout(
            vec2(48.0, 14.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(48.0);
                ui.label(RichText::new("M / S").size(9.5).color(TEXT_LO));
            },
        );
        ui.allocate_ui_with_layout(
            vec2(64.0, 14.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(64.0);
                ui.label(RichText::new("MIDI OUT").size(9.5).color(TEXT_LO));
            },
        );
        ui.allocate_ui_with_layout(
            vec2(106.0, 14.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_min_width(106.0);
                ui.label(RichText::new("ARTIC / KS").size(9.5).color(TEXT_LO));
            },
        );
        ui.label(
            RichText::new(format!(
                "CLIP PREVIEW  ({} BARS · {}/{})  —  DRAG DIRECTLY TO DAW",
                snap.total_bars, snap.meter_num, snap.meter_den
            ))
            .size(9.5)
            .color(TEXT_LO),
        );
    });

    ui.add_space(4.0);

    let span_q = (snap.score_end_q - snap.score_start_q).max(1.0);
    let playhead_frac = if live.host_playing || live.host_beat_q > 0.0 {
        Some(((live.host_beat_q - snap.score_start_q) / span_q).clamp(0.0, 1.0) as f32)
    } else {
        None
    };

    egui::Frame::new()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0_f32, HAIRLINE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::same(1))
        .show(ui, |ui| {
            let deck_h = ui.available_height().max(120.0);
            egui::ScrollArea::vertical()
                .id_salt("tracks_deck_scroll")
                .max_height(deck_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if snap.tracks.is_empty() {
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), deck_h - 16.0),
                            Layout::centered_and_justified(egui::Direction::TopDown),
                            |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.add_space((deck_h * 0.34).max(20.0));
                                    ui.label(
                                        RichText::new("NO SCORE LOADED")
                                            .size(12.0)
                                            .strong()
                                            .color(TEXT_MID),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(
                                            "Open a .maac project, capture MIDI from your DAW, or drop a .mid file here.",
                                        )
                                        .size(11.0)
                                        .color(TEXT_LO),
                                    );
                                });
                            },
                        );
                        return;
                    }

                    let empty_preview = TrackClipPreview::default();
                    let row_h = ((deck_h / snap.tracks.len() as f32).clamp(38.0, 46.0)).floor();

                    // Hoist & cache articulation map list outside the per-track loop.
                    if ui_state.cached_artic_ver != snap.snapshot_ver {
                        ui_state.cached_artic_maps = Arc::new(all_articulation_maps(
                            &snap.session.custom_articulation_maps,
                        ));
                        ui_state.cached_artic_ver = snap.snapshot_ver;
                    }
                    let available_maps = Arc::clone(&ui_state.cached_artic_maps);

                    for (idx, tr) in snap.tracks.iter().enumerate() {
                        let lane_col = LANE_COLORS[idx % LANE_COLORS.len()];
                        let is_muted = snap.session.muted_tracks.contains(&tr.name);
                        let is_solo = snap.session.solo_tracks.contains(&tr.name);
                        let audible = snap.session.is_track_audible(&tr.name);
                        let current_ch = snap.session.channel_for_track(tr);
                        let is_protected = snap
                            .session
                            .protected_melody
                            .as_ref()
                            .is_some_and(|(n, _)| n == &tr.name);
                        let preview = snap.track_previews.get(idx).unwrap_or(&empty_preview);

                        let row_bg = if idx % 2 == 0 { ROW_EVEN } else { ROW_ODD };
                        let (row_rect, _) = ui.allocate_exact_size(
                            vec2(ui.available_width(), row_h),
                            Sense::hover(),
                        );
                        let p = ui.painter();
                        p.rect_filled(row_rect, 0.0, row_bg);
                        // Left 3px studio channel color bar
                        p.rect_filled(
                            Rect::from_min_size(row_rect.min, vec2(3.0, row_h)),
                            0.0,
                            if audible {
                                lane_col
                            } else {
                                lane_col.linear_multiply(0.32)
                            },
                        );
                        // Crisp 1px row bottom divider
                        p.line_segment(
                            [
                                pos2(row_rect.left(), row_rect.bottom()),
                                pos2(row_rect.right(), row_rect.bottom()),
                            ],
                            Stroke::new(1.0_f32, HAIRLINE_SOFT),
                        );

                        let inner_rect = Rect::from_min_max(
                            pos2(row_rect.left() + 10.0, row_rect.top()),
                            pos2(row_rect.right() - 8.0, row_rect.bottom()),
                        );
                        let mut child = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(inner_rect)
                                .layout(Layout::left_to_right(Align::Center)),
                        );
                        child.spacing_mut().item_spacing.x = 6.0;

                        // 1. Track identity column (name + note count stacked tightly)
                        child.allocate_ui_with_layout(
                            vec2(114.0, row_h - 6.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_min_width(114.0);
                                ui.add_space(((row_h - 32.0) * 0.5).max(1.0));
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&tr.name)
                                                .strong()
                                                .size(12.0)
                                                .color(if audible { TEXT_HI } else { TEXT_LO }),
                                        )
                                        .truncate(),
                                    );
                                    if is_protected {
                                        let (lr, lresp) = ui.allocate_exact_size(
                                            vec2(10.0, 12.0),
                                            Sense::hover(),
                                        );
                                        paint_lock_icon(ui.painter(), lr, AMBER);
                                        lresp.on_hover_text("Protected melody");
                                    }
                                });
                                let meta = if tr.is_drum {
                                    format!("{} hits", tr.hit_count)
                                } else {
                                    format!("{} notes", tr.note_count)
                                };
                                ui.label(RichText::new(meta).monospace().size(9.5).color(TEXT_LO));
                            },
                        );

                        // 2. Square hardware M / S pads
                        if toggle_pad(&mut child, "M", is_muted, RED, 22.0).clicked() {
                            coord.send(CoordinatorCmd::ToggleMute(tr.name.clone()));
                        }
                        if toggle_pad(&mut child, "S", is_solo, AMBER, 22.0).clicked() {
                            coord.send(CoordinatorCmd::ToggleSolo(tr.name.clone()));
                        }

                        // 3. Compact MIDI channel selector
                        let ch_label = match current_ch {
                            Some(c) => format!("CH {:02}", c + 1),
                            None => "OFF".into(),
                        };
                        egui::ComboBox::from_id_salt(("midi_ch", &tr.name))
                            .width(62.0)
                            .selected_text(
                                RichText::new(ch_label)
                                    .monospace()
                                    .size(10.5)
                                    .color(if current_ch.is_some() { TEXT_HI } else { TEXT_LO }),
                            )
                            .show_ui(&mut child, |ui| {
                                if ui
                                    .selectable_label(current_ch.is_none(), "OFF")
                                    .clicked()
                                {
                                    coord.send(CoordinatorCmd::SetTrackChannel(
                                        tr.name.clone(),
                                        None,
                                    ));
                                }
                                for ch in 0u8..16 {
                                    let lbl = if ch == 9 {
                                        "CH 10  Drums".to_owned()
                                    } else {
                                        format!("CH {:02}", ch + 1)
                                    };
                                    if ui
                                        .selectable_label(current_ch == Some(ch), lbl)
                                        .clicked()
                                    {
                                        coord.send(CoordinatorCmd::SetTrackChannel(
                                            tr.name.clone(),
                                            Some(ch),
                                        ));
                                    }
                                }
                            });

                        // 3b. Articulation / Keyswitch map selector (melodic tracks)
                        let current_artic = snap.session.track_articulations.get(&tr.name);
                        let artic_label = format_artic_badge(current_artic, &available_maps);
                        let artic_resp = egui::ComboBox::from_id_salt(("midi_artic", &tr.name))
                            .width(104.0)
                            .selected_text(
                                RichText::new(artic_label)
                                    .monospace()
                                    .size(10.0)
                                    .color(if current_artic.is_some() { AMBER } else { TEXT_LO }),
                            )
                            .show_ui(&mut child, |ui| {
                                if ui
                                    .selectable_label(current_artic.is_none(), "Off (No Keyswitch)")
                                    .clicked()
                                {
                                    coord.send(CoordinatorCmd::SetTrackArticulation(
                                        tr.name.clone(),
                                        None,
                                    ));
                                }
                                ui.separator();
                                for map in available_maps.iter() {
                                    let is_auto_sel = current_artic.is_some_and(|b| {
                                        b.map_id.eq_ignore_ascii_case(&map.id)
                                            && b.fixed_articulation.is_none()
                                    });
                                    if ui
                                        .selectable_label(
                                            is_auto_sel,
                                            format!("{}  (Auto)", map.label),
                                        )
                                        .clicked()
                                    {
                                        coord.send(CoordinatorCmd::SetTrackArticulation(
                                            tr.name.clone(),
                                            Some(TrackArticulationBinding::auto(&map.id)),
                                        ));
                                    }
                                    for entry in &map.articulations {
                                        let is_fixed_sel = current_artic.is_some_and(|b| {
                                            b.map_id.eq_ignore_ascii_case(&map.id)
                                                && b.fixed_articulation
                                                    .as_deref()
                                                    .is_some_and(|f| {
                                                        f.eq_ignore_ascii_case(&entry.name)
                                                    })
                                        });
                                        if ui
                                            .selectable_label(
                                                is_fixed_sel,
                                                format!("    {}", entry.name),
                                            )
                                            .clicked()
                                        {
                                            coord.send(CoordinatorCmd::SetTrackArticulation(
                                                tr.name.clone(),
                                                Some(TrackArticulationBinding::fixed(
                                                    &map.id,
                                                    &entry.name,
                                                )),
                                            ));
                                        }
                                    }
                                }
                                ui.separator();
                                if ui.button("Load .maac-artic.json...").clicked() {
                                    let coord = Arc::clone(coord);
                                    ui_state.file_dialogs.launch(
                                        Some(ui.ctx().clone()),
                                        || {
                                            rfd::FileDialog::new()
                                                .add_filter("Articulation Map", &["json"])
                                                .pick_file()
                                        },
                                        move |path| {
                                            coord.send(CoordinatorCmd::LoadArticulationMapFile(
                                                path,
                                            ));
                                            Some(DialogNotice::Clear)
                                        },
                                    );
                                }
                                if !snap.session.custom_articulation_maps.is_empty()
                                    && ui.button("Clear custom maps").clicked()
                                {
                                    coord.send(CoordinatorCmd::ClearCustomArticulationMaps);
                                }
                            });
                        artic_resp.response.on_hover_text(
                            "Keyswitch / UACC CC32 articulation map (Auto reads `.maac` labels, pattern/track tokens, slurs, and short notes; or pin one technique)",
                        );

                        // 4. Wide live-painted miniature MIDI piano-roll clip (DRAGGABLE TO DAW!)
                        let clip_w = (child.available_width() - 32.0).max(120.0);
                        let clip_resp = paint_midi_clip_well(
                            &mut child,
                            vec2(clip_w, row_h - 10.0),
                            preview,
                            lane_col,
                            audible,
                            playhead_frac,
                            snap.total_bars,
                        );
                        if clip_resp.drag_started() {
                            trigger_drag_out(coord, Some(&tr.name), ui_state);
                        }
                        clip_resp.on_hover_text(format!(
                            "Drag '{}' MIDI clip directly onto a DAW track",
                            tr.name
                        ));

                        // 5. Minimal vector export button (zero emoji)
                        let (ex_rect, ex_resp) =
                            child.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                        {
                            let p = child.painter();
                            if ex_resp.hovered() {
                                p.rect_filled(ex_rect, 3.0, KEYCAP_HOVER);
                            }
                            paint_save_icon(
                                p,
                                ex_rect.shrink(5.0),
                                if ex_resp.hovered() { TEXT_HI } else { TEXT_LO },
                            );
                        }
                        if ex_resp
                            .on_hover_text(format!("Export '{}' as .mid", tr.name))
                            .clicked()
                        {
                            save_midi_with_dialog(
                                child.ctx(),
                                coord,
                                Some(&tr.name),
                                &snap.title,
                                ui_state,
                            );
                        }
                    }
                });
        });
}

fn render_bottom_console(
    ui: &mut egui::Ui,
    snap: &UiSnapshot,
    live: &LiveUiTelemetry,
    coord: &Arc<PluginCoordinator>,
    ui_state: &mut EditorUiState,
) {
    // Optional compact AI reply toast line
    if let Some(reply) = &snap.ai_last_reply {
        if ui_state.show_ai_reply {
            ui.horizontal(|ui| {
                ui.label(RichText::new("REPLY").size(9.5).strong().color(AMBER));
                let preview: String = reply.replace('\n', "  ").chars().take(135).collect();
                ui.label(RichText::new(preview).size(10.5).color(TEXT_MID));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("x").monospace().size(10.0).color(TEXT_LO),
                            )
                            .frame(false),
                        )
                        .clicked()
                    {
                        ui_state.show_ai_reply = false;
                    }
                });
            });
            ui.add_space(4.0);
        }
    }

    // Main single-line console prompt bar
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        if !snap.detected_agents.is_empty() {
            let cur_label = snap
                .detected_agents
                .get(ui_state.selected_agent_idx)
                .map(|a| a.kind.label())
                .unwrap_or("CLI");
            egui::ComboBox::from_id_salt("agent_cli_select")
                .width(74.0)
                .selected_text(RichText::new(cur_label).size(11.0).color(TEXT_HI))
                .show_ui(ui, |ui| {
                    for (i, ag) in snap.detected_agents.iter().enumerate() {
                        if ui
                            .selectable_label(ui_state.selected_agent_idx == i, ag.kind.label())
                            .clicked()
                        {
                            ui_state.select_agent(i);
                            coord.send(CoordinatorCmd::SetSelectedAgent(Some(
                                ag.kind.binary_name().to_owned(),
                            )));
                        }
                    }
                });
        } else {
            ui.label(RichText::new("NO CLI").monospace().size(10.0).color(TEXT_LO));
        }

        let input_w = (ui.available_width() - 122.0).max(160.0);
        let resp = ui.add_sized(
            [input_w, 25.0],
            egui::TextEdit::singleline(&mut ui_state.prompt_text)
                .margin(Margin::symmetric(8, 5))
                .hint_text("Describe an arrangement edit (e.g. 'Add tight pocket drums and warm Rhodes chords')..."),
        );

        let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let can_send = !snap.ai_running
            && !snap.detected_agents.is_empty()
            && !ui_state.prompt_text.trim().is_empty();

        let run_label = if snap.ai_running { "..." } else { "RUN" };
        let run_clicked = if can_send {
            accent_button(ui, run_label, AMBER, 54.0).clicked()
        } else {
            let _ = ui.add_enabled(
                false,
                egui::Button::new(RichText::new(run_label).size(10.5).color(TEXT_LO))
                    .fill(KEYCAP)
                    .min_size(vec2(54.0, 25.0)),
            );
            false
        };

        if (run_clicked || (enter_pressed && can_send)) && !snap.detected_agents.is_empty() {
            let agent = snap.detected_agents[ui_state.selected_agent_idx].clone();
            let instruction = ui_state.prompt_text.trim().to_owned();
            ui_state.show_ai_reply = true;
            coord.send(CoordinatorCmd::RunAiPrompt { agent, instruction });
            ui_state.prompt_text.clear();
        }

        if flat_button(ui, "COPY", false, 54.0)
            .on_hover_text("Copy .maac context, maac analyze telemetry, and melody lock rules to clipboard")
            .clicked()
        {
            let instr = if ui_state.prompt_text.trim().is_empty() {
                "Arrange complementary drums, bass, and harmony around this score.".to_owned()
            } else {
                ui_state.prompt_text.trim().to_owned()
            };
            coord.send(CoordinatorCmd::CopyAiContext(instr));
        }
    });

    ui.add_space(5.0);

    // Quiet monochrome hardware status rail
    ui.horizontal(|ui| {
        let (bar, beat) = format_bar_beat(live.host_beat_q, snap.meter_num, snap.meter_den);

        let (tri_rect, _) = ui.allocate_exact_size(vec2(10.0, 12.0), Sense::hover());
        let p = ui.painter();
        if live.host_playing {
            p.add(egui::Shape::convex_polygon(
                vec![
                    pos2(tri_rect.left() + 1.0, tri_rect.top() + 2.0),
                    pos2(tri_rect.right() - 1.0, tri_rect.center().y),
                    pos2(tri_rect.left() + 1.0, tri_rect.bottom() - 2.0),
                ],
                AMBER,
                Stroke::NONE,
            ));
        } else {
            p.rect_filled(
                Rect::from_min_size(
                    pos2(tri_rect.left() + 1.0, tri_rect.top() + 2.5),
                    vec2(2.5, 7.0),
                ),
                0.0,
                TEXT_LO,
            );
            p.rect_filled(
                Rect::from_min_size(
                    pos2(tri_rect.left() + 5.5, tri_rect.top() + 2.5),
                    vec2(2.5, 7.0),
                ),
                0.0,
                TEXT_LO,
            );
        }

        ui.label(
            RichText::new(format!("BAR {bar}.{beat}"))
                .monospace()
                .size(10.0)
                .color(if live.host_playing { AMBER } else { TEXT_MID }),
        );
        paint_v_divider(ui, 10.0);

        let status = ui_state
            .local_notice
            .as_deref()
            .unwrap_or(snap.status_message.as_str());
        ui.label(RichText::new(status).size(10.0).color(TEXT_LO));
    });
}

// ---------------------------------------------------------------------------
// Custom Pro-Audio Hardware Widgets & Vector Icons
// ---------------------------------------------------------------------------

fn paint_midi_clip_well(
    ui: &mut egui::Ui,
    size: Vec2,
    preview: &TrackClipPreview,
    color: Color32,
    audible: bool,
    playhead_frac: Option<f32>,
    total_bars: u32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let p = ui.painter();

    let hovered = resp.hovered();
    p.rect_filled(rect, 3.0, WELL_BG);
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(
            1.0_f32,
            if hovered {
                color.linear_multiply(0.85)
            } else {
                HAIRLINE_SOFT
            },
        ),
        StrokeKind::Inside,
    );

    // Subtle bar division ticks (every 4 bars for long songs, every bar for short loops).
    let inner = Rect::from_min_max(
        pos2(rect.left() + 4.0, rect.top() + 3.0),
        pos2(rect.right() - 18.0, rect.bottom() - 3.0),
    );
    let step_bars = if total_bars > 16 {
        4
    } else if total_bars > 8 {
        2
    } else {
        1
    };
    let bars = total_bars.max(1);
    let mut b = step_bars;
    while b < bars {
        let x = inner.left() + (b as f32 / bars as f32) * inner.width();
        p.line_segment(
            [pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)],
            Stroke::new(1.0_f32, Color32::from_rgb(26, 26, 30)),
        );
        b += step_bars;
    }

    // Paint real MIDI note / drum-hit bars
    let note_h = (inner.height() / 11.0).clamp(1.8, 3.0);
    for n in &preview.notes {
        let x0 = inner.left() + n.start_frac * inner.width();
        let x1 = (inner.left() + n.end_frac * inner.width()).max(x0 + 2.0);
        let y = inner.bottom() - note_h - n.pitch_norm * (inner.height() - note_h).max(1.0);
        let alpha = if audible {
            (0.45 + 0.55 * n.velocity).clamp(0.4, 1.0)
        } else {
            0.22
        };
        let fill = color.linear_multiply(alpha);
        p.rect_filled(
            Rect::from_min_max(pos2(x0, y), pos2(x1.min(inner.right()), y + note_h)),
            0.8,
            fill,
        );
    }

    // Moving DAW playhead hairline
    if let Some(frac) = playhead_frac {
        let px = inner.left() + frac * inner.width();
        p.line_segment(
            [pos2(px, rect.top() + 1.0), pos2(px, rect.bottom() - 1.0)],
            Stroke::new(1.2_f32, AMBER),
        );
    }

    // Right-edge tactile 6-dot drag grip handle
    let grip_rect = Rect::from_min_max(
        pos2(rect.right() - 14.0, rect.top() + 4.0),
        pos2(rect.right() - 4.0, rect.bottom() - 4.0),
    );
    paint_drag_grip(p, grip_rect, if hovered { TEXT_HI } else { TEXT_LO });

    resp
}

fn flat_gain_fader(
    ui: &mut egui::Ui,
    gain_db: f32,
    enabled: bool,
) -> (Option<f32>, egui::Response) {
    let (rect, resp) = ui.allocate_exact_size(vec2(86.0, 22.0), Sense::click_and_drag());
    let mut updated = None;

    if resp.double_clicked() {
        updated = Some(0.0);
    } else if resp.drag_started() || resp.dragged() || resp.drag_stopped() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let t = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            updated = Some(-48.0 + t * 54.0);
        }
    }

    let shown_db = updated.unwrap_or(gain_db);
    let norm = ((shown_db + 48.0) / 54.0).clamp(0.0, 1.0);
    let p = ui.painter();
    p.rect_filled(rect, 3.0, WELL_BG);
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, if resp.hovered() { TEXT_LO } else { HAIRLINE }),
        StrokeKind::Inside,
    );

    let fill_w = (rect.width() - 2.0) * norm;
    if fill_w > 0.5 {
        let fill_col = if enabled {
            AMBER.linear_multiply(0.32)
        } else {
            TEXT_LO.linear_multiply(0.22)
        };
        p.rect_filled(
            Rect::from_min_size(
                pos2(rect.left() + 1.0, rect.top() + 1.0),
                vec2(fill_w, rect.height() - 2.0),
            ),
            2.0,
            fill_col,
        );
        let thumb_x = (rect.left() + 1.0 + fill_w).min(rect.right() - 2.0);
        p.line_segment(
            [
                pos2(thumb_x, rect.top() + 2.0),
                pos2(thumb_x, rect.bottom() - 2.0),
            ],
            Stroke::new(1.8_f32, if enabled { AMBER } else { TEXT_LO }),
        );
    }

    // Zero-dB unity reference tick
    let zero_x = rect.left() + 1.0 + (rect.width() - 2.0) * (48.0 / 54.0);
    p.line_segment(
        [
            pos2(zero_x, rect.top() + 1.0),
            pos2(zero_x, rect.top() + 4.0),
        ],
        Stroke::new(1.0_f32, TEXT_LO),
    );

    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        format!("{shown_db:+.0} dB"),
        FontId::monospace(10.0),
        if enabled { TEXT_HI } else { TEXT_LO },
    );

    let resp =
        resp.on_hover_text("Drag to adjust preview output gain (double-click resets to 0 dB)");
    (updated, resp)
}

fn paint_led_meter(ui: &mut egui::Ui, peak_l: f32, peak_r: f32) {
    let segs = 12usize;
    let (rect, _) = ui.allocate_exact_size(vec2(64.0, 18.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, WELL_BG);
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, HAIRLINE),
        StrokeKind::Inside,
    );

    let to_norm = |v: f32| -> f32 {
        if v <= 1e-5 {
            0.0
        } else {
            ((20.0 * v.log10() + 48.0) / 48.0).clamp(0.0, 1.0)
        }
    };
    let nl = to_norm(peak_l);
    let nr = to_norm(peak_r);

    let pad = 3.0;
    let gap = 1.5;
    let seg_w = ((rect.width() - pad * 2.0 - gap * (segs as f32 - 1.0)) / segs as f32).max(2.0);
    let row_h = ((rect.height() - pad * 2.0 - 2.0) * 0.5).max(2.0);

    for (row_idx, level) in [(0usize, nl), (1usize, nr)] {
        let lit = (level * segs as f32).round() as usize;
        let y = rect.top() + pad + (row_idx as f32) * (row_h + 2.0);
        for s in 0..segs {
            let x = rect.left() + pad + (s as f32) * (seg_w + gap);
            let col = if s < lit {
                if s >= 10 {
                    RED
                } else if s >= 8 {
                    AMBER
                } else {
                    GREEN
                }
            } else {
                Color32::from_rgb(31, 31, 36)
            };
            p.rect_filled(
                Rect::from_min_size(pos2(x, y), vec2(seg_w, row_h)),
                0.8,
                col,
            );
        }
    }
}

fn segmented_switch(
    ui: &mut egui::Ui,
    labels: &[&str],
    active: usize,
    seg_w: f32,
) -> Option<usize> {
    let total_w = seg_w * labels.len() as f32 + 2.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total_w, 22.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, WELL_BG);
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, HAIRLINE),
        StrokeKind::Inside,
    );

    let mut clicked = None;
    for (i, label) in labels.iter().enumerate() {
        let seg_rect = Rect::from_min_size(
            pos2(rect.left() + 1.0 + i as f32 * seg_w, rect.top() + 1.0),
            vec2(seg_w, rect.height() - 2.0),
        );
        let resp = ui.interact(seg_rect, ui.id().with(("seg", label, i)), Sense::click());
        let is_on = i == active;
        if is_on {
            p.rect_filled(seg_rect, 2.0, KEYCAP_HOVER);
        } else if resp.hovered() {
            p.rect_filled(seg_rect, 2.0, KEYCAP.linear_multiply(0.7));
        }
        p.text(
            seg_rect.center(),
            Align2::CENTER_CENTER,
            *label,
            FontId::proportional(9.5),
            if is_on { TEXT_HI } else { TEXT_LO },
        );
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

fn flat_button(ui: &mut egui::Ui, label: &str, active: bool, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 22.0), Sense::click());
    let p = ui.painter();
    let bg = if active || resp.hovered() {
        KEYCAP_HOVER
    } else {
        KEYCAP
    };
    p.rect_filled(rect, 3.0, bg);
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, if active { TEXT_MID } else { HAIRLINE }),
        StrokeKind::Inside,
    );
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        if active || resp.hovered() {
            TEXT_HI
        } else {
            TEXT_MID
        },
    );
    resp
}

fn accent_button(ui: &mut egui::Ui, label: &str, accent: Color32, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 24.0), Sense::click());
    let p = ui.painter();
    let fill = if resp.hovered() {
        accent
    } else {
        accent.linear_multiply(0.9)
    };
    p.rect_filled(rect, 3.0, fill);
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        Color32::from_rgb(18, 18, 20),
    );
    resp
}

fn led_toggle_pad(
    ui: &mut egui::Ui,
    label: &str,
    on: bool,
    accent: Color32,
    width: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 22.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(
        rect,
        3.0,
        if resp.hovered() { KEYCAP_HOVER } else { KEYCAP },
    );
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, if resp.hovered() { TEXT_LO } else { HAIRLINE }),
        StrokeKind::Inside,
    );
    p.circle_filled(
        pos2(rect.left() + 10.0, rect.center().y),
        2.8,
        if on {
            accent
        } else {
            Color32::from_rgb(56, 56, 62)
        },
    );
    p.text(
        pos2(rect.left() + 19.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(10.0),
        if on || resp.hovered() {
            TEXT_HI
        } else {
            TEXT_LO
        },
    );
    resp
}

fn toggle_pad(
    ui: &mut egui::Ui,
    label: &str,
    on: bool,
    accent: Color32,
    width: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 22.0), Sense::click());
    let p = ui.painter();
    let bg = if on {
        accent
    } else if resp.hovered() {
        KEYCAP_HOVER
    } else {
        KEYCAP
    };
    p.rect_filled(rect, 3.0, bg);
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, if on { accent } else { HAIRLINE }),
        StrokeKind::Inside,
    );
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.0),
        if on {
            Color32::from_rgb(18, 18, 20)
        } else if resp.hovered() {
            TEXT_HI
        } else {
            TEXT_MID
        },
    );
    resp
}

fn paint_logo_mark(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let p = ui.painter();
    // 3 precision rhythmic bars (signature MaaC mark)
    p.rect_filled(
        Rect::from_min_size(pos2(rect.left() + 1.0, rect.top() + 5.0), vec2(2.5, 8.0)),
        0.5,
        TEXT_MID,
    );
    p.rect_filled(
        Rect::from_min_size(pos2(rect.left() + 5.5, rect.top() + 1.5), vec2(2.5, 11.5)),
        0.5,
        AMBER,
    );
    p.rect_filled(
        Rect::from_min_size(pos2(rect.left() + 10.0, rect.top() + 4.0), vec2(2.5, 9.0)),
        0.5,
        TEXT_HI,
    );
}

fn paint_drag_grip(p: &egui::Painter, rect: Rect, col: Color32) {
    let cx = rect.center().x;
    let cy = rect.center().y;
    for dx in [-2.0_f32, 2.0] {
        for dy in [-3.5_f32, 0.0, 3.5] {
            p.circle_filled(pos2(cx + dx, cy + dy), 1.05, col);
        }
    }
}

fn paint_save_icon(p: &egui::Painter, rect: Rect, col: Color32) {
    let s = Stroke::new(1.3_f32, col);
    let cx = rect.center().x;
    // Downward arrow
    p.line_segment(
        [pos2(cx, rect.top() + 1.0), pos2(cx, rect.bottom() - 4.0)],
        s,
    );
    p.line_segment(
        [
            pos2(cx - 3.0, rect.bottom() - 6.5),
            pos2(cx, rect.bottom() - 3.5),
        ],
        s,
    );
    p.line_segment(
        [
            pos2(cx + 3.0, rect.bottom() - 6.5),
            pos2(cx, rect.bottom() - 3.5),
        ],
        s,
    );
    // Tray base
    p.line_segment(
        [
            pos2(rect.left() + 1.5, rect.bottom() - 1.0),
            pos2(rect.right() - 1.5, rect.bottom() - 1.0),
        ],
        s,
    );
}

fn paint_lock_icon(p: &egui::Painter, rect: Rect, col: Color32) {
    let body = Rect::from_min_max(
        pos2(rect.left() + 1.0, rect.top() + rect.height() * 0.45),
        pos2(rect.right() - 1.0, rect.bottom() - 1.0),
    );
    p.rect_filled(body, 1.2, col);
    let shackle_rect = Rect::from_min_max(
        pos2(rect.left() + 2.5, rect.top() + 1.5),
        pos2(rect.right() - 2.5, rect.top() + rect.height() * 0.55),
    );
    p.rect_stroke(
        shackle_rect,
        2.5,
        Stroke::new(1.3_f32, col),
        StrokeKind::Outside,
    );
}

fn paint_v_divider(ui: &mut egui::Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(1.0, height), Sense::hover());
    ui.painter().line_segment(
        [
            pos2(rect.center().x, rect.top()),
            pos2(rect.center().x, rect.bottom()),
        ],
        Stroke::new(1.0_f32, HAIRLINE),
    );
}

fn draw_bottom_hairline(ui: &mut egui::Ui, color: Color32) {
    let r = ui.max_rect();
    ui.painter().line_segment(
        [
            pos2(r.left() - 20.0, r.bottom()),
            pos2(r.right() + 20.0, r.bottom()),
        ],
        Stroke::new(1.0_f32, color),
    );
}

fn draw_top_hairline(ui: &mut egui::Ui, color: Color32) {
    let r = ui.max_rect();
    ui.painter().line_segment(
        [
            pos2(r.left() - 20.0, r.top() - 8.0),
            pos2(r.right() + 20.0, r.top() - 8.0),
        ],
        Stroke::new(1.0_f32, color),
    );
}

// ---------------------------------------------------------------------------
// Actions, Native Drag, Theme & Fonts
// ---------------------------------------------------------------------------

fn trigger_drag_out(
    coord: &Arc<PluginCoordinator>,
    track_filter: Option<&str>,
    ui_state: &mut EditorUiState,
) {
    match coord.export_midi_to_temp(track_filter) {
        Ok(path) => match start_native_file_drag(&path) {
            Ok(()) => {
                ui_state.local_notice = Some(format!(
                    "Dragging {} into DAW...",
                    path.file_name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
            Err(err) => {
                ui_state.local_notice = Some(format!("Exported {} ({err})", path.display()));
            }
        },
        Err(err) => {
            ui_state.local_notice = Some(format!("MIDI export failed: {err}"));
        }
    }
}

fn save_midi_with_dialog(
    ctx: &egui::Context,
    coord: &Arc<PluginCoordinator>,
    track_filter: Option<&str>,
    title: &str,
    ui_state: &EditorUiState,
) {
    let default_name = match track_filter {
        Some(tr) => format!("{title}-{tr}.mid"),
        None => format!("{title}-all.mid"),
    };
    let coord = Arc::clone(coord);
    let track_filter = track_filter.map(str::to_owned);
    ui_state.file_dialogs.launch(
        Some(ctx.clone()),
        move || {
            rfd::FileDialog::new()
                .add_filter("MIDI File", &["mid"])
                .set_file_name(&default_name)
                .save_file()
        },
        move |dest| {
            let msg = match coord.export_midi_to_temp(track_filter.as_deref()) {
                Ok(tmp_path) => match std::fs::copy(&tmp_path, &dest) {
                    Ok(_) => format!("Exported {}", dest.display()),
                    Err(e) => format!("Export error: {e}"),
                },
                Err(e) => format!("MIDI export failed: {e}"),
            };
            Some(DialogNotice::Set(msg))
        },
    );
}

fn apply_hardware_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = CHASSIS;
    visuals.window_fill = BAR_BG;
    visuals.extreme_bg_color = WELL_BG;
    visuals.faint_bg_color = ROW_EVEN;
    visuals.popup_shadow = egui::Shadow::NONE;
    visuals.window_shadow = egui::Shadow::NONE;
    visuals.widgets.noninteractive.bg_fill = BAR_BG;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_HI);
    visuals.widgets.inactive.bg_fill = KEYCAP;
    visuals.widgets.inactive.weak_bg_fill = KEYCAP;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, HAIRLINE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_MID);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(3);
    visuals.widgets.hovered.bg_fill = KEYCAP_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, TEXT_LO);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_HI);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(3);
    visuals.widgets.active.bg_fill = KEYCAP_HOVER;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, AMBER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_HI);
    visuals.widgets.active.corner_radius = CornerRadius::same(3);
    visuals.selection.bg_fill = AMBER.linear_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0_f32, AMBER);
    ctx.set_visuals(visuals);
}

fn install_studio_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let mut modified = false;

    let prop_candidates = [
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
    ];
    for path in prop_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "sf_pro".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "sf_pro".to_owned());
            modified = true;
            break;
        }
    }

    let mono_candidates = [
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "C:\\Windows\\Fonts\\consola.ttf",
    ];
    for path in mono_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "sf_mono".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "sf_mono".to_owned());
            modified = true;
            break;
        }
    }

    let cjk_candidates = [
        "/System/Library/Fonts/Supplemental/AppleGothic.ttf",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    ];
    for path in cjk_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "system_cjk".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("system_cjk".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("system_cjk".to_owned());
            modified = true;
            break;
        }
    }

    if modified {
        ctx.set_fonts(fonts);
    }
}

fn format_bar_beat(host_beat_q: f64, meter_num: u32, meter_den: u32) -> (u64, u64) {
    let num = meter_num.max(1);
    let den = meter_den.max(1);
    let beat_q = if host_beat_q.is_finite() {
        host_beat_q.max(0.0)
    } else {
        0.0
    };
    let bar_q = f64::from(num) * (4.0 / f64::from(den));
    let bar_idx = (beat_q / bar_q).floor();
    let bar = (bar_idx as u64).saturating_add(1);
    let rem_q = (beat_q - bar_idx * bar_q).max(0.0);
    let beat = ((rem_q * (f64::from(den) / 4.0)).floor() as u64)
        .saturating_add(1)
        .clamp(1, u64::from(num));
    (bar, beat)
}

fn format_artic_badge(
    binding: Option<&TrackArticulationBinding>,
    maps: &[ArticulationMap],
) -> String {
    let Some(b) = binding else {
        return "Off".into();
    };
    let short_map = match b.map_id.as_str() {
        "bbcso_strings" => "BBCSO Str".to_owned(),
        "bbcso_winds" => "BBCSO Wnd".to_owned(),
        "uacc_strings" => "UACC Str".to_owned(),
        "uacc_winds" => "UACC Wnd".to_owned(),
        "general_strings" => "Gen Str".to_owned(),
        other => maps
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(other))
            .map(|m| m.label.chars().take(10).collect())
            .unwrap_or_else(|| other.chars().take(10).collect()),
    };
    match &b.fixed_articulation {
        Some(art) => {
            let short_art: String = art.chars().take(4).collect();
            let prefix: String = short_map
                .split_whitespace()
                .next()
                .unwrap_or(&short_map)
                .chars()
                .take(5)
                .collect();
            format!("{prefix}:{short_art}")
        }
        None => short_map,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maac_workbench::agent::{AgentKind, DetectedAgent};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn wait_until_closed(dispatcher: &FileDialogDispatcher) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while dispatcher.is_open() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for file dialog guard to release"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn editor_ui_state_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<EditorUiState>();
    }

    #[test]
    fn file_dialog_runs_off_caller_thread_and_delivers_path_and_notice() {
        let dispatcher = FileDialogDispatcher::default();
        let caller_tid = std::thread::current().id();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (picked_tx, picked_rx) = mpsc::channel();

        let launched = dispatcher.launch(
            None,
            move || {
                let worker_tid = std::thread::current().id();
                entered_tx.send(worker_tid).unwrap();
                release_rx.recv().unwrap();
                Some(PathBuf::from("/tmp/score.maac"))
            },
            move |path| {
                picked_tx.send(path.clone()).unwrap();
                Some(DialogNotice::Set(format!("Exported {}", path.display())))
            },
        );

        assert!(launched);
        assert!(dispatcher.is_open());

        // `launch` returned while the dialog is still blocked on `release_rx`.
        let worker_tid = entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("dialog thread started");
        assert_ne!(worker_tid, caller_tid);
        assert!(dispatcher.is_open());

        release_tx.send(()).unwrap();
        let picked = picked_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("picked path delivered");
        assert_eq!(picked, PathBuf::from("/tmp/score.maac"));

        wait_until_closed(&dispatcher);

        let mut notice = Some("previous".to_owned());
        dispatcher.apply_pending_notices(&mut notice);
        assert_eq!(notice.as_deref(), Some("Exported /tmp/score.maac"));
    }

    #[test]
    fn file_dialog_prevents_duplicate_concurrent_dialogs() {
        let dispatcher = FileDialogDispatcher::default();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let second_ran = Arc::new(AtomicBool::new(false));
        let second_ran_clone = Arc::clone(&second_ran);

        assert!(dispatcher.launch(
            None,
            move || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Some(PathBuf::from("/tmp/first.maac"))
            },
            |_| Some(DialogNotice::Clear),
        ));

        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first dialog running");

        // Second launch while first is still active must be rejected.
        let second_launched = dispatcher.launch(
            None,
            move || {
                second_ran_clone.store(true, Ordering::SeqCst);
                Some(PathBuf::from("/tmp/second.maac"))
            },
            |_| Some(DialogNotice::Clear),
        );
        assert!(!second_launched);
        assert!(!second_ran.load(Ordering::SeqCst));

        release_tx.send(()).unwrap();
        wait_until_closed(&dispatcher);

        let mut notice = Some("stale error".to_owned());
        dispatcher.apply_pending_notices(&mut notice);
        assert_eq!(notice, None);

        // Once the first dialog finishes, a subsequent dialog can launch cleanly.
        let (done_tx, done_rx) = mpsc::channel();
        assert!(dispatcher.launch(
            None,
            || Some(PathBuf::from("/tmp/third.maac")),
            move |p| {
                done_tx.send(p).unwrap();
                None
            },
        ));
        assert_eq!(
            done_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            PathBuf::from("/tmp/third.maac")
        );
        wait_until_closed(&dispatcher);
    }

    #[test]
    fn file_dialog_cancel_resets_guard_without_clearing_notice() {
        let dispatcher = FileDialogDispatcher::default();
        let handler_called = Arc::new(AtomicBool::new(false));
        let handler_called_clone = Arc::clone(&handler_called);

        assert!(dispatcher.launch(
            None,
            || None,
            move |_| {
                handler_called_clone.store(true, Ordering::SeqCst);
                Some(DialogNotice::Clear)
            },
        ));

        wait_until_closed(&dispatcher);
        assert!(!handler_called.load(Ordering::SeqCst));

        let mut notice = Some("keep me".to_owned());
        dispatcher.apply_pending_notices(&mut notice);
        assert_eq!(notice.as_deref(), Some("keep me"));
    }

    #[test]
    fn file_dialog_panic_resets_guard_and_reports_notice() {
        let dispatcher = FileDialogDispatcher::default();

        assert!(dispatcher.launch(
            None,
            || panic!("simulated non-windowed rfd panic"),
            |_| Some(DialogNotice::Clear),
        ));

        wait_until_closed(&dispatcher);

        let mut notice = None;
        dispatcher.apply_pending_notices(&mut notice);
        assert!(notice.as_deref().is_some_and(|m| m.contains("unavailable")));
    }

    fn sample_agents() -> Vec<DetectedAgent> {
        vec![
            DetectedAgent {
                kind: AgentKind::Claude,
                path: PathBuf::from("/usr/local/bin/claude"),
            },
            DetectedAgent {
                kind: AgentKind::Codex,
                path: PathBuf::from("/usr/local/bin/codex"),
            },
            DetectedAgent {
                kind: AgentKind::Gemini,
                path: PathBuf::from("/usr/local/bin/gemini"),
            },
        ]
    }

    #[test]
    fn format_bar_beat_handles_simple_and_compound_meters() {
        // 4/4 (bar = 4 quarter notes, beat = 1 quarter note)
        assert_eq!(format_bar_beat(0.0, 4, 4), (1, 1));
        assert_eq!(format_bar_beat(0.99, 4, 4), (1, 1));
        assert_eq!(format_bar_beat(1.0, 4, 4), (1, 2));
        assert_eq!(format_bar_beat(2.5, 4, 4), (1, 3));
        assert_eq!(format_bar_beat(3.99, 4, 4), (1, 4));
        assert_eq!(format_bar_beat(4.0, 4, 4), (2, 1));

        // 3/4 (bar = 3 quarter notes, beats 1..=3)
        assert_eq!(format_bar_beat(0.0, 3, 4), (1, 1));
        assert_eq!(format_bar_beat(1.0, 3, 4), (1, 2));
        assert_eq!(format_bar_beat(2.0, 3, 4), (1, 3));
        assert_eq!(format_bar_beat(3.0, 3, 4), (2, 1));
        assert_eq!(format_bar_beat(5.5, 3, 4), (2, 3));

        // 6/8 (bar = 3 quarter notes, 6 eighth-note beats 1..=6)
        assert_eq!(format_bar_beat(0.0, 6, 8), (1, 1));
        assert_eq!(format_bar_beat(0.5, 6, 8), (1, 2));
        assert_eq!(format_bar_beat(1.0, 6, 8), (1, 3));
        assert_eq!(format_bar_beat(1.5, 6, 8), (1, 4));
        assert_eq!(format_bar_beat(2.0, 6, 8), (1, 5));
        assert_eq!(format_bar_beat(2.5, 6, 8), (1, 6));
        assert_eq!(format_bar_beat(2.999, 6, 8), (1, 6));
        assert_eq!(format_bar_beat(3.0, 6, 8), (2, 1));
        assert_eq!(format_bar_beat(3.5, 6, 8), (2, 2));

        // 7/8 (bar = 3.5 quarter notes, 7 eighth-note beats 1..=7)
        assert_eq!(format_bar_beat(0.0, 7, 8), (1, 1));
        assert_eq!(format_bar_beat(0.5, 7, 8), (1, 2));
        assert_eq!(format_bar_beat(1.5, 7, 8), (1, 4));
        assert_eq!(format_bar_beat(3.0, 7, 8), (1, 7));
        assert_eq!(format_bar_beat(3.49, 7, 8), (1, 7));
        assert_eq!(format_bar_beat(3.5, 7, 8), (2, 1));

        // 12/8 (bar = 6 quarter notes, 12 eighth-note beats 1..=12)
        assert_eq!(format_bar_beat(0.0, 12, 8), (1, 1));
        assert_eq!(format_bar_beat(0.5, 12, 8), (1, 2));
        assert_eq!(format_bar_beat(2.5, 12, 8), (1, 6));
        assert_eq!(format_bar_beat(5.5, 12, 8), (1, 12));
        assert_eq!(format_bar_beat(5.999, 12, 8), (1, 12));
        assert_eq!(format_bar_beat(6.0, 12, 8), (2, 1));

        // Defensive handling of negative / non-finite / zero meter inputs
        assert_eq!(format_bar_beat(-2.0, 6, 8), (1, 1));
        assert_eq!(format_bar_beat(f64::NAN, 6, 8), (1, 1));
        assert_eq!(format_bar_beat(1.0, 0, 0), (1, 1));
    }

    #[test]
    fn stale_snapshot_does_not_clobber_pending_agent_selection() {
        let agents = sample_agents();
        let mut ui = EditorUiState::default();

        // Initial snapshot applies cleanly.
        ui.sync_selected_agent(Some("claude"), &agents);
        assert_eq!(ui.selected_agent_idx, 0);

        // User picks Codex (idx 1); stale frames with Claude or None must not flicker back.
        ui.select_agent(1);
        ui.sync_selected_agent(Some("claude"), &agents);
        assert_eq!(ui.selected_agent_idx, 1);
        assert_eq!(ui.pending_agent_selection, Some(1));

        ui.sync_selected_agent(None, &agents);
        assert_eq!(ui.selected_agent_idx, 1);
        assert_eq!(ui.pending_agent_selection, Some(1));

        // User switches again to Gemini (idx 2) before Codex is acknowledged.
        ui.select_agent(2);
        ui.sync_selected_agent(Some("codex"), &agents);
        assert_eq!(ui.selected_agent_idx, 2);
        assert_eq!(ui.pending_agent_selection, Some(2));

        // Snapshot finally acknowledges Gemini -> pending clears.
        ui.sync_selected_agent(Some("gemini"), &agents);
        assert_eq!(ui.selected_agent_idx, 2);
        assert_eq!(ui.pending_agent_selection, None);

        // Subsequent external state restore applies normally.
        ui.sync_selected_agent(Some("claude"), &agents);
        assert_eq!(ui.selected_agent_idx, 0);
    }
}
