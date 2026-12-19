//! Real-time transport-synced audio preview engine wrapping `maac::dsp::Playback`.
//!
//! Guarantees zero heap allocations, zero blocking locks, and zero `Playback`
//! thread joins on the DAW audio thread. Handles arbitrary host sample rates
//! (44.1 / 48 / 88.2 / 96 / 192 kHz) via carry-over linear resampling from
//! MaaC's 48 kHz foundation engine, plus click-free 5 ms fades on start/stop/seek.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use maac::dsp::Playback;

/// Max 48 kHz source frames read per DAW audio block (handles up to 4096 host
/// samples at 44.1 kHz or 8192 at 96 kHz without allocating).
const MAX_SCRATCH_FRAMES: usize = 8_192;

/// Fixed capacity of the lock-free retired `Playback` queue.
const RETIRED_PLAYBACK_CAP: usize = 64;

#[repr(align(64))]
struct CachePadded<T>(T);

struct QueueSlot<T> {
    stamp: AtomicUsize,
    value: UnsafeCell<MaybeUninit<T>>,
}

/// Fixed-capacity, lock-free bounded MPMC ring queue (Vyukov algorithm).
///
/// Allocates its slot array once in [`Self::new`] and performs zero heap
/// allocations and zero blocking locks in [`Self::push`] and [`Self::pop`].
pub(crate) struct BoundedQueue<T> {
    slots: Box<[QueueSlot<T>]>,
    mask: usize,
    cap: usize,
    head: CachePadded<AtomicUsize>,
    tail: CachePadded<AtomicUsize>,
}

// SAFETY: `BoundedQueue<T>` transfers owned `T` values across threads with
// Acquire/Release synchronization on each slot's sequence stamp.
unsafe impl<T: Send> Send for BoundedQueue<T> {}
unsafe impl<T: Send> Sync for BoundedQueue<T> {}

impl<T> BoundedQueue<T> {
    /// Creates a bounded lock-free queue whose capacity is a power of two >= 2.
    pub(crate) fn new(capacity: usize) -> Self {
        assert!(
            capacity >= 2 && capacity.is_power_of_two() && capacity <= (isize::MAX as usize / 2),
            "BoundedQueue capacity must be a power of two >= 2"
        );
        let mut slots = Vec::with_capacity(capacity);
        for i in 0..capacity {
            slots.push(QueueSlot {
                stamp: AtomicUsize::new(i),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            });
        }
        Self {
            slots: slots.into_boxed_slice(),
            mask: capacity - 1,
            cap: capacity,
            head: CachePadded(AtomicUsize::new(0)),
            tail: CachePadded(AtomicUsize::new(0)),
        }
    }

    /// Lock-free enqueue. Returns `Err(value)` without dropping `value` if full.
    pub(crate) fn push(&self, value: T) -> Result<(), T> {
        let mut tail = self.tail.0.load(Ordering::Relaxed);
        loop {
            let slot = &self.slots[tail & self.mask];
            let stamp = slot.stamp.load(Ordering::Acquire);
            let diff = (stamp as isize).wrapping_sub(tail as isize);
            if diff == 0 {
                match self.tail.0.compare_exchange_weak(
                    tail,
                    tail.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: CAS exclusively claimed `tail` while
                        // `slot.stamp == tail`, synchronized with the prior
                        // consumer's Release store (or initial construction).
                        unsafe {
                            slot.value.get().write(MaybeUninit::new(value));
                        }
                        slot.stamp.store(tail.wrapping_add(1), Ordering::Release);
                        return Ok(());
                    }
                    Err(next_tail) => tail = next_tail,
                }
            } else if diff < 0 {
                return Err(value);
            } else {
                tail = self.tail.0.load(Ordering::Relaxed);
            }
        }
    }

    /// Lock-free dequeue. Returns `None` if empty.
    pub(crate) fn pop(&self) -> Option<T> {
        let mut head = self.head.0.load(Ordering::Relaxed);
        loop {
            let slot = &self.slots[head & self.mask];
            let stamp = slot.stamp.load(Ordering::Acquire);
            let diff = (stamp as isize).wrapping_sub(head.wrapping_add(1) as isize);
            if diff == 0 {
                match self.head.0.compare_exchange_weak(
                    head,
                    head.wrapping_add(1),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        // SAFETY: CAS exclusively claimed `head` while
                        // `slot.stamp == head + 1`, synchronized with the
                        // producer's Release store after writing `slot.value`.
                        let value = unsafe { slot.value.get().read().assume_init() };
                        slot.stamp
                            .store(head.wrapping_add(self.cap), Ordering::Release);
                        return Some(value);
                    }
                    Err(next_head) => head = next_head,
                }
            } else if diff < 0 {
                return None;
            } else {
                head = self.head.0.load(Ordering::Relaxed);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        let head = self.head.0.load(Ordering::Acquire);
        let tail = self.tail.0.load(Ordering::Acquire);
        let diff = tail.wrapping_sub(head) as isize;
        if diff <= 0 {
            0
        } else {
            (diff as usize).min(self.cap)
        }
    }
}

impl<T> Drop for BoundedQueue<T> {
    fn drop(&mut self) {
        while self.pop().is_some() {}
    }
}

struct SwapMailbox<H, R> {
    incoming: Mutex<Option<H>>,
    retired: BoundedQueue<R>,
}

impl<H, R> SwapMailbox<H, R> {
    fn new(retired_capacity: usize) -> Self {
        Self {
            incoming: Mutex::new(None),
            retired: BoundedQueue::new(retired_capacity),
        }
    }

    fn publish(&self, handle: H) {
        let old = {
            let mut slot = self
                .incoming
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.replace(handle)
        };
        drop(old);
        self.drain_retired();
    }

    fn drain_retired(&self) {
        while let Some(old) = self.retired.pop() {
            drop(old);
        }
    }

    fn try_take_incoming(&self) -> Option<H> {
        self.incoming.try_lock().ok().and_then(|mut s| s.take())
    }

    fn try_retire(&self, old: R) -> Result<(), R> {
        self.retired.push(old)
    }
}

struct AudioSwapSlot<H, R> {
    active: Option<H>,
    pending_retire: Option<R>,
}

impl<H, R> AudioSwapSlot<H, R> {
    fn new() -> Self {
        Self {
            active: None,
            pending_retire: None,
        }
    }

    /// Polls `mailbox` for a new handle without blocking or ever dropping an
    /// active or retired payload on the calling (audio) thread.
    fn poll_swap<F>(&mut self, mailbox: &SwapMailbox<H, R>, into_retired: F) -> bool
    where
        F: FnOnce(H) -> R,
    {
        if let Some(pending) = self.pending_retire.take() {
            if let Err(returned) = mailbox.try_retire(pending) {
                self.pending_retire = Some(returned);
                return false;
            }
        }
        if let Some(next) = mailbox.try_take_incoming() {
            if let Some(old) = self.active.replace(next) {
                if let Err(returned) = mailbox.try_retire(into_retired(old)) {
                    self.pending_retire = Some(returned);
                }
            }
            return true;
        }
        false
    }
}

pub struct PlaybackHandle {
    pub playback: Arc<Playback>,
    pub score_rate_hz: f64,
    pub total_frames: u64,
    pub effective_bpm: f64,
    pub generation: u64,
}

/// Lock-free mailbox handing a newly built `PlaybackHandle` to the audio thread
/// and returning any retired `Playback` back to the coordinator thread so
/// `JoinHandle::join()` NEVER happens on the audio thread.
pub struct PlaybackMailbox {
    inner: SwapMailbox<PlaybackHandle, Arc<Playback>>,
}

impl Default for PlaybackMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackMailbox {
    pub fn new() -> Self {
        Self {
            inner: SwapMailbox::new(RETIRED_PLAYBACK_CAP),
        }
    }

    /// Coordinator thread installs a new `PlaybackHandle` (replacing any
    /// unconsumed pending one, whose old `Playback` is dropped outside the lock
    /// on the coordinator thread) and drains any retired `Playback`s.
    pub fn publish(&self, handle: PlaybackHandle) {
        self.inner.publish(handle);
    }

    /// Coordinator thread drops any `Playback` retired by the audio thread
    /// outside any lock.
    pub fn drain_retired(&self) {
        self.inner.drain_retired();
    }

    /// Kept for API compatibility; retirement storage is pre-allocated in [`Self::new`].
    pub fn preallocate_retired(&self) {}
}

pub struct AudioPreviewEngine {
    mailbox: Arc<PlaybackMailbox>,
    slot: AudioSwapSlot<PlaybackHandle, Arc<Playback>>,
    host_rate_hz: f64,
    /// Interleaved stereo scratch (`MAX_SCRATCH_FRAMES * 2` f64 samples).
    scratch: Vec<f64>,
    /// Resampler carry-over state across blocks when host rate != 48 kHz.
    carry_l: f64,
    carry_r: f64,
    frac_pos: f64,
    /// Where `active.playback`'s read cursor currently sits (48 kHz frames).
    /// Tracked accurately so we NEVER flush a pre-buffered ring with a redundant `seek(0)`.
    playback_cursor_frame: f64,
    /// Expected next DAW `target_score_frame` (used to detect DAW seeks/loops).
    expected_host_frame: f64,
    was_playing: bool,
    /// Set if a non-blocking `try_seek` saw transient producer ring contention;
    /// retried on the next audio block without playing stale pre-seek samples.
    pending_seek: bool,
    fade_gain: f32,
    last_l: f32,
    last_r: f32,
}

impl AudioPreviewEngine {
    pub fn new(mailbox: Arc<PlaybackMailbox>) -> Self {
        mailbox.preallocate_retired();
        Self {
            mailbox,
            slot: AudioSwapSlot::new(),
            host_rate_hz: 48_000.0,
            scratch: vec![0.0; MAX_SCRATCH_FRAMES * 2],
            carry_l: 0.0,
            carry_r: 0.0,
            frac_pos: 0.0,
            playback_cursor_frame: 0.0,
            expected_host_frame: 0.0,
            was_playing: false,
            pending_seek: false,
            fade_gain: 0.0,
            last_l: 0.0,
            last_r: 0.0,
        }
    }

    pub fn set_host_sample_rate(&mut self, sr: f64) {
        self.host_rate_hz = sr.clamp(8_000.0, 384_000.0);
        self.reset();
    }

    pub fn reset(&mut self) {
        self.was_playing = false;
        self.pending_seek = false;
        self.fade_gain = 0.0;
        self.carry_l = 0.0;
        self.carry_r = 0.0;
        self.frac_pos = 0.0;
        self.last_l = 0.0;
        self.last_r = 0.0;
    }

    /// Update live metadata (`effective_bpm`, `total_frames`) when `BackgroundSession::update`
    /// swaps the plan in-place without recreating `Playback`.
    pub fn update_score_timing(&mut self, effective_bpm: f64, total_frames: u64) {
        if let Some(h) = &mut self.slot.active {
            if effective_bpm.is_finite() && effective_bpm > 1.0 {
                h.effective_bpm = effective_bpm;
            }
            if total_frames > 0 {
                h.total_frames = total_frames;
            }
        }
    }

    /// Poll for a newly swapped `PlaybackHandle` without blocking or dropping on the audio thread.
    pub fn poll_swap(&mut self) {
        if self.slot.poll_swap(&self.mailbox.inner, |h| h.playback) {
            // Fresh `session.play(0, cfg)` starts pre-buffering from frame 0.
            self.playback_cursor_frame = 0.0;
            self.expected_host_frame = 0.0;
            self.was_playing = false;
            self.pending_seek = false;
            self.fade_gain = 0.0;
            self.carry_l = 0.0;
            self.carry_r = 0.0;
            self.frac_pos = 0.0;
        }
    }

    /// Render stereo preview audio into `out_l` / `out_r` (both of length `num_samples`).
    ///
    /// Returns stereo peak `(peak_l, peak_r)` for the UI meter.
    #[allow(clippy::too_many_arguments)]
    pub fn process_stereo(
        &mut self,
        playing: bool,
        audio_enabled: bool,
        gain: f32,
        block_start_beat: f64,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> (f32, f32) {
        let num_samples = out_l.len().min(out_r.len());
        if num_samples == 0 {
            return (0.0, 0.0);
        }

        self.poll_swap();

        let fade_step = (1.0 / (self.host_rate_hz * 0.005).max(1.0)) as f32;

        if !playing || !audio_enabled || self.slot.active.is_none() {
            // Smooth 5 ms fade-out from last sample to zero to avoid transport stop clicks.
            let mut peak_l = 0.0f32;
            let mut peak_r = 0.0f32;
            for i in 0..num_samples {
                if self.fade_gain > 0.0 {
                    self.fade_gain = (self.fade_gain - fade_step).max(0.0);
                    let sl = self.last_l * self.fade_gain;
                    let sr = self.last_r * self.fade_gain;
                    out_l[i] = sl;
                    out_r[i] = sr;
                    peak_l = peak_l.max(sl.abs());
                    peak_r = peak_r.max(sr.abs());
                } else {
                    out_l[i] = 0.0;
                    out_r[i] = 0.0;
                }
            }
            if !playing {
                self.was_playing = false;
                self.pending_seek = false;
            }
            return (peak_l, peak_r);
        }

        self.render_active_stereo(block_start_beat, None, || gain, out_l, out_r)
    }

    /// Render stereo preview audio with per-sample gain smoothing (eliminating
    /// block-stepped zipper noise) and optional piecewise [`ScoreTempoCurve`]
    /// mapping (accurately following authored tempo ramps).
    ///
    /// Returns stereo peak `(peak_l, peak_r)` for the UI meter.
    #[allow(clippy::too_many_arguments)]
    pub fn process_stereo_smoothed<G>(
        &mut self,
        playing: bool,
        audio_enabled: bool,
        mut next_gain: G,
        block_start_beat: f64,
        tempo_curve: Option<&maac_workbench::score::ScoreTempoCurve>,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> (f32, f32)
    where
        G: FnMut() -> f32,
    {
        let num_samples = out_l.len().min(out_r.len());
        if num_samples == 0 {
            return (0.0, 0.0);
        }

        self.poll_swap();

        let fade_step = (1.0 / (self.host_rate_hz * 0.005).max(1.0)) as f32;

        if !playing || !audio_enabled || self.slot.active.is_none() {
            // Smooth 5 ms fade-out from last sample to zero while keeping the gain smoother advancing.
            let mut peak_l = 0.0f32;
            let mut peak_r = 0.0f32;
            for i in 0..num_samples {
                let _ = next_gain();
                if self.fade_gain > 0.0 {
                    self.fade_gain = (self.fade_gain - fade_step).max(0.0);
                    let sl = self.last_l * self.fade_gain;
                    let sr = self.last_r * self.fade_gain;
                    out_l[i] = sl;
                    out_r[i] = sr;
                    peak_l = peak_l.max(sl.abs());
                    peak_r = peak_r.max(sr.abs());
                } else {
                    out_l[i] = 0.0;
                    out_r[i] = 0.0;
                }
            }
            if !playing {
                self.was_playing = false;
                self.pending_seek = false;
            }
            return (peak_l, peak_r);
        }

        self.render_active_stereo(block_start_beat, tempo_curve, next_gain, out_l, out_r)
    }

    fn render_active_stereo<G>(
        &mut self,
        block_start_beat: f64,
        tempo_curve: Option<&maac_workbench::score::ScoreTempoCurve>,
        mut next_gain: G,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> (f32, f32)
    where
        G: FnMut() -> f32,
    {
        let num_samples = out_l.len().min(out_r.len());
        let fade_step = (1.0 / (self.host_rate_hz * 0.005).max(1.0)) as f32;

        let handle = self.slot.active.as_ref().unwrap();
        let score_rate = handle.score_rate_hz.max(8_000.0);
        let bpm = handle.effective_bpm.clamp(20.0, 360.0);
        let step = score_rate / self.host_rate_hz;
        let is_one_to_one = (step - 1.0).abs() < 1e-6;
        let target_score_frame = if let Some(curve) = tempo_curve {
            curve
                .frame_at_beat_for_rate(block_start_beat, score_rate)
                .max(0.0)
        } else {
            (block_start_beat.max(0.0) * 60.0 / bpm) * score_rate
        };

        // Past end of compiled score: cleanly fade to silence.
        if target_score_frame >= handle.total_frames as f64 {
            for i in 0..num_samples {
                let _ = next_gain();
                self.fade_gain = (self.fade_gain - fade_step).max(0.0);
                out_l[i] = self.last_l * self.fade_gain;
                out_r[i] = self.last_r * self.fade_gain;
            }
            self.was_playing = true;
            self.pending_seek = false;
            self.expected_host_frame = target_score_frame + (num_samples as f64) * step;
            return (0.0, 0.0);
        }

        // Logical score frame represented by our current playback/resampler state.
        // In the primed resampling path, 2 lookahead frames (`carry` and `scratch[0..2]`)
        // have already been read ahead from `Playback`.
        let resampler_primed = !is_one_to_one && self.was_playing && self.frac_pos >= 0.0;
        let logical_cursor_frame = if resampler_primed {
            (self.playback_cursor_frame - 2.0 + self.frac_pos).max(0.0)
        } else {
            self.playback_cursor_frame
        };

        // Detect host DAW jumps (seek, loop wrap, start away from cursor) AND
        // underrun cursor desync (`playback_cursor_frame` drifting behind `target_score_frame`).
        const SYNC_TOLERANCE_FRAMES: f64 = 160.0;
        const HARD_RESYNC_FRAMES: f64 = 16_384.0;

        let host_jumped = self.was_playing
            && (target_score_frame - self.expected_host_frame).abs() > SYNC_TOLERANCE_FRAMES;
        let start_away_from_cursor = !self.was_playing
            && (target_score_frame - logical_cursor_frame).abs() > SYNC_TOLERANCE_FRAMES;

        let mut need_seek = host_jumped || start_away_from_cursor || self.pending_seek;
        if !need_seek && self.was_playing {
            let drift = target_score_frame - logical_cursor_frame;
            if drift < -SYNC_TOLERANCE_FRAMES {
                // Playback cursor is ahead of target: must seek backward.
                need_seek = true;
            } else if drift > SYNC_TOLERANCE_FRAMES {
                // Playback cursor lags target (e.g., after a producer underrun).
                // First try discarding stale buffered frames (instant catch-up without
                // restarting preroll); hard-seek only if still far behind (> ~340 ms).
                let to_skip = (target_score_frame - self.playback_cursor_frame)
                    .floor()
                    .max(0.0) as usize;
                let mut skipped = 0usize;
                while skipped < to_skip {
                    let chunk = (to_skip - skipped).min(MAX_SCRATCH_FRAMES);
                    let got = handle
                        .playback
                        .try_read(&mut self.scratch[..chunk * 2])
                        .unwrap_or(0);
                    self.playback_cursor_frame += got as f64;
                    skipped += got;
                    if got < chunk {
                        break;
                    }
                }
                let remaining_lag = target_score_frame - self.playback_cursor_frame;
                if skipped > 0 {
                    // Only hard-seek when the producer is actively emitting stale frames
                    // far behind the host; never seek while the ring is empty (`skipped == 0`)
                    // because that would cancel in-progress JIT compilation / preroll!
                    if remaining_lag > HARD_RESYNC_FRAMES {
                        need_seek = true;
                    } else {
                        self.carry_l = 0.0;
                        self.carry_r = 0.0;
                        self.frac_pos = -1.0;
                        self.fade_gain = 0.0;
                    }
                }
            }
        }

        if need_seek {
            let seek_frame = (target_score_frame.round() as u64).min(handle.total_frames);
            if handle.playback.try_seek(seek_frame) {
                self.pending_seek = false;
                self.playback_cursor_frame = seek_frame as f64;
                self.carry_l = 0.0;
                self.carry_r = 0.0;
                self.frac_pos = -1.0;
                self.fade_gain = 0.0;
            } else {
                self.pending_seek = true;
                let mut peak_l = 0.0f32;
                let mut peak_r = 0.0f32;
                for i in 0..num_samples {
                    let _ = next_gain();
                    if self.fade_gain > 0.0 {
                        self.fade_gain = (self.fade_gain - fade_step).max(0.0);
                        let sl = self.last_l * self.fade_gain;
                        let sr = self.last_r * self.fade_gain;
                        out_l[i] = sl;
                        out_r[i] = sr;
                        peak_l = peak_l.max(sl.abs());
                        peak_r = peak_r.max(sr.abs());
                    } else {
                        out_l[i] = 0.0;
                        out_r[i] = 0.0;
                    }
                }
                self.was_playing = true;
                self.expected_host_frame = target_score_frame + (num_samples as f64) * step;
                return (peak_l, peak_r);
            }
        }

        let (peak_l, peak_r) = if is_one_to_one {
            // Fast path: host sample rate == 48 kHz (exact 1:1 copy).
            let mut peak_l = 0.0f32;
            let mut peak_r = 0.0f32;
            let mut done = 0usize;
            while done < num_samples {
                let chunk = (num_samples - done).min(MAX_SCRATCH_FRAMES);
                let read = handle
                    .playback
                    .try_read(&mut self.scratch[..chunk * 2])
                    .unwrap_or(0);
                self.playback_cursor_frame += read as f64;
                for i in 0..chunk {
                    let g = next_gain();
                    self.fade_gain = (self.fade_gain + fade_step).min(1.0);
                    let (raw_l, raw_r) = if i < read {
                        (self.scratch[i * 2] as f32, self.scratch[i * 2 + 1] as f32)
                    } else {
                        (0.0, 0.0)
                    };
                    let sl = raw_l * g * self.fade_gain;
                    let sr = raw_r * g * self.fade_gain;
                    out_l[done + i] = sl;
                    out_r[done + i] = sr;
                    peak_l = peak_l.max(sl.abs());
                    peak_r = peak_r.max(sr.abs());
                    self.last_l = raw_l * g;
                    self.last_r = raw_r * g;
                }
                done += chunk;
            }
            (peak_l, peak_r)
        } else {
            // Lookahead linear resampling path (44.1 / 88.2 / 96 / 192 kHz, 1-sample sub-blocks,
            // and >MAX_SCRATCH_FRAMES blocks) with zero staircase clicks and zero phase drift.
            render_resampled_block(
                self.was_playing,
                &mut self.carry_l,
                &mut self.carry_r,
                &mut self.frac_pos,
                &mut self.playback_cursor_frame,
                &mut self.scratch,
                step,
                &mut self.fade_gain,
                fade_step,
                &mut self.last_l,
                &mut self.last_r,
                |buf| handle.playback.try_read(buf).unwrap_or(0),
                next_gain,
                &mut out_l[..num_samples],
                &mut out_r[..num_samples],
            )
        };

        self.was_playing = true;
        self.expected_host_frame = target_score_frame + (num_samples as f64) * step;
        (peak_l, peak_r)
    }
}

/// Carry-over 2-frame lookahead linear resampler.
///
/// Invariant while primed (`was_playing && *frac_pos >= 0.0`):
/// - `(*carry_l, *carry_r)` holds source frame `S[k]` (virtual index 0).
/// - `(scratch[0], scratch[1])` holds lookahead frame `S[k + 1]` (virtual index 1).
/// - Newly read `advance` frames are placed in `scratch[2..(1 + advance) * 2]`.
///
/// For any chunk of `chunk_out` output samples, `end_pos = base_pos + chunk_out * step`
/// and `advance = floor(end_pos)`. Every output sample `i < chunk_out` satisfies
/// `idx = floor(pos) <= advance`, so BOTH `idx` and `idx + 1 <= advance + 1` are always
/// valid without clamping — including `advance == 0` on 1-sample automation sub-blocks at
/// 88.2 / 96 / 192 kHz and multi-chunk blocks exceeding `MAX_SCRATCH_FRAMES`.
#[allow(clippy::too_many_arguments)]
fn render_resampled_block<R, G>(
    was_playing: bool,
    carry_l: &mut f64,
    carry_r: &mut f64,
    frac_pos: &mut f64,
    playback_cursor_frame: &mut f64,
    scratch: &mut [f64],
    step: f64,
    fade_gain: &mut f32,
    fade_step: f32,
    last_l: &mut f32,
    last_r: &mut f32,
    mut read_src: R,
    mut next_gain: G,
    out_l: &mut [f32],
    out_r: &mut [f32],
) -> (f32, f32)
where
    R: FnMut(&mut [f64]) -> usize,
    G: FnMut() -> f32,
{
    let num_samples = out_l.len().min(out_r.len());
    if num_samples == 0 {
        return (0.0, 0.0);
    }

    if !(was_playing && *frac_pos >= 0.0) {
        let mut init_buf = [0.0f64; 4];
        let read_init = read_src(&mut init_buf);
        *playback_cursor_frame += read_init as f64;
        if read_init < 2 {
            *carry_l = 0.0;
            *carry_r = 0.0;
            scratch[0] = 0.0;
            scratch[1] = 0.0;
            *frac_pos = -1.0;
            let mut peak_l = 0.0f32;
            let mut peak_r = 0.0f32;
            for i in 0..num_samples {
                let _ = next_gain();
                *fade_gain = (*fade_gain - fade_step).max(0.0);
                let sl = *last_l * *fade_gain;
                let sr = *last_r * *fade_gain;
                out_l[i] = sl;
                out_r[i] = sr;
                peak_l = peak_l.max(sl.abs());
                peak_r = peak_r.max(sr.abs());
            }
            return (peak_l, peak_r);
        }
        *carry_l = init_buf[0];
        *carry_r = init_buf[1];
        scratch[0] = init_buf[2];
        scratch[1] = init_buf[3];
        *frac_pos = 0.0;
    }

    // Reserve `scratch[0..2]` for lookahead `S[k + 1]`.
    let max_read = (scratch.len() / 2).saturating_sub(1).max(1);
    let max_out_per_chunk = (((max_read.saturating_sub(1)).max(1) as f64) / step)
        .floor()
        .max(1.0) as usize;

    let mut peak_l = 0.0f32;
    let mut peak_r = 0.0f32;
    let mut done = 0usize;

    while done < num_samples {
        let chunk_out = (num_samples - done).min(max_out_per_chunk);
        let base_pos = *frac_pos;
        let end_pos = base_pos + (chunk_out as f64) * step;
        let advance = (end_pos.floor() as usize).min(max_read);

        let mut underran = false;
        if advance > 0 {
            let read = read_src(&mut scratch[2..(1 + advance) * 2]);
            *playback_cursor_frame += read as f64;
            if read < advance {
                underran = true;
                scratch[(1 + read) * 2..(1 + advance) * 2].fill(0.0);
            }
        }

        for i in 0..chunk_out {
            let pos = base_pos + (i as f64) * step;
            let idx = (pos.floor() as usize).min(advance);
            let frac = (pos - (idx as f64)).clamp(0.0, 1.0);
            let (l0, r0) = if idx == 0 {
                (*carry_l, *carry_r)
            } else {
                let s = idx - 1;
                (scratch[s * 2], scratch[s * 2 + 1])
            };
            let (l1, r1) = (scratch[idx * 2], scratch[idx * 2 + 1]);
            let raw_l = (l0 + (l1 - l0) * frac) as f32;
            let raw_r = (r0 + (r1 - r0) * frac) as f32;

            let g = next_gain();
            *fade_gain = (*fade_gain + fade_step).min(1.0);
            let sl = raw_l * g * *fade_gain;
            let sr = raw_r * g * *fade_gain;
            out_l[done + i] = sl;
            out_r[done + i] = sr;
            peak_l = peak_l.max(sl.abs());
            peak_r = peak_r.max(sr.abs());
            *last_l = raw_l * g;
            *last_r = raw_r * g;
        }

        if underran {
            *carry_l = 0.0;
            *carry_r = 0.0;
            scratch[0] = 0.0;
            scratch[1] = 0.0;
            *frac_pos = -1.0;
            done += chunk_out;
            if done < num_samples {
                for i in done..num_samples {
                    let _ = next_gain();
                    *fade_gain = (*fade_gain - fade_step).max(0.0);
                    let sl = *last_l * *fade_gain;
                    let sr = *last_r * *fade_gain;
                    out_l[i] = sl;
                    out_r[i] = sr;
                    peak_l = peak_l.max(sl.abs());
                    peak_r = peak_r.max(sr.abs());
                }
                break;
            }
        } else {
            if advance > 0 {
                *carry_l = scratch[(advance - 1) * 2];
                *carry_r = scratch[(advance - 1) * 2 + 1];
                scratch[0] = scratch[advance * 2];
                scratch[1] = scratch[advance * 2 + 1];
            }
            *frac_pos = (end_pos - (advance as f64)).clamp(0.0, 1.0 - 1e-12);
            done += chunk_out;
        }
    }

    (peak_l, peak_r)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread::ThreadId;
    use std::time::Duration;

    use maac::bundle::SourceBundle;
    use maac::dsp::{BackgroundSession, PlaybackConfig, SessionPolicy};
    use maac_workbench::score::{compile_score_from_bundle, create_starter_project_source};

    use super::*;

    struct TrackedDrop {
        audio_thread: ThreadId,
        dropped_on_audio: Arc<AtomicBool>,
        drop_count: Arc<AtomicUsize>,
        on_drop_enter: Option<mpsc::Sender<()>>,
        on_drop_release: Option<mpsc::Receiver<()>>,
    }

    impl Drop for TrackedDrop {
        fn drop(&mut self) {
            if std::thread::current().id() == self.audio_thread {
                self.dropped_on_audio.store(true, Ordering::SeqCst);
            }
            if let Some(tx) = self.on_drop_enter.take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.on_drop_release.take() {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
            self.drop_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct TrackedHandle {
        payload: TrackedDrop,
    }

    #[test]
    fn bounded_queue_wraparound_and_concurrent_spsc_preserves_order() {
        let q = Arc::new(BoundedQueue::<usize>::new(4));
        for i in 0..4 {
            assert!(q.push(i).is_ok());
        }
        assert_eq!(q.push(99), Err(99));
        assert_eq!(q.pop(), Some(0));
        assert!(q.push(4).is_ok());
        assert_eq!(q.pop(), Some(1));
        assert_eq!(q.pop(), Some(2));
        assert_eq!(q.pop(), Some(3));
        assert_eq!(q.pop(), Some(4));
        assert_eq!(q.pop(), None);

        let q_prod = Arc::clone(&q);
        let producer = std::thread::spawn(move || {
            for i in 0..4_000usize {
                while q_prod.push(i).is_err() {
                    std::thread::yield_now();
                }
            }
        });
        let mut received = Vec::with_capacity(4_000);
        while received.len() < 4_000 {
            if let Some(v) = q.pop() {
                received.push(v);
            } else {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert_eq!(received, (0..4_000).collect::<Vec<_>>());
    }

    #[test]
    fn swap_mailbox_never_drops_on_audio_thread_during_concurrent_drain_and_overflow() {
        let mailbox = Arc::new(SwapMailbox::<TrackedHandle, TrackedDrop>::new(4));
        let dropped_on_audio = Arc::new(AtomicBool::new(false));
        let drop_count = Arc::new(AtomicUsize::new(0));

        let (tid_tx, tid_rx) = mpsc::channel();
        let (step_tx, step_rx) = mpsc::channel::<usize>();
        let (ack_tx, ack_rx) = mpsc::channel::<()>();

        let m_audio = Arc::clone(&mailbox);
        let audio_handle = std::thread::spawn(move || {
            tid_tx.send(std::thread::current().id()).unwrap();
            let mut slot = AudioSwapSlot::<TrackedHandle, TrackedDrop>::new();
            while let Ok(polls) = step_rx.recv() {
                for _ in 0..polls {
                    slot.poll_swap(&m_audio, |h| h.payload);
                }
                let _ = ack_tx.send(());
            }
            // Return `slot` to coordinator/main thread so teardown drop happens off audio thread.
            slot
        });

        let audio_tid = tid_rx.recv().unwrap();
        let mut total_created = 0usize;
        let make_handle =
            |enter: Option<mpsc::Sender<()>>, release: Option<mpsc::Receiver<()>>| TrackedHandle {
                payload: TrackedDrop {
                    audio_thread: audio_tid,
                    dropped_on_audio: Arc::clone(&dropped_on_audio),
                    drop_count: Arc::clone(&drop_count),
                    on_drop_enter: enter,
                    on_drop_release: release,
                },
            };

        // Install initial handle h0 whose Drop will pause inside `drain_retired()`
        // to simulate a slow `Playback::drop` (`JoinHandle::join()`).
        let (enter_tx, enter_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        mailbox.publish(make_handle(Some(enter_tx), Some(release_rx)));
        total_created += 1;
        step_tx.send(1).unwrap();
        ack_rx.recv().unwrap();

        // Install h1 so audio thread retires h0 into `mailbox.retired`.
        {
            let mut slot = mailbox.incoming.lock().unwrap();
            let _ = slot.replace(make_handle(None, None));
        }
        total_created += 1;
        step_tx.send(1).unwrap();
        ack_rx.recv().unwrap();
        assert_eq!(mailbox.retired.len(), 1);

        // Start `drain_retired()` on a coordinator thread and wait until it is
        // actively blocked inside `h0`'s Drop.
        let m_drain = Arc::clone(&mailbox);
        let drain_thread = std::thread::spawn(move || {
            m_drain.drain_retired();
        });
        enter_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("drain_retired should enter h0::drop");

        // While `drain_retired()` is blocked inside `Drop`, perform 12 more swaps
        // (3x the retired queue capacity of 4) so we hit BOTH concurrent drain
        // AND retired-queue overflow (`pending_retire` fallback + deferred incoming).
        for _ in 0..12 {
            let old = {
                let mut slot = mailbox.incoming.lock().unwrap();
                slot.replace(make_handle(None, None))
            };
            drop(old);
            total_created += 1;
            step_tx.send(1).unwrap();
            ack_rx.recv().unwrap();
        }
        assert!(
            !dropped_on_audio.load(Ordering::SeqCst),
            "audio thread must never drop retired items while drain_retired is running or full"
        );

        // Unblock `drain_retired()` and finish flushing any deferred/pending items.
        release_tx.send(()).unwrap();
        drain_thread.join().unwrap();
        for _ in 0..4 {
            step_tx.send(2).unwrap();
            ack_rx.recv().unwrap();
            mailbox.drain_retired();
        }

        drop(step_tx);
        let final_slot = audio_handle.join().unwrap();
        assert!(final_slot.pending_retire.is_none());
        drop(final_slot);
        mailbox.drain_retired();
        drop(mailbox);

        assert!(
            !dropped_on_audio.load(Ordering::SeqCst),
            "no payload may ever drop on the audio thread"
        );
        assert_eq!(drop_count.load(Ordering::SeqCst), total_created);
    }

    #[test]
    fn playback_mailbox_retires_real_playback_off_audio_thread() {
        let src = create_starter_project_source("rt_mailbox_test", 120.0);
        let bundle = maac::bundle::SourceBundle::new("rt_mailbox_test.maac", src);
        let score = compile_score_from_bundle(
            PathBuf::from("rt_mailbox_test.maac"),
            PathBuf::from("."),
            bundle,
            None,
        )
        .unwrap();
        let mut policy = SessionPolicy::new(48_000 * 4);
        policy.render_threads = Some(1);
        let session = BackgroundSession::new(&score.plan, &score.limits, policy).unwrap();
        let cfg = PlaybackConfig {
            lead_frames: 4_096,
            chunk_frames: 512,
            preview_preroll_frames: 0,
            approximate_start: false,
            render_threads: Some(1),
            ..Default::default()
        };

        let mailbox = Arc::new(PlaybackMailbox::new());
        let mut engine = AudioPreviewEngine::new(Arc::clone(&mailbox));
        let make_pb = |gen: u64| PlaybackHandle {
            playback: Arc::new(session.play(0, cfg).unwrap()),
            score_rate_hz: f64::from(score.sample_rate_hz),
            total_frames: score.total_frames,
            effective_bpm: score.effective_bpm,
            generation: gen,
        };

        // Install gen 1.
        mailbox.publish(make_pb(1));
        engine.poll_swap();
        assert_eq!(mailbox.inner.retired.len(), 0);

        // Publish gen 2 without draining yet, then poll on audio engine:
        // gen 1 must move into `retired` rather than dropping inside `poll_swap`.
        {
            let mut slot = mailbox.inner.incoming.lock().unwrap();
            let _ = slot.replace(make_pb(2));
        }
        engine.poll_swap();
        assert_eq!(mailbox.inner.retired.len(), 1);
        assert!(engine.slot.pending_retire.is_none());

        // Coordinator drains retired playback cleanly.
        mailbox.drain_retired();
        assert_eq!(mailbox.inner.retired.len(), 0);
    }

    /// Run `render_resampled_block` across a sequence of arbitrary block sizes against an
    /// exact linear ramp `S[n] = (n * scale, -n * scale)` and verify zero staircase glitches
    /// and zero phase drift across every single sample.
    fn assert_linear_ramp_resampling(host_sr: f64, block_sizes: &[usize]) {
        let score_sr = 48_000.0;
        let step = score_sr / host_sr;
        let scale = 1e-5_f64;

        let mut src_cursor = 0usize;
        let mut read_ramp = |buf: &mut [f64]| -> usize {
            let frames = buf.len() / 2;
            for f in 0..frames {
                let v = ((src_cursor + f) as f64) * scale;
                buf[f * 2] = v;
                buf[f * 2 + 1] = -v;
            }
            src_cursor += frames;
            frames
        };

        let mut carry_l = 0.0;
        let mut carry_r = 0.0;
        let mut frac_pos = 0.0;
        let mut cursor = 0.0;
        let mut scratch = vec![0.0; MAX_SCRATCH_FRAMES * 2];
        let mut fade_gain = 1.0_f32;
        let mut last_l = 0.0_f32;
        let mut last_r = 0.0_f32;
        let mut was_playing = false;

        let mut all_l = Vec::new();
        let mut all_r = Vec::new();
        for &n in block_sizes {
            let mut out_l = vec![0.0_f32; n];
            let mut out_r = vec![0.0_f32; n];
            render_resampled_block(
                was_playing,
                &mut carry_l,
                &mut carry_r,
                &mut frac_pos,
                &mut cursor,
                &mut scratch,
                step,
                &mut fade_gain,
                0.0,
                &mut last_l,
                &mut last_r,
                &mut read_ramp,
                || 1.0_f32,
                &mut out_l,
                &mut out_r,
            );
            was_playing = true;
            all_l.extend_from_slice(&out_l);
            all_r.extend_from_slice(&out_r);
        }

        let expected_step_val = step * scale;
        for (i, (&l, &r)) in all_l.iter().zip(all_r.iter()).enumerate() {
            let expected = (i as f64) * expected_step_val;
            let err_l = (f64::from(l) - expected).abs();
            let err_r = (f64::from(r) + expected).abs();
            assert!(
                err_l < 1e-5 && err_r < 1e-5,
                "sr={host_sr} sample {i}: got ({l}, {r}), expected ({expected}, -{expected})"
            );
            if i > 0 {
                // Verify zero staircase flat spots (every step delta equals `step * scale`).
                let diff = f64::from(l) - f64::from(all_l[i - 1]);
                assert!(
                    (diff - expected_step_val).abs() < 1e-5,
                    "sr={host_sr} staircase/glitch at sample {i}: diff={diff}, expected={expected_step_val}"
                );
            }
        }

        // Verify zero cumulative phase drift between logical cursor and ideal output position.
        let logical_cursor = cursor - 2.0 + frac_pos;
        let ideal_cursor = (all_l.len() as f64) * step;
        assert!(
            (logical_cursor - ideal_cursor).abs() < 1e-6,
            "sr={host_sr} phase drift: logical={logical_cursor}, ideal={ideal_cursor}"
        );
    }

    #[test]
    fn resampler_linear_ramp_at_88_2_96_and_192khz_normal_1sample_and_large_blocks() {
        // Normal + odd blocks + 128 consecutive 1-sample automation sub-blocks at 88.2 / 96 / 192 kHz.
        let mut mixed_blocks = vec![512, 513, 137, 256];
        mixed_blocks.extend(std::iter::repeat_n(1usize, 128));
        mixed_blocks.extend([64, 512]);

        assert_linear_ramp_resampling(88_200.0, &mixed_blocks);
        assert_linear_ramp_resampling(96_000.0, &mixed_blocks);
        assert_linear_ramp_resampling(192_000.0, &mixed_blocks);
        assert_linear_ramp_resampling(44_100.0, &mixed_blocks);

        // Large blocks whose source consumption exceeds `MAX_SCRATCH_FRAMES` (8192):
        // - 20_000 samples @ 44.1 kHz (~21_769 source frames -> 3 chunks)
        // - 40_000 samples @ 96 kHz (20_000 source frames -> 3 chunks)
        // - 40_000 samples @ 192 kHz (10_000 source frames -> 2 chunks)
        assert_linear_ramp_resampling(44_100.0, &[20_000, 512]);
        assert_linear_ramp_resampling(96_000.0, &[40_000, 1, 1, 512]);
        assert_linear_ramp_resampling(192_000.0, &[40_000, 1, 1, 1, 1, 512]);
    }

    #[test]
    fn per_sample_gain_smoothing_eliminates_block_zipper() {
        let mut read_const = |buf: &mut [f64]| -> usize {
            buf.fill(1.0);
            buf.len() / 2
        };
        let mut carry_l = 0.0;
        let mut carry_r = 0.0;
        let mut frac_pos = 0.0;
        let mut cursor = 0.0;
        let mut scratch = vec![0.0; MAX_SCRATCH_FRAMES * 2];
        let mut fade_gain = 1.0_f32;
        let mut last_l = 0.0_f32;
        let mut last_r = 0.0_f32;

        let n = 256usize;
        let mut out_l = vec![0.0_f32; n];
        let mut out_r = vec![0.0_f32; n];
        let mut g_idx = 0usize;
        render_resampled_block(
            false,
            &mut carry_l,
            &mut carry_r,
            &mut frac_pos,
            &mut cursor,
            &mut scratch,
            0.5, // 96 kHz
            &mut fade_gain,
            0.0,
            &mut last_l,
            &mut last_r,
            &mut read_const,
            || {
                let g = (g_idx as f32) / (n as f32);
                g_idx += 1;
                g
            },
            &mut out_l,
            &mut out_r,
        );
        assert_eq!(g_idx, n);
        for i in 0..n {
            let expected = (i as f32) / (n as f32);
            assert!(
                (out_l[i] - expected).abs() < 1e-6 && (out_r[i] - expected).abs() < 1e-6,
                "sample {i}: expected smooth gain {expected}, got ({}, {})",
                out_l[i],
                out_r[i]
            );
        }
    }

    #[test]
    fn underrun_recovery_resyncs_cursor_instead_of_staying_permanently_delayed() {
        log::set_max_level(log::LevelFilter::Warn);
        let src = create_starter_project_source("underrun_sync", 120.0);
        let score = compile_score_from_bundle(
            PathBuf::from("underrun_sync.maac"),
            PathBuf::from("."),
            SourceBundle::new("underrun_sync.maac", src),
            None,
        )
        .expect("compile starter");
        let curve = score.tempo_curve();
        let mut policy = SessionPolicy::new(48_000 * 4);
        policy.render_threads = Some(1);
        let session = BackgroundSession::new(&score.plan, &score.limits, policy).unwrap();
        let playback = session
            .play(
                0,
                PlaybackConfig {
                    lead_frames: 32_768,
                    chunk_frames: 1_024,
                    preview_preroll_frames: 4_096,
                    approximate_start: true,
                    render_threads: Some(1),
                    ..Default::default()
                },
            )
            .unwrap();
        let start = std::time::Instant::now();
        while playback.status().buffered_frames < 8_192 && start.elapsed() < Duration::from_secs(5)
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

        let mut out_l = vec![0.0_f32; 512];
        let mut out_r = vec![0.0_f32; 512];
        let beats_per_block = (120.0 / (60.0 * 48_000.0)) * 512.0;

        // Play 4 normal blocks -> cursor at 2048.
        for blk in 0..4 {
            engine.process_stereo_smoothed(
                true,
                true,
                || 1.0,
                (blk as f64) * beats_per_block,
                Some(&curve),
                &mut out_l,
                &mut out_r,
            );
        }
        let st = engine.slot.active.as_ref().map(|h| h.playback.status());
        assert!(
            (engine.playback_cursor_frame - 2048.0).abs() < 1.0,
            "cursor={}, status={st:?}",
            engine.playback_cursor_frame
        );

        // Simulate a 2-block producer underrun: host kept moving to frame 3072
        // (`expected_host_frame == 3072`), while `playback_cursor_frame` stayed stuck at 2048.
        engine.expected_host_frame = 3072.0;
        engine.process_stereo_smoothed(
            true,
            true,
            || 1.0,
            6.0 * beats_per_block, // frame 3072
            Some(&curve),
            &mut out_l,
            &mut out_r,
        );

        // Engine must have detected cursor lag (3072 - 2048 = 1024 > 160) and resynced
        // to frame 3072 + 512 = 3584 instead of staying permanently 1024 frames behind!
        assert!(
            (engine.playback_cursor_frame - 3584.0).abs() <= 2.0,
            "expected underrun recovery to advance cursor to 3584, got {}",
            engine.playback_cursor_frame
        );
    }

    #[test]
    fn tempo_ramp_curve_drives_audio_preview_continuously_without_spurious_seeks() {
        log::set_max_level(log::LevelFilter::Warn);
        let ramp_src = r#"maac 1;

project ramp_demo {
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 1s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
}

tempo clock { points = [(0q, 76bpm, linear), (8q, 114bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }

import studio { builtin = "std/studio/1.2.0"; }

node piano { instrument = &studio.piano; config = { voices = 8; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect piano_mix { from = &piano:out; to = &mix:in; }

pattern p { length = 16q;
  note n1 { at = 0q; dur = 4q; pitch = C4; velocity = 80/100; }
  note n2 { at = 4q; dur = 4q; pitch = E4; velocity = 80/100; }
  note n3 { at = 8q; dur = 4q; pitch = G4; velocity = 80/100; }
  note n4 { at = 12q; dur = 4q; pitch = C5; velocity = 80/100; }
}
track t { target = &piano:events; }
place pl { pattern = &p; track = &t; at = 0q; count = 1; }
"#;
        let score = compile_score_from_bundle(
            PathBuf::from("ramp_demo.maac"),
            PathBuf::from("."),
            SourceBundle::new("ramp_demo.maac", ramp_src.to_owned()),
            None,
        )
        .expect("compile tempo ramp score");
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
        let start = std::time::Instant::now();
        while playback.status().buffered_frames < 8_192 && start.elapsed() < Duration::from_secs(5)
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
        engine.set_host_sample_rate(96_000.0); // also exercise 96 kHz resampler across the ramp!

        let mut out_l = vec![0.0_f32; 1024];
        let mut out_r = vec![0.0_f32; 1024];
        let dt = 1024.0 / 96_000.0;
        let mut max_peak = 0.0_f32;
        let mut fade_dips = 0usize;

        // Walk 6.0 seconds (~562 blocks @ 96 kHz) straight across the entire 76 -> 114 BPM
        // linear ramp (0q..8q = 5.12s) and into the constant 114 BPM section past beat 8!
        for blk in 0..562 {
            // Pace against the background producer ring so the test never artificially starves
            // the producer when running faster than real time.
            let wait_start = std::time::Instant::now();
            while let Some(h) = &engine.slot.active {
                let st = h.playback.status();
                if st.buffered_frames >= 2_048
                    || st.ended
                    || wait_start.elapsed() > Duration::from_secs(2)
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let t = (blk as f64) * dt;
            let beat_q = curve.beat_at_seconds(t);
            let (pl, pr) = engine.process_stereo_smoothed(
                true,
                true,
                || 1.0,
                beat_q,
                Some(&curve),
                &mut out_l,
                &mut out_r,
            );
            max_peak = max_peak.max(pl).max(pr);
            if blk > 2 && engine.fade_gain < 0.99 {
                fade_dips += 1;
            }
        }
        assert!(
            max_peak > 1e-4,
            "expected audible audio preview across tempo ramp, got peak={max_peak}"
        );
        assert_eq!(
            fade_dips, 0,
            "tempo ramp must not trigger spurious seeks or fade_gain resets"
        );
    }
}
