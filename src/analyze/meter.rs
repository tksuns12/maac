//! Streaming per-source measurement in 100 ms blocks.
//!
//! Every source is measured on one block grid that starts at the first
//! rendered frame, so block `i` of any source covers the same frames as block
//! `i` of the project output. Each section also adds up its exact frames.
//! Loudness, the floor and activity come from the blocks that lie wholly
//! inside a section; everything that adds up frames, such as peaks, mean
//! squares and band energy, comes from the exact frames. Neither takes in
//! the start of the next section.

use crate::production_analysis::{integrated, k_weighting, loudness, Biquad, Interpolator};

use super::image::Spectrogram;
use super::notes::FrameValues;
use super::{round2, round3, Measures, Position, PositionMap, Stereo, BAND_CENTERS_HZ};

/// Samples at or beyond full scale clip when encoded as PCM.
const CLIP_LEVEL: f64 = 1.0;
/// A block is active when its mean square exceeds -60 dBFS.
const ACTIVE_MEAN_SQUARE: f64 = 1e-6;
/// Reported instead of minus infinity for an exact zero.
const FLOOR_DB: f64 = -120.0;
/// Like the BS.1770 absolute gate, blocks at or below -70 LUFS do not count
/// toward the floor or the block range.
const GATE_LUFS: f64 = -70.0;
/// The floor is the quietest tenth of the gated blocks, and needs at least
/// one second of them.
const FLOOR_FRACTION: f64 = 0.1;
const FLOOR_MIN_BLOCKS: usize = 10;
/// The block range runs from the floor percentile to this one.
const RANGE_HIGH: f64 = 0.95;
/// Low-end stereo check cutoff frequency (4th-order Butterworth LPF, 24 dB/oct).
const LOW_END_CUTOFF_HZ: f64 = 120.0;
/// Low-end energy must exceed -45 dBFS and sit within 24 dB of broadband RMS
/// before low-end stereo ratios are reported (prevents high-only filter bleed).
const LOW_END_MIN_MEAN_SQUARE: f64 = 3.1622776601683795e-5; // -45 dBFS
const LOW_END_MIN_SHARE_OF_RMS: f64 = 3.981071705534973e-3; // -24 dB

#[derive(Clone, Debug, Default)]
pub(super) struct Block {
    pub start: u64,
    pub frames: u64,
    /// Sum over channels and frames of the squared K-weighted sample.
    pub k: f64,
    pub sq: [f64; 2],
    pub lr: f64,
    /// Low-pass filtered (<120 Hz) squared and cross sums (populated on stereo output).
    pub low_sq: [f64; 2],
    pub low_lr: f64,
    pub peak: f64,
    pub true_peak: f64,
    pub clipped: u64,
    pub first_clip: Option<u64>,
    pub bands: [f64; 10],
}

/// A one-octave constant-peak-gain band-pass biquad (RBJ), direct form I.
#[derive(Clone, Copy)]
struct Band {
    b: [f64; 3],
    a: [f64; 3],
    z: [f64; 4],
}

impl Band {
    fn new(center: f64, rate: u32) -> Option<Self> {
        let nyquist = f64::from(rate) / 2.0;
        if center * std::f64::consts::SQRT_2 >= nyquist {
            return None;
        }
        let w0 = 2.0 * std::f64::consts::PI * center / f64::from(rate);
        let alpha = w0.sin() * (std::f64::consts::LN_2 / 2.0 * w0 / w0.sin()).sinh();
        let a0 = 1.0 + alpha;
        Some(Self {
            b: [alpha / a0, 0.0, -alpha / a0],
            a: [1.0, -2.0 * w0.cos() / a0, (1.0 - alpha) / a0],
            z: [0.0; 4],
        })
    }

    fn process(&mut self, x: f64) -> f64 {
        let [x1, x2, y1, y2] = self.z;
        let y = self.b[0] * x + self.b[1] * x1 + self.b[2] * x2 - self.a[1] * y1 - self.a[2] * y2;
        self.z = [x, x1, y, y1];
        y
    }

    #[inline]
    fn is_zero(&self) -> bool {
        self.z.iter().all(|&v| v == 0.0)
    }
}

/// Cascaded 4th-order Butterworth low-pass filter (two 2nd-order biquad stages,
/// 24 dB/oct) for measuring low-end (<120 Hz) stereo spread on the project output.
#[derive(Clone, Copy)]
struct LowPass4 {
    b: [f64; 3],
    a: [f64; 3],
    z1: [f64; 4],
    z2: [f64; 4],
}

impl LowPass4 {
    fn new(cutoff_hz: f64, rate: u32) -> Option<Self> {
        let nyquist = f64::from(rate) / 2.0;
        if cutoff_hz <= 0.0 || cutoff_hz >= nyquist {
            return None;
        }
        let w0 = 2.0 * std::f64::consts::PI * cutoff_hz / f64::from(rate);
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let b1 = (1.0 - cos_w0) / a0;
        Some(Self {
            b: [b1 / 2.0, b1, b1 / 2.0],
            a: [1.0, -2.0 * cos_w0 / a0, (1.0 - alpha) / a0],
            z1: [0.0; 4],
            z2: [0.0; 4],
        })
    }

    #[inline]
    fn process_stage(b: [f64; 3], a: [f64; 3], z: &mut [f64; 4], x: f64) -> f64 {
        let [x1, x2, y1, y2] = *z;
        let y = b[0] * x + b[1] * x1 + b[2] * x2 - a[1] * y1 - a[2] * y2;
        *z = [x, x1, y, y1];
        y
    }

    fn process(&mut self, x: f64) -> f64 {
        let y1 = Self::process_stage(self.b, self.a, &mut self.z1, x);
        Self::process_stage(self.b, self.a, &mut self.z2, y1)
    }

    #[inline]
    fn is_zero(&self) -> bool {
        self.z1.iter().all(|&v| v == 0.0) && self.z2.iter().all(|&v| v == 0.0)
    }
}

/// Which octave bands exist below the Nyquist frequency at `rate`.
pub(super) fn available_bands(rate: u32) -> [bool; 10] {
    BAND_CENTERS_HZ.map(|center| Band::new(center, rate).is_some())
}

pub(super) struct SourceMeter {
    channels: usize,
    hop: u64,
    k: Vec<[Biquad; 2]>,
    bands: Vec<[Option<Band>; 10]>,
    low_pass: Option<[LowPass4; 2]>,
    interpolator: Interpolator,
    silent_state: bool,
    zero_input_streak: u32,
    zero_k_streak: u32,
    current: Block,
    blocks: Vec<Block>,
    /// Each section's exact frames.
    sections: Vec<Block>,
    frame: u64,
    spectrogram: Option<Spectrogram>,
    error: Option<String>,
}

impl SourceMeter {
    pub fn new(rate: u32, channels: u8, hop: u64, spectrogram: Option<Spectrogram>) -> Self {
        let channels = usize::from(channels);
        Self {
            channels,
            hop,
            k: (0..channels).map(|_| k_weighting(rate)).collect(),
            bands: (0..channels)
                .map(|_| BAND_CENTERS_HZ.map(|center| Band::new(center, rate)))
                .collect(),
            low_pass: None,
            interpolator: Interpolator::default(),
            silent_state: true,
            zero_input_streak: 12,
            zero_k_streak: 2,
            current: Block::default(),
            blocks: Vec::new(),
            sections: Vec::new(),
            frame: 0,
            spectrogram,
            error: None,
        }
    }

    /// Enable <120 Hz stereo spread tracking on a stereo project output meter.
    pub fn with_low_end_stereo(mut self, rate: u32) -> Self {
        if self.channels == 2 {
            if let Some(lp) = LowPass4::new(LOW_END_CUTOFF_HZ, rate) {
                self.low_pass = Some([lp, lp]);
            }
        }
        self
    }

    /// Add up the exact frames of `count` sections, as [`push`](Self::push)
    /// names them.
    pub fn with_sections(mut self, count: usize) -> Self {
        self.sections = vec![Block::default(); count];
        self
    }

    /// Count frames from `frame` instead of 0, so block starts are positions
    /// in the piece when only a window is measured.
    pub fn starting_at(mut self, frame: u64) -> Self {
        self.frame = frame;
        self
    }

    /// Measure one frame, which lies in `sections`, and return what it adds
    /// to a note window.
    pub fn push(&mut self, frame: &[f64], sections: &[usize]) -> FrameValues {
        let mut values = FrameValues::default();
        if frame.len() != self.channels {
            self.error
                .get_or_insert_with(|| "rendered port changed its channel count".into());
            return values;
        }
        let exact_zero = frame.iter().all(|&x| x.to_bits() == 0);
        if self.silent_state && exact_zero {
            if let Some(spectrogram) = &mut self.spectrogram {
                spectrogram.push(0.0);
            }
            if self.current.frames == 0 {
                self.current.start = self.frame;
            }
            self.current.frames += 1;
            for &section in sections {
                let sec = &mut self.sections[section];
                if sec.frames == 0 {
                    sec.start = self.frame;
                }
                sec.frames += 1;
            }
            self.frame += 1;
            if self.current.frames == self.hop {
                let next = Block {
                    start: self.frame,
                    ..Block::default()
                };
                self.blocks.push(std::mem::replace(&mut self.current, next));
            }
            return values;
        }
        if !exact_zero {
            self.silent_state = false;
            self.zero_input_streak = 0;
            self.zero_k_streak = 0;
        }
        let mut input = [0.0; 2];
        let mut this = Block {
            start: self.frame,
            frames: 1,
            ..Block::default()
        };
        let mut all_k_zero = true;
        let mut all_bands_zero = true;
        for (c, &x) in frame.iter().enumerate() {
            input[c] = x;
            let magnitude = x.abs();
            this.peak = this.peak.max(magnitude);
            if magnitude >= CLIP_LEVEL {
                this.clipped += 1;
                this.first_clip.get_or_insert(self.frame);
            }
            this.sq[c] += x * x;
            if !(exact_zero && self.zero_k_streak >= 2) {
                let [shelf, pass] = &mut self.k[c];
                match shelf
                    .process(x)
                    .and_then(|y_shelf| pass.process(y_shelf).map(|y_pass| (y_shelf, y_pass)))
                {
                    Ok((y_shelf, y_pass)) => {
                        this.k += y_pass * y_pass;
                        if y_shelf != 0.0 || y_pass != 0.0 {
                            all_k_zero = false;
                        }
                    }
                    Err(failure) => {
                        all_k_zero = false;
                        self.error.get_or_insert(failure.message);
                    }
                }
            }
            for (energy, band) in this.bands.iter_mut().zip(self.bands[c].iter_mut()) {
                if let Some(band) = band {
                    if exact_zero && band.is_zero() {
                        continue;
                    }
                    let y = band.process(x);
                    *energy += y * y;
                    if !band.is_zero() {
                        all_bands_zero = false;
                    }
                }
            }
        }
        if self.channels == 2 {
            this.lr += frame[0] * frame[1];
            if let Some([lp_l, lp_r]) = &mut self.low_pass {
                if !(exact_zero && lp_l.is_zero() && lp_r.is_zero()) {
                    let yl = lp_l.process(frame[0]);
                    let yr = lp_r.process(frame[1]);
                    this.low_sq[0] += yl * yl;
                    this.low_sq[1] += yr * yr;
                    this.low_lr += yl * yr;
                    if !lp_l.is_zero() || !lp_r.is_zero() {
                        all_bands_zero = false;
                    }
                }
            }
        }
        if !(exact_zero && self.zero_input_streak >= 12) {
            match self.interpolator.push(input, self.channels) {
                Ok(outputs) => {
                    for output in outputs {
                        for value in output.iter().take(self.channels) {
                            this.true_peak = this.true_peak.max(value.abs());
                        }
                    }
                }
                Err(failure) => {
                    self.error.get_or_insert(failure.message);
                }
            }
        }
        if exact_zero {
            self.zero_input_streak = self.zero_input_streak.saturating_add(1);
            if all_k_zero {
                self.zero_k_streak = self.zero_k_streak.saturating_add(1);
            } else {
                self.zero_k_streak = 0;
            }
            if self.zero_input_streak >= 12 && self.zero_k_streak >= 2 && all_bands_zero {
                self.silent_state = true;
            }
        }
        values.k = this.k;
        values.bands = this.bands;
        values.mono = frame.iter().sum::<f64>() / self.channels as f64;
        if let Some(spectrogram) = &mut self.spectrogram {
            spectrogram.push(values.mono);
        }
        self.current.add(&this);
        for &section in sections {
            self.sections[section].add(&this);
        }
        self.frame += 1;
        if self.current.frames == self.hop {
            let next = Block {
                start: self.frame,
                ..Block::default()
            };
            self.blocks.push(std::mem::replace(&mut self.current, next));
        }
        values
    }

    /// Measure a contiguous batch of frames packed as `frames * self.channels`,
    /// writing each frame's `FrameValues` into `out_values`.
    pub fn push_batch(
        &mut self,
        samples: &[f64],
        start_frame: u64,
        section_bounds: &[(usize, u64, u64)],
        out_values: &mut Vec<FrameValues>,
    ) {
        let frame_count = samples.len() / self.channels;
        out_values.clear();
        out_values.reserve(frame_count);
        if frame_count == 0 {
            return;
        }
        let end_frame = start_frame + frame_count as u64;
        let mut relevant: Vec<(usize, u64, u64)> = Vec::new();
        for &(sec_idx, s_start, s_end) in section_bounds {
            if s_start >= end_frame {
                break;
            }
            if s_end > start_frame {
                relevant.push((sec_idx, s_start, s_end));
            }
        }
        if relevant.is_empty() {
            for frame in samples.chunks_exact(self.channels) {
                out_values.push(self.push(frame, &[]));
            }
            return;
        }
        if relevant
            .iter()
            .all(|&(_, s_start, s_end)| s_start <= start_frame && s_end >= end_frame)
        {
            let active: Vec<usize> = relevant.iter().map(|&(idx, _, _)| idx).collect();
            for frame in samples.chunks_exact(self.channels) {
                out_values.push(self.push(frame, &active));
            }
            return;
        }
        let mut active: Vec<usize> = Vec::with_capacity(relevant.len());
        let mut next = 0usize;
        for (offset, frame) in samples.chunks_exact(self.channels).enumerate() {
            let f = start_frame + offset as u64;
            while next < relevant.len() && relevant[next].1 <= f {
                active.push(relevant[next].0);
                next += 1;
            }
            active.retain(|&idx| {
                relevant
                    .iter()
                    .find(|&&(r_idx, _, _)| r_idx == idx)
                    .is_some_and(|&(_, _, s_end)| f < s_end)
            });
            out_values.push(self.push(frame, &active));
        }
    }

    /// Flush the true-peak interpolator into the last block and into
    /// `sections`, those of the last frame. Returns the blocks, each
    /// section's exact frames, and the spectrogram.
    #[allow(clippy::type_complexity)]
    pub fn finish(
        mut self,
        sections: &[usize],
    ) -> Result<(Vec<Block>, Vec<Block>, Option<Spectrogram>), String> {
        let mut flushed = 0.0_f64;
        for _ in 0..11 {
            match self.interpolator.push([0.0; 2], self.channels) {
                Ok(outputs) => {
                    for output in outputs {
                        for value in output.iter().take(self.channels) {
                            flushed = flushed.max(value.abs());
                        }
                    }
                }
                Err(failure) => {
                    self.error.get_or_insert(failure.message);
                }
            }
        }
        if let Some(error) = self.error {
            return Err(error);
        }
        if self.current.frames > 0 {
            self.blocks.push(self.current);
        }
        if let Some(last) = self.blocks.last_mut() {
            last.true_peak = last.true_peak.max(flushed);
        }
        for &section in sections {
            let section = &mut self.sections[section];
            section.true_peak = section.true_peak.max(flushed);
        }
        let spectrogram = self.spectrogram.map(Spectrogram::finish);
        Ok((self.blocks, self.sections, spectrogram))
    }
}

impl Block {
    /// Add `other`, which comes after every frame already added.
    pub(super) fn add(&mut self, other: &Block) {
        if self.frames == 0 {
            self.start = other.start;
        }
        self.frames += other.frames;
        self.k += other.k;
        for (total, value) in self.sq.iter_mut().zip(other.sq) {
            *total += value;
        }
        self.lr += other.lr;
        for (total, value) in self.low_sq.iter_mut().zip(other.low_sq) {
            *total += value;
        }
        self.low_lr += other.low_lr;
        self.peak = self.peak.max(other.peak);
        self.true_peak = self.true_peak.max(other.true_peak);
        self.clipped += other.clipped;
        self.first_clip = self.first_clip.or(other.first_clip);
        for (total, value) in self.bands.iter_mut().zip(other.bands) {
            *total += value;
        }
    }

    /// `blocks` added up.
    pub(super) fn total(blocks: &[Block]) -> Block {
        let mut total = Block::default();
        for block in blocks {
            total.add(block);
        }
        total
    }

    /// BS.1770 energy: K-weighted mean square summed over channels.
    fn energy(&self) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            self.k / self.frames as f64
        }
    }
}

/// The full blocks above the gate, as (index, loudness), quietest first; ties
/// keep block order.
fn gated(blocks: &[Block], hop: u64) -> Vec<(usize, f64)> {
    let mut gated: Vec<(usize, f64)> = blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| block.frames == hop && block.energy() > 0.0)
        .filter_map(|(index, block)| loudness(block.energy()).ok().map(|l| (index, l)))
        .filter(|(_, loudness)| *loudness > GATE_LUFS)
        .collect();
    gated.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
    gated
}

/// The nearest-rank percentile `p` of ascending `values`.
fn percentile(values: &[(usize, f64)], p: f64) -> f64 {
    let rank = (p * values.len() as f64).ceil() as usize;
    values[rank.clamp(1, values.len()) - 1].1
}

/// The indices of the quietest tenth of the gated blocks, in block order, or
/// `None` with fewer than [`FLOOR_MIN_BLOCKS`] gated blocks.
pub(super) fn floor_blocks(blocks: &[Block], hop: u64) -> Option<Vec<usize>> {
    let gated = gated(blocks, hop);
    if gated.len() < FLOOR_MIN_BLOCKS {
        return None;
    }
    let count = (FLOOR_FRACTION * gated.len() as f64).ceil() as usize;
    let mut floor: Vec<usize> = gated[..count].iter().map(|(index, _)| *index).collect();
    floor.sort_unstable();
    Some(floor)
}

/// The mean BS.1770 energy of `floor`'s blocks, per channel.
pub(super) fn floor_energy(blocks: &[Block], floor: &[usize], channels: u8) -> f64 {
    floor.iter().map(|&i| blocks[i].energy()).sum::<f64>()
        / floor.len() as f64
        / f64::from(channels)
}

/// Loudness of a BS.1770 energy, if it is positive.
pub(super) fn loudness_of(energy: f64) -> Option<f64> {
    (energy > 0.0).then(|| loudness(energy).ok()).flatten()
}

/// The loudness of `floor`'s blocks taken together.
pub(super) fn floor_loudness(blocks: &[Block], floor: &[usize]) -> Option<f64> {
    let energy = floor.iter().map(|&i| blocks[i].energy()).sum::<f64>() / floor.len() as f64;
    loudness(energy).ok()
}

/// How far block loudness spreads, from the floor percentile to the 95th, in
/// LU; `None` with too few gated blocks.
pub(super) fn block_range_lu(blocks: &[Block], hop: u64) -> Option<f64> {
    let gated = gated(blocks, hop);
    (gated.len() >= FLOOR_MIN_BLOCKS)
        .then(|| percentile(&gated, RANGE_HIGH) - percentile(&gated, FLOOR_FRACTION))
}

/// The fraction of full blocks above the gate.
pub(super) fn presence(blocks: &[Block], hop: u64) -> f64 {
    let full = blocks.iter().filter(|block| block.frames == hop).count();
    if full == 0 {
        0.0
    } else {
        gated(blocks, hop).len() as f64 / full as f64
    }
}

/// Octave-band energy summed over `indices`, per channel.
pub(super) fn band_energy(blocks: &[Block], indices: &[usize], channels: u8) -> [f64; 10] {
    let mut bands = [0.0; 10];
    for &index in indices {
        for (total, value) in bands.iter_mut().zip(blocks[index].bands) {
            *total += value;
        }
    }
    bands.map(|value| value / f64::from(channels))
}

pub(super) fn db_power(ratio: f64) -> f64 {
    if ratio > 0.0 {
        10.0 * ratio.log10()
    } else {
        FLOOR_DB
    }
}

fn db_amplitude(amplitude: f64) -> Option<f64> {
    (amplitude > 0.0).then(|| 20.0 * amplitude.log10())
}

/// Measure a span: `blocks` on the common grid for loudness, the floor and
/// activity, and `sums`, the span's exact frames, for the rest. `output` is
/// the project output's exact frames over the same span, for band shares.
#[allow(clippy::too_many_arguments)]
pub(super) fn measures(
    blocks: &[Block],
    sums: &Block,
    channels: u8,
    rate: u32,
    hop: u64,
    available: [bool; 10],
    output: Option<&Block>,
    positions: &PositionMap<'_>,
) -> Measures {
    let channels_f = f64::from(channels);
    let Block {
        sq,
        lr,
        low_sq,
        low_lr,
        bands,
        peak,
        clipped,
        first_clip,
        ..
    } = *sums;
    let true_peak = sums.true_peak.max(peak);
    let mean_square = if sums.frames == 0 {
        0.0
    } else {
        (sq[0] + sq[1]) / (sums.frames as f64 * channels_f)
    };
    let rms_dbfs = (mean_square > 0.0).then(|| db_power(mean_square));
    let sample_peak_dbfs = db_amplitude(peak);

    // 400 ms momentary blocks are four consecutive full 100 ms blocks; 3 s
    // short-term windows are thirty.
    let full = |window: &[Block]| window.iter().all(|block| block.frames == hop);
    let energy = |window: &[Block]| {
        let n: u64 = window.iter().map(|block| block.frames).sum();
        window.iter().map(|block| block.k).sum::<f64>() / n as f64
    };
    let momentary: Vec<f64> = blocks
        .windows(4)
        .filter(|window| full(window))
        .map(energy)
        .collect();
    // Like the BS.1770 absolute gate, nothing below -70 LUFS is reported.
    let max_loudness = |energies: &mut dyn Iterator<Item = f64>| {
        energies
            .filter(|energy| *energy > 0.0)
            .filter_map(|energy| loudness(energy).ok())
            .reduce(f64::max)
            .filter(|value| *value > -70.0)
    };
    let max_momentary = max_loudness(&mut momentary.iter().copied());
    let max_short_term =
        max_loudness(&mut blocks.windows(30).filter(|window| full(window)).map(energy));
    let integrated_lufs = integrated(&momentary, blocks.iter().all(|block| block.peak == 0.0))
        .ok()
        .and_then(|measurement| measurement.value);

    let band_total: f64 = bands.iter().sum();
    let bands_db = (0..10)
        .map(|b| {
            (available[b] && band_total > 0.0).then(|| round2(db_power(bands[b] / band_total)))
        })
        .collect();
    let master_share = output.map(|output| {
        let totals = output.bands;
        (0..10)
            .map(|b| (available[b] && totals[b] > 0.0).then(|| round3(bands[b] / totals[b])))
            .collect()
    });

    let floor = floor_blocks(blocks, hop);
    let floor_lufs = floor
        .as_ref()
        .and_then(|floor| floor_loudness(blocks, floor));
    let floor_bands_db = floor.as_ref().map(|floor| {
        let bands = band_energy(blocks, floor, channels);
        let total: f64 = bands.iter().sum();
        (0..10)
            .map(|b| (available[b] && total > 0.0).then(|| round2(db_power(bands[b] / total))))
            .collect()
    });

    let stereo = (channels == 2).then(|| {
        let (l, r) = (sq[0], sq[1]);
        let mid = (l + r + 2.0 * lr) / 4.0;
        let side = (l + r - 2.0 * lr) / 4.0;
        let low_mean_sq = if sums.frames == 0 {
            0.0
        } else {
            (low_sq[0] + low_sq[1]) / (sums.frames as f64 * 2.0)
        };
        let low_present = low_mean_sq >= LOW_END_MIN_MEAN_SQUARE
            && mean_square > 0.0
            && (low_mean_sq / mean_square) >= LOW_END_MIN_SHARE_OF_RMS;
        let (low_side_to_mid_db, low_correlation) = if low_present {
            let (ll, rr) = (low_sq[0], low_sq[1]);
            let l_mid = (ll + rr + 2.0 * low_lr) / 4.0;
            let l_side = (ll + rr - 2.0 * low_lr) / 4.0;
            let s_to_m = if l_mid > 0.0 {
                Some(round2(db_power(l_side.max(0.0) / l_mid)))
            } else if l_side > 0.0 {
                Some(120.0)
            } else {
                None
            };
            let corr = (ll > 0.0 && rr > 0.0).then(|| round3(low_lr / (ll * rr).sqrt()));
            (s_to_m, corr)
        } else {
            (None, None)
        };
        Stereo {
            balance_db: (l > 0.0 && r > 0.0).then(|| round2(db_power(l / r))),
            correlation: (l > 0.0 && r > 0.0).then(|| round3(lr / (l * r).sqrt())),
            side_to_mid_db: (mid > 0.0).then(|| round2(db_power(side.max(0.0) / mid))),
            mono_loss_db: (l + r > 0.0).then(|| round2(db_power(mid.max(0.0) / ((l + r) / 2.0)))),
            low_side_to_mid_db,
            low_correlation,
        }
    });

    let active: Vec<bool> = blocks
        .iter()
        .map(|block| {
            block.frames > 0
                && (block.sq[0] + block.sq[1]) / (block.frames as f64 * channels_f)
                    > ACTIVE_MEAN_SQUARE
        })
        .collect();
    let block_seconds = hop as f64 / f64::from(rate);
    let total_seconds =
        blocks.iter().map(|block| block.frames).sum::<u64>() as f64 / f64::from(rate);
    let (leading, trailing) = match (
        active.iter().position(|&a| a),
        active.iter().rposition(|&a| a),
    ) {
        (Some(first), Some(last)) => (
            first as f64 * block_seconds,
            (active.len() - 1 - last) as f64 * block_seconds,
        ),
        _ => (total_seconds, total_seconds),
    };

    Measures {
        integrated_lufs: integrated_lufs.map(round2),
        max_momentary_lufs: max_momentary.map(round2),
        max_short_term_lufs: max_short_term.map(round2),
        rms_dbfs: rms_dbfs.map(round2),
        crest_db: sample_peak_dbfs
            .zip(rms_dbfs)
            .map(|(peak, rms)| round2(peak - rms)),
        sample_peak_dbfs: sample_peak_dbfs.map(round2),
        true_peak_dbtp: db_amplitude(true_peak).map(round2),
        clipped_samples: clipped,
        first_clip: first_clip.map(|frame| positions.at(frame)),
        bands_db,
        master_share,
        floor_lufs: floor_lufs.map(round2),
        block_range_lu: block_range_lu(blocks, hop).map(round2),
        floor_bands_db,
        beat_dip_db: None,
        stereo,
        notes: None,
        lead: None,
        dynamics: None,
        active_fraction: if active.is_empty() {
            0.0
        } else {
            round3(active.iter().filter(|&&a| a).count() as f64 / active.len() as f64)
        },
        leading_silence_s: round2(leading.min(total_seconds)),
        trailing_silence_s: round2(trailing.min(total_seconds)),
    }
}

impl Measures {
    pub(super) fn is_active(&self) -> bool {
        self.active_fraction > 0.0
    }
}

impl Position {
    pub(super) fn seconds_of(frame: u64, rate: u32) -> f64 {
        round3(frame as f64 / f64::from(rate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ReferenceMeter {
        channels: usize,
        hop: u64,
        k: Vec<[Biquad; 2]>,
        bands: Vec<[Option<Band>; 10]>,
        interpolator: Interpolator,
        current: Block,
        blocks: Vec<Block>,
        sections: Vec<Block>,
        frame: u64,
    }

    impl ReferenceMeter {
        fn new(rate: u32, channels: u8, hop: u64, section_count: usize) -> Self {
            let channels = usize::from(channels);
            Self {
                channels,
                hop,
                k: (0..channels).map(|_| k_weighting(rate)).collect(),
                bands: (0..channels)
                    .map(|_| BAND_CENTERS_HZ.map(|center| Band::new(center, rate)))
                    .collect(),
                interpolator: Interpolator::default(),
                current: Block::default(),
                blocks: Vec::new(),
                sections: vec![Block::default(); section_count],
                frame: 0,
            }
        }

        fn push(&mut self, frame: &[f64], sections: &[usize]) -> FrameValues {
            let mut input = [0.0; 2];
            let mut this = Block {
                start: self.frame,
                frames: 1,
                ..Block::default()
            };
            for (c, &x) in frame.iter().enumerate() {
                input[c] = x;
                let magnitude = x.abs();
                this.peak = this.peak.max(magnitude);
                if magnitude >= CLIP_LEVEL {
                    this.clipped += 1;
                    this.first_clip.get_or_insert(self.frame);
                }
                this.sq[c] += x * x;
                let [shelf, pass] = &mut self.k[c];
                let y = shelf.process(x).and_then(|v| pass.process(v)).unwrap();
                this.k += y * y;
                for (energy, band) in this.bands.iter_mut().zip(self.bands[c].iter_mut()) {
                    if let Some(band) = band {
                        let y = band.process(x);
                        *energy += y * y;
                    }
                }
            }
            if self.channels == 2 {
                this.lr += frame[0] * frame[1];
            }
            for output in self.interpolator.push(input, self.channels).unwrap() {
                for value in output.iter().take(self.channels) {
                    this.true_peak = this.true_peak.max(value.abs());
                }
            }
            let values = FrameValues {
                k: this.k,
                bands: this.bands,
                mono: frame.iter().sum::<f64>() / self.channels as f64,
            };
            self.current.add(&this);
            for &section in sections {
                self.sections[section].add(&this);
            }
            self.frame += 1;
            if self.current.frames == self.hop {
                let next = Block {
                    start: self.frame,
                    ..Block::default()
                };
                self.blocks.push(std::mem::replace(&mut self.current, next));
            }
            values
        }

        fn finish(mut self, sections: &[usize]) -> (Vec<Block>, Vec<Block>) {
            let mut flushed = 0.0_f64;
            for _ in 0..11 {
                for output in self.interpolator.push([0.0; 2], self.channels).unwrap() {
                    for value in output.iter().take(self.channels) {
                        flushed = flushed.max(value.abs());
                    }
                }
            }
            if self.current.frames > 0 {
                self.blocks.push(self.current);
            }
            if let Some(last) = self.blocks.last_mut() {
                last.true_peak = last.true_peak.max(flushed);
            }
            for &section in sections {
                self.sections[section].true_peak = self.sections[section].true_peak.max(flushed);
            }
            (self.blocks, self.sections)
        }
    }

    fn assert_block_bit_eq(a: &Block, b: &Block) {
        assert_eq!(a.start, b.start);
        assert_eq!(a.frames, b.frames);
        assert_eq!(a.k.to_bits(), b.k.to_bits());
        assert_eq!(a.sq[0].to_bits(), b.sq[0].to_bits());
        assert_eq!(a.sq[1].to_bits(), b.sq[1].to_bits());
        assert_eq!(a.lr.to_bits(), b.lr.to_bits());
        assert_eq!(a.peak.to_bits(), b.peak.to_bits());
        assert_eq!(a.true_peak.to_bits(), b.true_peak.to_bits());
        assert_eq!(a.clipped, b.clipped);
        assert_eq!(a.first_clip, b.first_clip);
        for i in 0..10 {
            assert_eq!(a.bands[i].to_bits(), b.bands[i].to_bits(), "band {i}");
        }
    }

    #[test]
    fn silent_fast_path_and_push_batch_match_unoptimized_reference_bit_for_bit() {
        let rate = 48_000u32;
        let hop = 480u64;
        let total_frames = 3_600usize;
        let section_bounds = [(0usize, 0u64, 1_500u64), (1usize, 1_500u64, 3_600u64)];
        let mut samples = Vec::with_capacity(total_frames * 2);
        for f in 0..total_frames {
            // Leading silence (0..1000), burst (1000..1300), mid silence (1300..2600),
            // second burst (2600..2900), trailing silence (2900..3600).
            let (l, r) = if (1_000..1_300).contains(&f) {
                let t = (f - 1_000) as f64 / f64::from(rate);
                (
                    0.5 * (std::f64::consts::TAU * 440.0 * t).sin(),
                    -0.3 * (std::f64::consts::TAU * 880.0 * t).cos(),
                )
            } else if (2_600..2_900).contains(&f) {
                let t = (f - 2_600) as f64 / f64::from(rate);
                (
                    1.05 * (std::f64::consts::TAU * 220.0 * t).sin(),
                    0.4 * (std::f64::consts::TAU * 660.0 * t).sin(),
                )
            } else {
                (0.0, 0.0)
            };
            samples.push(l);
            samples.push(r);
        }

        let mut fast = SourceMeter::new(rate, 2, hop, None).with_sections(2);
        let mut batched = SourceMeter::new(rate, 2, hop, None).with_sections(2);
        let mut reference = ReferenceMeter::new(rate, 2, hop, 2);

        let mut ref_values = Vec::with_capacity(total_frames);
        for f in 0..total_frames {
            let sec = if (f as u64) < 1_500 {
                &[0][..]
            } else {
                &[1][..]
            };
            let frame = &samples[f * 2..f * 2 + 2];
            let fv = fast.push(frame, sec);
            let rv = reference.push(frame, sec);
            assert_eq!(fv.k.to_bits(), rv.k.to_bits(), "frame {f} k");
            assert_eq!(fv.mono.to_bits(), rv.mono.to_bits(), "frame {f} mono");
            for b in 0..10 {
                assert_eq!(
                    fv.bands[b].to_bits(),
                    rv.bands[b].to_bits(),
                    "frame {f} band {b}"
                );
            }
            ref_values.push(rv);
        }

        // Verify push_batch across 1024-frame blocks straddling section boundary at 1500.
        let mut batch_out = Vec::new();
        let mut offset = 0usize;
        while offset < total_frames {
            let len = 1024.min(total_frames - offset);
            batched.push_batch(
                &samples[offset * 2..(offset + len) * 2],
                offset as u64,
                &section_bounds,
                &mut batch_out,
            );
            assert_eq!(batch_out.len(), len);
            for (i, bv) in batch_out.iter().enumerate() {
                let rv = ref_values[offset + i];
                assert_eq!(bv.k.to_bits(), rv.k.to_bits());
                assert_eq!(bv.mono.to_bits(), rv.mono.to_bits());
                for b in 0..10 {
                    assert_eq!(bv.bands[b].to_bits(), rv.bands[b].to_bits());
                }
            }
            offset += len;
        }

        let (fast_blocks, fast_secs, _) = fast.finish(&[1]).unwrap();
        let (batch_blocks, batch_secs, _) = batched.finish(&[1]).unwrap();
        let (ref_blocks, ref_secs) = reference.finish(&[1]);
        assert_eq!(fast_blocks.len(), ref_blocks.len());
        assert_eq!(batch_blocks.len(), ref_blocks.len());
        for i in 0..ref_blocks.len() {
            assert_block_bit_eq(&fast_blocks[i], &ref_blocks[i]);
            assert_block_bit_eq(&batch_blocks[i], &ref_blocks[i]);
        }
        for s in 0..ref_secs.len() {
            assert_block_bit_eq(&fast_secs[s], &ref_secs[s]);
            assert_block_bit_eq(&batch_secs[s], &ref_secs[s]);
        }
    }
}
