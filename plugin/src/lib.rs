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

use nih_plug::prelude::*;
use nih_plug_egui::EguiState;

use crate::audio_engine::AudioPreviewEngine;
use crate::capture::RawCapturedMidiEvent;
use crate::coordinator::PluginCoordinator;
use crate::midi_out::MidiOutScheduler;
use crate::state::SharedPersistedSession;

pub struct MaacArranger {
    params: Arc<MaacArrangerParams>,
    coordinator: Arc<PluginCoordinator>,
    audio_engine: AudioPreviewEngine,
    midi_scheduler: MidiOutScheduler,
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
        true
    }

    fn reset(&mut self) {
        self.audio_engine.reset();
        self.midi_scheduler.reset_transport();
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

        if let Some(tl) = self.coordinator.try_clone_timeline() {
            if tl.generation != self.midi_scheduler.current_generation() {
                self.midi_scheduler.set_timeline(Some(tl));
            }
        }

        // Compute exact quarter-note beat window `[block_start_q, block_end_q)` from DAW transport.
        let active_bpm = if follow_daw {
            host_bpm
        } else if eff_bpm.is_finite() && (20.0..=360.0).contains(&eff_bpm) {
            eff_bpm
        } else {
            host_bpm
        };
        let beats_per_sample = active_bpm / (60.0 * host_sr);
        let block_start_q = transport
            .pos_beats()
            .filter(|b| b.is_finite())
            .or_else(|| {
                transport
                    .pos_samples()
                    .map(|s| (s.max(0) as f64) * beats_per_sample)
            })
            .unwrap_or(0.0)
            .max(0.0);
        let block_end_q = block_start_q + (num_samples as f64) * beats_per_sample;
        self.coordinator
            .metrics
            .host_beat_bits
            .store(block_start_q.to_bits(), Ordering::Relaxed);

        // 1. Drain incoming DAW MIDI events for Live Capture (`Capture MIDI -> melody`).
        let capture_armed = self.coordinator.capture_bridge.is_armed();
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
                    let beat_q = block_start_q + f64::from(timing) * beats_per_sample;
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
                    let beat_q = block_start_q + f64::from(timing) * beats_per_sample;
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

        // 3. Render transport-synced MaaC stereo audio preview directly into output buffer.
        let gain = self
            .params
            .preview_gain
            .smoothed
            .next_step(num_samples as u32);
        let slices = buffer.as_slice();
        let (peak_l, peak_r) = if slices.len() >= 2 {
            let (left_part, right_part) = slices.split_at_mut(1);
            let out_l = &mut left_part[0][..num_samples];
            let out_r = &mut right_part[0][..num_samples];
            self.audio_engine.process_stereo(
                playing,
                audio_enabled,
                gain,
                block_start_q,
                out_l,
                out_r,
            )
        } else if let Some(mono) = slices.first_mut() {
            for s in &mut mono[..num_samples] {
                *s = 0.0;
            }
            (0.0, 0.0)
        } else {
            (0.0, 0.0)
        };
        self.coordinator.metrics.set_peaks(peak_l, peak_r);

        ProcessStatus::Normal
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
    use nih_plug::params::persist::PersistentField;

    use crate::audio_engine::AudioPreviewEngine;
    use crate::capture::RawCapturedMidiEvent;
    use crate::coordinator::{CoordinatorCmd, PluginCoordinator};
    use crate::midi_out::MidiOutScheduler;
    use crate::state::{PersistedSessionSlot, PluginSessionState};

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
        // Give BackgroundSession's Playback producer ~150 ms to fill its initial chunk.
        std::thread::sleep(Duration::from_millis(200));
        let mut max_peak = 0.0f32;
        let mut out_l = vec![0.0f32; 512];
        let mut out_r = vec![0.0f32; 512];
        let beats_per_block = (128.0 / (60.0 * 44_100.0)) * 512.0;
        for blk in 0..20 {
            let (pl, pr) = engine.process_stereo(
                true,
                true,
                1.0,
                blk as f64 * beats_per_block,
                &mut out_l,
                &mut out_r,
            );
            max_peak = max_peak.max(pl).max(pr);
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
}
