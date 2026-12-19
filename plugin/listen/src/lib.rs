//! `MaaC Listen` — Zero-latency VST3 & CLAP DAW mixing analysis FX plugin.
//!
//! Passes stereo/mono audio through bit-identically with 0 samples latency while
//! streaming BS.1770-5 loudness, 4x true peak, 10-octave spectrum, stereo phase
//! correlation, per-bar summaries, reference track deltas, and cross-bus
//! frequency masking diagnostics to both the plugin UI and `~/.maac/listen/`.

pub mod coordinator;
pub mod editor;
pub mod state;

use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use nih_plug::prelude::*;
use nih_plug_egui::EguiState;

use crate::coordinator::{AudioTapPacket, ListenCoordinator, TAP_CHUNK_FRAMES};
use crate::state::SharedPersistedListen;

pub struct MaacListen {
    params: Arc<MaacListenParams>,
    coordinator: Arc<ListenCoordinator>,
    sample_rate: u32,
}

#[derive(Params)]
pub struct MaacListenParams {
    #[persist = "editor-state"]
    pub editor_state: Arc<EguiState>,

    #[id = "freeze"]
    pub freeze: BoolParam,

    #[persist = "listen-state"]
    pub listen_state: SharedPersistedListen,
}

impl Default for MaacListenParams {
    fn default() -> Self {
        Self {
            editor_state: EguiState::from_size(780, 520),
            freeze: BoolParam::new("Freeze", false),
            listen_state: SharedPersistedListen::default(),
        }
    }
}

impl Default for MaacListen {
    fn default() -> Self {
        if std::env::var_os("NIH_LOG").is_none() {
            log::set_max_level(log::LevelFilter::Warn);
        }
        let params = Arc::new(MaacListenParams::default());
        let coordinator = ListenCoordinator::start(Arc::clone(&params.listen_state.0));
        Self {
            params,
            coordinator,
            sample_rate: 48_000,
        }
    }
}

impl Plugin for MaacListen {
    const NAME: &'static str = "MaaC Listen";
    const VENDOR: &'static str = "MaaC";
    const URL: &'static str = "https://github.com/tksuns12/maac";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    const MIDI_INPUT: MidiConfig = MidiConfig::None;
    const MIDI_OUTPUT: MidiConfig = MidiConfig::None;
    const SAMPLE_ACCURATE_AUTOMATION: bool = false;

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
        context: &mut impl InitContext<Self>,
    ) -> bool {
        self.sample_rate = (buffer_config.sample_rate.round() as u32).clamp(8_000, 384_000);
        // Strictly 0-latency transparent pass-through.
        context.set_latency_samples(0);
        true
    }

    fn reset(&mut self) {}

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let frozen = self.params.freeze.value();
        self.coordinator
            .frozen_flag
            .store(frozen, Ordering::Relaxed);
        if frozen {
            return ProcessStatus::Normal;
        }

        let num_samples = buffer.samples();
        if num_samples == 0 {
            return ProcessStatus::Normal;
        }

        let transport = context.transport();
        let playing = transport.playing;
        let bpm = transport
            .tempo
            .filter(|t| t.is_finite() && (20.0..=400.0).contains(t))
            .unwrap_or(120.0);
        let beats_per_sample = bpm / (60.0 * f64::from(self.sample_rate));
        let base_beat_q = resolve_base_beat_q(
            transport.pos_beats(),
            transport.pos_samples(),
            beats_per_sample,
        );
        let meter_num = transport
            .time_sig_numerator
            .map(|n| n.clamp(1, 32) as u32)
            .unwrap_or(4);
        let meter_den = transport
            .time_sig_denominator
            .map(|d| d.clamp(1, 16) as u32)
            .unwrap_or(4);

        // Read-only tap: audio samples in `buffer` are NEVER modified.
        let slices = buffer.as_slice_immutable();
        let num_ch = slices.len();
        if num_ch == 0 {
            return ProcessStatus::Normal;
        }
        let left_ch = &slices[0][..num_samples];
        let right_ch = if num_ch >= 2 {
            &slices[1][..num_samples]
        } else {
            &slices[0][..num_samples]
        };

        let mut offset = 0usize;
        while offset < num_samples {
            let chunk = (num_samples - offset).min(TAP_CHUNK_FRAMES);
            let mut pkt = AudioTapPacket {
                frames: chunk,
                sample_rate: self.sample_rate,
                playing,
                start_beat_q: base_beat_q + (offset as f64) * beats_per_sample,
                bpm,
                meter_num,
                meter_den,
                left: [0.0; TAP_CHUNK_FRAMES],
                right: [0.0; TAP_CHUNK_FRAMES],
            };
            pkt.left[..chunk].copy_from_slice(&left_ch[offset..offset + chunk]);
            pkt.right[..chunk].copy_from_slice(&right_ch[offset..offset + chunk]);
            // Lock-free push; drops packet cleanly if background thread ever stalls.
            let _ = self.coordinator.tap_queue.push(pkt);
            offset += chunk;
        }

        ProcessStatus::Normal
    }
}

fn resolve_base_beat_q(
    pos_beats: Option<f64>,
    pos_samples: Option<i64>,
    beats_per_sample: f64,
) -> f64 {
    pos_beats
        .filter(|b| b.is_finite())
        .or_else(|| pos_samples.map(|s| (s.max(0) as f64) * beats_per_sample))
        .filter(|b| b.is_finite())
        .unwrap_or(0.0)
        .max(0.0)
}

impl ClapPlugin for MaacListen {
    const CLAP_ID: &'static str = "dev.maac.listen";
    const CLAP_DESCRIPTION: Option<&'static str> = Some(
        "Zero-latency DAW mixing analyzer FX with multi-bus masking hub, reference compare, and AI bridge",
    );
    const CLAP_MANUAL_URL: Option<&'static str> = Some(Self::URL);
    const CLAP_SUPPORT_URL: Option<&'static str> = Some(Self::URL);
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Analyzer,
        ClapFeature::Mixing,
        ClapFeature::Utility,
        ClapFeature::Stereo,
    ];
}

impl Vst3Plugin for MaacListen {
    const VST3_CLASS_ID: [u8; 16] = *b"MaaCListenFx0001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Fx,
        Vst3SubCategory::Analyzer,
        Vst3SubCategory::Tools,
    ];
}

nih_export_clap!(MaacListen);
nih_export_vst3!(MaacListen);
#[cfg(target_os = "macos")]
clap_wrapper::export_auv2!();

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use maac_workbench::listen::{BusRole, FindingCategory, ReferencePreset};

    use crate::coordinator::{AudioTapPacket, ListenCmd, ListenCoordinator, TAP_CHUNK_FRAMES};
    use crate::state::PersistedListenSlot;

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }

    fn push_sine(coord: &ListenCoordinator, freq_hz: f64, amp: f32, rate: u32, seconds: f64) {
        let total = (f64::from(rate) * seconds) as usize;
        let bpm = 120.0;
        let bps = bpm / (60.0 * f64::from(rate));
        let mut idx = 0usize;
        while idx < total {
            let chunk = (total - idx).min(TAP_CHUNK_FRAMES);
            let mut pkt = AudioTapPacket {
                frames: chunk,
                sample_rate: rate,
                playing: true,
                start_beat_q: idx as f64 * bps,
                bpm,
                meter_num: 4,
                meter_den: 4,
                left: [0.0; TAP_CHUNK_FRAMES],
                right: [0.0; TAP_CHUNK_FRAMES],
            };
            for i in 0..chunk {
                let s =
                    (2.0 * PI * freq_hz * (idx + i) as f64 / f64::from(rate)).sin() as f32 * amp;
                pkt.left[i] = s;
                pkt.right[i] = s;
            }
            while let Err(returned) = coord.tap_queue.push(pkt) {
                pkt = returned;
                std::thread::sleep(Duration::from_millis(5));
            }
            idx += chunk;
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn resolve_base_beat_q_filters_non_finite_and_falls_back_to_samples() {
        let bps = 120.0 / (60.0 * 48_000.0); // 2 beats per second
        assert!((super::resolve_base_beat_q(Some(8.5), Some(0), bps) - 8.5).abs() < 1e-9);
        assert!((super::resolve_base_beat_q(Some(f64::NAN), Some(48_000), bps) - 2.0).abs() < 1e-9);
        assert!(
            (super::resolve_base_beat_q(Some(f64::INFINITY), Some(24_000), bps) - 1.0).abs() < 1e-9
        );
        assert_eq!(
            super::resolve_base_beat_q(Some(f64::NEG_INFINITY), None, bps),
            0.0
        );
        assert_eq!(super::resolve_base_beat_q(None, Some(-512), bps), 0.0);
        assert_eq!(
            super::resolve_base_beat_q(Some(-4.0), Some(48_000), bps),
            0.0
        );
    }

    #[test]
    fn multi_bus_coordinators_detect_kick_bass_clash_and_sync_ipc_hub() {
        let _seq_guard = crate::state::TEST_SEQ_LOCK.read().unwrap();
        let dir = std::env::temp_dir().join("maac_listen_plugin_multibus_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let slot_kick = Arc::new(PersistedListenSlot::new());
        let coord_kick = ListenCoordinator::start_in_dir(Arc::clone(&slot_kick), dir.clone());
        coord_kick.send(ListenCmd::SetBusIdentity {
            name: "Kick".into(),
            role: BusRole::Bus,
        });
        coord_kick.send(ListenCmd::SetReferencePreset(ReferencePreset::None));

        let slot_bass = Arc::new(PersistedListenSlot::new());
        let coord_bass = ListenCoordinator::start_in_dir(Arc::clone(&slot_bass), dir.clone());
        coord_bass.send(ListenCmd::SetBusIdentity {
            name: "Bass".into(),
            role: BusRole::Bus,
        });
        coord_bass.send(ListenCmd::SetReferencePreset(ReferencePreset::None));

        // Feed overlapping 63 Hz energy into both buses across Bar 1.
        push_sine(&coord_kick, 63.0, 0.35, 48_000, 1.2);
        push_sine(&coord_bass, 65.0, 0.32, 48_000, 1.2);

        assert!(
            wait_until(Duration::from_secs(4), || {
                let s = coord_kick.snapshot();
                s.session.buses.len() == 2
                    && s.session
                        .findings
                        .iter()
                        .any(|f| f.category == FindingCategory::Masking && f.band_index == Some(1))
            }),
            "expected multi-bus IPC hub to surface 63 Hz Kick/Bass clash: {:?}",
            coord_kick.snapshot().session.findings
        );

        let md = coord_kick.format_markdown_report();
        assert!(md.contains("Kick"));
        assert!(md.contains("Bass"));
        assert!(md.contains("63 Hz"));

        // Verify persisted DAW chunk restores bus identity cleanly.
        let saved = slot_bass.read_json();
        assert!(saved.contains("\"Bass\""));

        // Pin Baseline A via coordinator command, then carve Bass out of 63 Hz and verify resolved diff.
        coord_kick.send(ListenCmd::SaveBaseline);
        assert!(
            wait_until(Duration::from_secs(3), || {
                let s = coord_kick.snapshot();
                s.baseline.is_some() && s.diff.is_some()
            }),
            "expected SaveBaseline to populate baseline and diff"
        );
        assert!(dir.join("baseline.json").is_file());

        coord_bass.send(ListenCmd::ResetMeters);
        std::thread::sleep(Duration::from_millis(80));
        push_sine(&coord_bass, 250.0, 0.25, 48_000, 1.2);

        assert!(
            wait_until(Duration::from_secs(4), || {
                let s = coord_kick.snapshot();
                s.diff.as_ref().is_some_and(|d| {
                    d.resolved_findings
                        .iter()
                        .any(|f| f.category == FindingCategory::Masking && f.band_index == Some(1))
                })
            }),
            "expected live diff to mark 63 Hz Kick/Bass clash as resolved: {:?}",
            coord_kick.snapshot().diff
        );
        let diff_md = coord_kick
            .format_diff_markdown()
            .expect("diff markdown available");
        assert!(diff_md.contains("RESOLVED · MASK"));

        coord_kick.send(ListenCmd::ClearBaseline);
        assert!(
            wait_until(Duration::from_secs(3), || {
                let s = coord_kick.snapshot();
                s.baseline.is_none() && !dir.join("baseline.json").is_file()
            }),
            "expected ClearBaseline to remove baseline.json"
        );

        drop(coord_kick);
        drop(coord_bass);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
