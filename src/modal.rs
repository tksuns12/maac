//! The modal resonator bank specified in docs/instruments.md#modal-bank.

use crate::dsp::{RenderError, Result};

pub const MAX_MODES: u8 = 64;
pub const MAX_STRINGS: u8 = 3;
const RATE_HZ: f64 = 48_000.0;
/// Modes at or above this frequency contribute nothing.
pub const MODE_CEILING_HZ: f64 = 20_000.0;

/// The parameters that set a bank's coefficients, after `ratio` is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ModalShape {
    pub frequency_hz: f64,
    pub stretch: f64,
    pub decay: f64,
    pub damping: f64,
    pub position: f64,
    pub detune_cents: f64,
}

impl ModalShape {
    fn key(&self) -> [u64; 6] {
        [
            self.frequency_hz.to_bits(),
            self.stretch.to_bits(),
            self.decay.to_bits(),
            self.damping.to_bits(),
            self.position.to_bits(),
            self.detune_cents.to_bits(),
        ]
    }
}

fn alloc_zeros(len: usize) -> Result<Vec<f64>> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len)
        .map_err(|_| RenderError::RenderState("modal bank state allocation failed".into()))?;
    buf.resize(len, 0.0);
    Ok(buf)
}

#[derive(Clone, Debug)]
pub(crate) struct Modal {
    modes: usize,
    strings: usize,
    /// Mode-major SoA: mode `n` of string `k` is at `n * strings + k`.
    re: Vec<f64>,
    im: Vec<f64>,
    pole_re: Vec<f64>,
    pole_im: Vec<f64>,
    weight: Vec<f64>,
    /// Length of the contiguous active prefix `0..contiguous_active`.
    contiguous_active: usize,
    /// Active resonator indices `>= contiguous_active`, strictly ascending.
    tail_active: Vec<usize>,
    /// Sub-cached mode/string terms so pitch bends skip `sqrt`/`powf`/`sin`.
    stretch_key: Option<u64>,
    stretch_factor: Vec<f64>,
    decay_damping_key: Option<(u64, u64)>,
    radii: Vec<f64>,
    position_key: Option<u64>,
    mode_weights: Vec<f64>,
    detune_key: Option<u64>,
    detune_ratio: [f64; MAX_STRINGS as usize],
    cached: Option<[u64; 6]>,
}

impl Modal {
    pub(crate) fn new(modes: u8, strings: u8) -> Result<Self> {
        if !(1..=MAX_MODES).contains(&modes) || !(1..=MAX_STRINGS).contains(&strings) {
            return Err(RenderError::RenderState(format!(
                "modal bank needs 1..={MAX_MODES} modes and 1..={MAX_STRINGS} strings"
            )));
        }
        let modes = usize::from(modes);
        let strings = usize::from(strings);
        let count = modes * strings;
        Ok(Self {
            modes,
            strings,
            re: alloc_zeros(count)?,
            im: alloc_zeros(count)?,
            pole_re: alloc_zeros(count)?,
            pole_im: alloc_zeros(count)?,
            weight: alloc_zeros(count)?,
            contiguous_active: 0,
            tail_active: Vec::new(),
            stretch_key: None,
            stretch_factor: alloc_zeros(modes)?,
            decay_damping_key: None,
            radii: alloc_zeros(modes)?,
            position_key: None,
            mode_weights: alloc_zeros(modes)?,
            detune_key: None,
            detune_ratio: [1.0; MAX_STRINGS as usize],
            cached: None,
        })
    }

    /// Recompute the poles and weights when the shape changed. A resonator
    /// that crosses the ceiling loses its state.
    fn prepare(&mut self, shape: &ModalShape) -> Result<()> {
        let key = shape.key();
        if self.cached == Some(key) {
            return Ok(());
        }
        if !shape.frequency_hz.is_finite() || shape.frequency_hz <= 0.0 {
            return Err(RenderError::Nonfinite(format!(
                "modal frequency {} Hz must be positive and finite",
                shape.frequency_hz
            )));
        }
        let stretch_bits = shape.stretch.to_bits();
        if self.stretch_key != Some(stretch_bits) {
            for (mode, factor) in self.stretch_factor.iter_mut().enumerate() {
                let n = (mode + 1) as f64;
                *factor = (1.0 + shape.stretch * n * n).sqrt();
            }
            self.stretch_key = Some(stretch_bits);
        }
        let decay_damping_bits = (shape.decay.to_bits(), shape.damping.to_bits());
        if self.decay_damping_key != Some(decay_damping_bits) {
            for (mode, radius) in self.radii.iter_mut().enumerate() {
                let n = (mode + 1) as f64;
                let time = shape.decay / (1.0 + shape.damping * (n - 1.0));
                *radius = 10f64.powf(-3.0 / (time * RATE_HZ));
            }
            self.decay_damping_key = Some(decay_damping_bits);
        }
        let position_bits = shape.position.to_bits();
        if self.position_key != Some(position_bits) {
            for (mode, weight) in self.mode_weights.iter_mut().enumerate() {
                let n = (mode + 1) as f64;
                *weight = if shape.position == 0.0 {
                    1.0
                } else {
                    (std::f64::consts::PI * n * shape.position).sin()
                };
            }
            self.position_key = Some(position_bits);
        }
        let detune_bits = shape.detune_cents.to_bits();
        if self.detune_key != Some(detune_bits) {
            let centre = (self.strings as f64 - 1.0) / 2.0;
            for (string, ratio) in self.detune_ratio.iter_mut().enumerate().take(self.strings) {
                let cents = (string as f64 - centre) * shape.detune_cents;
                *ratio = 2f64.powf(cents / 1200.0);
            }
            self.detune_key = Some(detune_bits);
        }

        // Invalidate the full key before mutating poles/weights so a mid-loop
        // nonfinite error never leaves a stale cached key behind.
        self.cached = None;
        let strings = self.strings;
        let count = self.modes * strings;
        let re = &mut self.re[..count];
        let im = &mut self.im[..count];
        let pole_re = &mut self.pole_re[..count];
        let pole_im = &mut self.pole_im[..count];
        let weight_buf = &mut self.weight[..count];
        let detune_ratio = &self.detune_ratio[..strings];
        let mut contiguous_active = 0;
        let mut seen_inactive = false;
        self.tail_active.clear();
        for mode in 0..self.modes {
            let n = (mode + 1) as f64;
            let base = n * shape.frequency_hz * self.stretch_factor[mode];
            let radius = self.radii[mode];
            let weight = self.mode_weights[mode];
            let row = mode * strings;
            let re_row = &mut re[row..row + strings];
            let im_row = &mut im[row..row + strings];
            let pole_re_row = &mut pole_re[row..row + strings];
            let pole_im_row = &mut pole_im[row..row + strings];
            let weight_row = &mut weight_buf[row..row + strings];
            for string in 0..strings {
                let frequency = base * detune_ratio[string];
                let index = row + string;
                if !frequency.is_finite() || !radius.is_finite() || !weight.is_finite() {
                    return Err(RenderError::Nonfinite(
                        "modal coefficients are nonfinite".into(),
                    ));
                }
                if frequency >= MODE_CEILING_HZ {
                    re_row[string] = 0.0;
                    im_row[string] = 0.0;
                    pole_re_row[string] = 0.0;
                    pole_im_row[string] = 0.0;
                    weight_row[string] = 0.0;
                    seen_inactive = true;
                    continue;
                }
                let omega = std::f64::consts::TAU * frequency / RATE_HZ;
                let (sin_omega, cos_omega) = omega.sin_cos();
                pole_re_row[string] = radius * cos_omega;
                pole_im_row[string] = radius * sin_omega;
                weight_row[string] = weight;
                if !seen_inactive {
                    contiguous_active = index + 1;
                } else {
                    self.tail_active.push(index);
                }
            }
        }
        self.contiguous_active = contiguous_active;
        self.cached = Some(key);
        Ok(())
    }

    /// Advance every resonator by one sample of `input` and return
    /// `level × Σ Im(s) / strings`.
    pub(crate) fn sample(&mut self, shape: &ModalShape, level: f64, input: f64) -> Result<f64> {
        self.prepare(shape)?;
        let n = self.contiguous_active;
        let re = &mut self.re[..n];
        let im = &mut self.im[..n];
        let pole_re = &self.pole_re[..n];
        let pole_im = &self.pole_im[..n];
        let weight = &self.weight[..n];
        for i in 0..n {
            let s_re = re[i];
            let s_im = im[i];
            let p_re = pole_re[i];
            let p_im = pole_im[i];
            re[i] = p_re * s_re - p_im * s_im + weight[i] * input;
            im[i] = p_re * s_im + p_im * s_re;
        }
        let mut sum = 0.0;
        for &value in im.iter() {
            sum += value;
        }
        for &i in &self.tail_active {
            let s_re = self.re[i];
            let s_im = self.im[i];
            let p_re = self.pole_re[i];
            let p_im = self.pole_im[i];
            let next_re = p_re * s_re - p_im * s_im + self.weight[i] * input;
            let next_im = p_re * s_im + p_im * s_re;
            self.re[i] = next_re;
            self.im[i] = next_im;
            sum += next_im;
        }
        self.finish(sum, level)
    }

    /// The output `sample` would return, without advancing the state.
    pub(crate) fn preview(&self, shape: &ModalShape, level: f64, input: f64) -> Result<f64> {
        let mut bank = self.clone();
        bank.sample(shape, level, input)
    }

    fn finish(&self, sum: f64, level: f64) -> Result<f64> {
        let output = level * sum / self.strings as f64;
        if !output.is_finite() {
            return Err(RenderError::Nonfinite("modal output is nonfinite".into()));
        }
        Ok(output)
    }

    /// Modes and strings below the ceiling, for tests.
    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.contiguous_active + self.tail_active.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(frequency_hz: f64) -> ModalShape {
        ModalShape {
            frequency_hz,
            stretch: 0.0,
            decay: 2.0,
            damping: 0.0,
            position: 0.0,
            detune_cents: 0.0,
        }
    }

    /// The impulse response of one isolated resonator.
    fn impulse(modes: u8, strings: u8, shape: &ModalShape, frames: usize) -> Vec<f64> {
        let mut bank = Modal::new(modes, strings).unwrap();
        (0..frames)
            .map(|frame| {
                bank.sample(shape, 1.0, if frame == 0 { 1.0 } else { 0.0 })
                    .unwrap()
            })
            .collect()
    }

    /// The frequency of a decaying sinusoid from its zero crossings.
    fn crossing_frequency(samples: &[f64]) -> f64 {
        let crossings: Vec<f64> = samples
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| pair[0] <= 0.0 && pair[1] > 0.0)
            .map(|(index, pair)| index as f64 + pair[0] / (pair[0] - pair[1]))
            .collect();
        let periods = (crossings.len() - 1) as f64;
        RATE_HZ * periods / (crossings[crossings.len() - 1] - crossings[0])
    }

    #[test]
    fn one_mode_rings_at_its_frequency_and_decays_60_db_in_its_time() {
        let samples = impulse(1, 1, &shape(441.0), 96_000);
        assert_eq!(samples[0], 0.0);
        let cents = 1200.0 * (crossing_frequency(&samples[..48_000]) / 441.0).log2();
        assert!(cents.abs() < 0.01, "{cents}");
        // The envelope |s| after T seconds is 10^-3 exactly.
        let mut bank = Modal::new(1, 1).unwrap();
        bank.sample(&shape(441.0), 1.0, 1.0).unwrap();
        for _ in 1..96_000 {
            bank.sample(&shape(441.0), 1.0, 0.0).unwrap();
        }
        let magnitude = bank.re[0].hypot(bank.im[0]);
        let expected = 10f64.powf(-3.0 * 95_999.0 / 96_000.0);
        assert!((magnitude / expected - 1.0).abs() < 1e-9, "{magnitude}");
    }

    #[test]
    fn stretched_modes_sit_at_n_f_root_one_plus_b_n_squared() {
        let mut stretched = shape(110.0);
        stretched.stretch = 1.0 / 400.0;
        let bank = {
            let mut bank = Modal::new(8, 1).unwrap();
            bank.prepare(&stretched).unwrap();
            bank
        };
        for mode in 0..bank.modes {
            let n = (mode + 1) as f64;
            let expected = n * 110.0 * (1.0 + n * n / 400.0).sqrt();
            let measured =
                bank.pole_im[mode].atan2(bank.pole_re[mode]) * RATE_HZ / std::f64::consts::TAU;
            let cents = 1200.0 * (measured / expected).log2();
            assert!(cents.abs() < 0.1, "mode {n}: {cents} cents");
        }
    }

    #[test]
    fn damping_shortens_higher_modes() {
        let mut damped = shape(200.0);
        damped.damping = 1.0;
        let mut bank = Modal::new(4, 1).unwrap();
        bank.prepare(&damped).unwrap();
        for mode in 0..bank.modes {
            let time = 2.0 / (1.0 + mode as f64);
            let radius = bank.pole_re[mode].hypot(bank.pole_im[mode]);
            let measured = -3.0 / (RATE_HZ * radius.log10());
            assert!((measured / time - 1.0).abs() < 1e-9, "{measured} {time}");
        }
    }

    #[test]
    fn modes_at_or_above_20_khz_are_absent() {
        let mut bank = Modal::new(64, 1).unwrap();
        bank.prepare(&shape(1_000.0)).unwrap();
        assert_eq!(bank.active_count(), 19);
        bank.prepare(&shape(5_000.0)).unwrap();
        assert_eq!(bank.active_count(), 3);
        // A note above the ceiling is silent, not an error.
        let silent = impulse(4, 2, &shape(21_000.0), 64);
        assert!(silent.iter().all(|&sample| sample == 0.0));
    }

    #[test]
    fn position_removes_the_modes_at_its_nodes() {
        let mut struck = shape(100.0);
        struck.position = 1.0 / 4.0;
        let mut bank = Modal::new(8, 1).unwrap();
        bank.prepare(&struck).unwrap();
        for (mode, &weight) in bank.weight.iter().enumerate().take(bank.modes) {
            let n = mode + 1;
            if n % 4 == 0 {
                assert!(weight.abs() < 1e-15, "mode {n}");
            } else {
                assert!(weight.abs() > 0.38, "mode {n}");
            }
        }
    }

    #[test]
    fn detuned_strings_spread_symmetrically_in_cents() {
        let mut detuned = shape(300.0);
        detuned.detune_cents = 4.0;
        let mut bank = Modal::new(1, 3).unwrap();
        bank.prepare(&detuned).unwrap();
        for (string, offset) in [-4.0, 0.0, 4.0].iter().enumerate() {
            let measured =
                bank.pole_im[string].atan2(bank.pole_re[string]) * RATE_HZ / std::f64::consts::TAU;
            let cents = 1200.0 * (measured / 300.0).log2();
            assert!((cents - offset).abs() < 1e-6, "{cents}");
        }
    }

    #[test]
    fn a_pitch_sweep_every_sample_stays_finite_and_bounded() {
        let mut bank = Modal::new(64, 3).unwrap();
        let mut sweep = shape(50.0);
        sweep.stretch = 1.0 / 100.0;
        sweep.detune_cents = 3.0;
        sweep.decay = 30.0;
        let mut peak: f64 = 0.0;
        for frame in 0..48_000 {
            sweep.frequency_hz = 50.0 * 2f64.powf(8.0 * frame as f64 / 48_000.0);
            let input = if frame < 96 { 1.0 } else { 0.0 };
            let output = bank.sample(&sweep, 1.0, input).unwrap();
            peak = peak.max(output.abs());
        }
        // The bound: every resonator's magnitude is at most the sum of its
        // weighted inputs, 96 here.
        assert!(peak.is_finite() && peak <= 96.0 * 64.0, "{peak}");
    }

    #[test]
    fn preview_matches_sample_without_advancing() {
        let mut bank = Modal::new(6, 2).unwrap();
        let mut ringing = shape(220.0);
        ringing.detune_cents = 2.0;
        bank.sample(&ringing, 1.0, 1.0).unwrap();
        let before_re = bank.re.clone();
        let before_im = bank.im.clone();
        let preview = bank.preview(&ringing, 0.5, 0.25).unwrap();
        assert_eq!(bank.re, before_re);
        assert_eq!(bank.im, before_im);
        assert_eq!(preview, bank.sample(&ringing, 0.5, 0.25).unwrap());
    }

    #[test]
    fn soa_and_subcaches_are_bit_identical_to_scalar_reference() {
        #[derive(Clone, Copy, Default)]
        struct RefResonator {
            re: f64,
            im: f64,
            pole_re: f64,
            pole_im: f64,
            weight: f64,
        }
        struct RefModal {
            modes: usize,
            strings: usize,
            resonators: Vec<RefResonator>,
            active: Vec<bool>,
        }
        impl RefModal {
            fn new(modes: usize, strings: usize) -> Self {
                let count = modes * strings;
                Self {
                    modes,
                    strings,
                    resonators: vec![RefResonator::default(); count],
                    active: vec![false; count],
                }
            }
            fn sample(&mut self, shape: &ModalShape, level: f64, input: f64) -> f64 {
                let centre = (self.strings as f64 - 1.0) / 2.0;
                for mode in 0..self.modes {
                    let n = (mode + 1) as f64;
                    let base = n * shape.frequency_hz * (1.0 + shape.stretch * n * n).sqrt();
                    let time = shape.decay / (1.0 + shape.damping * (n - 1.0));
                    let radius = 10f64.powf(-3.0 / (time * RATE_HZ));
                    let weight = if shape.position == 0.0 {
                        1.0
                    } else {
                        (std::f64::consts::PI * n * shape.position).sin()
                    };
                    for string in 0..self.strings {
                        let cents = (string as f64 - centre) * shape.detune_cents;
                        let frequency = base * 2f64.powf(cents / 1200.0);
                        let index = mode * self.strings + string;
                        let r = &mut self.resonators[index];
                        if frequency >= MODE_CEILING_HZ {
                            *r = RefResonator::default();
                            self.active[index] = false;
                            continue;
                        }
                        let omega = std::f64::consts::TAU * frequency / RATE_HZ;
                        let (sin_omega, cos_omega) = omega.sin_cos();
                        r.pole_re = radius * cos_omega;
                        r.pole_im = radius * sin_omega;
                        r.weight = weight;
                        self.active[index] = true;
                    }
                }
                let mut sum = 0.0;
                for (r, &active) in self.resonators.iter_mut().zip(&self.active) {
                    if !active {
                        continue;
                    }
                    let re = r.pole_re * r.re - r.pole_im * r.im + r.weight * input;
                    let im = r.pole_re * r.im + r.pole_im * r.re;
                    r.re = re;
                    r.im = im;
                    sum += im;
                }
                level * sum / self.strings as f64
            }
        }

        // Exercise positive & negative detune across the 20 kHz ceiling (tail_active holes),
        // pitch bends hitting sub-caches, parameter changes, and signed-zero inputs.
        for detune_cents in [150.0, -150.0, 0.0] {
            let mut opt = Modal::new(24, 3).unwrap();
            let mut reference = RefModal::new(24, 3);
            let mut s = ModalShape {
                frequency_hz: 990.0,
                stretch: 1.0 / 600.0,
                decay: 1.8,
                damping: 0.7,
                position: 0.13,
                detune_cents,
            };
            for frame in 0..512 {
                // Sweep pitch up and back down across the ceiling so modes drop out and return.
                s.frequency_hz = 980.0 + 30.0 * (frame as f64 * 0.04).sin();
                if frame == 128 {
                    s.stretch = 0.004;
                }
                if frame == 200 {
                    s.decay = 0.9;
                    s.damping = 1.4;
                }
                if frame == 260 {
                    s.position = -0.0;
                }
                if frame == 320 {
                    s.position = 0.25;
                }
                let input = match frame % 7 {
                    0 => 1.0,
                    1 => -0.0,
                    2 => -0.35,
                    _ => 0.0,
                };
                let actual = opt.sample(&s, 0.85, input).unwrap();
                let expected = reference.sample(&s, 0.85, input);
                for idx in 0..opt.re.len() {
                    let r = reference.resonators[idx];
                    if opt.pole_re[idx].to_bits() != r.pole_re.to_bits()
                        || opt.pole_im[idx].to_bits() != r.pole_im.to_bits()
                        || opt.weight[idx].to_bits() != r.weight.to_bits()
                        || opt.re[idx].to_bits() != r.re.to_bits()
                        || opt.im[idx].to_bits() != r.im.to_bits()
                    {
                        panic!(
                            "mismatch at detune={detune_cents} frame={frame} idx={idx} active={} contig={} tail={:?}\n  pole_re: {:x} vs {:x}\n  pole_im: {:x} vs {:x}\n  weight:  {:x} vs {:x}\n  re:      {:x} vs {:x}\n  im:      {:x} vs {:x}",
                            reference.active[idx],
                            opt.contiguous_active,
                            opt.tail_active,
                            opt.pole_re[idx].to_bits(),
                            r.pole_re.to_bits(),
                            opt.pole_im[idx].to_bits(),
                            r.pole_im.to_bits(),
                            opt.weight[idx].to_bits(),
                            r.weight.to_bits(),
                            opt.re[idx].to_bits(),
                            r.re.to_bits(),
                            opt.im[idx].to_bits(),
                            r.im.to_bits(),
                        );
                    }
                }
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "detune {detune_cents}, frame {frame}"
                );
            }
            if detune_cents < 0.0 {
                // Verify negative detune near 20 kHz actually exercises tail_active holes.
                s.frequency_hz = 1_000.0;
                s.stretch = 0.0;
                opt.prepare(&s).unwrap();
                assert!(!opt.tail_active.is_empty());
            }
        }

        // Inactive resonators must not be evaluated even on nonfinite input.
        let mut above = Modal::new(8, 2).unwrap();
        let out = above.sample(&shape(21_000.0), 1.0, f64::NAN).unwrap();
        assert_eq!(out.to_bits(), 0.0_f64.to_bits());
    }
}
