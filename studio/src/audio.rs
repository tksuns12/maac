//! Real-time audio device output (`cpal`) pulling from `maac::dsp::Playback`,
//! plus an allocation-free 16-voice polyphonic preview synth, 8-voice stereo
//! track-timbre clip player, and bar-synchronized metronome click.
//!
//! The audio callback never allocates, never blocks on the UI thread (`try_lock`),
//! and publishes stereo peak levels and the exact audio clock frame atomically.

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, Stream, StreamConfig};
use maac::dsp::Playback;

const SCRATCH_FRAMES: usize = 4_096;
const PREVIEW_QUEUE_CAP: usize = 64;
const MAX_PREVIEW_VOICES: usize = 16;
const MAX_CLIP_VOICES: usize = 8;
const RETIRE_QUEUE_CAP: usize = 64;
const LOCAL_RETIRE_CAP: usize = 32;

/// Heap-owned `Arc` payloads retired by the real-time audio callback so their
/// final reference count decrement and deallocation happen off the RT thread.
#[allow(dead_code)]
enum RetiredArc {
    ClipSamples(Arc<Vec<[f64; 2]>>),
    MetronomeBeats(Arc<Vec<MetronomeBeat>>),
}

struct RetireQueue {
    buf: [Option<RetiredArc>; RETIRE_QUEUE_CAP],
    len: usize,
}

impl RetireQueue {
    fn new() -> Self {
        Self {
            buf: std::array::from_fn(|_| None),
            len: 0,
        }
    }

    fn push(&mut self, item: RetiredArc) -> Result<(), RetiredArc> {
        if self.len >= RETIRE_QUEUE_CAP {
            return Err(item);
        }
        self.buf[self.len] = Some(item);
        self.len += 1;
        Ok(())
    }

    fn take_all(&mut self, out: &mut [Option<RetiredArc>; RETIRE_QUEUE_CAP]) -> usize {
        let count = self.len;
        for i in 0..count {
            out[i] = self.buf[i].take();
        }
        self.len = 0;
        count
    }
}

/// Callback-local bounded staging buffer so retiring an `Arc` never needs a
/// lock inline and survives occasional `try_lock` contention without dropping
/// on the real-time audio thread.
struct PendingRetire {
    buf: [Option<RetiredArc>; LOCAL_RETIRE_CAP],
    len: usize,
}

impl PendingRetire {
    fn new() -> Self {
        Self {
            buf: std::array::from_fn(|_| None),
            len: 0,
        }
    }

    fn push_clip(&mut self, samples: Arc<Vec<[f64; 2]>>) {
        self.push(RetiredArc::ClipSamples(samples));
    }

    fn push_beats(&mut self, beats: Arc<Vec<MetronomeBeat>>) {
        self.push(RetiredArc::MetronomeBeats(beats));
    }

    fn push(&mut self, item: RetiredArc) {
        if self.len < LOCAL_RETIRE_CAP {
            self.buf[self.len] = Some(item);
            self.len += 1;
        }
        // Only if the local staging queue is completely saturated does `item`
        // fall out of scope here.
    }

    fn flush_into(&mut self, state: &AudioState) {
        if self.len == 0 {
            return;
        }
        let Ok(mut q) = state.retire_queue.try_lock() else {
            return;
        };
        let mut moved = 0usize;
        let mut pushed_any = false;
        while moved < self.len {
            let Some(item) = self.buf[moved].take() else {
                moved += 1;
                continue;
            };
            match q.push(item) {
                Ok(()) => {
                    moved += 1;
                    pushed_any = true;
                }
                Err(returned) => {
                    self.buf[moved] = Some(returned);
                    break;
                }
            }
        }
        if pushed_any {
            state.has_retired.store(true, Ordering::Release);
        }
        if moved > 0 {
            let remaining = self.len - moved;
            for i in 0..remaining {
                self.buf[i] = self.buf[moved + i].take();
            }
            self.len = remaining;
        }
    }
}

/// Lock-free, allocation-free SPSC ring buffer for real-time audio capture.
///
/// Uses `AtomicU32` bit-patterns guarded by Release/Acquire `write`/`read`
/// cursors so the `cpal` input callback never locks or allocates and no
/// `unsafe` code is required.
struct SpscF32Ring {
    slots: Box<[AtomicU32]>,
    mask: usize,
    write: AtomicUsize,
    read: AtomicUsize,
    dropped: AtomicU64,
}

impl SpscF32Ring {
    fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(2).next_power_of_two();
        let slots: Vec<AtomicU32> = (0..cap).map(|_| AtomicU32::new(0)).collect();
        Self {
            slots: slots.into_boxed_slice(),
            mask: cap - 1,
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Convert and push interleaved input samples directly into the ring while
    /// tracking the block peak. Keeps channel alignment intact on rare overrun
    /// by clamping writes to whole frames (`channels` multiples).
    fn push_mapped_and_peak<T: Copy>(
        &self,
        data: &[T],
        channels: usize,
        mut to_f32: impl FnMut(T) -> f32,
    ) -> (usize, f32) {
        let ch = channels.max(1);
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let used = w.wrapping_sub(r);
        let free = self.slots.len().saturating_sub(used);
        let max_samples = (free / ch) * ch;
        let whole_input = (data.len() / ch) * ch;
        let to_write = whole_input.min(max_samples);

        let mut peak = 0.0_f32;
        for (i, &raw) in data.iter().enumerate() {
            let v = to_f32(raw);
            let a = v.abs();
            if a.is_finite() && a > peak {
                peak = a;
            }
            if i < to_write {
                self.slots[w.wrapping_add(i) & self.mask].store(v.to_bits(), Ordering::Relaxed);
            }
        }
        if to_write > 0 {
            self.write
                .store(w.wrapping_add(to_write), Ordering::Release);
        }
        if whole_input > to_write {
            self.dropped
                .fetch_add((whole_input - to_write) as u64, Ordering::Relaxed);
        }
        (to_write, peak.min(1.0))
    }

    fn drain_into(&self, dst: &mut Vec<f32>) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r).min(self.slots.len());
        if avail == 0 {
            return 0;
        }
        dst.reserve(avail);
        for i in 0..avail {
            let bits = self.slots[r.wrapping_add(i) & self.mask].load(Ordering::Relaxed);
            dst.push(f32::from_bits(bits));
        }
        self.read.store(r.wrapping_add(avail), Ordering::Release);
        avail
    }

    #[cfg(test)]
    fn dropped_samples(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

trait AudioSource {
    fn channels(&self) -> usize;
    fn read(&self, out: &mut [f64]) -> usize;
}

impl AudioSource for Playback {
    #[inline]
    fn channels(&self) -> usize {
        Playback::channels(self)
    }

    #[inline]
    fn read(&self, out: &mut [f64]) -> usize {
        Playback::read(self, out)
    }
}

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

    fn trigger(&mut self, clip: PreviewClip, tag: u8, sustained: bool, retire: &mut PendingRetire) {
        if clip.samples.is_empty() {
            retire.push_clip(clip.samples);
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

        if let Some(old_samples) = self.voices[slot].samples.take() {
            retire.push_clip(old_samples);
        }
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

    fn next_frame(&mut self, retire: &mut PendingRetire) -> [f64; 2] {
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
                if let Some(old_samples) = v.samples.take() {
                    retire.push_clip(old_samples);
                }
                continue;
            }
            if v.releasing {
                v.env *= self.release_mul;
                if v.env < 1e-4 {
                    v.active = false;
                    if let Some(old_samples) = v.samples.take() {
                        retire.push_clip(old_samples);
                    }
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
    retire_queue: Mutex<RetireQueue>,
    has_retired: AtomicBool,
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

impl AudioState {
    fn new(preferred_rate: u32) -> Self {
        Self {
            playback: Mutex::new(None),
            preview_queue: Mutex::new(PreviewQueue::new()),
            has_preview_cmds: AtomicBool::new(false),
            retire_queue: Mutex::new(RetireQueue::new()),
            has_retired: AtomicBool::new(false),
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
        }
    }

    /// Drop any `Arc`s retired by the real-time audio callback on a non-RT thread
    /// and strictly outside the retire queue mutex.
    fn drain_retired(&self) {
        if !self.has_retired.load(Ordering::Acquire) {
            return;
        }
        let mut local: [Option<RetiredArc>; RETIRE_QUEUE_CAP] = std::array::from_fn(|_| None);
        if let Ok(mut q) = self.retire_queue.lock() {
            q.take_all(&mut local);
            self.has_retired.store(false, Ordering::Release);
        }
        drop(local);
    }

    fn sync_transport(&self, frame: u64, loop_range: Option<(u64, u64)>) {
        let (ls, le) = loop_range.unwrap_or((0, 0));
        self.loop_start.store(ls, Ordering::Release);
        self.loop_end.store(le, Ordering::Release);
        self.transport_sync_frame.store(frame, Ordering::Release);
        // Bump generation BEFORE publishing `current_audio_frame` so an
        // in-flight callback sees the generation change and does not clobber
        // the seek target with its stale `local_frame`.
        self.transport_sync_gen.fetch_add(1, Ordering::AcqRel);
        self.current_audio_frame.store(frame, Ordering::Release);
    }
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
        self.state.drain_retired();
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
        let state = Arc::new(AudioState::new(preferred_rate));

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
        let prev = self.state.metronome_beats.lock().ok().map(|mut guard| {
            let old = std::mem::replace(&mut *guard, Arc::new(beats));
            self.state
                .metronome_beats_gen
                .fetch_add(1, Ordering::Release);
            old
        });
        drop(prev);
        self.state.drain_retired();
    }

    pub fn sync_transport(&self, frame: u64, loop_range: Option<(u64, u64)>) {
        self.state.sync_transport(frame, loop_range);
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
        let prev = self
            .state
            .playback
            .lock()
            .ok()
            .and_then(|mut guard| std::mem::replace(&mut *guard, playback));
        drop(prev);
        self.state.drain_retired();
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
        self.state.drain_retired();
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
                    move |data: &mut [i16], _| runner.fill_i16(data, &mut tmp),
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
///
/// The real-time `cpal` input callback converts samples inline into a lock-free
/// [`SpscF32Ring`] with zero locks or allocations; a dedicated non-RT background
/// thread drains the ring into the capture buffer.
pub struct AudioInputRecorder {
    _stream: Option<Stream>,
    stop_flag: Arc<AtomicBool>,
    drain_thread: Option<JoinHandle<Vec<f32>>>,
    device_name: String,
    sample_rate: u32,
    channels: u16,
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
        let ch_usize = usize::from(channels);

        // ~2s lock-free SPSC ring (power-of-two, at least 65,536 samples) keeps
        // the real-time callback allocation-free and wait-free even under jitter.
        let ring_min = (sample_rate as usize)
            .saturating_mul(ch_usize)
            .saturating_mul(2)
            .max(65_536);
        let ring = Arc::new(SpscF32Ring::new(ring_min));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let peak_bits = Arc::new(AtomicU32::new(0.0_f32.to_bits()));
        let frames = Arc::new(AtomicU64::new(0));

        let err_fn = |err| {
            eprintln!("[maac-studio] audio input stream error: {err}");
        };

        let stream = match fmt {
            SampleFormat::F32 => {
                let ring_tx = Arc::clone(&ring);
                let pk = Arc::clone(&peak_bits);
                let fr = Arc::clone(&frames);
                device
                    .build_input_stream(
                        &config,
                        move |data: &[f32], _| {
                            let (written, peak) =
                                ring_tx.push_mapped_and_peak(data, ch_usize, |s| s);
                            pk.store(peak.to_bits(), Ordering::Relaxed);
                            fr.fetch_add((written / ch_usize) as u64, Ordering::Relaxed);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("failed to build f32 input stream: {e}"))?
            }
            SampleFormat::I16 => {
                let ring_tx = Arc::clone(&ring);
                let pk = Arc::clone(&peak_bits);
                let fr = Arc::clone(&frames);
                device
                    .build_input_stream(
                        &config,
                        move |data: &[i16], _| {
                            let (written, peak) =
                                ring_tx.push_mapped_and_peak(data, ch_usize, |s| {
                                    s as f32 / i16::MAX as f32
                                });
                            pk.store(peak.to_bits(), Ordering::Relaxed);
                            fr.fetch_add((written / ch_usize) as u64, Ordering::Relaxed);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("failed to build i16 input stream: {e}"))?
            }
            SampleFormat::U16 => {
                let ring_tx = Arc::clone(&ring);
                let pk = Arc::clone(&peak_bits);
                let fr = Arc::clone(&frames);
                device
                    .build_input_stream(
                        &config,
                        move |data: &[u16], _| {
                            let (written, peak) =
                                ring_tx.push_mapped_and_peak(data, ch_usize, |s| {
                                    (s as f32 / u16::MAX as f32) * 2.0 - 1.0
                                });
                            pk.store(peak.to_bits(), Ordering::Relaxed);
                            fr.fetch_add((written / ch_usize) as u64, Ordering::Relaxed);
                        },
                        err_fn,
                        None,
                    )
                    .map_err(|e| format!("failed to build u16 input stream: {e}"))?
            }
            other => return Err(format!("unsupported audio input format: {other:?}")),
        };

        // Pre-allocate ~30s on the non-RT drain thread so capture growth stays off RT.
        let initial_cap = (sample_rate as usize)
            .saturating_mul(ch_usize)
            .saturating_mul(30);
        let ring_rx = Arc::clone(&ring);
        let stop_rx = Arc::clone(&stop_flag);
        let drain_thread = std::thread::Builder::new()
            .name("maac-audio-rec-drain".into())
            .spawn(move || {
                let mut captured = Vec::<f32>::with_capacity(initial_cap);
                while !stop_rx.load(Ordering::Acquire) {
                    if ring_rx.drain_into(&mut captured) == 0 {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
                ring_rx.drain_into(&mut captured);
                captured
            })
            .map_err(|e| format!("failed to spawn audio recorder drain thread: {e}"))?;

        if let Err(err) = stream.play() {
            drop(stream);
            stop_flag.store(true, Ordering::Release);
            let _ = drain_thread.join();
            return Err(format!("failed to start audio input stream: {err}"));
        }

        Ok(Self {
            _stream: Some(stream),
            stop_flag,
            drain_thread: Some(drain_thread),
            device_name: label,
            sample_rate,
            channels,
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

    pub fn stop(mut self) -> RecordedAudio {
        // Stop and drop the RT stream BEFORE signaling the drain thread so the
        // final drain captures every pushed sample without racing the callback.
        drop(self._stream.take());
        self.stop_flag.store(true, Ordering::Release);
        let captured = self
            .drain_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        RecordedAudio {
            device_name: std::mem::take(&mut self.device_name),
            sample_rate: self.sample_rate,
            channels: self.channels,
            samples: captured,
        }
    }
}

impl Drop for AudioInputRecorder {
    fn drop(&mut self) {
        drop(self._stream.take());
        self.stop_flag.store(true, Ordering::Release);
        if let Some(handle) = self.drain_thread.take() {
            let _ = handle.join();
        }
    }
}

struct CallbackCore {
    dev_rate: u32,
    dev_channels: usize,
    scratch: Vec<f64>,
    preview: PreviewSynth,
    clips: PreviewClipPlayer,
    metronome: MetronomeSynth,
    metronome_beats: Arc<Vec<MetronomeBeat>>,
    metronome_beats_gen: u64,
    metronome_cursor: usize,
    pending_retire: PendingRetire,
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

struct CallbackRunner {
    state: Arc<AudioState>,
    core: CallbackCore,
}

impl CallbackRunner {
    fn new(state: Arc<AudioState>, dev_rate: u32, dev_channels: usize) -> Self {
        let rate = dev_rate.max(1);
        let fade_frames = ((rate as f64) * 0.005).max(1.0);
        Self {
            state,
            core: CallbackCore {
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
                pending_retire: PendingRetire::new(),
                local_frame: 0,
                seen_sync_gen: 0,
                env: 0.0,
                env_step: 1.0 / fade_frames,
                frac_pos: 1.0,
                prev_l: 0.0,
                prev_r: 0.0,
                curr_l: 0.0,
                curr_r: 0.0,
            },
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
                        self.core.clips.trigger(
                            clip,
                            tag,
                            sustained,
                            &mut self.core.pending_retire,
                        );
                    }
                    PreviewCmd::MetronomeClick { accent } => {
                        self.core.metronome.trigger(accent);
                    }
                    PreviewCmd::NoteOff { midi } => {
                        self.core.preview.apply_cmd(PreviewCmd::NoteOff { midi });
                        self.core.clips.note_off(midi);
                    }
                    PreviewCmd::AllNotesOff => {
                        self.core.preview.apply_cmd(PreviewCmd::AllNotesOff);
                        self.core.clips.all_notes_off();
                    }
                    other => {
                        self.core.preview.apply_cmd(other);
                    }
                }
            }
            self.state.has_preview_cmds.store(false, Ordering::Release);
        }
    }

    fn sync_metronome_state(&mut self) {
        let beats_gen = self.state.metronome_beats_gen.load(Ordering::Acquire);
        if beats_gen != self.core.metronome_beats_gen {
            if let Ok(guard) = self.state.metronome_beats.try_lock() {
                let old = std::mem::replace(&mut self.core.metronome_beats, Arc::clone(&guard));
                self.core.pending_retire.push_beats(old);
                self.core.metronome_beats_gen = beats_gen;
                self.core.metronome_cursor = self
                    .core
                    .metronome_beats
                    .partition_point(|b| b.frame < self.core.local_frame);
            }
        }
        let sync_gen = self.state.transport_sync_gen.load(Ordering::Acquire);
        if sync_gen != self.core.seen_sync_gen {
            self.core.local_frame = self.state.transport_sync_frame.load(Ordering::Acquire);
            self.core.seen_sync_gen = sync_gen;
            self.core.metronome_cursor = self
                .core
                .metronome_beats
                .partition_point(|b| b.frame < self.core.local_frame);
        }
    }

    fn fill_i16(&mut self, data: &mut [i16], tmp: &mut [f32]) {
        let dev_ch = self.core.dev_channels.max(1);
        let chunk_samples = (tmp.len() / dev_ch) * dev_ch;
        if chunk_samples == 0 {
            data.fill(0);
            return;
        }
        let mut offset = 0usize;
        while offset < data.len() {
            let remaining = data.len() - offset;
            let whole = (remaining.min(chunk_samples) / dev_ch) * dev_ch;
            if whole == 0 {
                data[offset..].fill(0);
                break;
            }
            self.fill_f32(&mut tmp[..whole]);
            for (dst, &src) in data[offset..offset + whole].iter_mut().zip(&tmp[..whole]) {
                *dst = (src.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            }
            offset += whole;
        }
    }

    fn fill_f32(&mut self, out: &mut [f32]) {
        self.drain_preview_cmds();
        self.sync_metronome_state();

        let want_play = self.state.playing.load(Ordering::Acquire);
        let metronome_on = self.state.metronome_enabled.load(Ordering::Acquire);
        let overlay_active = self.core.preview.is_active()
            || self.core.clips.is_active()
            || self.core.metronome.is_active();
        if !want_play && self.core.env <= 0.0 && !overlay_active {
            out.fill(0.0);
            self.core.pending_retire.flush_into(&self.state);
            return;
        }

        let gain = f32::from_bits(self.state.gain_bits.load(Ordering::Relaxed)) as f64;
        let loop_start = self.state.loop_start.load(Ordering::Acquire);
        let loop_end = self.state.loop_end.load(Ordering::Acquire);
        let dev_ch = self.core.dev_channels;
        let out_frames = out.len() / dev_ch;

        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;

        // 1. Render main transport playback if running or fading out.
        let mut rendered_transport = false;
        if want_play || self.core.env > 0.0 {
            if let Ok(guard) = self.state.playback.try_lock() {
                if let Some(playback) = guard.as_ref() {
                    rendered_transport = true;
                    let plan_rate = self.state.plan_rate.load(Ordering::Acquire).max(1);
                    let (pl, pr) = self.core.render_source(
                        &self.state,
                        playback.as_ref(),
                        out,
                        plan_rate,
                        want_play,
                        metronome_on,
                        gain,
                        loop_start,
                        loop_end,
                    );
                    peak_l = pl;
                    peak_r = pr;
                } else {
                    self.core.env = 0.0;
                }
            }
        }

        // 2. If transport is stopped/unavailable, still render preview voices & clips cleanly.
        if !rendered_transport {
            if overlay_active {
                for f in 0..out_frames {
                    let ov = CallbackCore::next_overlay_frame(
                        &mut self.core.preview,
                        &mut self.core.clips,
                        &mut self.core.pending_retire,
                        &mut self.core.metronome,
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
                self.core.pending_retire.flush_into(&self.state);
                return;
            }
        }

        self.core.pending_retire.flush_into(&self.state);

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

impl CallbackCore {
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
        retire: &mut PendingRetire,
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
            let c = clips.next_frame(retire);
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

    #[allow(clippy::too_many_arguments)]
    fn render_source<S: AudioSource>(
        &mut self,
        state: &AudioState,
        source: &S,
        out: &mut [f32],
        plan_rate: u32,
        want_play: bool,
        metronome_on: bool,
        gain: f64,
        loop_start: u64,
        loop_end: u64,
    ) -> (f32, f32) {
        let dev_ch = self.dev_channels;
        let out_frames = out.len() / dev_ch;
        let plan_ch = source.channels().max(1);
        if plan_ch > self.scratch.len() {
            out.fill(0.0);
            return (0.0, 0.0);
        }

        let mut peak_l = 0.0_f32;
        let mut peak_r = 0.0_f32;

        if plan_rate == self.dev_rate {
            // Fast 1:1 path (e.g. 48 kHz -> 48 kHz).
            let mut offset = 0usize;
            while offset < out_frames {
                let max_chunk = (self.scratch.len() / plan_ch).min(out_frames - offset);
                let slice = &mut self.scratch[..max_chunk * plan_ch];
                let _got = source.read(slice);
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
                        &mut self.pending_retire,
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
            // Chunked linear resampling path when device rate differs from plan rate:
            // computes the exact number of source frames consumed by each output
            // chunk and reads them in a SINGLE `source.read(...)` call per chunk.
            let ratio = plan_rate as f64 / self.dev_rate as f64;
            let max_src = (self.scratch.len() / plan_ch).max(1);
            let mut offset = 0usize;
            while offset < out_frames {
                let remaining_out = out_frames - offset;
                let mut sim_pos = self.frac_pos;
                let mut needed = 0usize;
                let mut chunk_out = 0usize;
                while chunk_out < remaining_out {
                    let mut step_needed = 0usize;
                    let mut next_pos = sim_pos;
                    while next_pos >= 1.0 {
                        next_pos -= 1.0;
                        step_needed += 1;
                    }
                    if needed + step_needed > max_src {
                        break;
                    }
                    needed += step_needed;
                    sim_pos = next_pos + ratio;
                    chunk_out += 1;
                }

                if chunk_out == 0 {
                    // Pathological extreme ratio (> max_src source frames for a single
                    // output frame): drain in max_src-sized chunks, then emit 1 frame.
                    let mut total_steps = 0usize;
                    let mut next_pos = self.frac_pos;
                    while next_pos >= 1.0 {
                        next_pos -= 1.0;
                        total_steps += 1;
                    }
                    let mut left = total_steps;
                    while left > 0 {
                        let batch = left.min(max_src);
                        let _ = source.read(&mut self.scratch[..batch * plan_ch]);
                        for s in 0..batch {
                            self.prev_l = self.curr_l;
                            self.prev_r = self.curr_r;
                            let base = s * plan_ch;
                            self.curr_l = self.scratch[base];
                            self.curr_r = if plan_ch >= 2 {
                                self.scratch[base + 1]
                            } else {
                                self.scratch[base]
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
                        }
                        left -= batch;
                    }
                    self.frac_pos = next_pos;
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
                        &mut self.pending_retire,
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
                    let dst = offset * dev_ch;
                    if dev_ch == 1 {
                        out[dst] = 0.5 * (lf + rf);
                    } else {
                        out[dst] = lf;
                        out[dst + 1] = rf;
                        for extra in 2..dev_ch {
                            out[dst + extra] = 0.0;
                        }
                    }
                    offset += 1;
                    continue;
                }

                if needed > 0 {
                    let _ = source.read(&mut self.scratch[..needed * plan_ch]);
                }
                let mut src_idx = 0usize;
                for f in 0..chunk_out {
                    while self.frac_pos >= 1.0 {
                        self.frac_pos -= 1.0;
                        self.prev_l = self.curr_l;
                        self.prev_r = self.curr_r;
                        let base = src_idx * plan_ch;
                        self.curr_l = self.scratch[base];
                        self.curr_r = if plan_ch >= 2 {
                            self.scratch[base + 1]
                        } else {
                            self.scratch[base]
                        };
                        src_idx += 1;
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
                        &mut self.pending_retire,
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
                debug_assert_eq!(src_idx, needed);
                offset += chunk_out;
            }
        }

        if state.transport_sync_gen.load(Ordering::Acquire) == self.seen_sync_gen {
            state
                .current_audio_frame
                .store(self.local_frame, Ordering::Release);
        }
        (peak_l, peak_r)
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
        let mut retire = PendingRetire::new();
        assert!(!player.is_active());
        let samples = Arc::new(vec![[0.5, -0.4]; 24_000]);
        player.trigger(
            PreviewClip {
                sample_rate: 48_000,
                samples,
            },
            64,
            true,
            &mut retire,
        );
        assert!(player.is_active());
        let f0 = player.next_frame(&mut retire);
        assert!((f0[0] - 0.5).abs() < 1e-6 && (f0[1] + 0.4).abs() < 1e-6);

        player.note_off(64);
        for _ in 0..24_000 {
            let frame = player.next_frame(&mut retire);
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

    struct CountingSineSource {
        channels: usize,
        sample_rate: f64,
        freq_hz: f64,
        cursor: AtomicU64,
        reads: AtomicUsize,
    }

    impl CountingSineSource {
        fn new(channels: usize, sample_rate: u32, freq_hz: f64) -> Self {
            Self {
                channels,
                sample_rate: f64::from(sample_rate),
                freq_hz,
                cursor: AtomicU64::new(0),
                reads: AtomicUsize::new(0),
            }
        }

        fn read_calls(&self) -> usize {
            self.reads.load(Ordering::Relaxed)
        }
    }

    impl AudioSource for CountingSineSource {
        fn channels(&self) -> usize {
            self.channels
        }

        fn read(&self, out: &mut [f64]) -> usize {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let frames = out.len() / self.channels;
            let start = self.cursor.fetch_add(frames as u64, Ordering::Relaxed);
            for f in 0..frames {
                let t = (start + f as u64) as f64 / self.sample_rate;
                let s = (TAU * self.freq_hz * t).sin() * 0.5;
                let base = f * self.channels;
                out[base] = s;
                if self.channels >= 2 {
                    out[base + 1] = -s;
                }
            }
            frames
        }
    }

    fn verify_resampling_continuity(plan_rate: u32, dev_rate: u32) {
        let state = Arc::new(AudioState::new(plan_rate));
        state.playing.store(true, Ordering::Release);
        let mut runner = CallbackRunner::new(Arc::clone(&state), dev_rate, 2);
        // Bypass the initial 5 ms fade-in so we directly check steady-state waveform continuity.
        runner.core.env = 1.0;

        let freq = 440.0_f64;
        let src = CountingSineSource::new(2, plan_rate, freq);
        let block_frames = 512usize;
        let blocks = 12usize;
        let mut all_left = Vec::with_capacity(block_frames * blocks);
        let mut block = vec![0.0_f32; block_frames * 2];

        for _ in 0..blocks {
            runner
                .core
                .render_source(&state, &src, &mut block, plan_rate, true, false, 1.0, 0, 0);
            for f in 0..block_frames {
                let l = block[f * 2];
                let r = block[f * 2 + 1];
                assert!(l.is_finite() && r.is_finite());
                assert!((l + r).abs() < 1e-5, "expected opposite-polarity stereo");
                all_left.push(l);
            }
        }

        // Critical perf invariant: strictly ONE chunk read per output block (not 44k-48k/sec!).
        assert_eq!(
            src.read_calls(),
            blocks,
            "expected exactly 1 source.read() call per block for {plan_rate} -> {dev_rate}, got {}",
            src.read_calls()
        );

        // Verify waveform is audible and smooth across every sample including block boundaries.
        let max_expected_step = (TAU * freq / f64::from(dev_rate) * 0.5) as f32 * 1.35;
        let mut max_step = 0.0_f32;
        let mut peak = 0.0_f32;
        // Skip first 2 samples while initial prev_l=0 primes to curr_l.
        for w in all_left[2..].windows(2) {
            peak = peak.max(w[1].abs());
            max_step = max_step.max((w[1] - w[0]).abs());
        }
        assert!(
            peak > 0.45,
            "expected audible sine peak for {plan_rate} -> {dev_rate}, got {peak}"
        );
        assert!(
            max_step <= max_expected_step,
            "detected click/discontinuity for {plan_rate} -> {dev_rate}: max_step={max_step} > {max_expected_step}"
        );
    }

    #[test]
    fn chunked_resampler_44100_to_48000_single_read_per_block_and_smooth_continuity() {
        verify_resampling_continuity(44_100, 48_000);
    }

    #[test]
    fn chunked_resampler_48000_to_44100_single_read_per_block_and_smooth_continuity() {
        verify_resampling_continuity(48_000, 44_100);
    }

    #[test]
    fn chunked_resampler_large_block_chunks_cleanly_to_scratch_capacity() {
        let state = Arc::new(AudioState::new(48_000));
        state.playing.store(true, Ordering::Release);
        let mut runner = CallbackRunner::new(Arc::clone(&state), 44_100, 2);
        runner.core.env = 1.0;
        // Shrink scratch to force multi-chunking inside a single render_source call.
        runner.core.scratch.resize(256 * 2, 0.0);

        let src = CountingSineSource::new(2, 48_000, 330.0);
        let mut out = vec![0.0_f32; 1_024 * 2];
        runner
            .core
            .render_source(&state, &src, &mut out, 48_000, true, false, 1.0, 0, 0);

        // ~1115 source frames / 256 per scratch chunk = 5 reads (not 1,115!).
        assert!(
            src.read_calls() <= 6,
            "expected chunked reads, got {}",
            src.read_calls()
        );
        let tail_peak = out[out.len() - 64..]
            .iter()
            .fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        assert!(tail_peak > 0.1, "expected continuous non-zero tail");
    }

    #[test]
    fn i16_output_chunks_above_1024_frames_without_truncating_tail() {
        let state = Arc::new(AudioState::new(48_000));
        // Queue a sustained preview note so fill_f32 produces non-zero audio for > 2,500 frames.
        let handle = PreviewHandle {
            state: Arc::clone(&state),
        };
        handle.midi_note_on(69, 0.9);

        let mut runner = CallbackRunner::new(Arc::clone(&state), 48_000, 2);
        // Use a small tmp buffer (256 stereo frames) while filling 2,500 stereo frames (> 1024).
        let mut tmp = vec![0.0_f32; 256 * 2];
        let mut out = vec![0_i16; 2_500 * 2];
        runner.fill_i16(&mut out, &mut tmp);

        let first_half_peak = out[..2_048]
            .iter()
            .fold(0_i32, |acc, &s| acc.max(i32::from(s).abs()));
        let tail_peak = out[4_000..]
            .iter()
            .fold(0_i32, |acc, &s| acc.max(i32::from(s).abs()));
        assert!(first_half_peak > 500, "expected audible first half");
        assert!(
            tail_peak > 500,
            "expected non-zero i16 audio past frame 2000 (no truncation/zero-fill), got {tail_peak}"
        );
    }

    struct SeekingSource {
        state: Arc<AudioState>,
        seek_target: u64,
        fired: AtomicBool,
    }

    impl AudioSource for SeekingSource {
        fn channels(&self) -> usize {
            2
        }

        fn read(&self, out: &mut [f64]) -> usize {
            if !self.fired.swap(true, Ordering::AcqRel) {
                // Simulate UI thread seeking while the audio callback is mid-render.
                self.state.sync_transport(self.seek_target, None);
            }
            out.fill(0.1);
            out.len() / 2
        }
    }

    #[test]
    fn seek_generation_race_prevents_stale_callback_overwriting_audio_frame() {
        let state = Arc::new(AudioState::new(48_000));
        state.playing.store(true, Ordering::Release);
        state.sync_transport(1_000, None);

        let mut runner = CallbackRunner::new(Arc::clone(&state), 48_000, 2);
        runner.sync_metronome_state();
        assert_eq!(runner.core.local_frame, 1_000);

        let src = SeekingSource {
            state: Arc::clone(&state),
            seek_target: 50_000,
            fired: AtomicBool::new(false),
        };
        let mut block = vec![0.0_f32; 256 * 2];
        runner
            .core
            .render_source(&state, &src, &mut block, 48_000, true, false, 1.0, 0, 0);

        // Stale pre-seek local_frame (1_256) MUST NOT overwrite the mid-callback seek (50_000).
        assert_eq!(
            state.current_audio_frame.load(Ordering::Acquire),
            50_000,
            "stale callback clobbered concurrent seek target"
        );

        // Next callback observes the new generation and advances cleanly from 50_000.
        runner.sync_metronome_state();
        assert_eq!(runner.core.local_frame, 50_000);
        runner
            .core
            .render_source(&state, &src, &mut block, 48_000, true, false, 1.0, 0, 0);
        assert_eq!(state.current_audio_frame.load(Ordering::Acquire), 50_256);
    }

    #[test]
    fn retired_clip_and_metronome_arcs_drop_off_rt_thread() {
        let state = Arc::new(AudioState::new(48_000));
        let mut runner = CallbackRunner::new(Arc::clone(&state), 48_000, 2);

        // 1. Seed initial metronome beats, let callback clone them, then swap beats off-RT.
        let initial_beats = Arc::new(vec![MetronomeBeat {
            frame: 0,
            accent: true,
        }]);
        let beats_weak = Arc::downgrade(&initial_beats);
        {
            let mut g = state.metronome_beats.lock().unwrap();
            *g = initial_beats;
            state.metronome_beats_gen.fetch_add(1, Ordering::Release);
        }
        let mut out = vec![0.0_f32; 64 * 2];
        runner.fill_f32(&mut out);
        // Replace beats on the non-RT side so the callback holds the sole remaining Arc.
        {
            let mut g = state.metronome_beats.lock().unwrap();
            *g = Arc::new(Vec::new());
            state.metronome_beats_gen.fetch_add(1, Ordering::Release);
        }
        assert_eq!(beats_weak.strong_count(), 1);

        // 2. Push a short 8-frame clip so the callback holds the sole remaining Arc and exhausts it.
        let clip_samples = Arc::new(vec![[0.25, -0.25]; 8]);
        let clip_weak = Arc::downgrade(&clip_samples);
        let handle = PreviewHandle {
            state: Arc::clone(&state),
        };
        handle.play_clip(
            PreviewClip {
                sample_rate: 48_000,
                samples: clip_samples,
            },
            60,
            false,
        );

        // Run RT callback: swaps metronome_beats AND finishes the 8-frame clip.
        runner.fill_f32(&mut out);

        // Neither Arc was dropped on the RT thread — both sit safely in the retire queue.
        assert_eq!(
            beats_weak.strong_count(),
            1,
            "metronome beats Arc must not drop on RT callback thread"
        );
        assert_eq!(
            clip_weak.strong_count(),
            1,
            "clip samples Arc must not drop on RT callback thread"
        );

        // Draining off-RT drops both Arcs cleanly.
        state.drain_retired();
        assert_eq!(beats_weak.strong_count(), 0);
        assert_eq!(clip_weak.strong_count(), 0);
    }

    #[test]
    fn spsc_recorder_ring_streams_formats_and_preserves_frame_alignment() {
        // 1. Exact wraparound & concurrent producer/consumer transfer.
        let ring = Arc::new(SpscF32Ring::new(128));
        assert_eq!(ring.capacity(), 128);

        let ring_tx = Arc::clone(&ring);
        let total_frames = 4_000usize;
        let producer = std::thread::spawn(move || {
            let mut sent = 0usize;
            while sent < total_frames {
                let batch = (total_frames - sent).min(37);
                let mut chunk = Vec::with_capacity(batch * 2);
                for i in 0..batch {
                    let idx = (sent + i) as f32;
                    chunk.push(idx / 10_000.0);
                    chunk.push(-idx / 10_000.0);
                }
                let (written, _peak) = ring_tx.push_mapped_and_peak(&chunk, 2, |s| s);
                sent += written / 2;
                if written < chunk.len() {
                    std::thread::yield_now();
                }
            }
        });

        let mut drained = Vec::with_capacity(total_frames * 2);
        while drained.len() < total_frames * 2 {
            if ring.drain_into(&mut drained) == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert_eq!(drained.len(), total_frames * 2);
        for f in 0..total_frames {
            let expected = f as f32 / 10_000.0;
            assert!((drained[f * 2] - expected).abs() < 1e-6);
            assert!((drained[f * 2 + 1] + expected).abs() < 1e-6);
        }

        // 2. Inline I16 & U16 conversion + peak metering without allocation.
        let fmt_ring = SpscF32Ring::new(16);
        let i16_in = [0_i16, i16::MAX, -i16::MAX, i16::MAX / 2];
        let (w_i16, pk_i16) =
            fmt_ring.push_mapped_and_peak(&i16_in, 2, |s| s as f32 / i16::MAX as f32);
        assert_eq!(w_i16, 4);
        assert!((pk_i16 - 1.0).abs() < 1e-4);

        let u16_in = [u16::MIN, u16::MAX];
        let (w_u16, pk_u16) =
            fmt_ring.push_mapped_and_peak(&u16_in, 2, |s| (s as f32 / u16::MAX as f32) * 2.0 - 1.0);
        assert_eq!(w_u16, 2);
        assert!((pk_u16 - 1.0).abs() < 1e-4);

        let mut converted = Vec::new();
        fmt_ring.drain_into(&mut converted);
        assert_eq!(converted.len(), 6);
        assert!((converted[1] - 1.0).abs() < 1e-4);
        assert!((converted[2] + 1.0).abs() < 1e-4);
        assert!((converted[4] + 1.0).abs() < 1e-4);
        assert!((converted[5] - 1.0).abs() < 1e-4);

        // 3. Overrun preserves stereo frame alignment (never writes a half-frame).
        let tiny = SpscF32Ring::new(4); // 4 samples = 2 stereo frames
        let six_samples = [0.1_f32, -0.1, 0.2, -0.2, 0.3, -0.3];
        let (written, _) = tiny.push_mapped_and_peak(&six_samples, 2, |s| s);
        assert_eq!(written, 4);
        assert_eq!(written % 2, 0);
        assert_eq!(tiny.dropped_samples(), 2);
    }
}
