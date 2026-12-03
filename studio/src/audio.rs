//! Real-time audio device output (`cpal`) pulling from `maac::dsp::Playback`,
//! plus an allocation-free 16-voice polyphonic preview synth, 8-voice stereo
//! track-timbre clip player, and bar-synchronized metronome click.
//!
//! The audio callback never allocates, never blocks on the UI thread (`try_lock`),
//! and publishes stereo peak levels and the exact audio clock frame atomically.

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, Stream, StreamConfig};
use maac::dsp::Playback;

const SCRATCH_FRAMES: usize = 4_096;
const PREVIEW_QUEUE_CAP: usize = 64;
const MAX_PREVIEW_VOICES: usize = 16;
const MAX_CLIP_VOICES: usize = 8;

/// A pre-rendered stereo audio clip (e.g. a real MaaC track note, drum hit,
/// or hosted plugin preview) played inside the audio callback with zero allocs.
#[derive(Clone, Debug)]
pub struct PreviewClip {
    pub sample_rate: u32,
    pub samples: Arc<Vec<[f64; 2]>>,
}

/// One precomputed beat position for the audio-callback metronome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MetronomeBeat {
    pub frame: u64,
    pub accent: bool,
}

#[derive(Clone, Debug)]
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
    PlayClip {
        clip: PreviewClip,
        tag: u8,
        sustained: bool,
    },
    MetronomeClick {
        accent: bool,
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
            buf: std::array::from_fn(|_| PreviewCmd::None),
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    fn push(&mut self, cmd: PreviewCmd) {
        if self.len == PREVIEW_QUEUE_CAP {
            self.buf[self.head] = PreviewCmd::None;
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
        let cmd = std::mem::replace(&mut self.buf[self.head], PreviewCmd::None);
        self.head = (self.head + 1) % PREVIEW_QUEUE_CAP;
        self.len -= 1;
        Some(cmd)
    }
}

struct ClipVoice {
    active: bool,
    tag: u8,
    sustained: bool,
    age: u64,
    pos: f64,
    step: f64,
    env: f64,
    releasing: bool,
    samples: Option<Arc<Vec<[f64; 2]>>>,
}

impl ClipVoice {
    fn empty() -> Self {
        Self {
            active: false,
            tag: 255,
            sustained: false,
            age: 0,
            pos: 0.0,
            step: 1.0,
            env: 1.0,
            releasing: false,
            samples: None,
        }
    }
}

pub(crate) struct PreviewClipPlayer {
    rate: f64,
    release_mul: f64,
    seq: u64,
    voices: [ClipVoice; MAX_CLIP_VOICES],
}

impl PreviewClipPlayer {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8_000) as f64;
        Self {
            rate,
            release_mul: (-1.0 / (rate * 0.035)).exp(),
            seq: 0,
            voices: std::array::from_fn(|_| ClipVoice::empty()),
        }
    }

    fn is_active(&self) -> bool {
        self.voices.iter().any(|v| v.active)
    }

    fn trigger(&mut self, clip: PreviewClip, tag: u8, sustained: bool) {
        if clip.samples.is_empty() {
            return;
        }
        self.seq = self.seq.wrapping_add(1);
        let step = (clip.sample_rate.max(8_000) as f64) / self.rate;
        let slot = if tag < 128 {
            self.voices
                .iter()
                .position(|v| v.active && v.tag == tag && v.sustained == sustained)
        } else {
            None
        }
        .or_else(|| self.voices.iter().position(|v| !v.active))
        .unwrap_or_else(|| {
            self.voices
                .iter()
                .enumerate()
                .min_by_key(|(_, v)| v.age)
                .map(|(i, _)| i)
                .unwrap_or(0)
        });

        self.voices[slot] = ClipVoice {
            active: true,
            tag,
            sustained,
            age: self.seq,
            pos: 0.0,
            step,
            env: 1.0,
            releasing: false,
            samples: Some(clip.samples),
        };
    }

    fn note_off(&mut self, midi: u8) {
        for v in &mut self.voices {
            if v.active && v.sustained && v.tag == midi {
                v.releasing = true;
            }
        }
    }

    fn all_notes_off(&mut self) {
        for v in &mut self.voices {
            if v.active {
                v.releasing = true;
            }
        }
    }

    fn next_frame(&mut self) -> [f64; 2] {
        let mut sum_l = 0.0_f64;
        let mut sum_r = 0.0_f64;
        for v in &mut self.voices {
            if !v.active {
                continue;
            }
            let Some(buf) = v.samples.as_ref() else {
                v.active = false;
                continue;
            };
            let idx = v.pos as usize;
            if idx >= buf.len() {
                v.active = false;
                v.samples = None;
                continue;
            }
            if v.releasing {
                v.env *= self.release_mul;
                if v.env < 1e-4 {
                    v.active = false;
                    v.samples = None;
                    continue;
                }
            }
            let s0 = buf[idx];
            let s1 = buf.get(idx + 1).copied().unwrap_or([0.0, 0.0]);
            let frac = v.pos - (idx as f64);
            let l = s0[0] + (s1[0] - s0[0]) * frac;
            let r = s0[1] + (s1[1] - s0[1]) * frac;
            sum_l += l * v.env;
            sum_r += r * v.env;
            v.pos += v.step;
        }
        [sum_l, sum_r]
    }
}

pub(crate) struct MetronomeSynth {
    rate: f64,
    active: bool,
    phase: f64,
    phase_inc: f64,
    env: f64,
    decay_mul: f64,
    gain: f64,
}

impl MetronomeSynth {
    pub(crate) fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(8_000) as f64;
        Self {
            rate,
            active: false,
            phase: 0.0,
            phase_inc: 0.0,
            env: 0.0,
            decay_mul: 0.99,
            gain: 0.0,
        }
    }

    pub(crate) fn trigger(&mut self, accent: bool) {
        let freq = if accent { 1480.0 } else { 980.0 };
        let decay_s = if accent { 0.018 } else { 0.013 };
        self.active = true;
        self.phase = 0.0;
        self.phase_inc = TAU * freq / self.rate;
        self.env = 1.0;
        self.decay_mul = (-1.0 / (self.rate * decay_s)).exp();
        self.gain = if accent { 0.24 } else { 0.14 };
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    pub(crate) fn next_sample(&mut self) -> f64 {
        if !self.active {
            return 0.0;
        }
        let p = self.phase;
        let tone = p.sin() + 0.30 * (2.0 * p).sin();
        let out = tone * self.gain * self.env;
        self.phase += self.phase_inc;
        if self.phase >= TAU {
            self.phase -= TAU;
        }
        self.env *= self.decay_mul;
        if self.env < 1e-4 {
            self.active = false;
        }
        out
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
            PreviewCmd::PlayClip { .. } | PreviewCmd::MetronomeClick { .. } => {}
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
    midi_direct_synth: AtomicBool,
    playing: AtomicBool,
    gain_bits: AtomicU32,
    peak_left_bits: AtomicU32,
    peak_right_bits: AtomicU32,
    plan_rate: AtomicU32,
    plan_channels: AtomicUsize,
    // Metronome & audio-clock synchronization (zero-alloc on callback thread).
    metronome_enabled: AtomicBool,
    metronome_beats: Mutex<Arc<Vec<MetronomeBeat>>>,
    metronome_beats_gen: AtomicU64,
    transport_sync_frame: AtomicU64,
    transport_sync_gen: AtomicU64,
    current_audio_frame: AtomicU64,
    loop_start: AtomicU64,
    loop_end: AtomicU64,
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

    /// Trigger a pre-rendered stereo audio clip (real track timbre / drum hit / plugin).
    pub fn play_clip(&self, clip: PreviewClip, tag: u8, sustained: bool) {
        self.push_preview_cmd(PreviewCmd::PlayClip {
            clip,
            tag,
            sustained,
        });
    }

    /// Trigger a sustained preview voice for live MIDI keyboard Note On.
    pub fn midi_note_on(&self, midi: u8, velocity: f32) {
        self.push_preview_cmd(PreviewCmd::NoteOn {
            midi: midi.min(127),
            velocity,
        });
    }

    /// Release a sustained preview voice (both synth and clip player) for MIDI Note Off.
    pub fn midi_note_off(&self, midi: u8) {
        self.push_preview_cmd(PreviewCmd::NoteOff {
            midi: midi.min(127),
        });
    }

    /// Smoothly release all sounding preview voices.
    pub fn midi_all_notes_off(&self) {
        self.push_preview_cmd(PreviewCmd::AllNotesOff);
    }

    /// Fire a standalone metronome click (used for 1-bar recording count-in while stopped).
    pub fn trigger_metronome_click(&self, accent: bool) {
        self.push_preview_cmd(PreviewCmd::MetronomeClick { accent });
    }

    /// Whether incoming MIDI NoteOn should fire the built-in zero-latency preview synth
    /// directly on the MIDI callback thread (false when Track-Timbre preview handles audio).
    pub fn midi_direct_synth(&self) -> bool {
        self.state.midi_direct_synth.load(Ordering::Acquire)
    }

    /// Current playback clock frame reported directly by the audio callback.
    pub fn audio_frame(&self) -> u64 {
        self.state.current_audio_frame.load(Ordering::Acquire)
    }

    pub fn is_playing(&self) -> bool {
        self.state.playing.load(Ordering::Acquire)
    }
}

pub struct AudioEngine {
    _stream: Option<Stream>,
    state: Arc<AudioState>,
    preferred_rate: u32,
    device_label: String,
    device_rate: u32,
    device_channels: usize,
    init_error: Option<String>,
}

impl AudioEngine {
    /// Enumerate available OS output audio device names.
    pub fn list_output_devices() -> Vec<String> {
        let host = cpal::default_host();
        let mut names = Vec::new();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                if let Ok(name) = dev.name() {
                    if !name.trim().is_empty() && !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        names
    }

    /// Enumerate available OS input audio device names (microphones / interfaces).
    pub fn list_input_devices() -> Vec<String> {
        let host = cpal::default_host();
        let mut names = Vec::new();
        if let Ok(devices) = host.input_devices() {
            for dev in devices {
                if let Ok(name) = dev.name() {
                    if !name.trim().is_empty() && !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        names
    }

    pub fn new(preferred_rate: u32) -> Self {
        let state = Arc::new(AudioState {
            playback: Mutex::new(None),
            preview_queue: Mutex::new(PreviewQueue::new()),
            has_preview_cmds: AtomicBool::new(false),
            midi_direct_synth: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            gain_bits: AtomicU32::new(0.85_f32.to_bits()),
            peak_left_bits: AtomicU32::new(0.0_f32.to_bits()),
            peak_right_bits: AtomicU32::new(0.0_f32.to_bits()),
            plan_rate: AtomicU32::new(preferred_rate.max(1)),
            plan_channels: AtomicUsize::new(2),
            metronome_enabled: AtomicBool::new(false),
            metronome_beats: Mutex::new(Arc::new(Vec::new())),
            metronome_beats_gen: AtomicU64::new(0),
            transport_sync_frame: AtomicU64::new(0),
            transport_sync_gen: AtomicU64::new(0),
            current_audio_frame: AtomicU64::new(0),
            loop_start: AtomicU64::new(0),
            loop_end: AtomicU64::new(0),
        });

        match open_stream_on(Arc::clone(&state), preferred_rate, None) {
            Ok((stream, label, rate, channels)) => Self {
                _stream: Some(stream),
                state,
                preferred_rate,
                device_label: label,
                device_rate: rate,
                device_channels: channels,
                init_error: None,
            },
            Err(err) => Self {
                _stream: None,
                state,
                preferred_rate,
                device_label: "No audio output".into(),
                device_rate: preferred_rate,
                device_channels: 2,
                init_error: Some(err),
            },
        }
    }

    /// Switch the live output stream to the named device (or OS default when `None`),
    /// preserving the active `Playback`, transport clock, gain, and metronome state.
    pub fn select_output_device(&mut self, device_name: Option<&str>) -> Result<String, String> {
        // Release the existing output stream first so exclusive audio hosts re-open cleanly.
        self._stream = None;
        match open_stream_on(Arc::clone(&self.state), self.preferred_rate, device_name) {
            Ok((stream, label, rate, channels)) => {
                self._stream = Some(stream);
                self.device_label = label;
                self.device_rate = rate;
                self.device_channels = channels;
                self.init_error = None;
                Ok(self.device_summary())
            }
            Err(err) => {
                self.init_error = Some(err.clone());
                Err(err)
            }
        }
    }

    pub fn current_device_name(&self) -> &str {
        &self.device_label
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

    pub fn set_midi_direct_synth(&self, enabled: bool) {
        self.state
            .midi_direct_synth
            .store(enabled, Ordering::Release);
    }

    pub fn set_metronome_enabled(&self, enabled: bool) {
        self.state
            .metronome_enabled
            .store(enabled, Ordering::Release);
    }

    pub fn metronome_enabled(&self) -> bool {
        self.state.metronome_enabled.load(Ordering::Acquire)
    }

    pub fn trigger_metronome_click(&self, accent: bool) {
        self.preview_handle().trigger_metronome_click(accent);
    }

    pub fn set_metronome_beats(&self, beats: Vec<MetronomeBeat>) {
        if let Ok(mut guard) = self.state.metronome_beats.lock() {
            *guard = Arc::new(beats);
            self.state
                .metronome_beats_gen
                .fetch_add(1, Ordering::Release);
        }
    }

    pub fn sync_transport(&self, frame: u64, loop_range: Option<(u64, u64)>) {
        let (ls, le) = loop_range.unwrap_or((0, 0));
        self.state.loop_start.store(ls, Ordering::Release);
        self.state.loop_end.store(le, Ordering::Release);
        self.state
            .transport_sync_frame
            .store(frame, Ordering::Release);
        self.state
            .current_audio_frame
            .store(frame, Ordering::Release);
        self.state
            .transport_sync_gen
            .fetch_add(1, Ordering::Release);
    }

    pub fn set_loop_bounds(&self, loop_range: Option<(u64, u64)>) {
        let (ls, le) = loop_range.unwrap_or((0, 0));
        self.state.loop_start.store(ls, Ordering::Release);
        self.state.loop_end.store(le, Ordering::Release);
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

fn open_stream_on(
    state: Arc<AudioState>,
    preferred_rate: u32,
    device_name: Option<&str>,
) -> Result<(Stream, String, u32, usize), String> {
    let host = cpal::default_host();
    let device = if let Some(wanted) = device_name {
        host.output_devices()
            .map_err(|e| format!("failed to enumerate output devices: {e}"))?
            .find(|d| d.name().ok().as_deref() == Some(wanted))
            .ok_or_else(|| format!("output audio device not found: {wanted}"))?
    } else {
        host.default_output_device()
            .ok_or_else(|| "no default output audio device found".to_string())?
    };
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

/// Captured PCM audio returned when [`AudioInputRecorder::stop`] completes.
#[derive(Clone, Debug)]
pub struct RecordedAudio {
    pub device_name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
}

impl RecordedAudio {
    pub fn frame_count(&self) -> usize {
        let ch = usize::from(self.channels.max(1));
        self.samples.len() / ch
    }

    /// Convert captured audio into `target_channels` (1 or 2) interleaved `f32` PCM.
    pub fn to_interleaved_f32_channels(&self, target_channels: u16) -> Vec<f32> {
        let src_ch = usize::from(self.channels.max(1));
        let dst_ch = usize::from(target_channels.clamp(1, 2));
        let frames = self.frame_count();
        if src_ch == dst_ch {
            return self.samples[..frames * src_ch].to_vec();
        }
        let mut out = Vec::with_capacity(frames * dst_ch);
        for f in 0..frames {
            let base = f * src_ch;
            match (src_ch, dst_ch) {
                (1, 2) => {
                    let s = self.samples[base];
                    out.push(s);
                    out.push(s);
                }
                (_, 1) => {
                    let sum: f32 = self.samples[base..base + src_ch].iter().copied().sum();
                    out.push(sum / src_ch as f32);
                }
                (_, 2) => {
                    out.push(self.samples[base]);
                    out.push(self.samples[base + 1]);
                }
                _ => out.push(self.samples[base]),
            }
        }
        out
    }
}

/// Live microphone / line-in audio recorder backed by `cpal` input streams.
pub struct AudioInputRecorder {
    _stream: Stream,
    device_name: String,
    sample_rate: u32,
    channels: u16,
    samples: Arc<Mutex<Vec<f32>>>,
    peak_bits: Arc<AtomicU32>,
    frames: Arc<AtomicU64>,
}

impl AudioInputRecorder {
    pub fn start(device_name: Option<&str>, preferred_rate: u32) -> Result<Self, String> {
        let host = cpal::default_host();
        let device = if let Some(wanted) = device_name {
            host.input_devices()
                .map_err(|e| format!("failed to enumerate input devices: {e}"))?
                .find(|d| d.name().ok().as_deref() == Some(wanted))
                .ok_or_else(|| format!("input audio device not found: {wanted}"))?
        } else {
            host.default_input_device()
                .ok_or_else(|| "no default input audio device found".to_string())?
        };
        let label = device
            .name()
            .unwrap_or_else(|_| "Default Input".to_string());

        let chosen = device
            .supported_input_configs()
            .ok()
            .and_then(|mut iter| {
                iter.find_map(|range| {
                    let rate = SampleRate(preferred_rate);
                    if range.sample_format() == SampleFormat::F32
                        && range.min_sample_rate() <= rate
                        && rate <= range.max_sample_rate()
                    {
                        Some(range.with_sample_rate(rate))
                    } else {
                        None
                    }
                })
            })
            .or_else(|| device.default_input_config().ok())
            .ok_or_else(|| "no usable input audio stream config".to_string())?;

        let fmt = chosen.sample_format();
        let config: StreamConfig = chosen.into();
        let sample_rate = config.sample_rate.0.max(1);
        let channels = config.channels.max(1);

        // Pre-allocate ~30s of capture buffer to avoid reallocations while recording.
        let samples = Arc::new(Mutex::new(Vec::<f32>::with_capacity(
            sample_rate as usize * usize::from(channels) * 30,
        )));
        let peak_bits = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let frames = Arc::new(AtomicU64::new(0));

        let err_fn = |err| {
            eprintln!("[maac-studio] audio input stream error: {err}");
        };

        let ch_usize = usize::from(channels);
        let stream = match fmt {
            SampleFormat::F32 => {
                let buf = Arc::clone(&samples);
                let pk = Arc::clone(&peak_bits);
                let fr = Arc::clone(&frames);
                device
                    .build_input_stream(
                        &config,
                        move |data: &[f32], _| {
                            let mut peak = 0.0_f32;
                            for &s in data {
                                let a = s.abs();
                                if a.is_finite() && a > peak {
                                    peak = a;
                                }
                            }
                            pk.store(peak.min(1.0).to_bits(), Ordering::Relaxed);
                            if let Ok(mut guard) = buf.lock() {
                                guard.extend_from_slice(data);
                            }
                            fr.fetch_add((data.len() / ch_usize) as u64, Ordering::Relaxed);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("failed to build f32 input stream: {e}"))?
            }
            SampleFormat::I16 => {
                let buf = Arc::clone(&samples);
                let pk = Arc::clone(&peak_bits);
                let fr = Arc::clone(&frames);
                device
                    .build_input_stream(
                        &config,
                        move |data: &[i16], _| {
                            let mut peak = 0.0_f32;
                            let converted: Vec<f32> = data
                                .iter()
                                .map(|&s| {
                                    let v = s as f32 / i16::MAX as f32;
                                    peak = peak.max(v.abs());
                                    v
                                })
                                .collect();
                            pk.store(peak.min(1.0).to_bits(), Ordering::Relaxed);
                            if let Ok(mut guard) = buf.lock() {
                                guard.extend_from_slice(&converted);
                            }
                            fr.fetch_add((data.len() / ch_usize) as u64, Ordering::Relaxed);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("failed to build i16 input stream: {e}"))?
            }
            SampleFormat::U16 => {
                let buf = Arc::clone(&samples);
                let pk = Arc::clone(&peak_bits);
                let fr = Arc::clone(&frames);
                device
                    .build_input_stream(
                        &config,
                        move |data: &[u16], _| {
                            let mut peak = 0.0_f32;
                            let converted: Vec<f32> = data
                                .iter()
                                .map(|&s| {
                                    let v = (s as f32 / u16::MAX as f32) * 2.0 - 1.0;
                                    peak = peak.max(v.abs());
                                    v
                                })
                                .collect();
                            pk.store(peak.min(1.0).to_bits(), Ordering::Relaxed);
                            if let Ok(mut guard) = buf.lock() {
                                guard.extend_from_slice(&converted);
                            }
                            fr.fetch_add((data.len() / ch_usize) as u64, Ordering::Relaxed);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("failed to build u16 input stream: {e}"))?
            }
            other => return Err(format!("unsupported audio input format: {other:?}")),
        };

        stream
            .play()
            .map_err(|e| format!("failed to start audio input stream: {e}"))?;

        Ok(Self {
            _stream: stream,
            device_name: label,
            sample_rate,
            channels,
            samples,
            peak_bits,
            frames,
        })
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn input_peak(&self) -> f32 {
        f32::from_bits(self.peak_bits.load(Ordering::Relaxed))
    }

    pub fn recorded_frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    pub fn stop(self) -> RecordedAudio {
        let Self {
            _stream,
            device_name,
            sample_rate,
            channels,
            samples,
            ..
        } = self;
        drop(_stream);
        let captured = samples
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        RecordedAudio {
            device_name,
            sample_rate,
            channels,
            samples: captured,
        }
    }
}

struct CallbackRunner {
    state: Arc<AudioState>,
    dev_rate: u32,
    dev_channels: usize,
    scratch: Vec<f64>,
    preview: PreviewSynth,
    clips: PreviewClipPlayer,
    metronome: MetronomeSynth,
    metronome_beats: Arc<Vec<MetronomeBeat>>,
    metronome_beats_gen: u64,
    metronome_cursor: usize,
    local_frame: u64,
    seen_sync_gen: u64,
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
            clips: PreviewClipPlayer::new(rate),
            metronome: MetronomeSynth::new(rate),
            metronome_beats: Arc::new(Vec::new()),
            metronome_beats_gen: 0,
            metronome_cursor: 0,
            local_frame: 0,
            seen_sync_gen: 0,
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
                match cmd {
                    PreviewCmd::PlayClip {
                        clip,
                        tag,
                        sustained,
                    } => {
                        self.clips.trigger(clip, tag, sustained);
                    }
                    PreviewCmd::MetronomeClick { accent } => {
                        self.metronome.trigger(accent);
                    }
                    PreviewCmd::NoteOff { midi } => {
                        self.preview.apply_cmd(PreviewCmd::NoteOff { midi });
                        self.clips.note_off(midi);
                    }
                    PreviewCmd::AllNotesOff => {
                        self.preview.apply_cmd(PreviewCmd::AllNotesOff);
                        self.clips.all_notes_off();
                    }
                    other => {
                        self.preview.apply_cmd(other);
                    }
                }
            }
            self.state.has_preview_cmds.store(false, Ordering::Release);
        }
    }

    fn sync_metronome_state(&mut self) {
        let beats_gen = self.state.metronome_beats_gen.load(Ordering::Acquire);
        if beats_gen != self.metronome_beats_gen {
            if let Ok(guard) = self.state.metronome_beats.try_lock() {
                self.metronome_beats = Arc::clone(&guard);
                self.metronome_beats_gen = beats_gen;
                self.metronome_cursor = self
                    .metronome_beats
                    .partition_point(|b| b.frame < self.local_frame);
            }
        }
        let sync_gen = self.state.transport_sync_gen.load(Ordering::Acquire);
        if sync_gen != self.seen_sync_gen {
            self.local_frame = self.state.transport_sync_frame.load(Ordering::Acquire);
            self.seen_sync_gen = sync_gen;
            self.metronome_cursor = self
                .metronome_beats
                .partition_point(|b| b.frame < self.local_frame);
        }
    }

    #[inline]
    fn advance_plan_frame(
        metronome: &mut MetronomeSynth,
        metronome_beats: &[MetronomeBeat],
        metronome_cursor: &mut usize,
        local_frame: &mut u64,
        metronome_on: bool,
        loop_start: u64,
        loop_end: u64,
    ) {
        if metronome_on && !metronome_beats.is_empty() {
            while let Some(&beat) = metronome_beats.get(*metronome_cursor) {
                if beat.frame == *local_frame {
                    metronome.trigger(beat.accent);
                    *metronome_cursor += 1;
                } else if beat.frame < *local_frame {
                    *metronome_cursor += 1;
                } else {
                    break;
                }
            }
        }
        *local_frame = local_frame.saturating_add(1);
        if loop_end > loop_start && *local_frame >= loop_end {
            *local_frame = loop_start;
            *metronome_cursor = metronome_beats.partition_point(|b| b.frame < *local_frame);
        }
    }

    #[inline]
    fn next_overlay_frame(
        preview: &mut PreviewSynth,
        clips: &mut PreviewClipPlayer,
        metronome: &mut MetronomeSynth,
        gain: f64,
        want_play: bool,
        metronome_on: bool,
    ) -> [f64; 2] {
        let mut l = 0.0_f64;
        let mut r = 0.0_f64;
        if preview.is_active() {
            let s = preview.next_sample() * gain;
            l += s;
            r += s;
        }
        if clips.is_active() {
            let c = clips.next_frame();
            l += c[0] * gain;
            r += c[1] * gain;
        }
        if (want_play && metronome_on) || metronome.is_active() {
            let m = metronome.next_sample() * gain;
            l += m;
            r += m;
        }
        [l, r]
    }

    fn fill_f32(&mut self, out: &mut [f32]) {
        self.drain_preview_cmds();
        self.sync_metronome_state();

        let want_play = self.state.playing.load(Ordering::Acquire);
        let metronome_on = self.state.metronome_enabled.load(Ordering::Acquire);
        let overlay_active =
            self.preview.is_active() || self.clips.is_active() || self.metronome.is_active();
        if !want_play && self.env <= 0.0 && !overlay_active {
            out.fill(0.0);
            return;
        }

        let gain = f32::from_bits(self.state.gain_bits.load(Ordering::Relaxed)) as f64;
        let loop_start = self.state.loop_start.load(Ordering::Acquire);
        let loop_end = self.state.loop_end.load(Ordering::Acquire);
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
                                if want_play {
                                    Self::advance_plan_frame(
                                        &mut self.metronome,
                                        &self.metronome_beats,
                                        &mut self.metronome_cursor,
                                        &mut self.local_frame,
                                        metronome_on,
                                        loop_start,
                                        loop_end,
                                    );
                                }
                                let eff_gain = gain * self.env;
                                let base = f * plan_ch;
                                let l = slice[base] * eff_gain;
                                let r = if plan_ch >= 2 {
                                    slice[base + 1] * eff_gain
                                } else {
                                    l
                                };
                                let ov = Self::next_overlay_frame(
                                    &mut self.preview,
                                    &mut self.clips,
                                    &mut self.metronome,
                                    gain,
                                    want_play,
                                    metronome_on,
                                );
                                let lf = (l + ov[0]).clamp(-1.0, 1.0) as f32;
                                let rf = (r + ov[1]).clamp(-1.0, 1.0) as f32;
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
                                if want_play {
                                    Self::advance_plan_frame(
                                        &mut self.metronome,
                                        &self.metronome_beats,
                                        &mut self.metronome_cursor,
                                        &mut self.local_frame,
                                        metronome_on,
                                        loop_start,
                                        loop_end,
                                    );
                                }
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
                            let ov = Self::next_overlay_frame(
                                &mut self.preview,
                                &mut self.clips,
                                &mut self.metronome,
                                gain,
                                want_play,
                                metronome_on,
                            );
                            let lf = (l + ov[0]).clamp(-1.0, 1.0) as f32;
                            let rf = (r + ov[1]).clamp(-1.0, 1.0) as f32;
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
                    self.state
                        .current_audio_frame
                        .store(self.local_frame, Ordering::Release);
                } else {
                    self.env = 0.0;
                }
            }
        }

        // 2. If transport is stopped/unavailable, still render preview voices & clips cleanly.
        if !rendered_transport {
            if overlay_active {
                for f in 0..out_frames {
                    let ov = Self::next_overlay_frame(
                        &mut self.preview,
                        &mut self.clips,
                        &mut self.metronome,
                        gain,
                        false,
                        false,
                    );
                    let lf = ov[0].clamp(-1.0, 1.0) as f32;
                    let rf = ov[1].clamp(-1.0, 1.0) as f32;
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

    #[test]
    fn preview_clip_player_plays_stereo_clips_and_releases_on_note_off() {
        let mut player = PreviewClipPlayer::new(48_000);
        assert!(!player.is_active());
        let samples = Arc::new(vec![[0.5, -0.4]; 24_000]);
        player.trigger(
            PreviewClip {
                sample_rate: 48_000,
                samples,
            },
            64,
            true,
        );
        assert!(player.is_active());
        let f0 = player.next_frame();
        assert!((f0[0] - 0.5).abs() < 1e-6 && (f0[1] + 0.4).abs() < 1e-6);

        player.note_off(64);
        for _ in 0..24_000 {
            let frame = player.next_frame();
            assert!(frame[0].is_finite() && frame[1].is_finite());
        }
        assert!(
            !player.is_active(),
            "sustained clip should decay to silence after note_off"
        );
    }

    #[test]
    fn metronome_synth_triggers_accent_and_sub_beats_and_decays() {
        let mut metro = MetronomeSynth::new(48_000);
        assert!(!metro.is_active());
        metro.trigger(true);
        assert!(metro.is_active());
        let mut peak_accent = 0.0_f64;
        for _ in 0..9_600 {
            peak_accent = peak_accent.max(metro.next_sample().abs());
        }
        assert!(peak_accent > 0.15, "expected audible accent click");
        assert!(!metro.is_active(), "click should finish within 200ms");

        metro.trigger(false);
        let mut peak_beat = 0.0_f64;
        for _ in 0..9_600 {
            peak_beat = peak_beat.max(metro.next_sample().abs());
        }
        assert!(peak_beat > 0.08 && peak_beat < peak_accent);
    }

    #[test]
    fn recorded_audio_converts_mono_and_stereo_channels() {
        let mono = RecordedAudio {
            device_name: "Test Mic".into(),
            sample_rate: 48_000,
            channels: 1,
            samples: vec![0.25, -0.5, 0.75],
        };
        assert_eq!(mono.frame_count(), 3);
        assert_eq!(
            mono.to_interleaved_f32_channels(2),
            vec![0.25, 0.25, -0.5, -0.5, 0.75, 0.75]
        );
        let stereo = RecordedAudio {
            device_name: "Test Stereo".into(),
            sample_rate: 48_000,
            channels: 2,
            samples: vec![0.2, 0.6, -0.4, 0.4],
        };
        let down = stereo.to_interleaved_f32_channels(1);
        assert_eq!(down.len(), 2);
        assert!((down[0] - 0.4).abs() < 1e-6);
        assert!(down[1].abs() < 1e-6);
    }
}
