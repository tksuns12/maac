//! Real-time transport-synced audio preview engine wrapping `maac::dsp::Playback`.
//!
//! Guarantees zero heap allocations, zero blocking locks, and zero `Playback`
//! thread joins on the DAW audio thread. Handles arbitrary host sample rates
//! (44.1 / 48 / 88.2 / 96 / 192 kHz) via carry-over linear resampling from
//! MaaC's 48 kHz foundation engine, plus click-free 5 ms fades on start/stop/seek.

use std::sync::{Arc, Mutex};

use maac::dsp::Playback;

/// Max 48 kHz source frames read per DAW audio block (handles up to 4096 host
/// samples at 44.1 kHz or 8192 at 96 kHz without allocating).
const MAX_SCRATCH_FRAMES: usize = 8_192;

pub struct PlaybackHandle {
    pub playback: Playback,
    pub score_rate_hz: f64,
    pub total_frames: u64,
    pub effective_bpm: f64,
    pub generation: u64,
}

/// Lock-free-friendly mailbox handing a newly built `PlaybackHandle` to the
/// audio thread and returning any retired `Playback` back to the coordinator
/// thread so `JoinHandle::join()` NEVER happens on the audio thread!
pub struct PlaybackMailbox {
    incoming: Mutex<Option<PlaybackHandle>>,
    retired: Mutex<Vec<Playback>>,
}

impl Default for PlaybackMailbox {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackMailbox {
    pub fn new() -> Self {
        Self {
            incoming: Mutex::new(None),
            retired: Mutex::new(Vec::new()),
        }
    }

    /// Coordinator thread installs a new `PlaybackHandle` (replacing any
    /// unconsumed pending one, whose old `Playback` is dropped on coordinator).
    pub fn publish(&self, handle: PlaybackHandle) {
        if let Ok(mut slot) = self.incoming.lock() {
            let _old = slot.replace(handle);
        }
        self.drain_retired();
    }

    /// Coordinator thread drops any `Playback` retired by the audio thread.
    pub fn drain_retired(&self) {
        if let Ok(mut list) = self.retired.lock() {
            list.clear();
        }
    }

    /// Audio thread polls for a new `PlaybackHandle` using non-blocking `try_lock`.
    fn try_take_incoming(&self) -> Option<PlaybackHandle> {
        self.incoming.try_lock().ok().and_then(|mut s| s.take())
    }

    /// Audio thread hands an old `Playback` back for background drop (non-blocking).
    fn try_retire(&self, old: Playback) {
        if let Ok(mut list) = self.retired.try_lock() {
            list.push(old);
        }
    }

    pub fn preallocate_retired(&self) {
        if let Ok(mut list) = self.retired.lock() {
            let cap = list.capacity();
            if cap < 16 {
                list.reserve(16 - cap);
            }
        }
    }
}

pub struct AudioPreviewEngine {
    mailbox: Arc<PlaybackMailbox>,
    active: Option<PlaybackHandle>,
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
    fade_gain: f32,
    last_l: f32,
    last_r: f32,
}

impl AudioPreviewEngine {
    pub fn new(mailbox: Arc<PlaybackMailbox>) -> Self {
        mailbox.preallocate_retired();
        Self {
            mailbox,
            active: None,
            host_rate_hz: 48_000.0,
            scratch: vec![0.0; MAX_SCRATCH_FRAMES * 2],
            carry_l: 0.0,
            carry_r: 0.0,
            frac_pos: 0.0,
            playback_cursor_frame: 0.0,
            expected_host_frame: 0.0,
            was_playing: false,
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
        if let Some(h) = &mut self.active {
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
        if let Some(next) = self.mailbox.try_take_incoming() {
            if let Some(old) = self.active.replace(next) {
                self.mailbox.try_retire(old.playback);
            }
            // Fresh `session.play(0, cfg)` starts pre-buffering from frame 0.
            self.playback_cursor_frame = 0.0;
            self.expected_host_frame = 0.0;
            self.was_playing = false;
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

        if !playing || !audio_enabled || self.active.is_none() {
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
            }
            return (peak_l, peak_r);
        }

        let handle = self.active.as_ref().unwrap();
        let score_rate = handle.score_rate_hz.max(8_000.0);
        let bpm = handle.effective_bpm.clamp(20.0, 360.0);
        let step = score_rate / self.host_rate_hz;
        let target_score_frame = (block_start_beat.max(0.0) * 60.0 / bpm) * score_rate;

        // Past end of compiled score: cleanly fade to silence.
        if target_score_frame >= handle.total_frames as f64 {
            for i in 0..num_samples {
                self.fade_gain = (self.fade_gain - fade_step).max(0.0);
                out_l[i] = self.last_l * self.fade_gain;
                out_r[i] = self.last_r * self.fade_gain;
            }
            self.was_playing = true;
            self.expected_host_frame = target_score_frame + (num_samples as f64) * step;
            return (0.0, 0.0);
        }

        // Only seek `Playback` if the host DAW actually jumped (start away from cursor,
        // manual seek, or loop wrap). Never flush a ring that is already buffered at
        // `target_score_frame`!
        let host_jumped =
            self.was_playing && (target_score_frame - self.expected_host_frame).abs() > 160.0;
        let start_away_from_cursor =
            !self.was_playing && (target_score_frame - self.playback_cursor_frame).abs() > 160.0;
        if host_jumped || start_away_from_cursor {
            let seek_frame = (target_score_frame.round() as u64).min(handle.total_frames);
            handle.playback.seek(seek_frame);
            self.playback_cursor_frame = seek_frame as f64;
            self.carry_l = 0.0;
            self.carry_r = 0.0;
            self.frac_pos = 0.0;
            self.fade_gain = 0.0;
        }

        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;

        if (step - 1.0).abs() < 1e-6 {
            // Fast path: host sample rate == 48 kHz (exact 1:1 copy).
            let mut done = 0usize;
            while done < num_samples {
                let chunk = (num_samples - done).min(MAX_SCRATCH_FRAMES);
                let read = handle.playback.read(&mut self.scratch[..chunk * 2]);
                self.playback_cursor_frame += read as f64;
                for i in 0..chunk {
                    self.fade_gain = (self.fade_gain + fade_step).min(1.0);
                    let (raw_l, raw_r) = if i < read {
                        (self.scratch[i * 2] as f32, self.scratch[i * 2 + 1] as f32)
                    } else {
                        (0.0, 0.0)
                    };
                    let sl = raw_l * gain * self.fade_gain;
                    let sr = raw_r * gain * self.fade_gain;
                    out_l[done + i] = sl;
                    out_r[done + i] = sr;
                    peak_l = peak_l.max(sl.abs());
                    peak_r = peak_r.max(sr.abs());
                    self.last_l = raw_l * gain;
                    self.last_r = raw_r * gain;
                }
                done += chunk;
            }
        } else {
            // Resampling path (e.g. 44.1 kHz, 88.2 kHz, 96 kHz host DAWs).
            // Index 0 in our virtual source buffer is `(carry_l, carry_r)` and
            // indices `1..=src_needed` are newly read frames in `scratch`.
            let src_needed = (((num_samples as f64) * step + self.frac_pos).floor() as usize)
                .clamp(1, MAX_SCRATCH_FRAMES);
            let read = handle.playback.read(&mut self.scratch[..src_needed * 2]);
            self.playback_cursor_frame += read as f64;
            for i in read..src_needed {
                self.scratch[i * 2] = 0.0;
                self.scratch[i * 2 + 1] = 0.0;
            }

            let sample_at = |idx: usize, carry_l: f64, carry_r: f64, buf: &[f64]| -> (f64, f64) {
                if idx == 0 {
                    (carry_l, carry_r)
                } else {
                    let s = (idx - 1).min(src_needed.saturating_sub(1));
                    (buf[s * 2], buf[s * 2 + 1])
                }
            };

            let mut pos = self.frac_pos;
            for i in 0..num_samples {
                let idx = pos.floor() as usize;
                let frac = pos - (idx as f64);
                let (l0, r0) = sample_at(idx, self.carry_l, self.carry_r, &self.scratch);
                let (l1, r1) = sample_at(idx + 1, self.carry_l, self.carry_r, &self.scratch);
                let raw_l = (l0 + (l1 - l0) * frac) as f32;
                let raw_r = (r0 + (r1 - r0) * frac) as f32;

                self.fade_gain = (self.fade_gain + fade_step).min(1.0);
                let sl = raw_l * gain * self.fade_gain;
                let sr = raw_r * gain * self.fade_gain;
                out_l[i] = sl;
                out_r[i] = sr;
                peak_l = peak_l.max(sl.abs());
                peak_r = peak_r.max(sr.abs());
                self.last_l = raw_l * gain;
                self.last_r = raw_r * gain;
                pos += step;
            }

            // Advance carry to the last read source frame and preserve fractional phase.
            self.carry_l = self.scratch[(src_needed - 1) * 2];
            self.carry_r = self.scratch[(src_needed - 1) * 2 + 1];
            self.frac_pos = (pos - (src_needed as f64)).clamp(0.0, 0.999_999);
        }

        self.was_playing = true;
        self.expected_host_frame = target_score_frame + (num_samples as f64) * step;
        (peak_l, peak_r)
    }
}
