//! Real-time audio device output (`cpal`) pulling from `maac::dsp::Playback`,
//! plus an allocation-free 16-voice polyphonic preview synth for instant
//! piano-roll note auditioning and live MIDI keyboard playing.
//!
//! The audio callback never allocates, never blocks on the UI thread (`try_lock`),
//! and publishes stereo peak levels atomically for the 60fps UI meter.

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, Stream, StreamConfig};
use maac::dsp::Playback;

const SCRATCH_FRAMES: usize = 4_096;
const PREVIEW_QUEUE_CAP: usize = 64;
const MAX_PREVIEW_VOICES: usize = 16;

#[derive(Clone, Copy, Debug)]
enum PreviewCmd {
    None,
    Audition {
        midi: u8,
        velocity: f32,
        duration_ms: u32,
    },
    NoteOn {
        midi: u8,
        velocity: f32,
    },
    NoteOff {
        midi: u8,
    },
    AllNotesOff,
}

struct PreviewQueue {
    buf: [PreviewCmd; PREVIEW_QUEUE_CAP],
    head: usize,
    tail: usize,
    len: usize,
}

impl PreviewQueue {
    fn new() -> Self {
        Self {
            buf: [PreviewCmd::None; PREVIEW_QUEUE_CAP],
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    fn push(&mut self, cmd: PreviewCmd) {
        if self.len == PREVIEW_QUEUE_CAP {
            self.head = (self.head + 1) % PREVIEW_QUEUE_CAP;
            self.len -= 1;
        }
        self.buf[self.tail] = cmd;
        self.tail = (self.tail + 1) % PREVIEW_QUEUE_CAP;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<PreviewCmd> {
        if self.len == 0 {
            return None;
        }
        let cmd = self.buf[self.head];
        self.head = (self.head + 1) % PREVIEW_QUEUE_CAP;
        self.len -= 1;
        Some(cmd)
    }
}

#[derive(Clone, Copy)]
struct PreviewVoice {
    active: bool,
    midi: u8,
    sustained: bool,
    age: u64,
    phase: f64,
    phase_inc: f64,
    gain: f64,
    bright: f64,
    env: f64,
    releasing: bool,
    hold_frames: u32,
}

impl PreviewVoice {
    const fn empty() -> Self {
        Self {
            active: false,
            midi: 0,
            sustained: false,
            age: 0,
            phase: 0.0,
            phase_inc: 0.0,
            gain: 0.0,
            bright: 0.0,
            env: 0.0,
            releasing: false,
            hold_frames: 0,
        }
    }
}

pub(crate) struct PreviewSynth {
    rate: f64,
    attack_step: f64,
    decay_mul: f64,
    release_mul: f64,
    seq: u64,
    voices: [PreviewVoice; MAX_PREVIEW_VOICES],
}

impl PreviewSynth {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = (sample_rate.max(8_000)) as f64;
        Self {
            rate,
            attack_step: 1.0 / (rate * 0.003).max(1.0),
            decay_mul: (-1.0 / (rate * 1.4)).exp(),
            release_mul: (-1.0 / (rate * 0.085)).exp(),
            seq: 0,
            voices: [PreviewVoice::empty(); MAX_PREVIEW_VOICES],
        }
    }

    fn is_active(&self) -> bool {
        self.voices.iter().any(|v| v.active)
    }

    fn apply_cmd(&mut self, cmd: PreviewCmd) {
        match cmd {
            PreviewCmd::None => {}
            PreviewCmd::Audition {
                midi,
                velocity,
                duration_ms,
            } => {
                let hold = ((self.rate * (duration_ms.clamp(40, 2_000) as f64)) / 1000.0) as u32;
                self.trigger(midi, velocity, false, hold);
            }
            PreviewCmd::NoteOn { midi, velocity } => {
                self.trigger(midi, velocity, true, 0);
            }
            PreviewCmd::NoteOff { midi } => {
                for v in &mut self.voices {
                    if v.active && v.sustained && v.midi == midi {
                        v.releasing = true;
                    }
                }
            }
            PreviewCmd::AllNotesOff => {
                for v in &mut self.voices {
                    if v.active {
                        v.releasing = true;
                    }
                }
            }
        }
    }

    fn trigger(&mut self, midi: u8, velocity: f32, sustained: bool, hold_frames: u32) {
        self.seq = self.seq.wrapping_add(1);
        let vel = velocity.clamp(0.05, 1.0) as f64;
        let freq = 440.0 * 2.0_f64.powf((midi as f64 - 69.0) / 12.0);
        // Reuse same-pitch voice (retrigger cleanly) or free slot or steal oldest voice.
        let slot = self
            .voices
            .iter()
            .position(|v| v.active && v.midi == midi && v.sustained == sustained)
            .or_else(|| self.voices.iter().position(|v| !v.active))
            .unwrap_or_else(|| {
                self.voices
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, v)| v.age)
                    .map(|(i, _)| i)
                    .unwrap_or(0)
            });

        self.voices[slot] = PreviewVoice {
            active: true,
            midi,
            sustained,
            age: self.seq,
            phase: 0.0,
            phase_inc: TAU * freq / self.rate,
            gain: 0.22 * vel,
            bright: 0.35 + 0.65 * vel,
            env: 0.0,
            releasing: false,
            hold_frames,
        };
    }

    fn next_sample(&mut self) -> f64 {
        let mut sum = 0.0_f64;
        for v in &mut self.voices {
            if !v.active {
                continue;
            }
            if v.releasing {
                v.env *= self.release_mul;
                if v.env < 1e-5 {
                    v.active = false;
                    continue;
                }
            } else {
                if v.env < 1.0 {
                    v.env = (v.env + self.attack_step).min(1.0);
                } else {
                    v.gain *= self.decay_mul;
                }
                if !v.sustained {
                    if v.hold_frames == 0 {
                        v.releasing = true;
                    } else {
                        v.hold_frames -= 1;
                    }
                } else if v.gain < 1e-4 {
                    v.active = false;
                    continue;
                }
            }
            let p = v.phase;
            let tone =
                p.sin() + 0.26 * v.bright * (2.0 * p).sin() + 0.09 * v.bright * (3.0 * p).sin();
            sum += tone * v.gain * v.env;
            v.phase += v.phase_inc;
            if v.phase >= TAU {
                v.phase -= TAU;
            }
        }
        sum
    }
}

struct AudioState {
    playback: Mutex<Option<Arc<Playback>>>,
    preview_queue: Mutex<PreviewQueue>,
    has_preview_cmds: AtomicBool,
    playing: AtomicBool,
    gain_bits: AtomicU32,
    peak_left_bits: AtomicU32,
    peak_right_bits: AtomicU32,
    plan_rate: AtomicU32,
    plan_channels: AtomicUsize,
}

#[derive(Clone)]
pub struct PreviewHandle {
    state: Arc<AudioState>,
}

impl PreviewHandle {
    fn push_preview_cmd(&self, cmd: PreviewCmd) {
        if let Ok(mut q) = self.state.preview_queue.lock() {
            q.push(cmd);
            self.state.has_preview_cmds.store(true, Ordering::Release);
        }
    }

    /// Trigger a short one-shot note preview (e.g. piano-roll click / drag / insert).
    pub fn audition_note(&self, midi: u8, velocity: f32, duration_ms: u32) {
        self.push_preview_cmd(PreviewCmd::Audition {
            midi: midi.min(127),
            velocity,
            duration_ms,
        });
    }

    /// Trigger a sustained preview voice for live MIDI keyboard Note On.
    pub fn midi_note_on(&self, midi: u8, velocity: f32) {
        self.push_preview_cmd(PreviewCmd::NoteOn {
            midi: midi.min(127),
            velocity,
        });
    }

    /// Release a sustained preview voice for live MIDI keyboard Note Off.
    pub fn midi_note_off(&self, midi: u8) {
        self.push_preview_cmd(PreviewCmd::NoteOff {
            midi: midi.min(127),
        });
    }

    /// Smoothly release all sounding preview voices.
    pub fn midi_all_notes_off(&self) {
        self.push_preview_cmd(PreviewCmd::AllNotesOff);
    }
}

pub struct AudioEngine {
    _stream: Option<Stream>,
    state: Arc<AudioState>,
    device_label: String,
    device_rate: u32,
    device_channels: usize,
    init_error: Option<String>,
}

impl AudioEngine {
    pub fn new(preferred_rate: u32) -> Self {
        let state = Arc::new(AudioState {
            playback: Mutex::new(None),
            preview_queue: Mutex::new(PreviewQueue::new()),
            has_preview_cmds: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            gain_bits: AtomicU32::new(0.85_f32.to_bits()),
            peak_left_bits: AtomicU32::new(0.0_f32.to_bits()),
            peak_right_bits: AtomicU32::new(0.0_f32.to_bits()),
            plan_rate: AtomicU32::new(preferred_rate.max(1)),
            plan_channels: AtomicUsize::new(2),
        });

        match open_stream(Arc::clone(&state), preferred_rate) {
            Ok((stream, label, rate, channels)) => Self {
                _stream: Some(stream),
                state,
                device_label: label,
                device_rate: rate,
                device_channels: channels,
                init_error: None,
            },
            Err(err) => Self {
                _stream: None,
                state,
                device_label: "No audio output".into(),
                device_rate: preferred_rate,
                device_channels: 2,
                init_error: Some(err),
            },
        }
    }

    /// Return a lightweight `Send + Sync` handle for triggering preview notes
    /// from the UI or real-time MIDI callback thread.
    pub fn preview_handle(&self) -> PreviewHandle {
        PreviewHandle {
            state: Arc::clone(&self.state),
        }
    }

    /// Trigger a short one-shot note preview (e.g. piano-roll click / drag / insert).
    pub fn audition_note(&self, midi: u8, velocity: f32, duration_ms: u32) {
        self.preview_handle()
            .audition_note(midi, velocity, duration_ms);
    }

    pub fn set_playback(&self, playback: Option<Arc<Playback>>, rate: u32, channels: usize) {
        self.state.plan_rate.store(rate.max(1), Ordering::Release);
        self.state
            .plan_channels
            .store(channels.max(1), Ordering::Release);
        if let Ok(mut guard) = self.state.playback.lock() {
            *guard = playback;
        }
    }

    pub fn set_playing(&self, playing: bool) {
        self.state.playing.store(playing, Ordering::Release);
        if !playing {
            self.state
                .peak_left_bits
                .store(0.0_f32.to_bits(), Ordering::Relaxed);
            self.state
                .peak_right_bits
                .store(0.0_f32.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn is_playing(&self) -> bool {
        self.state.playing.load(Ordering::Acquire)
    }

    pub fn set_gain(&self, gain: f32) {
        let clamped = gain.clamp(0.0, 1.5);
        self.state
            .gain_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.state.gain_bits.load(Ordering::Relaxed))
    }

    pub fn peaks(&self) -> (f32, f32) {
        let left = f32::from_bits(self.state.peak_left_bits.load(Ordering::Relaxed));
        let right = f32::from_bits(self.state.peak_right_bits.load(Ordering::Relaxed));
        (left, right)
    }

    pub fn device_summary(&self) -> String {
        if let Some(err) = &self.init_error {
            format!("Audio unavailable: {err}")
        } else {
            format!(
                "{} ({} Hz, {} ch)",
                self.device_label, self.device_rate, self.device_channels
            )
        }
    }
}

fn open_stream(
    state: Arc<AudioState>,
    preferred_rate: u32,
) -> Result<(Stream, String, u32, usize), String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no default output audio device found".to_string())?;
    let name = device
        .name()
        .unwrap_or_else(|_| "Default Output".to_string());

    let supported = device
        .supported_output_configs()
        .map_err(|e| format!("failed to query output configs: {e}"))?;

    // Prefer f32 stereo at `preferred_rate` (48 kHz), falling back to default config.
    let chosen = supported
        .filter(|cfg| cfg.sample_format() == SampleFormat::F32)
        .find_map(|range| {
            let rate = SampleRate(preferred_rate);
            if range.min_sample_rate() <= rate
                && rate <= range.max_sample_rate()
                && range.channels() >= 2
            {
                return Some(range.with_sample_rate(rate));
            }
            None
        })
        .or_else(|| device.default_output_config().ok())
        .ok_or_else(|| "no usable output stream config".to_string())?;

    let sample_format = chosen.sample_format();
    let config: StreamConfig = chosen.into();
    let dev_rate = config.sample_rate.0;
    let dev_channels = usize::from(config.channels);

    let err_fn = |err| {
        eprintln!("[maac-studio] audio stream error: {err}");
    };

    let stream = match sample_format {
        SampleFormat::F32 => {
            let mut runner = CallbackRunner::new(state, dev_rate, dev_channels);
            device
                .build_output_stream(
                    &config,
                    move |data: &mut [f32], _| runner.fill_f32(data),
                    err_fn,
                    None,
                )
                .map_err(|e| format!("failed to build f32 output stream: {e}"))?
        }
        SampleFormat::I16 => {
            let mut runner = CallbackRunner::new(state, dev_rate, dev_channels);
            let mut tmp = vec![0.0_f32; SCRATCH_FRAMES * dev_channels.max(2)];
            device
                .build_output_stream(
                    &config,
                    move |data: &mut [i16], _| {
                        let len = data.len().min(tmp.len());
                        runner.fill_f32(&mut tmp[..len]);
                        for (dst, &src) in data[..len].iter_mut().zip(&tmp[..len]) {
                            *dst = (src.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                        }
                        if len < data.len() {
                            data[len..].fill(0);
                        }
                    },
                    err_fn,
                    None,
                )
                .map_err(|e| format!("failed to build i16 output stream: {e}"))?
        }
        other => return Err(format!("unsupported audio sample format: {other:?}")),
    };

    stream
        .play()
        .map_err(|e| format!("failed to start audio stream: {e}"))?;
    Ok((stream, name, dev_rate, dev_channels))
}

struct CallbackRunner {
    state: Arc<AudioState>,
    dev_rate: u32,
    dev_channels: usize,
    scratch: Vec<f64>,
    preview: PreviewSynth,
    // Smooth 5 ms de-click envelope on play/pause transitions.
    env: f64,
    env_step: f64,
    // Simple fractional resampler state when device rate != plan rate.
    frac_pos: f64,
    prev_l: f64,
    prev_r: f64,
    curr_l: f64,
    curr_r: f64,
}

impl CallbackRunner {
    fn new(state: Arc<AudioState>, dev_rate: u32, dev_channels: usize) -> Self {
        let rate = dev_rate.max(1);
        let fade_frames = ((rate as f64) * 0.005).max(1.0);
        Self {
            state,
            dev_rate: rate,
            dev_channels: dev_channels.max(1),
            // Pre-allocated for up to 8 channels * SCRATCH_FRAMES: zero allocs in callback.
            scratch: vec![0.0; SCRATCH_FRAMES * 8],
            preview: PreviewSynth::new(rate),
            env: 0.0,
            env_step: 1.0 / fade_frames,
            frac_pos: 1.0,
            prev_l: 0.0,
            prev_r: 0.0,
            curr_l: 0.0,
            curr_r: 0.0,
        }
    }

    fn drain_preview_cmds(&mut self) {
        if !self.state.has_preview_cmds.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut q) = self.state.preview_queue.try_lock() {
            while let Some(cmd) = q.pop() {
                self.preview.apply_cmd(cmd);
            }
            self.state.has_preview_cmds.store(false, Ordering::Release);
        }
    }

    fn fill_f32(&mut self, out: &mut [f32]) {
        self.drain_preview_cmds();

        let want_play = self.state.playing.load(Ordering::Acquire);
        let preview_active = self.preview.is_active();
        if !want_play && self.env <= 0.0 && !preview_active {
            out.fill(0.0);
            return;
        }

        let gain = f32::from_bits(self.state.gain_bits.load(Ordering::Relaxed)) as f64;
        let dev_ch = self.dev_channels;
        let out_frames = out.len() / dev_ch;

        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;

        // 1. Render main transport playback if running or fading out.
        let mut rendered_transport = false;
        if want_play || self.env > 0.0 {
            if let Ok(guard) = self.state.playback.try_lock() {
                if let Some(playback) = guard.as_ref() {
                    rendered_transport = true;
                    let plan_rate = self.state.plan_rate.load(Ordering::Acquire).max(1);
                    let plan_ch = playback.channels().max(1);

                    if plan_rate == self.dev_rate {
                        // Fast 1:1 path (e.g. 48 kHz -> 48 kHz).
                        let mut offset = 0usize;
                        while offset < out_frames {
                            let max_chunk = (self.scratch.len() / plan_ch).min(out_frames - offset);
                            let slice = &mut self.scratch[..max_chunk * plan_ch];
                            let _got = playback.read(slice);
                            for f in 0..max_chunk {
                                self.env = if want_play {
                                    (self.env + self.env_step).min(1.0)
                                } else {
                                    (self.env - self.env_step).max(0.0)
                                };
                                let eff_gain = gain * self.env;
                                let base = f * plan_ch;
                                let l = slice[base] * eff_gain;
                                let r = if plan_ch >= 2 {
                                    slice[base + 1] * eff_gain
                                } else {
                                    l
                                };
                                let pv = if preview_active {
                                    self.preview.next_sample() * gain
                                } else {
                                    0.0
                                };
                                let lf = (l + pv).clamp(-1.0, 1.0) as f32;
                                let rf = (r + pv).clamp(-1.0, 1.0) as f32;
                                peak_l = peak_l.max(lf.abs());
                                peak_r = peak_r.max(rf.abs());
                                let dst = (offset + f) * dev_ch;
                                if dev_ch == 1 {
                                    out[dst] = 0.5 * (lf + rf);
                                } else {
                                    out[dst] = lf;
                                    out[dst + 1] = rf;
                                    for extra in 2..dev_ch {
                                        out[dst + extra] = 0.0;
                                    }
                                }
                            }
                            offset += max_chunk;
                        }
                    } else {
                        // Linear resampling path when device rate differs from plan rate.
                        let ratio = plan_rate as f64 / self.dev_rate as f64;
                        let one_frame_len = plan_ch.min(self.scratch.len());
                        for f in 0..out_frames {
                            while self.frac_pos >= 1.0 {
                                self.frac_pos -= 1.0;
                                self.prev_l = self.curr_l;
                                self.prev_r = self.curr_r;
                                let slice = &mut self.scratch[..one_frame_len];
                                let _ = playback.read(slice);
                                self.curr_l = slice[0];
                                self.curr_r = if plan_ch >= 2 { slice[1] } else { slice[0] };
                            }
                            self.env = if want_play {
                                (self.env + self.env_step).min(1.0)
                            } else {
                                (self.env - self.env_step).max(0.0)
                            };
                            let eff_gain = gain * self.env;
                            let t = self.frac_pos;
                            let l = (self.prev_l + (self.curr_l - self.prev_l) * t) * eff_gain;
                            let r = (self.prev_r + (self.curr_r - self.prev_r) * t) * eff_gain;
                            let pv = if preview_active {
                                self.preview.next_sample() * gain
                            } else {
                                0.0
                            };
                            let lf = (l + pv).clamp(-1.0, 1.0) as f32;
                            let rf = (r + pv).clamp(-1.0, 1.0) as f32;
                            self.frac_pos += ratio;
                            peak_l = peak_l.max(lf.abs());
                            peak_r = peak_r.max(rf.abs());
                            let dst = f * dev_ch;
                            if dev_ch == 1 {
                                out[dst] = 0.5 * (lf + rf);
                            } else {
                                out[dst] = lf;
                                out[dst + 1] = rf;
                                for extra in 2..dev_ch {
                                    out[dst + extra] = 0.0;
                                }
                            }
                        }
                    }
                } else {
                    self.env = 0.0;
                }
            }
        }

        // 2. If transport is stopped/unavailable, still render preview voices cleanly.
        if !rendered_transport {
            if preview_active {
                for f in 0..out_frames {
                    let s = (self.preview.next_sample() * gain).clamp(-1.0, 1.0) as f32;
                    peak_l = peak_l.max(s.abs());
                    peak_r = peak_r.max(s.abs());
                    let dst = f * dev_ch;
                    if dev_ch == 1 {
                        out[dst] = s;
                    } else {
                        out[dst] = s;
                        out[dst + 1] = s;
                        for extra in 2..dev_ch {
                            out[dst + extra] = 0.0;
                        }
                    }
                }
            } else {
                out.fill(0.0);
                return;
            }
        }

        // Smooth decay toward new peaks for readable metering.
        let prev_pl = f32::from_bits(self.state.peak_left_bits.load(Ordering::Relaxed));
        let prev_pr = f32::from_bits(self.state.peak_right_bits.load(Ordering::Relaxed));
        let next_pl = peak_l.max(prev_pl * 0.88);
        let next_pr = peak_r.max(prev_pr * 0.88);
        self.state
            .peak_left_bits
            .store(next_pl.to_bits(), Ordering::Relaxed);
        self.state
            .peak_right_bits
            .store(next_pr.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_synth_audition_sounds_and_decays_to_silence() {
        let mut synth = PreviewSynth::new(48_000);
        assert!(!synth.is_active());

        synth.apply_cmd(PreviewCmd::Audition {
            midi: 60,
            velocity: 0.8,
            duration_ms: 80,
        });
        assert!(synth.is_active());

        let mut peak = 0.0_f64;
        for _ in 0..4_800 {
            let s = synth.next_sample();
            assert!(s.is_finite());
            peak = peak.max(s.abs());
        }
        assert!(peak > 0.05, "expected audible audition peak, got {peak}");

        // After ~0.8 s more, the released voice finishes cleanly.
        for _ in 0..48_000 {
            let s = synth.next_sample();
            assert!(s.is_finite());
        }
        assert!(!synth.is_active(), "audition voice should auto-release");
    }

    #[test]
    fn preview_synth_handles_polyphonic_midi_note_on_off_and_voice_stealing() {
        let mut synth = PreviewSynth::new(48_000);
        // Trigger 20 distinct notes (> 16 voice polyphony) to exercise voice stealing.
        for midi in 48..68u8 {
            synth.apply_cmd(PreviewCmd::NoteOn {
                midi,
                velocity: 0.7,
            });
        }
        assert!(synth.is_active());
        let mut peak = 0.0_f64;
        for _ in 0..512 {
            let s = synth.next_sample();
            assert!(s.is_finite());
            peak = peak.max(s.abs());
        }
        assert!(peak > 0.1);

        synth.apply_cmd(PreviewCmd::AllNotesOff);
        for _ in 0..48_000 {
            let s = synth.next_sample();
            assert!(s.is_finite());
        }
        assert!(
            !synth.is_active(),
            "all_notes_off should silence all voices"
        );
    }
}
