//! Linked lookahead true-peak limiting for the 48 kHz production profile.
//!
//! The input is driven by `gain`, delayed by the lookahead `L` (the declared
//! technical latency), and multiplied by a gain that never exceeds 1. Each
//! frame's detected level combines its sample magnitudes with the four-times
//! Annex 2 interpolation used by the delivery analyzer, so inter-sample peaks
//! are seen before they reach the output.

use std::collections::VecDeque;

use crate::dsp::{RenderError, Result};
use crate::production_analysis::Interpolator;

/// The interpolated values pushed with input frame `n` are computed from input
/// frames `n - 11` through `n`. Holding the required gain over all of them
/// keeps the output's interpolation at or under the ceiling.
const SUPPORT: u64 = 11;
pub(crate) const MIN_LOOKAHEAD_FRAMES: u32 = 12;
pub(crate) const MAX_LOOKAHEAD_FRAMES: u32 = 480;

#[derive(Clone, Copy, Debug)]
pub(crate) struct LimiterParams {
    pub gain: f64,
    pub ceiling: f64,
    pub release: f64,
}

/// Pure-function caches for drive, ceiling, and release smoothing coefficient.
/// Not processing state, so they take no part in equality.
#[derive(Clone, Copy, Debug, Default)]
struct ParamCache {
    gain: Option<(u64, f64)>,
    ceiling: Option<(u64, f64)>,
    release: Option<(u64, f64)>,
}

impl PartialEq for ParamCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// A pending detection: the required gain and the input frame that found it.
#[derive(Clone, Copy, Debug)]
struct Detection {
    frame: u64,
    required: f64,
}

#[derive(Debug, Clone)]
pub(crate) struct Limiter {
    channels: usize,
    lookahead: u64,
    interpolator: Interpolator,
    delay: Vec<VecDeque<f64>>,
    /// Monotonic-increasing deque of detections in the hold phase `[k - L, k - R]`.
    hold_deque: VecDeque<Detection>,
    /// Start frame `B` of the current `R`-frame ramp block `[B, B + R)`.
    block_start: u64,
    /// All detections in `[B, k]` in ascending frame order.
    curr_block: Vec<Detection>,
    /// All detections in `[B - R, B)` in ascending frame order.
    prev_block: Vec<Detection>,
    /// Next index in `prev_block` awaiting entry into `hold_deque` at `d.frame + R`.
    hold_cursor: usize,
    /// Lower convex hull of ramp lines for `curr_block` (`[B, k]`).
    prefix_hull: VecDeque<Detection>,
    /// Reusable hull buffer for rebuilding `suffix_min` once per `R` frames.
    suffix_hull: VecDeque<Detection>,
    /// Precomputed exact minimum over `[B + j - R + 1, B)` evaluated at `B + j`.
    suffix_min: Vec<f64>,
    suffix_active: bool,
    cache: ParamCache,
    gain: f64,
    frame: u64,
}

/// Relative crossing frame of two prefix-hull ramp lines (`a.frame < b.frame`,
/// `a.required > b.required`), measured from `base`.
#[inline]
fn prefix_cross_rel(a: Detection, b: Detection, base: u64) -> f64 {
    let ta = (a.frame - base) as f64;
    let tb = (b.frame - base) as f64;
    let da = 1.0 - a.required;
    let db = 1.0 - b.required;
    tb + da * (tb - ta) / (db - da)
}

/// Relative crossing frame of two suffix-hull ramp lines (`a.frame > b.frame`,
/// `a.required < b.required`), measured from `origin = base - ramp`.
#[inline]
fn suffix_cross_rel(a: Detection, b: Detection, origin: u64) -> f64 {
    let ta = (a.frame - origin) as f64;
    let tb = (b.frame - origin) as f64;
    let da = 1.0 - a.required;
    let db = 1.0 - b.required;
    tb + da * (ta - tb) / (da - db)
}

impl Limiter {
    pub(crate) fn new(channels: u8, lookahead_frames: u32) -> Result<Self> {
        if !(1..=2).contains(&channels)
            || !(MIN_LOOKAHEAD_FRAMES..=MAX_LOOKAHEAD_FRAMES).contains(&lookahead_frames)
        {
            return Err(RenderError::RenderState(
                "limiter layout must be mono or stereo with a 12 to 480 frame lookahead".into(),
            ));
        }
        let lookahead = u64::from(lookahead_frames);
        let ramp = (lookahead - SUPPORT) as usize;
        Ok(Self {
            channels: usize::from(channels),
            lookahead,
            interpolator: Interpolator::default(),
            delay: (0..channels)
                .map(|_| VecDeque::from(vec![0.0; lookahead as usize]))
                .collect(),
            hold_deque: VecDeque::new(),
            block_start: 0,
            curr_block: Vec::new(),
            prev_block: Vec::new(),
            hold_cursor: 0,
            prefix_hull: VecDeque::new(),
            suffix_hull: VecDeque::new(),
            suffix_min: vec![1.0; ramp],
            suffix_active: false,
            cache: ParamCache::default(),
            gain: 1.0,
            frame: 0,
        })
    }

    /// The bound a detection places on the gain at output frame `k`: a line
    /// from 1 at detection down to `required` when the earliest input frame of
    /// its interpolation support (`frame - 11`) reaches the output, held until
    /// `frame` does.
    #[inline]
    fn bound(&self, detection: Detection, k: u64) -> f64 {
        let ramp = self.lookahead - SUPPORT;
        let reached = detection.frame + ramp;
        if k >= reached {
            detection.required
        } else {
            let remaining = (reached - k) as f64 / ramp as f64;
            detection.required + (1.0 - detection.required) * remaining
        }
    }

    /// True if middle line `b` is provably dominated by `min(a, c)` at every
    /// integer frame of the prefix block `[base, base + ramp)` in exact `f64`.
    fn prefix_middle_redundant(&self, a: Detection, b: Detection, c: Detection, base: u64) -> bool {
        let ramp = self.lookahead - SUPPORT;
        let x_ab = prefix_cross_rel(a, b, base);
        let x_bc = prefix_cross_rel(b, c, base);
        if !x_ab.is_finite() || !x_bc.is_finite() {
            return false;
        }
        let last = base + ramp - 1;
        if x_ab >= ramp as f64 {
            return self.bound(a, last) <= self.bound(b, last);
        }
        if x_bc > x_ab {
            return false;
        }
        let tc = c.frame - base;
        let k0 = base + (x_bc.floor().max(tc as f64) as u64).min(ramp - 1);
        let dominated = |kf: u64| self.bound(a, kf).min(self.bound(c, kf)) <= self.bound(b, kf);
        if !dominated(k0) {
            return false;
        }
        if k0 > c.frame && !dominated(k0 - 1) {
            return false;
        }
        if k0 < last && !dominated(k0 + 1) {
            return false;
        }
        true
    }

    /// True if middle line `b` is provably dominated by `min(a, c)` at every
    /// integer frame of the suffix sweep `[base, upper_k]` in exact `f64`.
    fn suffix_middle_redundant(
        &self,
        a: Detection,
        b: Detection,
        c: Detection,
        base: u64,
        upper_k: u64,
    ) -> bool {
        let ramp = self.lookahead - SUPPORT;
        let origin = base - ramp;
        let x_ab = suffix_cross_rel(a, b, origin);
        let x_bc = suffix_cross_rel(b, c, origin);
        if !x_ab.is_finite() || !x_bc.is_finite() {
            return false;
        }
        if x_ab <= ramp as f64 {
            return self.bound(a, base) <= self.bound(b, base);
        }
        if x_bc < x_ab {
            return false;
        }
        let k0 = origin + (x_ab.floor().max(ramp as f64) as u64).min(upper_k - origin);
        let dominated = |kf: u64| self.bound(a, kf).min(self.bound(c, kf)) <= self.bound(b, kf);
        if !dominated(k0) {
            return false;
        }
        if k0 > base && !dominated(k0 - 1) {
            return false;
        }
        if k0 < upper_k && !dominated(k0 + 1) {
            return false;
        }
        true
    }

    /// Advance the block-decomposed sliding-window minimum by one frame `k`,
    /// inserting `detection` (if any) and returning the exact minimum of
    /// `bound(d, k)` over all detections with `d.frame + lookahead >= k`.
    fn update_required_bound(&mut self, k: u64, detection: Option<Detection>) -> f64 {
        let ramp = self.lookahead - SUPPORT;

        // Roll over to a new `ramp`-frame block once every `ramp` frames.
        if k == self.block_start + ramp {
            self.block_start = k;
            std::mem::swap(&mut self.prev_block, &mut self.curr_block);
            self.curr_block.clear();
            self.prefix_hull.clear();
            self.hold_cursor = 0;

            if self.prev_block.is_empty() || ramp == 1 {
                self.suffix_active = false;
            } else {
                self.suffix_active = true;
                self.suffix_hull.clear();
                let r = ramp as usize;
                let base = k;
                let origin = base - ramp;
                let mut idx = self.prev_block.len();
                for j in (0..r).rev() {
                    let kj = base + j as u64;
                    let t_min = kj + 1 - ramp;
                    if idx > 0 && self.prev_block[idx - 1].frame == t_min {
                        idx -= 1;
                        let d = self.prev_block[idx];
                        while self
                            .suffix_hull
                            .back()
                            .is_some_and(|back| back.required >= d.required)
                        {
                            self.suffix_hull.pop_back();
                        }
                        while self.suffix_hull.len() >= 2 {
                            let len = self.suffix_hull.len();
                            let a = self.suffix_hull[len - 2];
                            let b = self.suffix_hull[len - 1];
                            if self.suffix_middle_redundant(a, b, d, base, kj) {
                                self.suffix_hull.pop_back();
                            } else {
                                break;
                            }
                        }
                        self.suffix_hull.push_back(d);
                    }
                    let kj_rel = (kj - origin) as f64;
                    while self.suffix_hull.len() >= 2 {
                        let h0 = self.suffix_hull[0];
                        let h1 = self.suffix_hull[1];
                        let b0 = self.bound(h0, kj);
                        let b1 = self.bound(h1, kj);
                        if b1 < b0 || (b1 == b0 && kj_rel <= suffix_cross_rel(h0, h1, origin)) {
                            self.suffix_hull.pop_front();
                        } else {
                            break;
                        }
                    }
                    self.suffix_min[j] =
                        self.suffix_hull.front().map_or(1.0, |&d| self.bound(d, kj));
                }
            }
        }

        // Hold phase `[k - lookahead, k - ramp]`: expire old detections and admit
        // the detection whose ramp completes at frame `k`.
        while self
            .hold_deque
            .front()
            .is_some_and(|d| d.frame + self.lookahead < k)
        {
            self.hold_deque.pop_front();
        }
        if k >= ramp {
            let enter = k - ramp;
            if let Some(&d) = self.prev_block.get(self.hold_cursor) {
                if d.frame == enter {
                    self.hold_cursor += 1;
                    while self
                        .hold_deque
                        .back()
                        .is_some_and(|back| back.required >= d.required)
                    {
                        self.hold_deque.pop_back();
                    }
                    self.hold_deque.push_back(d);
                }
            }
        }

        // Prefix phase `[block_start, k]`: append new detection if it beats the
        // current steepest ramp in this block.
        if let Some(d) = detection {
            self.curr_block.push(d);
            if self
                .prefix_hull
                .back()
                .is_none_or(|back| d.required < back.required)
            {
                let base = self.block_start;
                while self.prefix_hull.len() >= 2 {
                    let len = self.prefix_hull.len();
                    let a = self.prefix_hull[len - 2];
                    let b = self.prefix_hull[len - 1];
                    if self.prefix_middle_redundant(a, b, d, base) {
                        self.prefix_hull.pop_back();
                    } else {
                        break;
                    }
                }
                self.prefix_hull.push_back(d);
            }
        }

        let k_rel = (k - self.block_start) as f64;
        while self.prefix_hull.len() >= 2 {
            let h0 = self.prefix_hull[0];
            let h1 = self.prefix_hull[1];
            let b0 = self.bound(h0, k);
            let b1 = self.bound(h1, k);
            if b1 < b0 || (b1 == b0 && k_rel >= prefix_cross_rel(h0, h1, self.block_start)) {
                self.prefix_hull.pop_front();
            } else {
                break;
            }
        }

        let hold_min = self.hold_deque.front().map_or(1.0, |d| d.required);
        let prefix_min = self.prefix_hull.front().map_or(1.0, |&d| self.bound(d, k));
        let suffix_min = if self.suffix_active {
            self.suffix_min[(k - self.block_start) as usize]
        } else {
            1.0
        };
        hold_min.min(suffix_min).min(prefix_min)
    }

    /// Return to the state of a new limiter: silent history, no pending
    /// detections and unit gain.
    pub(crate) fn reset(&mut self) {
        self.interpolator = Interpolator::default();
        for line in &mut self.delay {
            line.iter_mut().for_each(|sample| *sample = 0.0);
        }
        self.hold_deque.clear();
        self.block_start = 0;
        self.curr_block.clear();
        self.prev_block.clear();
        self.hold_cursor = 0;
        self.prefix_hull.clear();
        self.suffix_hull.clear();
        self.suffix_active = false;
        self.gain = 1.0;
        self.frame = 0;
    }

    /// The gain reduction applied to the last output frame, in dB, leaving
    /// out the drive.
    pub(crate) fn reduction(&self) -> f64 {
        if self.gain >= 1.0 {
            0.0
        } else {
            -20.0 * self.gain.log10()
        }
    }

    /// Process one frame. The unused second output channel is zero for mono.
    pub(crate) fn process(&mut self, input: &[f64], params: LimiterParams) -> Result<[f64; 2]> {
        if input.len() != self.channels {
            return Err(RenderError::RenderState(
                "limiter input width differs from its immutable layout".into(),
            ));
        }
        for (name, value, minimum, maximum) in [
            ("gain", params.gain, -24.0, 24.0),
            ("ceiling", params.ceiling, -24.0, 0.0),
            ("release", params.release, 0.001, 5.0),
        ] {
            if !value.is_finite() || !(minimum..=maximum).contains(&value) {
                return Err(RenderError::Nonfinite(format!(
                    "limiter {name} is nonfinite or outside its declared range"
                )));
            }
        }
        let gain_bits = params.gain.to_bits();
        let (drive, new_gain_cache) = match self.cache.gain {
            Some((bits, v)) if bits == gain_bits => (v, None),
            _ => {
                let v = finite(10.0_f64.powf(params.gain / 20.0), "drive")?;
                (v, Some((gain_bits, v)))
            }
        };
        let ceiling_bits = params.ceiling.to_bits();
        let (ceiling, new_ceiling_cache) = match self.cache.ceiling {
            Some((bits, v)) if bits == ceiling_bits => (v, None),
            _ => {
                let v = finite(10.0_f64.powf(params.ceiling / 20.0), "ceiling")?;
                (v, Some((ceiling_bits, v)))
            }
        };
        let release_bits = params.release.to_bits();
        let (coefficient, new_release_cache) = match self.cache.release {
            Some((bits, v)) if bits == release_bits => (v, None),
            _ => {
                let v = finite((-1.0 / (48000.0 * params.release)).exp(), "release")?;
                (v, Some((release_bits, v)))
            }
        };
        let mut driven = [0.0; 2];
        for (destination, &sample) in driven.iter_mut().zip(input) {
            *destination = finite(finite(sample, "input")? * drive, "driven input")?;
        }
        let released = finite(1.0 - coefficient * (1.0 - self.gain), "release envelope")?;
        for line in self.delay.iter().take(self.channels) {
            let delayed = *line.front().expect("the delay line holds L frames");
            finite(delayed, "output")?;
        }

        // Detection: sample magnitudes and the interpolated inter-sample values.
        let mut level = driven
            .iter()
            .take(self.channels)
            .fold(0.0_f64, |peak, x| peak.max(x.abs()));
        let interpolated = self
            .interpolator
            .push(driven, self.channels)
            .map_err(|failure| RenderError::Nonfinite(failure.message))?;
        for phase in interpolated {
            for value in phase.iter().take(self.channels) {
                level = level.max(value.abs());
            }
        }
        let detection = if level > ceiling {
            Some(Detection {
                frame: self.frame,
                required: finite(ceiling / level, "required gain")?,
            })
        } else {
            None
        };

        // Output frame `k` carries input frame `k - L`; compute the exact
        // minimum bound over all active detections in O(1) amortized time.
        let k = self.frame;
        let required = self.update_required_bound(k, detection);
        let gain = required.min(released).min(1.0);

        let mut output = [0.0; 2];
        for (channel, &sample) in driven.iter().enumerate().take(self.channels) {
            self.delay[channel].push_back(sample);
            let delayed = self.delay[channel]
                .pop_front()
                .expect("the delay line holds L frames");
            // Clamping only absorbs rounding: the gain already meets the
            // ceiling for every detected sample.
            output[channel] = finite(delayed * gain, "output")?.clamp(-ceiling, ceiling);
        }
        self.gain = gain;
        self.frame += 1;
        if let Some(entry) = new_gain_cache {
            self.cache.gain = Some(entry);
        }
        if let Some(entry) = new_ceiling_cache {
            self.cache.ceiling = Some(entry);
        }
        if let Some(entry) = new_release_cache {
            self.cache.release = Some(entry);
        }
        Ok(output)
    }
}

/// Offline lookahead true-peak limiting with zero-latency delay compensation.
///
/// Applies `gain_db` linearly and limits any 4x Annex 2 true peaks exceeding
/// `ceiling_dbtp` while compensating for the limiter's lookahead delay so the
/// output stays phase-aligned and identical in frame count to `samples`.
/// Returns the maximum gain reduction applied in dB (`>= 0.0`).
pub fn limit_true_peak_offline(
    samples: &mut [f64],
    sample_rate_hz: u32,
    channels: u8,
    gain_db: f64,
    ceiling_dbtp: f64,
    release_seconds: f64,
) -> Result<f64> {
    if !(1..=2).contains(&channels) {
        return Err(RenderError::RenderState(
            "offline limiter requires mono or stereo audio".into(),
        ));
    }
    if sample_rate_hz == 0 {
        return Err(RenderError::RenderState(
            "offline limiter requires a positive sample rate".into(),
        ));
    }
    let ch = usize::from(channels);
    if !samples.len().is_multiple_of(ch) {
        return Err(RenderError::RenderState(
            "offline limiter buffer length is not a multiple of channel count".into(),
        ));
    }
    if !gain_db.is_finite() {
        return Err(RenderError::Nonfinite(
            "offline limiter gain_db is not finite".into(),
        ));
    }
    if !ceiling_dbtp.is_finite() || !(-24.0..=0.0).contains(&ceiling_dbtp) {
        return Err(RenderError::Nonfinite(
            "offline limiter ceiling_dbtp must be finite and within [-24, 0] dBTP".into(),
        ));
    }
    if !release_seconds.is_finite() || !(0.001..=5.0).contains(&release_seconds) {
        return Err(RenderError::Nonfinite(
            "offline limiter release_seconds must be finite and within [0.001, 5] s".into(),
        ));
    }
    if samples.is_empty() {
        return Ok(0.0);
    }

    let drive = finite(10.0_f64.powf(gain_db / 20.0), "offline drive")?;
    let lookahead_frames = ((f64::from(sample_rate_hz) * 0.005).round() as u32)
        .clamp(MIN_LOOKAHEAD_FRAMES, MAX_LOOKAHEAD_FRAMES);
    let lookahead = lookahead_frames as usize;
    // `Limiter::process` uses `48_000.0` in its release time constant; scale
    // `release` proportionally so the physical release time holds at any rate.
    let scaled_release =
        (release_seconds * (f64::from(sample_rate_hz) / 48_000.0)).clamp(0.001, 5.0);
    let params = LimiterParams {
        gain: 0.0,
        ceiling: ceiling_dbtp,
        release: scaled_release,
    };

    let mut limiter = Limiter::new(channels, lookahead_frames)?;
    let total_frames = samples.len() / ch;
    let mut out = vec![0.0_f64; samples.len()];
    let mut max_gr_db = 0.0_f64;
    let mut driven = [0.0_f64; 2];

    for frame_idx in 0..(total_frames + lookahead) {
        if frame_idx < total_frames {
            let base = frame_idx * ch;
            for c in 0..ch {
                driven[c] = finite(
                    finite(samples[base + c], "offline input")? * drive,
                    "offline driven input",
                )?;
            }
        } else {
            driven = [0.0; 2];
        }
        let limited = limiter.process(&driven[..ch], params)?;
        if frame_idx >= lookahead {
            let out_base = (frame_idx - lookahead) * ch;
            out[out_base..(out_base + ch)].copy_from_slice(&limited[..ch]);
            max_gr_db = max_gr_db.max(limiter.reduction());
        }
    }

    samples.copy_from_slice(&out);
    Ok(max_gr_db)
}

fn finite(value: f64, context: &str) -> Result<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(RenderError::Nonfinite(format!(
            "limiter {context} is nonfinite"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(gain: f64) -> LimiterParams {
        LimiterParams {
            gain,
            ceiling: -1.0,
            release: 0.1,
        }
    }

    #[test]
    fn an_impulse_is_delayed_by_the_lookahead_and_held_at_the_ceiling() {
        let mut limiter = Limiter::new(1, 72).unwrap();
        let mut out = Vec::new();
        for n in 0..200 {
            out.push(
                limiter
                    .process(&[if n == 10 { 1.0 } else { 0.0 }], params(0.0))
                    .unwrap()[0],
            );
        }
        let ceiling = 10.0_f64.powf(-1.0 / 20.0);
        let peak = out.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
        let at = out.iter().position(|x| x.abs() == peak).unwrap();
        assert_eq!(at, 10 + 72);
        assert!(peak <= ceiling);
    }

    #[test]
    fn quiet_input_passes_unchanged_after_the_delay() {
        let mut limiter = Limiter::new(2, 12).unwrap();
        let input: Vec<[f64; 2]> = (0..64)
            .map(|n| [0.1 * (n as f64 * 0.3).sin(), -0.05])
            .collect();
        let out: Vec<[f64; 2]> = input
            .iter()
            .map(|frame| limiter.process(frame, params(0.0)).unwrap())
            .collect();
        for n in 12..64 {
            assert_eq!(out[n], input[n - 12]);
        }
    }

    #[test]
    fn reset_replays_from_silence() {
        let input: Vec<f64> = (0..400).map(|n| 0.9 * (n as f64 * 0.05).sin()).collect();
        let mut limiter = Limiter::new(1, 72).unwrap();
        let run = |limiter: &mut Limiter| -> Vec<u64> {
            input
                .iter()
                .map(|x| limiter.process(&[*x], params(6.0)).unwrap()[0].to_bits())
                .collect()
        };
        let first = run(&mut limiter);
        limiter.reset();
        assert_eq!(limiter.reduction(), 0.0);
        assert_eq!(run(&mut limiter), first);
    }

    #[test]
    fn layouts_and_parameters_are_checked() {
        assert!(Limiter::new(3, 72).is_err());
        assert!(Limiter::new(1, 11).is_err());
        assert!(Limiter::new(1, 481).is_err());
        let mut limiter = Limiter::new(1, 72).unwrap();
        assert!(limiter.process(&[0.0], params(25.0)).is_err());
        assert!(limiter.process(&[0.0, 0.0], params(0.0)).is_err());
    }

    #[test]
    fn sliding_window_bound_is_bit_identical_to_linear_scan_across_all_regimes() {
        let mut rng = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for lookahead in [12_u32, 13, 14, 23, 72, 480] {
            let mut limiter = Limiter::new(1, lookahead).unwrap();
            let mut ref_detections: VecDeque<Detection> = VecDeque::new();
            let total = usize::try_from(lookahead).unwrap() * 6 + 200;

            for k in 0..total as u64 {
                let mode = (k / 150) % 7;
                let detection = match mode {
                    // Dense random detections every frame.
                    0 => {
                        let u = (next_u64() >> 11) as f64 / ((1_u64 << 53) as f64);
                        Some(Detection {
                            frame: k,
                            required: (0.05 + 0.94 * u).min(1.0 - f64::EPSILON),
                        })
                    }
                    // Near-1.0 ULP stress (exercises Sterbenz & tie-breaking).
                    1 => {
                        let ulps = (next_u64() % 16) + 1;
                        Some(Detection {
                            frame: k,
                            required: 1.0 - (ulps as f64) * (f64::EPSILON / 2.0),
                        })
                    }
                    // Monotonic decreasing required (strictly steeper every frame).
                    2 => Some(Detection {
                        frame: k,
                        required: 0.95 - ((k % 150) as f64) * 0.005,
                    }),
                    // Monotonic increasing required (strictly shallower every frame).
                    3 => Some(Detection {
                        frame: k,
                        required: 0.1 + ((k % 150) as f64) * 0.005,
                    }),
                    // Equal required with periodic spikes.
                    4 => Some(Detection {
                        frame: k,
                        required: if k % 17 == 0 { 0.25 } else { 0.5 },
                    }),
                    // Quiet gap (empty blocks -> suffix_active == false).
                    5 => None,
                    // Sparse random bursts.
                    _ => {
                        if next_u64() % 5 == 0 {
                            let u = (next_u64() >> 11) as f64 / ((1_u64 << 53) as f64);
                            Some(Detection {
                                frame: k,
                                required: 0.01 + 0.98 * u,
                            })
                        } else {
                            None
                        }
                    }
                };

                if let Some(d) = detection {
                    ref_detections.push_back(d);
                }
                while ref_detections
                    .front()
                    .is_some_and(|d| d.frame + u64::from(lookahead) < k)
                {
                    ref_detections.pop_front();
                }
                let expected = ref_detections
                    .iter()
                    .fold(1.0_f64, |gain, d| gain.min(limiter.bound(*d, k)));
                let actual = limiter.update_required_bound(k, detection);
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "lookahead={lookahead} frame={k} mode={mode}: actual={actual:?} expected={expected:?}"
                );
            }
        }
    }

    #[test]
    fn nonfinite_input_or_bad_param_rolls_back_all_limiter_state() {
        let mut limiter = Limiter::new(2, 72).unwrap();
        let valid = params(6.0);
        for n in 0..120 {
            let x = 0.85 * ((n as f64) * 0.19).sin();
            limiter.process(&[x, -x * 0.7], valid).unwrap();
        }
        let before = limiter.clone();
        assert!(limiter.process(&[f64::NAN, 0.0], valid).is_err());
        assert!(limiter.process(&[0.0, f64::INFINITY], valid).is_err());
        assert!(limiter.process(&[f64::MAX, 0.0], valid).is_err());
        assert!(limiter
            .process(
                &[0.1, 0.1],
                LimiterParams {
                    gain: 25.0,
                    ..valid
                }
            )
            .is_err());
        assert!(limiter
            .process(
                &[0.1, 0.1],
                LimiterParams {
                    ceiling: 0.5,
                    ..valid
                }
            )
            .is_err());
        assert!(limiter
            .process(
                &[0.1, 0.1],
                LimiterParams {
                    release: 0.0,
                    ..valid
                }
            )
            .is_err());
        assert_eq!(limiter.frame, before.frame);
        assert_eq!(limiter.gain.to_bits(), before.gain.to_bits());
        assert_eq!(limiter.curr_block.len(), before.curr_block.len());
        assert_eq!(limiter.cache.gain, before.cache.gain);
        assert_eq!(limiter.cache.ceiling, before.cache.ceiling);
        assert_eq!(limiter.cache.release, before.cache.release);

        // Next valid frames match the untouched clone bit-for-bit.
        let mut control = before;
        for n in 120..260 {
            let x = 0.9 * ((n as f64) * 0.13).cos();
            let a = limiter.process(&[x, x * 0.5], valid).unwrap();
            let b = control.process(&[x, x * 0.5], valid).unwrap();
            assert_eq!(a[0].to_bits(), b[0].to_bits());
            assert_eq!(a[1].to_bits(), b[1].to_bits());
        }
    }

    #[test]
    fn offline_limiter_compensates_lookahead_and_enforces_true_peak_ceiling() {
        // 1) Impulse alignment: peak stays at exact input frame 10 (0 latency shift).
        let mut imp = vec![0.0_f64; 200];
        imp[10] = 1.0;
        let gr = limit_true_peak_offline(&mut imp, 48_000, 1, 0.0, -1.0, 0.08).unwrap();
        let ceiling = 10.0_f64.powf(-1.0 / 20.0);
        let peak = imp.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
        let peak_idx = imp.iter().position(|x| x.abs() == peak).unwrap();
        assert_eq!(peak_idx, 10, "lookahead delay must be fully compensated");
        assert!(peak <= ceiling + 1e-12);
        assert!(gr > 0.9);

        // 2) Hot stereo signal stays strictly under -1.0 dBTP when checked by Analyzer.
        let mut hot = Vec::with_capacity(4800 * 2);
        for n in 0..4800 {
            let t = n as f64 / 48_000.0;
            let s = 0.8 * (2.0 * std::f64::consts::PI * 997.0 * t).sin();
            hot.push(s);
            hot.push(s * 0.9);
        }
        let gr_hot = limit_true_peak_offline(&mut hot, 48_000, 2, 6.0, -1.0, 0.08).unwrap();
        assert!(gr_hot > 3.0);
        let mut analyzer = crate::production_analysis::Analyzer::new(48_000, 2).unwrap();
        for frame in hot.as_chunks::<2>().0 {
            analyzer.push_frame(frame).unwrap();
        }
        let rep = analyzer.finish().unwrap();
        let tp = rep.true_peak.value.unwrap();
        assert!(tp <= -0.99, "expected true peak <= -1.0 dBTP, got {tp}");

        // 3) Quiet signal below ceiling incurs zero gain reduction.
        let mut quiet = vec![0.05_f64; 512 * 2];
        let gr_quiet = limit_true_peak_offline(&mut quiet, 48_000, 2, 6.0, -1.0, 0.08).unwrap();
        assert_eq!(gr_quiet, 0.0);
        let expected = 0.05 * 10.0_f64.powf(6.0 / 20.0);
        assert!((quiet[256] - expected).abs() < 1e-12);
    }
}
