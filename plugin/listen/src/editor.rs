//! Tactile studio-hardware `egui` metering console (780x520) for `MaaC Listen`.
//!
//! Matches `MaaC Arranger`'s matte warm graphite chassis (`#18181a`), recessed
//! display wells (`#111113`), studio amber (`#e68639`), and macOS native SF Pro
//! / SF Mono typography with zero emojis and zero visual clutter.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use maac_workbench::agent::copy_to_clipboard;
use maac_workbench::listen::{
    mean_center_bands, BusRole, BusTelemetrySnapshot, FindingCategory, FindingSeverity,
    MixDiffReport, MixSessionReport, ReferencePreset, BAND_LABELS,
};
use nih_plug::prelude::*;
use nih_plug_egui::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText,
    Sense, Stroke, StrokeKind, Vec2,
};
use nih_plug_egui::{create_egui_editor, EguiState};

use crate::coordinator::{ListenCmd, ListenCoordinator, UiListenSnapshot};
use crate::MaacListenParams;

// Shared matte studio-hardware palette.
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
const TEAL: Color32 = Color32::from_rgb(92, 168, 164);

#[derive(Clone, Copy, Eq, PartialEq)]
enum LowerTab {
    Findings,
    Buses,
    Bars,
    Diff,
}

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
/// panels never execute while `baseview`'s `window_handler` `RefCell` is
/// mutably borrowed.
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
            .name("maac-listen-file-dialog".into())
            .spawn(move || {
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

struct ListenUiState {
    bus_name_draft: String,
    bus_name_synced_from: String,
    active_tab: LowerTab,
    spectrum_avg_mode: bool,
    show_baseline_overlay: bool,
    selected_bar: Option<u32>,
    prompt_text: String,
    show_ai_reply: bool,
    local_notice: Option<String>,
    selected_agent_idx: usize,
    file_dialogs: FileDialogDispatcher,
    pending_agent_selection: Option<usize>,
}

impl Default for ListenUiState {
    fn default() -> Self {
        Self {
            bus_name_draft: String::new(),
            bus_name_synced_from: String::new(),
            active_tab: LowerTab::Findings,
            spectrum_avg_mode: false,
            show_baseline_overlay: true,
            selected_bar: None,
            prompt_text: String::new(),
            show_ai_reply: true,
            local_notice: None,
            selected_agent_idx: 0,
            file_dialogs: FileDialogDispatcher::default(),
            pending_agent_selection: None,
        }
    }
}

impl ListenUiState {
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
    params: Arc<MaacListenParams>,
    coordinator: Arc<ListenCoordinator>,
    editor_state: Arc<EguiState>,
) -> Option<Box<dyn Editor>> {
    create_egui_editor(
        editor_state,
        ListenUiState::default(),
        |egui_ctx, _| {
            install_studio_fonts(egui_ctx);
            apply_hardware_theme(egui_ctx);
        },
        move |egui_ctx, setter, ui_state| {
            ui_state
                .file_dialogs
                .apply_pending_notices(&mut ui_state.local_notice);

            let snap = coordinator.snapshot();
            let active_ui = snap.ai_running
                || (!snap.frozen && (snap.own.host_playing || snap.own.momentary_lufs > -65.0));
            let repaint_ms = if active_ui { 40 } else { 220 };
            egui_ctx.request_repaint_after(std::time::Duration::from_millis(repaint_ms));
            if ui_state.bus_name_synced_from != snap.state.bus_name {
                ui_state.bus_name_draft = snap.state.bus_name.clone();
                ui_state.bus_name_synced_from = snap.state.bus_name.clone();
            }

            ui_state.sync_selected_agent(
                snap.state.selected_agent_bin.as_deref(),
                &snap.detected_agents,
            );

            // Accept dropped `.wav` reference tracks anywhere on the window.
            let dropped: Vec<PathBuf> = egui_ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .collect()
            });
            for path in dropped {
                if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
                {
                    coordinator.send(ListenCmd::LoadReferenceWav(path));
                    ui_state.local_notice = None;
                } else {
                    ui_state.local_notice =
                        Some("Drop a .wav file to load a reference track.".into());
                }
            }

            // 1. Top Console Header Bar
            egui::TopBottomPanel::top("listen_top_console")
                .exact_height(46.0)
                .frame(
                    egui::Frame::new()
                        .fill(BAR_BG)
                        .inner_margin(Margin::symmetric(12, 0))
                        .stroke(Stroke::new(1.0_f32, HAIRLINE)),
                )
                .show(egui_ctx, |ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        render_top_console(ui, &snap, &params, setter, &coordinator, ui_state);
                    });
                });

            // 2. Bottom AI Mix Advisor Console + Status Strip
            let bottom_h = if snap.ai_last_reply.is_some() && ui_state.show_ai_reply {
                88.0
            } else {
                64.0
            };
            egui::TopBottomPanel::bottom("listen_bottom_console")
                .exact_height(bottom_h)
                .frame(
                    egui::Frame::new()
                        .fill(BAR_BG)
                        .inner_margin(Margin::symmetric(12, 7))
                        .stroke(Stroke::new(1.0_f32, HAIRLINE)),
                )
                .show(egui_ctx, |ui| {
                    render_bottom_console(ui, &snap, &coordinator, ui_state);
                });

            // 3. Central Telemetry & Diagnostic Deck
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(CHASSIS)
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(egui_ctx, |ui| {
                    if let Some(err) = &snap.error_banner {
                        render_error_strip(ui, err, &coordinator);
                        ui.add_space(6.0);
                    }

                    // Upper 2-column Telemetry Deck (214 px)
                    let deck_h = 212.0;
                    let total_w = ui.available_width();
                    let left_w = (total_w * 0.625).floor();
                    let right_w = (total_w - left_w - 8.0).max(200.0);

                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.allocate_ui_with_layout(
                            vec2(left_w, deck_h),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                render_spectrum_panel(ui, &snap, ui_state, vec2(left_w, deck_h));
                            },
                        );
                        ui.allocate_ui_with_layout(
                            vec2(right_w, deck_h),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                render_loudness_rack(ui, &snap.own, vec2(right_w, deck_h));
                            },
                        );
                    });

                    ui.add_space(8.0);

                    // Lower Diagnostic / Multi-Bus / Bars Deck
                    render_lower_deck(ui, &snap, &coordinator, ui_state);
                });
        },
    )
}

fn render_top_console(
    ui: &mut egui::Ui,
    snap: &UiListenSnapshot,
    params: &Arc<MaacListenParams>,
    setter: &ParamSetter,
    coord: &Arc<ListenCoordinator>,
    ui_state: &mut ListenUiState,
) {
    ui.spacing_mut().item_spacing.x = 6.0;

    // MaaC vector mark + LISTEN wordmark
    let (logo_rect, _) = ui.allocate_exact_size(vec2(15.0, 16.0), Sense::hover());
    paint_maac_mark(ui.painter(), logo_rect);
    ui.label(
        RichText::new("LISTEN")
            .strong()
            .size(12.5)
            .color(TEXT_HI)
            .extra_letter_spacing(0.9),
    );

    hairline_vsep(ui, 20.0);

    // Role segmented switch: MASTER | BUS
    let is_master = snap.state.role == BusRole::Master;
    if let Some(sel_master) = segmented_pair(ui, "MASTER", "BUS", is_master, 54.0, 38.0) {
        let new_role = if sel_master {
            BusRole::Master
        } else {
            BusRole::Bus
        };
        let suggested_name = if sel_master && ui_state.bus_name_draft.starts_with("Bus") {
            "Master".to_owned()
        } else if !sel_master && ui_state.bus_name_draft == "Master" {
            "Bass".to_owned()
        } else {
            ui_state.bus_name_draft.clone()
        };
        ui_state.bus_name_draft = suggested_name.clone();
        coord.send(ListenCmd::SetBusIdentity {
            name: suggested_name,
            role: new_role,
        });
    }

    // Editable Bus Name well
    let name_edit = ui.add_sized(
        [86.0, 24.0],
        egui::TextEdit::singleline(&mut ui_state.bus_name_draft)
            .font(FontId::monospace(11.0))
            .hint_text("Bus name"),
    );
    if (name_edit.lost_focus() && ui_state.bus_name_draft != snap.state.bus_name)
        || (name_edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
    {
        coord.send(ListenCmd::SetBusIdentity {
            name: ui_state.bus_name_draft.clone(),
            role: snap.state.role,
        });
    }

    hairline_vsep(ui, 20.0);

    // Freeze LED pad (host-automatable param) + Reset button
    let frozen = params.freeze.value();
    if led_toggle_button(ui, "FRZ", frozen, AMBER, 52.0)
        .on_hover_text("Freeze measurements to inspect current mix state")
        .clicked()
    {
        let next = !frozen;
        setter.begin_set_parameter(&params.freeze);
        setter.set_parameter(&params.freeze, next);
        setter.end_set_parameter(&params.freeze);
        coord.send(ListenCmd::SetFrozen(next));
    }

    if flat_button(ui, "Reset", false, 44.0)
        .on_hover_text("Clear integrated loudness, peaks, and bar history")
        .clicked()
    {
        ui_state.selected_bar = None;
        coord.send(ListenCmd::ResetMeters);
    }

    let has_baseline = snap.baseline.is_some();
    if led_toggle_button(ui, "SNAP A", has_baseline, GREEN, 60.0)
        .on_hover_text(if has_baseline {
            "Update Baseline A snapshot with current live mix (use DIFF tab to compare or clear)"
        } else {
            "Pin current live multi-bus mix as Baseline A for Before/After comparison"
        })
        .clicked()
    {
        coord.send(ListenCmd::SaveBaseline);
        ui_state.show_baseline_overlay = true;
        ui_state.local_notice = None;
    }

    hairline_vsep(ui, 20.0);

    // Reference Target Selector + Load .wav
    let current_ref_label = match snap.state.reference_preset {
        ReferencePreset::CustomWav => snap
            .state
            .custom_reference_profile
            .as_ref()
            .map(|p| truncate_str(&p.name, 14))
            .unwrap_or_else(|| "Custom .wav".into()),
        other => match other {
            ReferencePreset::None => "No Target".into(),
            ReferencePreset::PopRock => "Pop/Rock".into(),
            ReferencePreset::EdmClub => "EDM/Club".into(),
            ReferencePreset::AcousticBallad => "Acoustic".into(),
            ReferencePreset::HipHopTrap => "Hip-Hop".into(),
            ReferencePreset::CustomWav => "Custom .wav".into(),
        },
    };
    egui::ComboBox::from_id_salt("ref_target_combo")
        .width(96.0)
        .selected_text(RichText::new(current_ref_label).size(10.5).color(TEXT_HI))
        .show_ui(ui, |ui| {
            for preset in [
                ReferencePreset::None,
                ReferencePreset::PopRock,
                ReferencePreset::EdmClub,
                ReferencePreset::AcousticBallad,
                ReferencePreset::HipHopTrap,
            ] {
                if ui
                    .selectable_label(snap.state.reference_preset == preset, preset.label())
                    .clicked()
                {
                    coord.send(ListenCmd::SetReferencePreset(preset));
                }
            }
            if snap.state.custom_reference_profile.is_some() {
                let lbl = snap
                    .state
                    .custom_reference_profile
                    .as_ref()
                    .map(|p| format!("WAV: {}", p.name))
                    .unwrap_or_else(|| "Custom .wav".into());
                if ui
                    .selectable_label(
                        snap.state.reference_preset == ReferencePreset::CustomWav,
                        lbl,
                    )
                    .clicked()
                {
                    coord.send(ListenCmd::SetReferencePreset(ReferencePreset::CustomWav));
                }
            }
        });

    if flat_button(ui, "Ref .wav", false, 56.0)
        .on_hover_text("Load a commercial reference .wav to compare tonal balance & loudness")
        .clicked()
    {
        let coord = Arc::clone(coord);
        ui_state.file_dialogs.launch(
            Some(ui.ctx().clone()),
            || {
                rfd::FileDialog::new()
                    .add_filter("WAV audio", &["wav", "WAV"])
                    .pick_file()
            },
            move |path| {
                coord.send(ListenCmd::LoadReferenceWav(path));
                Some(DialogNotice::Clear)
            },
        );
    }

    // Right-aligned live bus hub status indicator
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let bus_count = snap.session.buses.len().max(1);
        let (dot_col, txt) = if frozen {
            (AMBER, format!("HOLD · {bus_count}B"))
        } else if snap.own.host_playing {
            (GREEN, format!("LIVE · {bus_count}B"))
        } else {
            (TEAL, format!("IDLE · {bus_count}B"))
        };
        ui.label(RichText::new(txt).monospace().size(10.0).color(TEXT_MID));
        let (dot_r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
        ui.painter().circle_filled(dot_r.center(), 3.2, dot_col);
    });
}

fn render_spectrum_panel(
    ui: &mut egui::Ui,
    snap: &UiListenSnapshot,
    ui_state: &mut ListenUiState,
    size: Vec2,
) {
    egui::Frame::new()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0_f32, HAIRLINE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_min_size(vec2(size.x - 22.0, size.y - 16.0));
            ui.set_max_size(vec2(size.x - 22.0, size.y - 16.0));

            // Micro-header row
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let title = match ui_state.selected_bar {
                    Some(bar) => format!("10-OCTAVE SPECTRUM · BAR {bar}"),
                    None => "10-OCTAVE SPECTRUM".into(),
                };
                ui.label(RichText::new(title).size(9.5).strong().color(
                    if ui_state.selected_bar.is_some() {
                        AMBER
                    } else {
                        TEXT_MID
                    },
                ));

                if ui_state.selected_bar.is_some() && flat_button(ui, "Live", false, 34.0).clicked()
                {
                    ui_state.selected_bar = None;
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(sel_avg) =
                        segmented_pair(ui, "LIVE", "AVG", !ui_state.spectrum_avg_mode, 34.0, 32.0)
                    {
                        ui_state.spectrum_avg_mode = !sel_avg;
                    }
                    if snap.baseline.is_some()
                        && flat_button(ui, "BASE A", ui_state.show_baseline_overlay, 48.0)
                            .on_hover_text(
                                "Overlay pinned Baseline A 10-octave curve & band deltas",
                            )
                            .clicked()
                    {
                        ui_state.show_baseline_overlay = !ui_state.show_baseline_overlay;
                    }
                    if let Some(rd) = &snap.session.reference_delta {
                        ui.label(
                            RichText::new(format!(
                                "REF {} ({:+.1} LU)",
                                truncate_str(&rd.reference_name, 12),
                                rd.lufs_delta
                            ))
                            .monospace()
                            .size(9.5)
                            .color(TEAL),
                        );
                    }
                });
            });

            ui.add_space(4.0);

            // Custom-painted 10-band studio analyzer canvas
            let plot_size = vec2(ui.available_width(), ui.available_height().max(120.0));
            let (rect, _) = ui.allocate_exact_size(plot_size, Sense::hover());
            paint_octave_spectrum(ui.painter(), rect, snap, ui_state);
        });
}

fn paint_octave_spectrum(
    p: &egui::Painter,
    rect: Rect,
    snap: &UiListenSnapshot,
    ui_state: &ListenUiState,
) {
    let label_h = 16.0;
    let top_pad = 14.0;
    let left_pad = 26.0;
    let right_pad = 6.0;
    let plot = Rect::from_min_max(
        pos2(rect.left() + left_pad, rect.top() + top_pad),
        pos2(rect.right() - right_pad, rect.bottom() - label_h),
    );
    if plot.width() < 40.0 || plot.height() < 40.0 {
        return;
    }

    let db_min = -60.0_f32;
    let db_max = 0.0_f32;
    let db_to_y = |db: f64| -> f32 {
        let t = ((db as f32 - db_min) / (db_max - db_min)).clamp(0.0, 1.0);
        plot.bottom() - t * plot.height()
    };

    // Subtle recessed dB grid lines
    for db in [0, -12, -24, -36, -48, -60] {
        let y = db_to_y(f64::from(db));
        p.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0_f32, if db == -60 { HAIRLINE } else { HAIRLINE_SOFT }),
        );
        if db != -60 {
            p.text(
                pos2(plot.left() - 4.0, y),
                Align2::RIGHT_CENTER,
                format!("{db}"),
                FontId::monospace(8.5),
                TEXT_LO,
            );
        }
    }

    // Choose bands to render (selected bar, avg, or live).
    let selected_bar_data = ui_state
        .selected_bar
        .and_then(|bn| snap.own.bars.iter().find(|b| b.bar == bn));
    let fg_bands = if let Some(br) = selected_bar_data {
        br.bands_db
    } else if ui_state.spectrum_avg_mode {
        snap.own.avg_bands_db
    } else {
        snap.own.realtime_bands_db
    };
    let bg_bands = snap.own.avg_bands_db;
    let hold_bands = snap.own.peak_hold_bands_db;

    // Identify bands currently flagged for cross-bus masking involving this bus (or Master).
    let mut clash_bands = [false; 10];
    for f in &snap.session.findings {
        if f.category == FindingCategory::Masking {
            if let Some(idx) = f.band_index {
                if idx < 10
                    && (snap.own.role == BusRole::Master
                        || f.bus_names.iter().any(|n| n == &snap.own.bus_name))
                {
                    clash_bands[idx] = true;
                }
            }
        }
    }

    let col_w = plot.width() / 10.0;
    let bar_w = (col_w * 0.58).clamp(12.0, 30.0);

    // Compute loudness-aligned reference curve y-positions if a reference is active.
    let active_ref = snap.own.reference.as_ref();
    let mix_mean_db = {
        let mut sum = 0.0_f64;
        let mut cnt = 0usize;
        for i in 0..10 {
            if snap.own.available_bands[i] && bg_bands[i] > -110.0 {
                sum += bg_bands[i];
                cnt += 1;
            }
        }
        if cnt > 0 {
            sum / cnt as f64
        } else {
            -24.0
        }
    };
    let ref_curve_pts: Option<[egui::Pos2; 10]> = active_ref.map(|r| {
        let rel = mean_center_bands(r.relative_bands_db);
        std::array::from_fn(|i| {
            let cx = plot.left() + (i as f32 + 0.5) * col_w;
            let target_db = (mix_mean_db + rel[i]).clamp(-60.0, 0.0);
            pos2(cx, db_to_y(target_db))
        })
    });

    let own_baseline_diff = snap.diff.as_ref().and_then(|d| {
        d.buses
            .iter()
            .find(|b| b.bus_id == snap.own.bus_id)
            .or_else(|| {
                d.buses.iter().find(|b| {
                    b.role == snap.own.role && b.bus_name.eq_ignore_ascii_case(&snap.own.bus_name)
                })
            })
    });
    let show_base_curve = ui_state.show_baseline_overlay && own_baseline_diff.is_some();

    for i in 0..10 {
        let cx = plot.left() + (i as f32 + 0.5) * col_w;
        let avail = snap.own.available_bands[i];

        // Subtle clash column wash behind clashing frequency band
        if clash_bands[i] {
            let wash = Rect::from_min_max(
                pos2(cx - col_w * 0.44, plot.top()),
                pos2(cx + col_w * 0.44, plot.bottom()),
            );
            p.rect_filled(wash, 2.0, RED.linear_multiply(0.11));
            p.text(
                pos2(cx, rect.top() + 5.0),
                Align2::CENTER_CENTER,
                "MASK",
                FontId::monospace(8.0),
                RED,
            );
        }

        if avail {
            // Integrated average ghost bar
            if bg_bands[i] > -60.0 {
                let y_avg = db_to_y(bg_bands[i]);
                let avg_rect = Rect::from_min_max(
                    pos2(cx - bar_w * 0.5 - 2.0, y_avg),
                    pos2(cx + bar_w * 0.5 + 2.0, plot.bottom()),
                );
                p.rect_filled(avg_rect, 1.5, Color32::from_rgb(52, 54, 62));
            }

            // Primary active bar (live or selected bar)
            if fg_bands[i] > -60.0 {
                let y_fg = db_to_y(fg_bands[i]);
                let fg_rect = Rect::from_min_max(
                    pos2(cx - bar_w * 0.5, y_fg),
                    pos2(cx + bar_w * 0.5, plot.bottom()),
                );
                let fill = if clash_bands[i] {
                    RED.linear_multiply(0.88)
                } else if ui_state.selected_bar.is_some() {
                    TEAL.linear_multiply(0.9)
                } else {
                    AMBER.linear_multiply(0.86)
                };
                p.rect_filled(fg_rect, 1.5, fill);
            }

            // Peak-hold horizontal cap (in live mode)
            if selected_bar_data.is_none() && !ui_state.spectrum_avg_mode && hold_bands[i] > -59.5 {
                let y_hold = db_to_y(hold_bands[i]);
                p.line_segment(
                    [
                        pos2(cx - bar_w * 0.5, y_hold),
                        pos2(cx + bar_w * 0.5, y_hold),
                    ],
                    Stroke::new(2.0_f32, if clash_bands[i] { RED } else { TEXT_HI }),
                );
            }
        }

        // Reference tonal delta tag if deviating >= 3.5 dB (and not obscured by MASK or BASE A tags)
        if !clash_bands[i] && !show_base_curve {
            if let Some(rd) = &snap.session.reference_delta {
                let d = rd.band_deltas_db[i];
                if d.abs() >= 3.5 && (1..=8).contains(&i) {
                    p.text(
                        pos2(cx, rect.top() + 5.0),
                        Align2::CENTER_CENTER,
                        format!("{d:+.0}"),
                        FontId::monospace(8.5),
                        if d > 0.0 { AMBER } else { TEAL },
                    );
                }
            }
        }

        // Frequency label at bottom
        p.text(
            pos2(cx, plot.bottom() + 9.0),
            Align2::CENTER_CENTER,
            BAND_LABELS[i],
            FontId::monospace(8.5),
            if clash_bands[i] { RED } else { TEXT_LO },
        );
    }

    // Draw smooth Reference Target Curve polyline overlay on top
    if let Some(pts) = ref_curve_pts {
        for seg in pts.windows(2) {
            p.line_segment([seg[0], seg[1]], Stroke::new(1.6_f32, TEAL));
        }
        for pt in pts {
            p.circle_filled(pt, 2.2, TEAL);
        }
    }

    // Draw Baseline A 10-octave curve overlay + per-band Δ dB tags when enabled
    if show_base_curve {
        if let Some(bd) = own_baseline_diff {
            let mut base_pts = [egui::Pos2::ZERO; 10];
            let mut base_len = 0usize;
            for i in 0..10 {
                let cx = plot.left() + (i as f32 + 0.5) * col_w;
                if bd.available_bands[i] && bd.before_bands_db[i] > -60.0 {
                    base_pts[base_len] = pos2(cx, db_to_y(bd.before_bands_db[i]));
                    base_len += 1;
                }
                if !clash_bands[i]
                    && bd.available_bands[i]
                    && bd.before_bands_db[i] > -60.0
                    && bd.after_bands_db[i] > -60.0
                    && bd.delta_bands_db[i].abs() >= 1.5
                {
                    let d = bd.delta_bands_db[i];
                    p.text(
                        pos2(cx, rect.top() + 5.0),
                        Align2::CENTER_CENTER,
                        format!("{d:+.0}"),
                        FontId::monospace(8.5),
                        if d < 0.0 { GREEN } else { AMBER },
                    );
                }
            }
            for seg in base_pts[..base_len].windows(2) {
                p.line_segment(
                    [seg[0], seg[1]],
                    Stroke::new(1.5_f32, GREEN.linear_multiply(0.85)),
                );
            }
            for &pt in &base_pts[..base_len] {
                p.circle_filled(pt, 2.2, GREEN);
            }
        }
    }
}

fn render_loudness_rack(ui: &mut egui::Ui, own: &BusTelemetrySnapshot, size: Vec2) {
    egui::Frame::new()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0_f32, HAIRLINE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(9, 7))
        .show(ui, |ui| {
            ui.set_min_size(vec2(size.x - 20.0, size.y - 16.0));
            ui.set_max_size(vec2(size.x - 20.0, size.y - 16.0));

            ui.label(
                RichText::new("LOUDNESS & STEREO")
                    .size(9.5)
                    .strong()
                    .color(TEXT_MID),
            );
            ui.add_space(5.0);

            let cell_w = ((ui.available_width() - 6.0) * 0.5).floor();
            let cell_h = 37.0;

            let fmt_lufs = |v: f64| -> String {
                if v <= -110.0 {
                    "-inf".into()
                } else {
                    format!("{v:.1}")
                }
            };
            let fmt_tp = |v: f64| -> String {
                if v <= -110.0 {
                    "-inf".into()
                } else {
                    format!("{v:+.2}")
                }
            };

            // Row 1: INT LUFS | SHORT LUFS
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                lcd_cell(
                    ui,
                    vec2(cell_w, cell_h),
                    "INT LUFS",
                    &fmt_lufs(own.integrated_lufs),
                    AMBER,
                );
                lcd_cell(
                    ui,
                    vec2(cell_w, cell_h),
                    "SHORT (3s)",
                    &fmt_lufs(own.short_term_lufs),
                    TEXT_HI,
                );
            });
            ui.add_space(5.0);

            // Row 2: TRUE PEAK | CREST
            let tp_col = if own.clipped_samples > 0 || own.true_peak_db > -1.0 {
                RED
            } else if own.true_peak_db > -2.5 {
                AMBER
            } else {
                GREEN
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                lcd_cell(
                    ui,
                    vec2(cell_w, cell_h),
                    "TRUE PEAK dBTP",
                    &fmt_tp(own.true_peak_db),
                    tp_col,
                );
                lcd_cell(
                    ui,
                    vec2(cell_w, cell_h),
                    "CREST dB",
                    &format!("{:.1}", own.crest_db),
                    if own.crest_db > 0.1 && own.crest_db < 5.0 {
                        AMBER
                    } else {
                        TEXT_HI
                    },
                );
            });
            ui.add_space(5.0);

            // Row 3: LRA | MONO LOSS
            let mono_col = if own.mono_loss_db < -6.0 {
                RED
            } else if own.mono_loss_db < -3.5 {
                AMBER
            } else {
                TEXT_HI
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                lcd_cell(
                    ui,
                    vec2(cell_w, cell_h),
                    "LRA (LU)",
                    &format!("{:.1}", own.loudness_range_lu),
                    TEXT_MID,
                );
                lcd_cell(
                    ui,
                    vec2(cell_w, cell_h),
                    "MONO LOSS dB",
                    &format!("{:.1}", own.mono_loss_db),
                    mono_col,
                );
            });

            ui.add_space(7.0);

            // Stereo Phase Correlation Bar (-1 .. 0 .. +1)
            paint_correlation_bar(ui, own.correlation);
            ui.add_space(4.0);
            // L/R Balance Bar
            paint_balance_bar(ui, own.lr_balance_db);
        });
}

fn lcd_cell(ui: &mut egui::Ui, size: Vec2, label: &str, value: &str, val_color: Color32) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 3.0, Color32::from_rgb(22, 22, 26));
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(1.0_f32, HAIRLINE_SOFT),
        StrokeKind::Inside,
    );
    p.text(
        pos2(rect.left() + 7.0, rect.top() + 8.5),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(8.5),
        TEXT_LO,
    );
    p.text(
        pos2(rect.left() + 7.0, rect.bottom() - 12.0),
        Align2::LEFT_CENTER,
        value,
        FontId::monospace(14.5),
        val_color,
    );
}

fn paint_correlation_bar(ui: &mut egui::Ui, corr: f64) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
    let p = ui.painter();
    p.text(
        pos2(rect.left(), rect.top() + 5.0),
        Align2::LEFT_CENTER,
        "PHASE CORR",
        FontId::proportional(8.5),
        TEXT_LO,
    );
    let val_col = if corr < 0.0 {
        RED
    } else if corr < 0.2 {
        AMBER
    } else {
        GREEN
    };
    p.text(
        pos2(rect.right(), rect.top() + 5.0),
        Align2::RIGHT_CENTER,
        format!("{corr:+.2}"),
        FontId::monospace(9.5),
        val_col,
    );
    let track = Rect::from_min_max(
        pos2(rect.left(), rect.bottom() - 8.0),
        pos2(rect.right(), rect.bottom() - 1.0),
    );
    p.rect_filled(track, 2.0, Color32::from_rgb(26, 26, 30));
    p.rect_stroke(
        track,
        2.0,
        Stroke::new(1.0_f32, HAIRLINE),
        StrokeKind::Inside,
    );

    let mid_x = track.center().x;
    let c = (corr as f32).clamp(-1.0, 1.0);
    let end_x = mid_x + c * (track.width() * 0.5 - 1.0);
    let fill_rect = if c >= 0.0 {
        Rect::from_min_max(
            pos2(mid_x, track.top() + 1.0),
            pos2(end_x, track.bottom() - 1.0),
        )
    } else {
        Rect::from_min_max(
            pos2(end_x, track.top() + 1.0),
            pos2(mid_x, track.bottom() - 1.0),
        )
    };
    p.rect_filled(fill_rect, 1.0, val_col.linear_multiply(0.85));
    p.line_segment(
        [pos2(mid_x, track.top()), pos2(mid_x, track.bottom())],
        Stroke::new(1.0_f32, TEXT_LO),
    );
}

fn paint_balance_bar(ui: &mut egui::Ui, balance_db: f64) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
    let p = ui.painter();
    p.text(
        pos2(rect.left(), rect.top() + 5.0),
        Align2::LEFT_CENTER,
        "L/R BAL",
        FontId::proportional(8.5),
        TEXT_LO,
    );
    let bal_txt = if balance_db.abs() < 0.15 {
        "CENTER".to_owned()
    } else if balance_db > 0.0 {
        format!("R +{:.1} dB", balance_db)
    } else {
        format!("L +{:.1} dB", balance_db.abs())
    };
    p.text(
        pos2(rect.right(), rect.top() + 5.0),
        Align2::RIGHT_CENTER,
        bal_txt,
        FontId::monospace(9.5),
        if balance_db.abs() > 3.0 {
            AMBER
        } else {
            TEXT_MID
        },
    );
    let track = Rect::from_min_max(
        pos2(rect.left(), rect.bottom() - 7.0),
        pos2(rect.right(), rect.bottom() - 1.0),
    );
    p.rect_filled(track, 2.0, Color32::from_rgb(26, 26, 30));
    p.rect_stroke(
        track,
        2.0,
        Stroke::new(1.0_f32, HAIRLINE),
        StrokeKind::Inside,
    );

    let mid_x = track.center().x;
    let norm = (balance_db as f32 / 12.0).clamp(-1.0, 1.0);
    let needle_x = mid_x + norm * (track.width() * 0.5 - 3.0);
    p.line_segment(
        [pos2(mid_x, track.top()), pos2(mid_x, track.bottom())],
        Stroke::new(1.0_f32, TEXT_LO),
    );
    p.rect_filled(
        Rect::from_center_size(
            pos2(needle_x, track.center().y),
            vec2(5.0, track.height() - 1.0),
        ),
        1.0,
        AMBER,
    );
}

fn render_lower_deck(
    ui: &mut egui::Ui,
    snap: &UiListenSnapshot,
    coord: &Arc<ListenCoordinator>,
    ui_state: &mut ListenUiState,
) {
    // Tab strip + quick bus preset pills
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let f_cnt = snap.session.findings.len();
        let b_cnt = snap.session.buses.len();
        let bar_cnt = snap.own.bars.len();

        if tab_pill(
            ui,
            &format!("FINDINGS ({f_cnt})"),
            ui_state.active_tab == LowerTab::Findings,
            f_cnt > 0,
        )
        .clicked()
        {
            ui_state.active_tab = LowerTab::Findings;
        }
        if tab_pill(
            ui,
            &format!("BUSES ({b_cnt})"),
            ui_state.active_tab == LowerTab::Buses,
            false,
        )
        .clicked()
        {
            ui_state.active_tab = LowerTab::Buses;
        }
        if tab_pill(
            ui,
            &format!("BARS ({bar_cnt})"),
            ui_state.active_tab == LowerTab::Bars,
            false,
        )
        .clicked()
        {
            ui_state.active_tab = LowerTab::Bars;
        }
        let (diff_lbl, diff_alert) = match &snap.diff {
            Some(d) => (
                format!(
                    "DIFF (-{}/+{})",
                    d.resolved_findings.len(),
                    d.new_findings.len()
                ),
                !d.new_findings.is_empty(),
            ),
            None => ("DIFF".into(), false),
        };
        if tab_pill(
            ui,
            &diff_lbl,
            ui_state.active_tab == LowerTab::Diff,
            diff_alert,
        )
        .clicked()
        {
            ui_state.active_tab = LowerTab::Diff;
        }

        // Quick 1-click bus presets right-aligned
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 3.0;
            for (lbl, role) in [
                ("Vocal", BusRole::Bus),
                ("Lead", BusRole::Bus),
                ("Bass", BusRole::Bus),
                ("Drums", BusRole::Bus),
                ("Master", BusRole::Master),
            ] {
                let active =
                    snap.state.bus_name.eq_ignore_ascii_case(lbl) && snap.state.role == role;
                if flat_button(ui, lbl, active, 44.0).clicked() {
                    ui_state.bus_name_draft = lbl.to_owned();
                    coord.send(ListenCmd::SetBusIdentity {
                        name: lbl.to_owned(),
                        role,
                    });
                }
            }
            ui.label(RichText::new("TAG").size(9.0).color(TEXT_LO));
        });
    });

    ui.add_space(4.0);

    egui::Frame::new()
        .fill(WELL_BG)
        .stroke(Stroke::new(1.0_f32, HAIRLINE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::same(1))
        .show(ui, |ui| {
            let h = ui.available_height().max(90.0);
            match ui_state.active_tab {
                LowerTab::Findings => render_findings_list(ui, &snap.session, h),
                LowerTab::Buses => render_buses_table(ui, &snap.session, &snap.state.bus_id, h),
                LowerTab::Bars => render_bars_strip(ui, snap, ui_state, h),
                LowerTab::Diff => render_diff_panel(ui, snap, coord, ui_state, h),
            }
        });
}

fn render_findings_list(ui: &mut egui::Ui, session: &MixSessionReport, h: f32) {
    egui::ScrollArea::vertical()
        .id_salt("listen_findings_scroll")
        .max_height(h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if session.findings.is_empty() {
                ui.add_space((h * 0.32).max(16.0));
                ui.vertical_centered(|ui| {
                    let msg = if session.buses.iter().all(|b| b.frames_measured == 0) {
                        "PLAY YOUR DAW TO CAPTURE LIVE MIX TELEMETRY"
                    } else {
                        "NO TECHNICAL MIXING ISSUES DETECTED"
                    };
                    ui.label(RichText::new(msg).size(10.5).strong().color(TEXT_MID));
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "Insert additional MaaC Listen instances on Kick, Bass, or Lead buses to detect cross-bus masking.",
                        )
                        .size(10.0)
                        .color(TEXT_LO),
                    );
                });
                return;
            }

            for (idx, f) in session.findings.iter().enumerate() {
                let row_bg = if idx % 2 == 0 { ROW_EVEN } else { ROW_ODD };
                let sev_col = match f.severity {
                    FindingSeverity::Critical => RED,
                    FindingSeverity::Warning => AMBER,
                    FindingSeverity::Info => TEAL,
                };
                egui::Frame::new()
                    .fill(row_bg)
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            badge_chip(ui, f.category.tag(), sev_col);
                            ui.label(RichText::new(&f.summary).size(11.0).color(TEXT_HI));
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(44.0);
                            ui.label(RichText::new(&f.suggestion).size(10.0).color(TEXT_LO));
                        });
                    });
            }
        });
}

fn render_buses_table(ui: &mut egui::Ui, session: &MixSessionReport, own_id: &str, h: f32) {
    egui::ScrollArea::vertical()
        .id_salt("listen_buses_scroll")
        .max_height(h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (idx, b) in session.buses.iter().enumerate() {
                let is_self = b.bus_id == own_id;
                let row_bg = if idx % 2 == 0 { ROW_EVEN } else { ROW_ODD };
                let (row_rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(row_rect, 0.0, row_bg);
                if is_self {
                    p.rect_filled(
                        Rect::from_min_size(row_rect.min, vec2(3.0, row_rect.height())),
                        0.0,
                        AMBER,
                    );
                }
                p.line_segment(
                    [
                        pos2(row_rect.left(), row_rect.bottom()),
                        pos2(row_rect.right(), row_rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, HAIRLINE_SOFT),
                );

                let inner = Rect::from_min_max(
                    pos2(row_rect.left() + 10.0, row_rect.top()),
                    pos2(row_rect.right() - 8.0, row_rect.bottom()),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                child.spacing_mut().item_spacing.x = 10.0;
                badge_chip(
                    &mut child,
                    b.role.label(),
                    if b.role == BusRole::Master {
                        AMBER
                    } else {
                        TEAL
                    },
                );
                child.allocate_ui_with_layout(
                    vec2(120.0, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(&b.bus_name)
                                .strong()
                                .size(11.0)
                                .color(if is_self { TEXT_HI } else { TEXT_MID }),
                        );
                    },
                );
                let ilufs = if b.integrated_lufs <= -110.0 {
                    "-inf".into()
                } else {
                    format!("{:.1} LUFS", b.integrated_lufs)
                };
                let tp = if b.true_peak_db <= -110.0 {
                    "-inf".into()
                } else {
                    format!("{:+.2} dBTP", b.true_peak_db)
                };
                let dom = maac_workbench::listen::dominant_band_label(
                    &b.avg_bands_db,
                    &b.available_bands,
                );
                child.label(RichText::new(ilufs).monospace().size(10.5).color(TEXT_HI));
                child.label(
                    RichText::new(tp)
                        .monospace()
                        .size(10.5)
                        .color(if b.true_peak_db > -1.0 { RED } else { TEXT_MID }),
                );
                child.label(
                    RichText::new(format!("corr {:+.2}", b.correlation))
                        .monospace()
                        .size(10.0)
                        .color(if b.correlation < 0.15 { RED } else { TEXT_LO }),
                );
                child.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(dom).monospace().size(10.0).color(TEXT_MID));
                });
            }
        });
}

fn render_bars_strip(
    ui: &mut egui::Ui,
    snap: &UiListenSnapshot,
    ui_state: &mut ListenUiState,
    h: f32,
) {
    if snap.own.bars.is_empty() {
        ui.add_space((h * 0.34).max(16.0));
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("NO BAR TELEMETRY RECORDED YET")
                    .size(10.5)
                    .strong()
                    .color(TEXT_MID),
            );
            ui.label(
                RichText::new("Press Play in your DAW to map loudness & clashes bar-by-bar.")
                    .size(10.0)
                    .color(TEXT_LO),
            );
        });
        return;
    }

    let plot_h = (h - 8.0).max(76.0);
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width() - 8.0, plot_h), Sense::click());
    let p = ui.painter();
    let inner = rect.shrink2(vec2(8.0, 6.0));
    let n = snap.own.bars.len().min(48);
    let step_w = (inner.width() / n as f32).clamp(12.0, 36.0);

    for (idx, br) in snap.own.bars.iter().take(n).enumerate() {
        let x0 = inner.left() + idx as f32 * step_w;
        let bar_rect = Rect::from_min_max(
            pos2(x0 + 1.5, inner.top() + 8.0),
            pos2(x0 + step_w - 1.5, inner.bottom() - 14.0),
        );
        let norm = ((br.lufs as f32 + 48.0) / 48.0).clamp(0.05, 1.0);
        let fill_top = bar_rect.bottom() - norm * bar_rect.height();
        let fill_rect = Rect::from_min_max(
            pos2(bar_rect.left(), fill_top),
            pos2(bar_rect.right(), bar_rect.bottom()),
        );
        let selected = ui_state.selected_bar == Some(br.bar);
        let hot = br.true_peak_db > -1.0 || br.clipped_samples > 0;
        let fill_col = if selected {
            TEAL
        } else if hot {
            RED.linear_multiply(0.85)
        } else {
            AMBER.linear_multiply(0.75)
        };
        p.rect_filled(fill_rect, 1.5, fill_col);
        if selected {
            p.rect_stroke(
                bar_rect.expand(1.0),
                2.0,
                Stroke::new(1.0_f32, TEXT_HI),
                StrokeKind::Outside,
            );
        }
        if step_w >= 18.0 || idx % 2 == 0 {
            p.text(
                pos2(bar_rect.center().x, inner.bottom() - 5.0),
                Align2::CENTER_CENTER,
                format!("{}", br.bar),
                FontId::monospace(8.5),
                if selected { TEXT_HI } else { TEXT_LO },
            );
        }
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                if pos.x >= x0 && pos.x < x0 + step_w {
                    ui_state.selected_bar = if selected { None } else { Some(br.bar) };
                }
            }
        }
    }
}

fn render_diff_panel(
    ui: &mut egui::Ui,
    snap: &UiListenSnapshot,
    coord: &Arc<ListenCoordinator>,
    ui_state: &mut ListenUiState,
    h: f32,
) {
    let Some(diff) = &snap.diff else {
        ui.add_space((h * 0.28).max(14.0));
        ui.vertical_centered(|ui| {
            ui.label(
                RichText::new("NO BASELINE A PINNED YET")
                    .size(10.5)
                    .strong()
                    .color(TEXT_MID),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Click SNAP A (or run `maac listen --save-baseline`) to capture a Before snapshot, then tweak EQ/dynamics and compare.",
                )
                .size(10.0)
                .color(TEXT_LO),
            );
            ui.add_space(8.0);
            if flat_button(ui, "SNAP BASELINE A", true, 128.0).clicked() {
                coord.send(ListenCmd::SaveBaseline);
                ui_state.show_baseline_overlay = true;
            }
        });
        return;
    };

    render_diff_contents(ui, diff, &snap.state.bus_id, coord, ui_state, h);
}

fn render_diff_contents(
    ui: &mut egui::Ui,
    diff: &MixDiffReport,
    own_id: &str,
    coord: &Arc<ListenCoordinator>,
    ui_state: &mut ListenUiState,
    h: f32,
) {
    // Compact baseline control strip
    egui::Frame::new()
        .fill(BAR_BG)
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(format!("BASELINE: {}", diff.baseline_label.to_uppercase()))
                        .monospace()
                        .size(9.5)
                        .strong()
                        .color(GREEN),
                );
                badge_chip(
                    ui,
                    &format!("RESOLVED {}", diff.resolved_findings.len()),
                    GREEN,
                );
                if !diff.new_findings.is_empty() {
                    badge_chip(ui, &format!("NEW {}", diff.new_findings.len()), RED);
                }
                if !diff.persistent_findings.is_empty() {
                    badge_chip(
                        ui,
                        &format!("PERSIST {}", diff.persistent_findings.len()),
                        AMBER,
                    );
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if flat_button(ui, "CLEAR A", false, 58.0).clicked() {
                        coord.send(ListenCmd::ClearBaseline);
                    }
                    if flat_button(ui, "COPY DIFF", false, 68.0).clicked() {
                        if let Some(md) = coord.format_diff_markdown() {
                            match copy_to_clipboard(&md) {
                                Ok(()) => {
                                    ui_state.local_notice =
                                        Some("Copied Before/After mix diff to clipboard.".into());
                                }
                                Err(err) => {
                                    ui_state.local_notice =
                                        Some(format!("Clipboard failed: {err}"));
                                }
                            }
                        }
                    }
                    if flat_button(ui, "RE-SNAP A", false, 66.0).clicked() {
                        coord.send(ListenCmd::SaveBaseline);
                    }
                });
            });
        });

    egui::ScrollArea::vertical()
        .id_salt("listen_diff_scroll")
        .max_height((h - 32.0).max(56.0))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;

            for (idx, b) in diff.buses.iter().enumerate() {
                let is_self = b.bus_id == own_id;
                let row_bg = if idx % 2 == 0 { ROW_EVEN } else { ROW_ODD };
                let (row_rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(row_rect, 0.0, row_bg);
                if is_self {
                    p.rect_filled(
                        Rect::from_min_size(row_rect.min, vec2(3.0, row_rect.height())),
                        0.0,
                        GREEN,
                    );
                }
                p.line_segment(
                    [
                        pos2(row_rect.left(), row_rect.bottom()),
                        pos2(row_rect.right(), row_rect.bottom()),
                    ],
                    Stroke::new(1.0_f32, HAIRLINE_SOFT),
                );

                let inner = Rect::from_min_max(
                    pos2(row_rect.left() + 10.0, row_rect.top()),
                    pos2(row_rect.right() - 8.0, row_rect.bottom()),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(inner)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                child.spacing_mut().item_spacing.x = 10.0;
                badge_chip(
                    &mut child,
                    b.role.label(),
                    if b.role == BusRole::Master {
                        AMBER
                    } else {
                        TEAL
                    },
                );
                child.allocate_ui_with_layout(
                    vec2(96.0, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(&b.bus_name)
                                .strong()
                                .size(10.5)
                                .color(if is_self { TEXT_HI } else { TEXT_MID }),
                        );
                    },
                );
                child.label(
                    RichText::new(format!("LUFS {:+.1}", b.delta_lufs))
                        .monospace()
                        .size(10.0)
                        .color(if b.delta_lufs.abs() >= 0.5 {
                            AMBER
                        } else {
                            TEXT_MID
                        }),
                );
                child.label(
                    RichText::new(format!("TP {:+.2}", b.delta_true_peak_db))
                        .monospace()
                        .size(10.0)
                        .color(if b.delta_true_peak_db > 0.3 {
                            RED
                        } else if b.delta_true_peak_db < -0.3 {
                            GREEN
                        } else {
                            TEXT_MID
                        }),
                );
                child.label(
                    RichText::new(format!("CREST {:+.1}", b.delta_crest_db))
                        .monospace()
                        .size(10.0)
                        .color(TEXT_MID),
                );
                child.label(
                    RichText::new(format!("CORR {:+.2}", b.delta_correlation))
                        .monospace()
                        .size(10.0)
                        .color(if b.delta_correlation > 0.05 {
                            GREEN
                        } else if b.delta_correlation < -0.05 {
                            RED
                        } else {
                            TEXT_LO
                        }),
                );
                child.label(
                    RichText::new(format!("MONO {:+.1}", b.delta_mono_loss_db))
                        .monospace()
                        .size(10.0)
                        .color(if b.delta_mono_loss_db > 0.5 {
                            GREEN
                        } else if b.delta_mono_loss_db < -0.5 {
                            RED
                        } else {
                            TEXT_LO
                        }),
                );
            }

            let mut row_idx = diff.buses.len();
            for f in &diff.resolved_findings {
                let row_bg = if row_idx.is_multiple_of(2) {
                    ROW_EVEN
                } else {
                    ROW_ODD
                };
                row_idx += 1;
                egui::Frame::new()
                    .fill(row_bg)
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            badge_chip(ui, "RESOLVED", GREEN);
                            badge_chip(ui, f.category.tag(), GREEN);
                            ui.label(RichText::new(&f.summary).size(10.5).color(TEXT_MID));
                        });
                    });
            }
            for f in &diff.new_findings {
                let row_bg = if row_idx.is_multiple_of(2) {
                    ROW_EVEN
                } else {
                    ROW_ODD
                };
                row_idx += 1;
                egui::Frame::new()
                    .fill(row_bg)
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            badge_chip(ui, "NEW", RED);
                            badge_chip(ui, f.category.tag(), RED);
                            ui.label(RichText::new(&f.summary).size(10.5).color(TEXT_HI));
                        });
                    });
            }
            for f in &diff.persistent_findings {
                let row_bg = if row_idx.is_multiple_of(2) {
                    ROW_EVEN
                } else {
                    ROW_ODD
                };
                row_idx += 1;
                egui::Frame::new()
                    .fill(row_bg)
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            badge_chip(ui, "PERSIST", AMBER);
                            badge_chip(ui, f.category.tag(), AMBER);
                            ui.label(RichText::new(&f.summary).size(10.5).color(TEXT_LO));
                        });
                    });
            }
        });
}

fn render_bottom_console(
    ui: &mut egui::Ui,
    snap: &UiListenSnapshot,
    coord: &Arc<ListenCoordinator>,
    ui_state: &mut ListenUiState,
) {
    if let Some(reply) = &snap.ai_last_reply {
        if ui_state.show_ai_reply {
            ui.horizontal(|ui| {
                ui.label(RichText::new("ADVISOR").size(9.5).strong().color(AMBER));
                let preview: String = reply.replace('\n', "  ").chars().take(130).collect();
                ui.label(RichText::new(preview).size(10.5).color(TEXT_HI));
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
            ui.add_space(3.0);
        }
    }

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;

        let agent_label = snap
            .detected_agents
            .get(ui_state.selected_agent_idx)
            .map(|a| a.kind.label())
            .unwrap_or("No CLI");
        egui::ComboBox::from_id_salt("listen_agent_combo")
            .width(72.0)
            .selected_text(RichText::new(agent_label).size(10.5).color(TEXT_HI))
            .show_ui(ui, |ui| {
                if snap.detected_agents.is_empty() {
                    ui.label(
                        RichText::new("No local CLI found")
                            .size(10.5)
                            .color(TEXT_LO),
                    );
                } else {
                    for (idx, ag) in snap.detected_agents.iter().enumerate() {
                        if ui
                            .selectable_label(ui_state.selected_agent_idx == idx, ag.kind.label())
                            .clicked()
                        {
                            ui_state.select_agent(idx);
                            coord.send(ListenCmd::SelectAgent(ag.kind.binary_name().to_owned()));
                        }
                    }
                }
            });

        let prompt_w = (ui.available_width() - 168.0).max(160.0);
        let resp = ui.add_sized(
            [prompt_w, 25.0],
            egui::TextEdit::singleline(&mut ui_state.prompt_text)
                .font(FontId::proportional(11.5))
                .hint_text("Ask about your live mix (e.g. 'Where do kick and bass clash?')..."),
        );

        let enter_send = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let can_ask = !snap.ai_running
            && !ui_state.prompt_text.trim().is_empty()
            && !snap.detected_agents.is_empty();

        if accent_button_enabled(
            ui,
            if snap.ai_running { "..." } else { "ASK" },
            AMBER,
            48.0,
            can_ask,
        )
        .clicked()
            || (enter_send && can_ask)
        {
            let q = ui_state.prompt_text.trim().to_owned();
            ui_state.prompt_text.clear();
            ui_state.show_ai_reply = true;
            coord.send(ListenCmd::RunAiMixAdvice(q));
        }

        if flat_button(ui, "COPY REPORT", false, 96.0)
            .on_hover_text("Copy live multi-bus mix telemetry Markdown report for Claude / Codex")
            .clicked()
        {
            let md = coord.format_markdown_report();
            match copy_to_clipboard(&md) {
                Ok(()) => {
                    ui_state.local_notice =
                        Some("Copied live mix telemetry report to clipboard.".into());
                }
                Err(err) => {
                    ui_state.local_notice = Some(format!("Clipboard failed: {err}"));
                }
            }
        }
    });

    ui.add_space(4.0);

    // Bottom hardware telemetry status line
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (icon_r, _) = ui.allocate_exact_size(vec2(9.0, 10.0), Sense::hover());
        paint_transport_icon(ui.painter(), icon_r, snap.own.host_playing);

        let bar_txt = format!(
            "BAR {} · {:.1} BPM · {:.1} kHz",
            snap.own.host_bar,
            snap.own.host_bpm,
            f64::from(snap.own.sample_rate) / 1000.0
        );
        ui.label(
            RichText::new(bar_txt)
                .monospace()
                .size(10.0)
                .color(TEXT_MID),
        );
        ui.label(RichText::new("|").size(10.0).color(HAIRLINE));

        let status = ui_state
            .local_notice
            .as_deref()
            .unwrap_or(&snap.status_line);
        ui.label(RichText::new(status).size(10.0).color(TEXT_LO));
    });
}

fn render_error_strip(ui: &mut egui::Ui, err: &str, coord: &Arc<ListenCoordinator>) {
    egui::Frame::new()
        .fill(Color32::from_rgb(38, 22, 24))
        .stroke(Stroke::new(1.0_f32, RED.linear_multiply(0.75)))
        .corner_radius(CornerRadius::same(3))
        .inner_margin(Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("NOTICE").size(9.5).strong().color(RED));
                let short: String = err.replace('\n', "  ").chars().take(150).collect();
                ui.label(RichText::new(short).monospace().size(10.0).color(TEXT_HI));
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
                        coord.send(ListenCmd::ClearError);
                    }
                });
            });
        });
}

// ---------------------------------------------------------------------------
// Hardware Control Primitives (Consistent with MaaC Arranger)
// ---------------------------------------------------------------------------

fn install_studio_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let prop_candidates = [
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/Helvetica.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
    ];
    for path in prop_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "studio_sans".into(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "studio_sans".into());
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
                "studio_mono".into(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "studio_mono".into());
            break;
        }
    }

    let kr_candidates = [
        "/System/Library/Fonts/Supplemental/AppleGothic.ttf",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
    ];
    for path in kr_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "studio_kr".into(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("studio_kr".into());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("studio_kr".into());
            break;
        }
    }

    ctx.set_fonts(fonts);
}

fn apply_hardware_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = CHASSIS;
    visuals.panel_fill = CHASSIS;
    visuals.extreme_bg_color = WELL_BG;
    visuals.faint_bg_color = ROW_EVEN;
    visuals.widgets.noninteractive.bg_fill = KEYCAP;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, HAIRLINE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_MID);
    visuals.widgets.inactive.bg_fill = KEYCAP;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, HAIRLINE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_HI);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(3);
    visuals.widgets.hovered.bg_fill = KEYCAP_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(76, 76, 86));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_HI);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(3);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 56, 64);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, AMBER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_HI);
    visuals.widgets.active.corner_radius = CornerRadius::same(3);
    visuals.selection.bg_fill = AMBER.linear_multiply(0.32);
    visuals.selection.stroke = Stroke::new(1.0_f32, AMBER);
    ctx.set_visuals(visuals);
}

fn paint_maac_mark(p: &egui::Painter, rect: Rect) {
    let cols = [AMBER, Color32::from_rgb(207, 160, 68), TEAL];
    let heights = [0.58_f32, 1.0, 0.72];
    for i in 0..3 {
        let x = rect.left() + i as f32 * 5.0;
        let h = rect.height() * heights[i];
        let r = Rect::from_min_max(pos2(x, rect.bottom() - h), pos2(x + 3.0, rect.bottom()));
        p.rect_filled(r, 1.0, cols[i]);
    }
}

fn paint_transport_icon(p: &egui::Painter, rect: Rect, playing: bool) {
    if playing {
        let pts = vec![
            pos2(rect.left() + 1.0, rect.top() + 1.0),
            pos2(rect.right(), rect.center().y),
            pos2(rect.left() + 1.0, rect.bottom() - 1.0),
        ];
        p.add(egui::Shape::convex_polygon(pts, GREEN, Stroke::NONE));
    } else {
        let w = 2.4;
        p.rect_filled(
            Rect::from_min_max(
                pos2(rect.left() + 1.0, rect.top() + 1.0),
                pos2(rect.left() + 1.0 + w, rect.bottom() - 1.0),
            ),
            0.5,
            TEXT_LO,
        );
        p.rect_filled(
            Rect::from_min_max(
                pos2(rect.right() - 1.0 - w, rect.top() + 1.0),
                pos2(rect.right() - 1.0, rect.bottom() - 1.0),
            ),
            0.5,
            TEXT_LO,
        );
    }
}

fn hairline_vsep(ui: &mut egui::Ui, height: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(5.0, height), Sense::hover());
    ui.painter().line_segment(
        [pos2(r.center().x, r.top()), pos2(r.center().x, r.bottom())],
        Stroke::new(1.0_f32, HAIRLINE),
    );
}

fn badge_chip(ui: &mut egui::Ui, text: &str, col: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(42.0, 16.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 2.5, col.linear_multiply(0.18));
    p.rect_stroke(
        r,
        2.5,
        Stroke::new(1.0_f32, col.linear_multiply(0.65)),
        StrokeKind::Inside,
    );
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::monospace(8.5),
        col,
    );
}

fn tab_pill(ui: &mut egui::Ui, label: &str, active: bool, alert: bool) -> egui::Response {
    let w = (label.len() as f32 * 6.5 + 18.0).max(74.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
    let p = ui.painter();
    let fill = if active {
        Color32::from_rgb(48, 48, 56)
    } else if resp.hovered() {
        KEYCAP_HOVER
    } else {
        WELL_BG
    };
    p.rect_filled(r, 3.0, fill);
    p.rect_stroke(
        r,
        3.0,
        Stroke::new(
            1.0_f32,
            if active {
                AMBER
            } else if alert {
                AMBER.linear_multiply(0.45)
            } else {
                HAIRLINE
            },
        ),
        StrokeKind::Inside,
    );
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::monospace(9.5),
        if active {
            TEXT_HI
        } else if alert {
            AMBER
        } else {
            TEXT_MID
        },
    );
    resp
}

fn flat_button(ui: &mut egui::Ui, label: &str, active: bool, width: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 23.0), Sense::click());
    let p = ui.painter();
    let fill = if active {
        Color32::from_rgb(54, 54, 62)
    } else if resp.hovered() {
        KEYCAP_HOVER
    } else {
        KEYCAP
    };
    p.rect_filled(r, 3.0, fill);
    p.rect_stroke(
        r,
        3.0,
        Stroke::new(1.0_f32, if active { AMBER } else { HAIRLINE }),
        StrokeKind::Inside,
    );
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        if active { TEXT_HI } else { TEXT_MID },
    );
    resp
}

fn accent_button_enabled(
    ui: &mut egui::Ui,
    label: &str,
    accent: Color32,
    width: f32,
    enabled: bool,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (r, resp) = ui.allocate_exact_size(vec2(width, 25.0), sense);
    let p = ui.painter();
    let fill = if !enabled {
        KEYCAP
    } else if resp.hovered() {
        accent
    } else {
        accent.linear_multiply(0.86)
    };
    p.rect_filled(r, 3.0, fill);
    p.rect_stroke(
        r,
        3.0,
        Stroke::new(1.0_f32, if enabled { accent } else { HAIRLINE }),
        StrokeKind::Inside,
    );
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        FontId::proportional(10.5),
        if enabled {
            Color32::from_rgb(16, 16, 18)
        } else {
            TEXT_LO
        },
    );
    resp
}

fn led_toggle_button(
    ui: &mut egui::Ui,
    label: &str,
    on: bool,
    led_col: Color32,
    width: f32,
) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(vec2(width, 23.0), Sense::click());
    let p = ui.painter();
    let fill = if resp.hovered() {
        KEYCAP_HOVER
    } else if on {
        Color32::from_rgb(44, 44, 50)
    } else {
        KEYCAP
    };
    p.rect_filled(r, 3.0, fill);
    p.rect_stroke(
        r,
        3.0,
        Stroke::new(
            1.0_f32,
            if on {
                led_col.linear_multiply(0.65)
            } else {
                HAIRLINE
            },
        ),
        StrokeKind::Inside,
    );
    p.circle_filled(
        pos2(r.left() + 10.0, r.center().y),
        2.8,
        if on {
            led_col
        } else {
            Color32::from_rgb(66, 66, 74)
        },
    );
    p.text(
        pos2(r.left() + 18.0, r.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::monospace(10.0),
        if on { TEXT_HI } else { TEXT_LO },
    );
    resp
}

fn segmented_pair(
    ui: &mut egui::Ui,
    left_label: &str,
    right_label: &str,
    left_active: bool,
    left_w: f32,
    right_w: f32,
) -> Option<bool> {
    let total_w = left_w + right_w;
    let (r, resp) = ui.allocate_exact_size(vec2(total_w, 22.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(r, 3.0, WELL_BG);
    p.rect_stroke(r, 3.0, Stroke::new(1.0_f32, HAIRLINE), StrokeKind::Inside);

    let split_x = r.left() + left_w;
    let left_rect = Rect::from_min_max(
        pos2(r.left() + 1.0, r.top() + 1.0),
        pos2(split_x, r.bottom() - 1.0),
    );
    let right_rect = Rect::from_min_max(
        pos2(split_x, r.top() + 1.0),
        pos2(r.right() - 1.0, r.bottom() - 1.0),
    );

    if left_active {
        p.rect_filled(left_rect, 2.0, KEYCAP_HOVER);
    } else {
        p.rect_filled(right_rect, 2.0, KEYCAP_HOVER);
    }
    p.text(
        left_rect.center(),
        Align2::CENTER_CENTER,
        left_label,
        FontId::monospace(9.5),
        if left_active { TEXT_HI } else { TEXT_LO },
    );
    p.text(
        right_rect.center(),
        Align2::CENTER_CENTER,
        right_label,
        FontId::monospace(9.5),
        if !left_active { TEXT_HI } else { TEXT_LO },
    );

    if resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let clicked_left = pos.x < split_x;
            if clicked_left != left_active {
                return Some(clicked_left);
            }
        }
    }
    None
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        out.push('…');
        out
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
                "timed out waiting for listen file dialog guard to release"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn listen_ui_state_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ListenUiState>();
    }

    #[test]
    fn listen_file_dialog_is_non_blocking_and_rejects_duplicates() {
        let dispatcher = FileDialogDispatcher::default();
        let caller_tid = std::thread::current().id();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (picked_tx, picked_rx) = mpsc::channel();

        assert!(dispatcher.launch(
            None,
            move || {
                entered_tx.send(std::thread::current().id()).unwrap();
                release_rx.recv().unwrap();
                Some(PathBuf::from("/tmp/ref.wav"))
            },
            move |path| {
                picked_tx.send(path).unwrap();
                Some(DialogNotice::Clear)
            },
        ));

        let worker_tid = entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("listen dialog thread started");
        assert_ne!(worker_tid, caller_tid);
        assert!(dispatcher.is_open());

        // Duplicate dialog launch while in flight must be rejected.
        assert!(!dispatcher.launch(None, || Some(PathBuf::from("/tmp/other.wav")), |_| None));

        release_tx.send(()).unwrap();
        assert_eq!(
            picked_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            PathBuf::from("/tmp/ref.wav")
        );
        wait_until_closed(&dispatcher);

        let mut notice = Some("previous warning".to_owned());
        dispatcher.apply_pending_notices(&mut notice);
        assert_eq!(notice, None);
    }

    #[test]
    fn listen_file_dialog_panic_resets_guard() {
        let dispatcher = FileDialogDispatcher::default();
        assert!(dispatcher.launch(
            None,
            || panic!("simulated rfd failure"),
            |_| Some(DialogNotice::Clear),
        ));
        wait_until_closed(&dispatcher);

        let mut notice = None;
        dispatcher.apply_pending_notices(&mut notice);
        assert!(notice.is_some());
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
    fn stale_snapshot_does_not_clobber_pending_agent_selection() {
        let agents = sample_agents();
        let mut ui = ListenUiState::default();

        ui.sync_selected_agent(Some("claude"), &agents);
        assert_eq!(ui.selected_agent_idx, 0);

        ui.select_agent(1);
        ui.sync_selected_agent(Some("claude"), &agents);
        assert_eq!(ui.selected_agent_idx, 1);
        assert_eq!(ui.pending_agent_selection, Some(1));

        ui.sync_selected_agent(Some("codex"), &agents);
        assert_eq!(ui.selected_agent_idx, 1);
        assert_eq!(ui.pending_agent_selection, None);

        // Subsequent host state restore applies once pending is cleared.
        ui.sync_selected_agent(Some("gemini"), &agents);
        assert_eq!(ui.selected_agent_idx, 2);
    }
}
