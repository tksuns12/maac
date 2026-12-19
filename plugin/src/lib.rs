//! `MaaC Arranger` — VST3 & CLAP DAW Instrument + MIDI Out + AI Co-Producer plugin.

pub mod audio_engine;
pub mod capture;
pub mod coordinator;
pub mod drag_out;
pub mod editor;
pub mod midi_out;
pub mod state;

use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use maac_workbench::score::ScoreTempoCurve;
use nih_plug::prelude::*;
use nih_plug_egui::EguiState;

use crate::audio_engine::AudioPreviewEngine;
use crate::capture::RawCapturedMidiEvent;
use crate::coordinator::PluginCoordinator;
use crate::midi_out::{MidiOutScheduler, MidiTimeline};
use crate::state::SharedPersistedSession;

/// Block timing window resolved from host DAW transport in either `DAW`
/// (`follow_daw_tempo = true`) or `SCR` (`follow_daw_tempo = false`) mode.
#[derive(Clone, Copy, Debug)]
pub struct BlockTiming {
    pub start_q: f64,
    pub end_q: f64,
    pub beats_per_sample: f64,
    pub score_start_s: f64,
}

/// Transport clock tracker ensuring continuous, seek-aware score beat windows
/// in both `DAW` (host-beat follow) and `SCR` (score-tempo elapsed-time) modes.
#[derive(Clone, Debug, Default)]
pub struct TransportClock {
    was_playing: bool,
    was_follow_daw: bool,
    expected_host_samples: Option<i64>,
    expected_host_beat: Option<f64>,
    scr_elapsed_s: f64,
}

impl TransportClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.was_playing = false;
        self.was_follow_daw = false;
        self.expected_host_samples = None;
        self.expected_host_beat = None;
        self.scr_elapsed_s = 0.0;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn advance(
        &mut self,
        playing: bool,
        follow_daw: bool,
        num_samples: usize,
        host_sr: f64,
        host_bpm: f64,
        pos_samples: Option<i64>,
        pos_beats: Option<f64>,
        tempo_curve: Option<&ScoreTempoCurve>,
        fallback_scr_bpm: f64,
    ) -> BlockTiming {
        let safe_sr = host_sr.max(1.0);
        let safe_host_bpm = if host_bpm.is_finite() && (20.0..=360.0).contains(&host_bpm) {
            host_bpm
        } else {
            120.0
        };
        let safe_scr_bpm =
            if fallback_scr_bpm.is_finite() && (20.0..=360.0).contains(&fallback_scr_bpm) {
                fallback_scr_bpm
            } else {
                safe_host_bpm
            };
        let finite_beats = pos_beats.filter(|b| b.is_finite());
        let host_bps = safe_host_bpm / (60.0 * safe_sr);

        let host_time_s = || -> f64 {
            if let Some(s) = pos_samples {
                (s.max(0) as f64) / safe_sr
            } else if let Some(b) = finite_beats {
                (b.max(0.0) * 60.0) / safe_host_bpm
            } else {
                0.0
            }
        };
        let beat_at_s = |seconds: f64| -> f64 {
            if let Some(curve) = tempo_curve {
                curve.beat_at_seconds(seconds).max(0.0)
            } else {
                (seconds.max(0.0) * safe_scr_bpm / 60.0).max(0.0)
            }
        };
        let seconds_at_q = |beat_q: f64| -> f64 {
            if let Some(curve) = tempo_curve {
                curve.seconds_at_beat(beat_q).max(0.0)
            } else {
                (beat_q.max(0.0) * 60.0 / safe_scr_bpm).max(0.0)
            }
        };

        if !playing {
            self.was_playing = false;
            self.expected_host_samples = None;
            self.expected_host_beat = None;
            if follow_daw {
                let start_q = finite_beats
                    .or_else(|| pos_samples.map(|s| (s.max(0) as f64) * host_bps))
                    .unwrap_or(0.0)
                    .max(0.0);
                let score_start_s = seconds_at_q(start_q);
                self.scr_elapsed_s = score_start_s;
                return BlockTiming {
                    start_q,
                    end_q: start_q,
                    beats_per_sample: host_bps,
                    score_start_s,
                };
            } else {
                let t = host_time_s();
                self.scr_elapsed_s = t;
                let start_q = beat_at_s(t);
                let local_bpm = tempo_curve.map_or(safe_scr_bpm, |c| c.bpm_at_beat(start_q));
                return BlockTiming {
                    start_q,
                    end_q: start_q,
                    beats_per_sample: local_bpm / (60.0 * safe_sr),
                    score_start_s: t,
                };
            }
        }

        if follow_daw {
            let start_q = finite_beats
                .or_else(|| pos_samples.map(|s| (s.max(0) as f64) * host_bps))
                .unwrap_or(0.0)
                .max(0.0);
            let end_q = start_q + (num_samples as f64) * host_bps;
            let score_start_s = seconds_at_q(start_q);
            self.was_playing = true;
            self.was_follow_daw = true;
            self.expected_host_samples = pos_samples.map(|s| s.saturating_add(num_samples as i64));
            self.expected_host_beat = finite_beats.map(|b| b + (num_samples as f64) * host_bps);
            self.scr_elapsed_s = score_start_s;
            return BlockTiming {
                start_q,
                end_q,
                beats_per_sample: host_bps,
                score_start_s,
            };
        }

        // SCR mode (`follow_daw == false`): detect host seeks/loops using host sample
        // or host-BPM beat discontinuities (NEVER comparing host beats against authored BPM),
        // and advance score time continuously by elapsed real time `num_samples / host_sr`.
        let host_jumped = if !self.was_playing || self.was_follow_daw {
            true
        } else if let (Some(cur_s), Some(exp_s)) = (pos_samples, self.expected_host_samples) {
            cur_s.abs_diff(exp_s) > 16
        } else if let (Some(cur_b), Some(exp_b)) = (finite_beats, self.expected_host_beat) {
            cur_b + 1e-3 < exp_b || (cur_b - exp_b).abs() > 0.05
        } else {
            false
        };

        if host_jumped {
            self.scr_elapsed_s = host_time_s();
        }

        let dt = (num_samples as f64) / safe_sr;
        let start_s = self.scr_elapsed_s.max(0.0);
        let end_s = start_s + dt;
        let start_q = beat_at_s(start_s);
        let end_q = beat_at_s(end_s).max(start_q);
        let beats_per_sample = if num_samples > 0 {
            (end_q - start_q) / (num_samples as f64)
        } else {
            let local_bpm = tempo_curve.map_or(safe_scr_bpm, |c| c.bpm_at_beat(start_q));
            local_bpm / (60.0 * safe_sr)
        };

        self.scr_elapsed_s = end_s;
        self.was_playing = true;
        self.was_follow_daw = false;
        self.expected_host_samples = pos_samples.map(|s| s.saturating_add(num_samples as i64));
        self.expected_host_beat = finite_beats.map(|b| b + (num_samples as f64) * host_bps);

        BlockTiming {
            start_q,
            end_q,
            beats_per_sample,
            score_start_s: start_s,
        }
    }
}

pub struct MaacArranger {
    params: Arc<MaacArrangerParams>,
    coordinator: Arc<PluginCoordinator>,
    audio_engine: AudioPreviewEngine,
    midi_scheduler: MidiOutScheduler,
    /// Pre-allocated audio-thread fallback slot if the coordinator's lock-free
    /// retired timeline queue is momentarily full, guaranteeing `Arc<MidiTimeline>`
    /// is never dropped on the DAW audio thread.
    pending_retired_timeline: Option<Arc<MidiTimeline>>,
    transport_clock: TransportClock,
    host_sample_rate: f64,
}

#[derive(Params)]
pub struct MaacArrangerParams {
    #[persist = "editor-state"]
    pub editor_state: Arc<EguiState>,

    #[id = "preview_gain"]
    pub preview_gain: FloatParam,

    #[id = "audio_preview"]
    pub audio_preview: BoolParam,

    #[id = "follow_daw_tempo"]
    pub follow_daw_tempo: BoolParam,

    #[persist = "session-state"]
    pub session_state: SharedPersistedSession,
}

impl Default for MaacArrangerParams {
    fn default() -> Self {
        Self {
            editor_state: EguiState::from_size(780, 520),
            preview_gain: FloatParam::new(
                "Preview Gain",
                util::db_to_gain(0.0),
                FloatRange::Skewed {
                    min: util::db_to_gain(-48.0),
                    max: util::db_to_gain(6.0),
                    factor: FloatRange::gain_skew_factor(-48.0, 6.0),
                },
            )
            .with_smoother(SmoothingStyle::Logarithmic(20.0))
            .with_unit(" dB")
            .with_value_to_string(formatters::v2s_f32_gain_to_db(1))
            .with_string_to_value(formatters::s2v_f32_gain_to_db()),
            audio_preview: BoolParam::new("Audio Preview", true),
            follow_daw_tempo: BoolParam::new("Follow DAW Tempo", true),
            session_state: SharedPersistedSession::default(),
        }
    }
}

impl Default for MaacArranger {
    fn default() -> Self {
        // `nih_plug` installs a Trace logger in dev builds, which makes Cranelift JIT
        // emit tens of thousands of trace lines per compile unless capped.
        if std::env::var_os("NIH_LOG").is_none() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        let params = Arc::new(MaacArrangerParams::default());
        let coordinator = PluginCoordinator::start(Arc::clone(&params.session_state.0));
        let audio_engine = AudioPreviewEngine::new(Arc::clone(&coordinator.playback_mailbox));
        Self {
            params,
            coordinator,
            audio_engine,
            midi_scheduler: MidiOutScheduler::new(),
            pending_retired_timeline: None,
            transport_clock: TransportClock::new(),
            host_sample_rate: 48_000.0,
        }
    }
}

impl Plugin for MaacArranger {
    const NAME: &'static str = "MaaC Arranger";
    const VENDOR: &'static str = "MaaC";
    const URL: &'static str = "https://github.com/tksuns12/maac";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: None,
        main_output_channels: NonZeroU32::new(2),
        ..AudioIOLayout::const_default()
    }];

    const MIDI_INPUT: MidiConfig = MidiConfig::Basic;
    const MIDI_OUTPUT: MidiConfig = MidiConfig::MidiCCs;
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        crate::editor::create_editor(
            Arc::clone(&self.params),
            Arc::clone(&self.coordinator),
            self.params.editor_state.clone(),
        )
    }

    fn initialize(
        &mut self,
        _audio_io_layout: &AudioIOLayout,
        buffer_config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        self.host_sample_rate = f64::from(buffer_config.sample_rate).clamp(8_000.0, 384_000.0);
        self.audio_engine
            .set_host_sample_rate(self.host_sample_rate);
        self.midi_scheduler.reset_transport();
        self.transport_clock.reset();
        true
    }

    fn reset(&mut self) {
        self.audio_engine.reset();
        self.midi_scheduler.reset_transport();
        self.transport_clock.reset();
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let num_samples = buffer.samples();
        let transport = context.transport();
        let playing = transport.playing;
        let host_sr = f64::from(transport.sample_rate).max(self.host_sample_rate);
        let follow_daw = self.params.follow_daw_tempo.value();
        let audio_enabled = self.params.audio_preview.value();

        self.coordinator
            .metrics
            .follow_daw_tempo
            .store(follow_daw, Ordering::Relaxed);
        self.coordinator
            .metrics
            .host_playing
            .store(playing, Ordering::Relaxed);

        let host_bpm = transport
            .tempo
            .filter(|b| b.is_finite() && (20.0..=360.0).contains(b))
            .unwrap_or_else(|| self.coordinator.metrics.host_bpm());
        self.coordinator.metrics.set_host_bpm(host_bpm);

        // Refresh audio preview timing metadata and lock-free MIDI timeline.
        let eff_bpm = f64::from_bits(
            self.coordinator
                .metrics
                .effective_bpm_bits
                .load(Ordering::Relaxed),
        );
        let total_frames = self
            .coordinator
            .metrics
            .total_frames
            .load(Ordering::Relaxed);
        self.audio_engine.update_score_timing(eff_bpm, total_frames);

        poll_midi_timeline_swap(
            &self.coordinator,
            &mut self.midi_scheduler,
            &mut self.pending_retired_timeline,
        );

        // Compute exact quarter-note beat window `[block_start_q, block_end_q)` from DAW transport.
        let fallback_scr_bpm = if eff_bpm.is_finite() && (20.0..=360.0).contains(&eff_bpm) {
            eff_bpm
        } else {
            host_bpm
        };
        let timing = self.transport_clock.advance(
            playing,
            follow_daw,
            num_samples,
            host_sr,
            host_bpm,
            transport.pos_samples(),
            transport.pos_beats(),
            self.midi_scheduler.tempo_curve(),
            fallback_scr_bpm,
        );
        let block_start_q = timing.start_q;
        let block_end_q = timing.end_q;
        let beats_per_sample = timing.beats_per_sample;
        self.coordinator
            .metrics
            .host_beat_bits
            .store(block_start_q.to_bits(), Ordering::Relaxed);

        // 1. Drain incoming DAW MIDI events for Live Capture (`Capture MIDI -> melody`).
        let capture_armed = self.coordinator.capture_bridge.is_armed();
        let capture_block_start_q = self.coordinator.metrics.next_capture_block_start_q(
            capture_armed,
            playing,
            block_start_q,
            (num_samples as f64) * beats_per_sample,
        );
        while let Some(ev) = context.next_event() {
            if !capture_armed {
                continue;
            }
            match ev {
                NoteEvent::NoteOn {
                    timing,
                    note,
                    velocity,
                    ..
                } => {
                    let beat_q = capture_block_start_q + f64::from(timing) * beats_per_sample;
                    self.coordinator
                        .capture_bridge
                        .push_from_audio(RawCapturedMidiEvent {
                            beat_q,
                            note,
                            velocity,
                            is_note_on: velocity > 0.0,
                        });
                }
                NoteEvent::NoteOff { timing, note, .. } => {
                    let beat_q = capture_block_start_q + f64::from(timing) * beats_per_sample;
                    self.coordinator
                        .capture_bridge
                        .push_from_audio(RawCapturedMidiEvent {
                            beat_q,
                            note,
                            velocity: 0.0,
                            is_note_on: false,
                        });
                }
                _ => {}
            }
        }

        // 2. Emit sample-accurate beat-synced MIDI Out events.
        self.midi_scheduler
            .process_block(playing, block_start_q, block_end_q, num_samples, |ev| {
                context.send_event(ev);
            });

        // 3. Render transport-synced MaaC stereo audio preview directly into output buffer
        // with per-sample smoothed gain and score tempo curve mapping.
        let slices = buffer.as_slice();
        let (peak_l, peak_r) = if slices.len() >= 2 {
            let (left_part, right_part) = slices.split_at_mut(1);
            let out_l = &mut left_part[0][..num_samples];
            let out_r = &mut right_part[0][..num_samples];
            let tempo_curve = self.midi_scheduler.tempo_curve();
            self.audio_engine.process_stereo_smoothed(
                playing,
                audio_enabled,
                || self.params.preview_gain.smoothed.next(),
                block_start_q,
                tempo_curve,
                out_l,
                out_r,
            )
        } else {
            let _ = self
                .params
                .preview_gain
                .smoothed
                .next_step(num_samples as u32);
            if let Some(mono) = slices.first_mut() {
                for s in &mut mono[..num_samples] {
                    *s = 0.0;
                }
            }
            (0.0, 0.0)
        };
        self.coordinator.metrics.set_peaks(peak_l, peak_r);

        ProcessStatus::Normal
    }
}

/// Audio-thread helper: drains any deferred retired `Arc<MidiTimeline>` first,
/// then polls for a newer timeline and retires the previous one lock-free so
/// the final `Arc` drop (`Vec` frees) never occurs inside `process()`.
fn poll_midi_timeline_swap(
    coordinator: &PluginCoordinator,
    midi_scheduler: &mut MidiOutScheduler,
    pending_retired: &mut Option<Arc<MidiTimeline>>,
) {
    if let Some(pending) = pending_retired.take() {
        if let Err(returned) = coordinator.try_retire_timeline(pending) {
            *pending_retired = Some(returned);
            return;
        }
    }
    if let Some(tl) = coordinator.try_clone_timeline_if_changed(midi_scheduler.current_generation())
    {
        if let Some(old) = midi_scheduler.set_timeline(Some(tl)) {
            if let Err(returned) = coordinator.try_retire_timeline(old) {
                *pending_retired = Some(returned);
            }
        }
    }
}

impl ClapPlugin for MaacArranger {
    const CLAP_ID: &'static str = "dev.maac.arranger";
    const CLAP_DESCRIPTION: Option<&'static str> = Some(
        "Live MaaC (Music as a Code) AI arranger with audio preview, MIDI Out, and drag-and-drop",
    );
    const CLAP_MANUAL_URL: Option<&'static str> = Some(Self::URL);
    const CLAP_SUPPORT_URL: Option<&'static str> = Some(Self::URL);
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::Instrument,
        ClapFeature::Synthesizer,
        ClapFeature::NoteEffect,
        ClapFeature::Stereo,
    ];
}

impl Vst3Plugin for MaacArranger {
    const VST3_CLASS_ID: [u8; 16] = *b"MaaCArrangerV001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Instrument,
        Vst3SubCategory::Synth,
        Vst3SubCategory::Stereo,
    ];
}

nih_export_clap!(MaacArranger);
nih_export_vst3!(MaacArranger);
#[cfg(target_os = "macos")]
clap_wrapper::export_auv2!();

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use maac_workbench::score::create_starter_project_source;
    use nih_plug::midi::NoteEvent;
    use nih_plug::params::persist::PersistentField;

    use crate::audio_engine::AudioPreviewEngine;
    use crate::capture::RawCapturedMidiEvent;
    use crate::coordinator::{CoordinatorCmd, PluginCoordinator};
    use crate::midi_out::{MidiOutScheduler, MidiTimeline, ScheduledMidiNote};
    use crate::poll_midi_timeline_swap;
    use crate::state::{PersistedSessionSlot, PluginSessionState};
    use crate::TransportClock;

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
    fn coordinator_loads_syncs_audio_and_midi_captures_melody_and_recovers_snapshot() {
        let tmp = std::env::temp_dir().join("maac_arranger_e2e_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("arranger_demo.maac");
        let src = create_starter_project_source("arranger_demo", 110.0);
        std::fs::write(&entry, &src).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.metrics.set_host_bpm(128.0);
        coord.send(CoordinatorCmd::OpenFile(entry.clone()));

        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = coord.snapshot();
                s.generation >= 1 && s.tracks.len() >= 2
            }),
            "coordinator should compile starter project"
        );

        let snap = coord.snapshot();
        assert!((snap.authored_bpm - 110.0).abs() < 0.01);
        assert!((snap.effective_bpm - 128.0).abs() < 0.01);
        assert_eq!(snap.status_badge, "SYNC");

        // 1. Verify MIDI Out emits notes & drums cleanly at host tempo.
        let mut midi_sched = MidiOutScheduler::new();
        let tl = coord.try_clone_timeline().expect("timeline published");
        assert!(!tl.events.is_empty());
        midi_sched.set_timeline(Some(tl));
        let mut emitted = Vec::new();
        midi_sched.process_block(true, 0.0, 1.0, 512, |ev| emitted.push(ev));
        assert!(!emitted.is_empty(), "expected MIDI Out notes in first beat");

        // 2. Verify Audio Preview renders real non-zero stereo samples even at 44.1 kHz!
        let mut engine = AudioPreviewEngine::new(Arc::clone(&coord.playback_mailbox));
        engine.set_host_sample_rate(44_100.0);
        // Give BackgroundSession's Playback producer time to fill its initial chunk
        // (up to 5 s under heavy CI/build contention).
        let mut max_peak = 0.0f32;
        let mut out_l = vec![0.0f32; 512];
        let mut out_r = vec![0.0f32; 512];
        let beats_per_block = (128.0 / (60.0 * 44_100.0)) * 512.0;
        let preview_start = Instant::now();
        let mut blk = 0usize;
        while preview_start.elapsed() < Duration::from_secs(5) && blk < 400 {
            let (pl, pr) = engine.process_stereo(
                true,
                true,
                1.0,
                blk as f64 * beats_per_block,
                &mut out_l,
                &mut out_r,
            );
            max_peak = max_peak.max(pl).max(pr);
            if max_peak > 1e-4 && blk >= 19 {
                break;
            }
            blk += 1;
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            max_peak > 1e-4,
            "expected audible stereo preview at 44.1 kHz, got peak={max_peak}"
        );

        // 3. Verify temp .mid export (single track + full song).
        let all_mid = coord.export_midi_to_temp(None).expect("export all mid");
        assert!(all_mid.is_file());
        let piano_mid = coord
            .export_midi_to_temp(Some("piano"))
            .expect("export piano mid");
        assert!(piano_mid.is_file());

        // 4. Verify Live MIDI Capture writes `melody` via Protocol-2 and sets melody lock.
        let prev_gen = coord.snapshot().generation;
        coord.send(CoordinatorCmd::StartCapture);
        assert!(wait_until(Duration::from_secs(2), || {
            coord.capture_bridge.is_armed()
        }));
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 0.0,
            note: 72,
            velocity: 0.85,
            is_note_on: true,
        });
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 1.0,
            note: 72,
            velocity: 0.0,
            is_note_on: false,
        });
        coord.send(CoordinatorCmd::StopCaptureAndSave);
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = coord.snapshot();
                s.generation > prev_gen && s.session.protected_melody.is_some()
            }),
            "capture should write melody and set protection lock"
        );

        // 5. Verify DAW snapshot fallback when moving project to a machine without the disk file.
        let saved_json = slot.read_json();
        let parsed = PluginSessionState::from_json(&saved_json);
        assert!(parsed.source_snapshot.is_some());
        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);

        let slot2 = Arc::new(PersistedSessionSlot::new());
        let coord2 = PluginCoordinator::start(Arc::clone(&slot2));
        // Simulate DAW calling `state.load` AFTER startup!
        slot2.set(saved_json);
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = coord2.snapshot();
                s.generation >= 1 && s.using_embedded_snapshot
            }),
            "plugin must recover from embedded DAW snapshot when disk file is gone"
        );
        assert_eq!(coord2.snapshot().status_badge, "SNAPSHOT");
    }

    #[test]
    fn ab_review_melody_guard_and_reject_restore_work_end_to_end() {
        let tmp = std::env::temp_dir().join("maac_arranger_ab_guard_test");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let entry = tmp.join("guard_demo.maac");
        let src = create_starter_project_source("guard_demo", 120.0);
        std::fs::write(&entry, &src).unwrap();

        let slot = Arc::new(PersistedSessionSlot::new());
        let coord = PluginCoordinator::start(Arc::clone(&slot));
        coord.send(CoordinatorCmd::OpenFile(entry.clone()));
        assert!(wait_until(Duration::from_secs(5), || {
            coord.snapshot().generation >= 1
        }));

        // Capture a melody note so `melody` / `melody_part` becomes protected.
        let g0 = coord.snapshot().generation;
        coord.send(CoordinatorCmd::StartCapture);
        assert!(wait_until(Duration::from_secs(2), || {
            coord.capture_bridge.is_armed()
        }));
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 0.0,
            note: 64, // E4
            velocity: 0.85,
            is_note_on: true,
        });
        coord.capture_bridge.push_from_audio(RawCapturedMidiEvent {
            beat_q: 2.0,
            note: 64,
            velocity: 0.0,
            is_note_on: false,
        });
        coord.send(CoordinatorCmd::StopCaptureAndSave);
        assert!(wait_until(Duration::from_secs(5), || {
            let s = coord.snapshot();
            s.generation > g0 && s.session.protected_melody.is_some()
        }));

        // Wait past self-save watch suppression (600 ms), then simulate an external AI
        // modifying the protected melody note on disk!
        std::thread::sleep(Duration::from_millis(750));
        let before_disk = std::fs::read_to_string(&entry).unwrap();
        let idx = before_disk
            .rfind("pitch = E4;")
            .expect("captured E4 inside melody_part");
        let mut edited_disk = before_disk.clone();
        edited_disk.replace_range(idx..idx + "pitch = E4;".len(), "pitch = G4;");
        std::fs::write(&entry, &edited_disk).unwrap();

        assert!(
            wait_until(Duration::from_secs(5), || {
                coord.snapshot().ab_review.is_some()
            }),
            "watcher should detect external edit and open A/B review banner"
        );

        let ab = coord.snapshot().ab_review.expect("ab review present");
        assert!(ab.showing_after);
        assert_eq!(ab.diff.added, 1);
        assert_eq!(ab.diff.removed, 1);
        assert!(
            ab.melody_guard.warning_badge().is_some(),
            "MelodyGuard must warn when locked melody is modified: {:?}",
            ab.melody_guard
        );

        // Toggle A: Before and verify zero-stop switch
        let g_ab = coord.snapshot().generation;
        coord.send(CoordinatorCmd::SetAbVariant(false));
        assert!(wait_until(Duration::from_secs(3), || {
            let s = coord.snapshot();
            s.generation > g_ab && s.ab_review.as_ref().is_some_and(|r| !r.showing_after)
        }));

        // Reject must revert disk `.maac` back to `before_disk` and close A/B review!
        coord.send(CoordinatorCmd::RejectAb);
        assert!(wait_until(Duration::from_secs(3), || {
            coord.snapshot().ab_review.is_none()
        }));
        let restored_disk = std::fs::read_to_string(&entry).unwrap();
        assert_eq!(restored_disk, before_disk);

        drop(coord);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn replaced_midi_timeline_strong_count_stays_above_one_until_coordinator_drains() {
        let coord = PluginCoordinator::new_headless_for_test();
        let mut sched = MidiOutScheduler::new();
        let mut pending_retired: Option<Arc<MidiTimeline>> = None;

        let make_tl = |generation: u64| {
            Arc::new(
                MidiTimeline {
                    generation,
                    score_end_q: 4.0,
                    tempo_curve: maac_workbench::score::ScoreTempoCurve::constant(120.0, 48_000.0),
                    events: vec![ScheduledMidiNote {
                        start_q: 0.0,
                        end_q: 1.0,
                        midi_note: 60,
                        velocity: 0.8,
                        channel: 0,
                    }],
                    keyswitches: Vec::new(),
                    controls: Vec::new(),
                    ..Default::default()
                }
                .with_chase_masks(),
            )
        };
        let publish_test_tl = |tl: Arc<MidiTimeline>| {
            let gen = tl.generation;
            *coord.midi_timeline.lock().unwrap() = Some(tl);
            coord
                .metrics
                .midi_timeline_gen
                .store(gen, std::sync::atomic::Ordering::Release);
        };

        // 1. Coordinator publishes gen 1; audio thread adopts it.
        let tl1 = make_tl(1);
        let probe1 = Arc::clone(&tl1);
        publish_test_tl(tl1);
        poll_midi_timeline_swap(&coord, &mut sched, &mut pending_retired);
        assert_eq!(sched.current_generation(), 1);
        assert_eq!(Arc::strong_count(&probe1), 3); // probe1 + coordinator slot + scheduler

        // 2. Coordinator publishes gen 2, dropping coordinator's reference to gen 1
        //    so `sched` and `probe1` are the only owners before the audio swap.
        let tl2 = make_tl(2);
        let weak2 = Arc::downgrade(&tl2);
        publish_test_tl(tl2);
        assert_eq!(Arc::strong_count(&probe1), 2);

        // 3. Audio thread swaps gen 1 -> gen 2. Gen 1 must NOT be dropped on the
        //    audio thread: its strong count stays > 1 until coordinator drains!
        poll_midi_timeline_swap(&coord, &mut sched, &mut pending_retired);
        assert_eq!(sched.current_generation(), 2);
        assert!(pending_retired.is_none());
        assert_eq!(
            Arc::strong_count(&probe1),
            2,
            "replaced Arc<MidiTimeline> strong count must stay > 1 until drained by coordinator"
        );

        // 4. Repeat with no external strong probe on gen 2 (using `Weak`):
        //    after coordinator replaces slot with gen 3 and audio thread swaps,
        //    gen 2's sole remaining Arc stays alive in the retire queue (strong_count == 1).
        publish_test_tl(make_tl(3));
        assert_eq!(weak2.strong_count(), 1);
        poll_midi_timeline_swap(&coord, &mut sched, &mut pending_retired);
        assert_eq!(sched.current_generation(), 3);
        assert_eq!(
            weak2.strong_count(),
            1,
            "sole remaining Arc<MidiTimeline> must remain alive in retire queue until drained"
        );

        // 5. Coordinator drains retired timelines -> both gen 1 and gen 2 drop here.
        coord.drain_retired_timelines();
        assert_eq!(Arc::strong_count(&probe1), 1);
        assert_eq!(weak2.strong_count(), 0);

        // 6. Stress retire-queue overflow (> 64 swaps without coordinator draining):
        //    none of the replaced timelines may be dropped on the audio thread.
        let mut probes = Vec::new();
        for gen in 4..80u64 {
            let tl = make_tl(gen);
            probes.push(Arc::clone(&tl));
            publish_test_tl(tl);
            poll_midi_timeline_swap(&coord, &mut sched, &mut pending_retired);
        }
        assert!(
            pending_retired.is_some(),
            "overflowing retire queue should retain excess timeline in pending_retired"
        );
        // Every timeline that was ever adopted by the audio thread still has a
        // reference outside `probes` (either in retired queue, pending_retired,
        // scheduler, or coordinator slot).
        let adopted_count = probes.iter().filter(|p| Arc::strong_count(p) > 1).count();
        assert!(
            adopted_count >= 66,
            "expected at least 64 retired + 1 pending + 1 active timelines retained, got {adopted_count}"
        );

        // Coordinator drains; audio thread flushes pending_retired and picks up latest.
        coord.drain_retired_timelines();
        poll_midi_timeline_swap(&coord, &mut sched, &mut pending_retired);
        assert!(pending_retired.is_none());
        assert_eq!(sched.current_generation(), 79);
        coord.drain_retired_timelines();
    }

    #[test]
    fn scr_mode_runs_smoothly_when_authored_bpm_differs_from_host_bpm() {
        log::set_max_level(log::LevelFilter::Warn);
        use std::path::PathBuf;

        use maac::bundle::SourceBundle;
        use maac::dsp::{BackgroundSession, PlaybackConfig, SessionPolicy};
        use maac_workbench::score::{compile_score_from_bundle, ScoreTempoCurve};

        use crate::audio_engine::{PlaybackHandle, PlaybackMailbox};
        use crate::midi_out::{MidiTimeline, ScheduledMidiNote};

        for (authored_bpm, host_bpm) in [(90.0_f64, 120.0_f64), (120.0_f64, 90.0_f64)] {
            for provide_samples in [true, false] {
                let host_sr = 48_000.0;
                let block = 512usize;
                let curve = ScoreTempoCurve::constant(authored_bpm, 48_000.0);

                // 8 quarter-note beats, 1 note every 0.5 beat (16 notes total) sustaining 0.4q each.
                let mut notes = Vec::new();
                for i in 0..16usize {
                    let start_q = (i as f64) * 0.5;
                    notes.push(ScheduledMidiNote {
                        start_q,
                        end_q: start_q + 0.4,
                        midi_note: (60 + (i % 8)) as u8,
                        velocity: 0.8,
                        channel: 0,
                    });
                }
                let tl = Arc::new(
                    MidiTimeline {
                        generation: 1,
                        score_end_q: 8.0,
                        tempo_curve: curve.clone(),
                        events: notes,
                        keyswitches: Vec::new(),
                        controls: Vec::new(),
                        ..Default::default()
                    }
                    .with_chase_masks(),
                );

                let mut clock = TransportClock::new();
                let mut sched = MidiOutScheduler::new();
                sched.set_timeline(Some(tl));

                // Run long enough to cover all 8 beats at `authored_bpm` plus margin.
                let total_seconds = (8.5 * 60.0) / authored_bpm;
                let num_blocks = ((total_seconds * host_sr) / (block as f64)).ceil() as usize;
                let host_bps = host_bpm / (60.0 * host_sr);

                let mut note_ons: Vec<(u64, u8)> = Vec::new();
                let mut note_offs: Vec<(u64, u8)> = Vec::new();
                let mut prev_end_q: Option<f64> = None;

                for blk in 0..num_blocks {
                    let abs_sample = (blk * block) as i64;
                    let host_beat = (abs_sample as f64) * host_bps;
                    let timing = clock.advance(
                        true,
                        false, // SCR mode
                        block,
                        host_sr,
                        host_bpm,
                        provide_samples.then_some(abs_sample),
                        Some(host_beat),
                        sched.tempo_curve(),
                        authored_bpm,
                    );
                    if let Some(pe) = prev_end_q {
                        assert!(
                            (timing.start_q - pe).abs() < 1e-12,
                            "SCR mode (authored={authored_bpm}, host={host_bpm}, samples={provide_samples}) gap/overlap at blk {blk}: {} vs {pe}",
                            timing.start_q
                        );
                    }
                    prev_end_q = Some(timing.end_q);

                    let mut prev_t = 0u32;
                    sched.process_block(true, timing.start_q, timing.end_q, block, |ev| {
                        assert!(
                            ev.timing() >= prev_t,
                            "non-monotonic MIDI offset in SCR mode"
                        );
                        prev_t = ev.timing();
                        let s = (abs_sample as u64) + u64::from(ev.timing());
                        match ev {
                            NoteEvent::NoteOn { note, .. } => note_ons.push((s, note)),
                            NoteEvent::NoteOff { note, .. } => note_offs.push((s, note)),
                            _ => {}
                        }
                    });
                }

                // Every single one of the 16 notes must emit ONCE at exact authored-BPM wall time,
                // with zero drops, zero double-triggers, and zero premature flushes!
                assert_eq!(
                    note_ons.len(),
                    16,
                    "SCR mode (authored={authored_bpm}, host={host_bpm}, samples={provide_samples}) expected 16 NoteOns, got {}",
                    note_ons.len()
                );
                assert_eq!(
                    note_offs.len(),
                    16,
                    "SCR mode (authored={authored_bpm}, host={host_bpm}, samples={provide_samples}) expected 16 NoteOffs, got {}",
                    note_offs.len()
                );
                for (i, (&(on_s, on_n), &(off_s, off_n))) in
                    note_ons.iter().zip(note_offs.iter()).enumerate()
                {
                    let expected_note = (60 + (i % 8)) as u8;
                    assert_eq!(on_n, expected_note);
                    assert_eq!(off_n, expected_note);
                    let expected_on =
                        (((i as f64) * 0.5) * 60.0 / authored_bpm * host_sr).round() as u64;
                    let expected_off =
                        ((((i as f64) * 0.5) + 0.4) * 60.0 / authored_bpm * host_sr).round() as u64;
                    assert!(
                        on_s.abs_diff(expected_on) <= 2,
                        "SCR note {i} NoteOn sample {on_s} vs expected {expected_on} (authored={authored_bpm}, host={host_bpm})"
                    );
                    assert!(
                        off_s.abs_diff(expected_off) <= 2,
                        "SCR note {i} NoteOff sample {off_s} vs expected {expected_off} (authored={authored_bpm}, host={host_bpm})"
                    );
                }

                // Verify a real host loop back to 0 IS detected and restarts cleanly at beat 0.
                let loop_timing = clock.advance(
                    true,
                    false,
                    block,
                    host_sr,
                    host_bpm,
                    provide_samples.then_some(0),
                    Some(0.0),
                    sched.tempo_curve(),
                    authored_bpm,
                );
                assert!(
                    loop_timing.start_q.abs() < 1e-12,
                    "host seek back to 0 must reset SCR playhead to beat 0, got {}",
                    loop_timing.start_q
                );
                let mut loop_evs = Vec::new();
                sched.process_block(true, loop_timing.start_q, loop_timing.end_q, block, |ev| {
                    loop_evs.push(ev);
                });
                assert!(
                    loop_evs.iter().any(|e| matches!(
                        e,
                        NoteEvent::NoteOn {
                            timing: 0,
                            note: 60,
                            ..
                        }
                    )),
                    "restarting at 0 in SCR mode must immediately trigger beat-0 note"
                );
            }

            // Also verify AudioPreviewEngine stays continuous (zero spurious seeks) in SCR mode!
            let src = create_starter_project_source("scr_audio", authored_bpm);
            let score = compile_score_from_bundle(
                PathBuf::from("scr_audio.maac"),
                PathBuf::from("."),
                SourceBundle::new("scr_audio.maac", src),
                None,
            )
            .expect("compile SCR starter");
            let curve = score.tempo_curve();
            let mut policy = SessionPolicy::new(48_000 * 4);
            policy.render_threads = Some(1);
            let session = BackgroundSession::new(&score.plan, &score.limits, policy).unwrap();
            let playback = session
                .play(
                    0,
                    PlaybackConfig {
                        lead_frames: 48_000,
                        chunk_frames: 1_024,
                        preview_preroll_frames: 4_096,
                        approximate_start: true,
                        render_threads: Some(1),
                        ..Default::default()
                    },
                )
                .unwrap();
            let start = Instant::now();
            while playback.status().buffered_frames < 8_192
                && start.elapsed() < Duration::from_secs(5)
            {
                std::thread::sleep(Duration::from_millis(20));
            }

            let mailbox = Arc::new(PlaybackMailbox::new());
            mailbox.publish(PlaybackHandle {
                playback: Arc::new(playback),
                score_rate_hz: f64::from(score.sample_rate_hz),
                total_frames: score.total_frames,
                effective_bpm: score.effective_bpm,
                generation: 1,
            });
            let mut engine = AudioPreviewEngine::new(mailbox);
            engine.set_host_sample_rate(48_000.0);
            let mut clock = TransportClock::new();
            let mut out_l = vec![0.0_f32; 512];
            let mut out_r = vec![0.0_f32; 512];
            let host_bps = host_bpm / (60.0 * 48_000.0);
            let mut max_peak = 0.0_f32;

            for blk in 0..40 {
                let s = (blk * 512) as i64;
                let timing = clock.advance(
                    true,
                    false,
                    512,
                    48_000.0,
                    host_bpm,
                    Some(s),
                    Some((s as f64) * host_bps),
                    Some(&curve),
                    authored_bpm,
                );
                let (pl, pr) = engine.process_stereo_smoothed(
                    true,
                    true,
                    || 1.0,
                    timing.start_q,
                    Some(&curve),
                    &mut out_l,
                    &mut out_r,
                );
                max_peak = max_peak.max(pl).max(pr);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                max_peak > 1e-4,
                "SCR audio preview (authored={authored_bpm}, host={host_bpm}) must be audible, got peak={max_peak}"
            );
        }
    }
}
