//! The bounded native feedback network specified by `docs/production.md`.

use crate::dsp::{RenderError, Result};
use crate::plan::PlanError;

const LENGTHS: [usize; 8] = [1493, 1601, 1747, 1867, 1999, 2137, 2281, 2437];

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Ring {
    start: usize,
    length: usize,
    index: usize,
}

impl Ring {
    fn position(self) -> usize {
        self.start + self.index
    }

    #[inline(always)]
    fn advance(&mut self) {
        if self.length != 0 {
            let next = self.index + 1;
            self.index = if next == self.length { 0 } else { next };
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reverb {
    channels: usize,
    damping: f64,
    history: Vec<f64>,
    preprocessing: [[Ring; 3]; 2],
    feedback: [Ring; 8],
    previous: [f64; 8],
    scale: f64,
    gains: GainCache,
}

/// The feedback gains for the last decay, a pure function of it. It is not
/// processing state, so it takes no part in equality.
#[derive(Clone, Debug, Default)]
struct GainCache(Option<(u64, [f64; 8])>);

impl PartialEq for GainCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Reverb {
    pub(crate) fn new(channels: u8, predelay_frames: usize, damping: f64) -> Result<Self> {
        if !(1..=2).contains(&channels)
            || predelay_frames > 12000
            || !damping.is_finite()
            || !(0.0..=1.0).contains(&damping)
        {
            return Err(plan_error(
                "E_RANGE",
                "invalid reverb channels, predelay, or damping",
            ));
        }
        let channels = usize::from(channels);
        let cells = predelay_frames
            .checked_add(360)
            .and_then(|n| n.checked_mul(channels))
            .and_then(|n| n.checked_add(15562))
            .ok_or_else(|| plan_error("E_RESOURCE_LIMIT", "reverb storage count overflow"))?;
        // Account for the eight previous-read histories and byte conversion too.
        cells
            .checked_add(8)
            .and_then(|n| n.checked_mul(size_of::<f64>()))
            .ok_or_else(|| plan_error("E_RESOURCE_LIMIT", "reverb storage byte count overflow"))?;
        let mut history = Vec::new();
        history
            .try_reserve_exact(cells)
            .map_err(|_| plan_error("E_RESOURCE_LIMIT", "cannot allocate reverb histories"))?;
        history.resize(cells, 0.0);
        let mut cursor = 0;
        let mut make_ring = |length| {
            let ring = Ring {
                start: cursor,
                length,
                index: 0,
            };
            cursor += length;
            ring
        };
        let mut preprocessing = [[Ring::default(); 3]; 2];
        for channel in preprocessing.iter_mut().take(channels) {
            *channel = [make_ring(predelay_frames), make_ring(149), make_ring(211)];
        }
        let feedback = LENGTHS.map(&mut make_ring);
        debug_assert_eq!(cursor, cells);
        let scale = 1.0 / 8.0_f64.sqrt();
        Ok(Self {
            channels,
            damping,
            history,
            preprocessing,
            feedback,
            previous: [0.0; 8],
            scale,
            gains: GainCache::default(),
        })
    }

    pub(crate) fn reset(&mut self) {
        self.history.fill(0.0);
        self.previous.fill(0.0);
        for channel in &mut self.preprocessing {
            for ring in channel {
                ring.index = 0;
            }
        }
        for ring in &mut self.feedback {
            ring.index = 0;
        }
    }

    pub(crate) fn process(&mut self, input: &[f64], decay: f64, mix: f64) -> Result<[f64; 2]> {
        if input.len() != self.channels {
            return Err(RenderError::RenderState(
                "reverb input width does not match channels".into(),
            ));
        }
        if !decay.is_finite()
            || !(0.1..=30.0).contains(&decay)
            || !mix.is_finite()
            || !(0.0..=1.0).contains(&mix)
            || input.iter().any(|x| !x.is_finite())
        {
            return Err(RenderError::Nonfinite(
                "reverb input or parameter is outside its finite range".into(),
            ));
        }
        // Fixed candidate scratch: never copy rings or mutate any history until
        // every preprocessing, feedback, and output operation has succeeded.
        let mut prewrites = [[0.0; 3]; 2];
        let mut u = [0.0; 2];
        for c in 0..self.channels {
            let predelay = self.preprocessing[c][0];
            let mut x = if predelay.length == 0 {
                input[c]
            } else {
                self.history[predelay.position()]
            };
            prewrites[c][0] = input[c];
            for (stage, write) in prewrites[c].iter_mut().enumerate().skip(1) {
                let old = self.history[self.preprocessing[c][stage].position()];
                let y = old - 0.5 * x;
                *write = x + 0.5 * y;
                x = y;
            }
            u[c] = x;
            if !u[c].is_finite() || !prewrites[c][1].is_finite() || !prewrites[c][2].is_finite() {
                return Err(nonfinite());
            }
        }
        let mut reads = [0.0; 8];
        let mut filtered = [0.0; 8];
        let half_damping = self.damping / 2.0;
        let one_minus_half_damping = 1.0 - half_damping;
        for i in 0..8 {
            reads[i] = self.history[self.feedback[i].position()];
            filtered[i] = one_minus_half_damping * reads[i] + half_damping * self.previous[i];
        }
        if filtered.iter().any(|v| !v.is_finite()) {
            return Err(nonfinite());
        }
        let gains = match self.gains.0 {
            Some((bits, gains)) if bits == decay.to_bits() => gains,
            _ => {
                let mut gains = [0.0; 8];
                for (i, gain) in gains.iter_mut().enumerate() {
                    let seconds = LENGTHS[i] as f64 / 48000.0;
                    *gain = finite(10.0_f64.powf(-3.0 * seconds / decay))?;
                }
                gains
            }
        };
        let scale = self.scale;
        let u0 = 0.0 + scale * u[0];
        let projected = if self.channels == 1 {
            [u0; 8]
        } else {
            let u1 = scale * u[1];
            let p_pos = u0 + u1;
            let p_neg = u0 + (-u1);
            [p_pos, p_neg, p_pos, p_neg, p_pos, p_neg, p_pos, p_neg]
        };
        // Pre-scale filtered reads once (8 multiplies instead of 64) and apply
        // exact IEEE-754 sign negation per Sylvester H_8 entry while summing
        // j = 0..8 in exact left-to-right order for every row i = 0..8.
        let p = filtered.map(|v| scale * v);
        let n = p.map(|v| -v);
        let mut feedback = [0.0; 8];
        let columns = [
            [p[0], p[0], p[0], p[0], p[0], p[0], p[0], p[0]],
            [p[1], n[1], p[1], n[1], p[1], n[1], p[1], n[1]],
            [p[2], p[2], n[2], n[2], p[2], p[2], n[2], n[2]],
            [p[3], n[3], n[3], p[3], p[3], n[3], n[3], p[3]],
            [p[4], p[4], p[4], p[4], n[4], n[4], n[4], n[4]],
            [p[5], n[5], p[5], n[5], n[5], p[5], n[5], p[5]],
            [p[6], p[6], n[6], n[6], n[6], n[6], p[6], p[6]],
            [p[7], n[7], n[7], p[7], n[7], p[7], p[7], n[7]],
        ];
        for col in &columns {
            for i in 0..8 {
                feedback[i] += col[i];
            }
        }
        let mut writes = [0.0; 8];
        for i in 0..8 {
            writes[i] = projected[i] + gains[i] * feedback[i];
        }
        if writes.iter().any(|v| !v.is_finite()) {
            return Err(nonfinite());
        }
        let r = reads.map(|v| scale * v);
        let mut output = [0.0; 2];
        let one_minus_mix = 1.0 - mix;
        let mut wet0 = 0.0;
        for &value in &r {
            wet0 += value;
        }
        output[0] = one_minus_mix * input[0] + mix * wet0;
        if self.channels == 2 {
            let mut wet1 = 0.0;
            for (i, &value) in r.iter().enumerate() {
                wet1 += if i % 2 == 0 { value } else { -value };
            }
            output[1] = one_minus_mix * input[1] + mix * wet1;
        }
        if !output[0].is_finite() || !output[1].is_finite() {
            return Err(nonfinite());
        }
        for (c, channel) in self
            .preprocessing
            .iter_mut()
            .enumerate()
            .take(self.channels)
        {
            for (stage, ring) in channel.iter_mut().enumerate() {
                if ring.length != 0 {
                    self.history[ring.position()] = prewrites[c][stage];
                    ring.advance();
                }
            }
        }
        for (i, ring) in self.feedback.iter_mut().enumerate() {
            self.history[ring.position()] = writes[i];
            ring.advance();
        }
        self.previous = reads;
        self.gains.0 = Some((decay.to_bits(), gains));
        Ok(output)
    }
}

#[inline(always)]
fn finite(value: f64) -> Result<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(nonfinite())
    }
}

#[cold]
fn nonfinite() -> RenderError {
    RenderError::Nonfinite("reverb intermediate or state is nonfinite".into())
}

fn plan_error(code: &str, message: &str) -> RenderError {
    RenderError::Plan(PlanError {
        code: code.into(),
        path: "reverb".into(),
        message: message.into(),
        span: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_wet_impulse_includes_predelay() {
        for predelay in [0, 1, 37, 12000] {
            let mut reverb = Reverb::new(1, predelay, 0.5).unwrap();
            for frame in 0..=1493 + predelay {
                let output = reverb
                    .process(&[if frame == 0 { 1.0 } else { 0.0 }], 1.5, 1.0)
                    .unwrap();
                if frame < 1493 + predelay {
                    assert_eq!(output, [0.0, 0.0]);
                } else {
                    assert!(
                        (output[0] - 1.0 / 32.0).abs() < 1e-16,
                        "frame {frame}: {output:?}"
                    );
                    assert_eq!(output[1], 0.0);
                }
            }
        }
    }

    #[test]
    fn stereo_projection_uses_first_two_sylvester_columns() {
        for excited_channel in 0..2 {
            let mut reverb = Reverb::new(2, 0, 0.5).unwrap();
            for frame in 0..=1601 {
                let mut input = [0.0; 2];
                if frame == 0 {
                    input[excited_channel] = 1.0;
                }
                let output = reverb.process(&input, 1.5, 1.0).unwrap();
                let expected = match frame {
                    1493 => [1.0 / 32.0; 2],
                    1601 if excited_channel == 0 => [1.0 / 32.0, -1.0 / 32.0],
                    1601 => [-1.0 / 32.0, 1.0 / 32.0],
                    _ => [0.0; 2],
                };
                for c in 0..2 {
                    assert!(
                        (output[c] - expected[c]).abs() < 1e-16,
                        "frame {frame}: {output:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn feedback_uses_old_reads_damping_and_destination_gain() {
        let mut reverb = Reverb::new(1, 0, 0.5).unwrap();
        reverb.history[reverb.feedback[1].position()] = 1.0;
        reverb.previous[1] = 0.5;
        let positions = reverb.feedback.map(Ring::position);
        let output = reverb.process(&[0.0], 2.0, 1.0).unwrap();
        assert_eq!(output[0], 1.0 / 8.0_f64.sqrt());
        for i in 0..8 {
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
            let expected = 10.0_f64.powf(-3.0 * (LENGTHS[i] as f64 / 48000.0) / 2.0)
                * (sign * (1.0 / 8.0_f64.sqrt()) * 0.875);
            assert_eq!(reverb.history[positions[i]], expected);
        }
        assert_eq!(reverb.previous, [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn reset_replays_history_indices_and_parameter_changes() {
        let mut reverb = Reverb::new(2, 23, 0.8).unwrap();
        let run = |reverb: &mut Reverb| {
            (0..6000)
                .map(|n| {
                    let input = if n < 9 { [0.3, -0.2] } else { [0.0; 2] };
                    let decay = if n < 1800 { 0.7 } else { 4.0 };
                    reverb.process(&input, decay, 0.6).unwrap()
                })
                .collect::<Vec<_>>()
        };
        let first = run(&mut reverb);
        assert!(first[1800..]
            .iter()
            .any(|frame| frame.iter().any(|x| *x != 0.0)));
        reverb.reset();
        assert_eq!(reverb, Reverb::new(2, 23, 0.8).unwrap());
        assert_eq!(run(&mut reverb), first);
    }

    #[test]
    fn muted_network_receives_input_and_keeps_tail_across_automation() {
        let mut muted = Reverb::new(1, 0, 0.5).unwrap();
        let mut wet = muted.clone();
        for n in 0..1493 {
            let input = [if n == 0 { 1.0 } else { 0.0 }];
            let decay = if n < 700 { 0.1 } else { 30.0 };
            assert_eq!(muted.process(&input, decay, 0.0).unwrap()[0], input[0]);
            wet.process(&input, decay, 1.0).unwrap();
        }
        assert_eq!(muted, wet);
        let actual = muted.process(&[0.0], 3.0, 1.0).unwrap();
        assert!((actual[0] - 1.0 / 32.0).abs() < 1e-16);
        assert_eq!(actual, wet.process(&[0.0], 3.0, 1.0).unwrap());
    }

    #[test]
    fn finite_feedback_overflow_does_not_commit_any_candidate_state() {
        let mut reverb = Reverb::new(2, 7, 0.0).unwrap();
        for ring in reverb.feedback {
            reverb.history[ring.position()] = f64::MAX;
        }
        let before = reverb.clone();
        let error = reverb.process(&[0.1, 0.2], 1.5, 0.0).unwrap_err();
        assert_eq!(error.code(), "E_NONFINITE");
        assert_eq!(reverb, before);
    }

    #[test]
    fn allpass_overflow_and_bad_parameters_leave_state_unchanged() {
        let mut reverb = Reverb::new(1, 1, 0.5).unwrap();
        reverb.history[reverb.preprocessing[0][0].position()] = f64::MAX;
        reverb.history[reverb.preprocessing[0][1].position()] = -f64::MAX;
        let before = reverb.clone();
        assert!(reverb.process(&[0.2], 1.5, 0.0).is_err());
        assert_eq!(reverb, before);
        for (input, decay, mix) in [
            (f64::NAN, 1.5, 0.2),
            (0.0, f64::INFINITY, 0.2),
            (0.0, 0.09, 0.2),
            (0.0, 30.1, 0.2),
            (0.0, 1.5, -0.01),
            (0.0, 1.5, 1.01),
            (0.0, 1.5, f64::NAN),
        ] {
            assert!(reverb.process(&[input], decay, mix).is_err());
            assert_eq!(reverb, before);
        }
        assert!(reverb.process(&[0.0, 0.0], 1.5, 0.2).is_err());
        assert_eq!(reverb, before);
    }

    #[test]
    fn configuration_and_history_storage_are_bounded() {
        for channels in [0, 3, u8::MAX] {
            assert!(Reverb::new(channels, 0, 0.5).is_err());
        }
        for predelay in [12001, usize::MAX] {
            assert!(Reverb::new(1, predelay, 0.5).is_err());
        }
        for damping in [-0.1, 1.1, f64::NAN, f64::INFINITY] {
            assert!(Reverb::new(1, 0, damping).is_err());
        }
        for channels in [1, 2] {
            for predelay in [0, 12000] {
                let mut reverb = Reverb::new(channels, predelay, 1.0).unwrap();
                let expected = 15562 + usize::from(channels) * (predelay + 360) + 8;
                assert_eq!(reverb.history.len() + reverb.previous.len(), expected);
                let allocation = (reverb.history.as_ptr(), reverb.history.capacity());
                let input = vec![0.0; usize::from(channels)];
                reverb.process(&input, 0.1, 1.0).unwrap();
                reverb.reset();
                assert_eq!(
                    (reverb.history.as_ptr(), reverb.history.capacity()),
                    allocation
                );
            }
        }
    }

    #[test]
    fn prescaled_hadamard_is_bit_identical_to_matrix_reference() {
        let scale = 1.0 / 8.0_f64.sqrt();
        let mut hadamard = [[0.0; 8]; 8];
        for (i, row) in hadamard.iter_mut().enumerate() {
            for (j, value) in row.iter_mut().enumerate() {
                *value = if (i & j).count_ones() % 2 == 0 {
                    scale
                } else {
                    -scale
                };
            }
        }
        for (channels, predelay, damping) in [(1, 0, 0.0), (1, 31, 0.5), (2, 19, 0.75)] {
            let mut opt = Reverb::new(channels, predelay, damping).unwrap();
            let mut ref_hist = opt.history.clone();
            let mut ref_pre = opt.preprocessing;
            let mut ref_fb = opt.feedback;
            let mut ref_prev = opt.previous;
            let ch = usize::from(channels);
            for frame in 0..4000 {
                let raw = [
                    if frame == 5 {
                        -0.0
                    } else {
                        ((frame as f64) * 0.19).sin() * 0.6
                    },
                    ((frame as f64) * 0.31).cos() * -0.4,
                ];
                let decay = if frame < 2000 { 1.7 } else { 4.3 };
                let mix = if frame % 5 == 0 { 0.0 } else { 0.65 };
                let actual = opt.process(&raw[..ch], decay, mix).unwrap();

                let mut prewrites = [[0.0; 3]; 2];
                let mut u = [0.0; 2];
                for c in 0..ch {
                    let mut x = if ref_pre[c][0].length == 0 {
                        raw[c]
                    } else {
                        ref_hist[ref_pre[c][0].position()]
                    };
                    prewrites[c][0] = raw[c];
                    for (stage, write) in prewrites[c].iter_mut().enumerate().skip(1) {
                        let old = ref_hist[ref_pre[c][stage].position()];
                        let y = old - 0.5 * x;
                        *write = x + 0.5 * y;
                        x = y;
                    }
                    u[c] = x;
                }
                let mut reads = [0.0; 8];
                let mut filtered = [0.0; 8];
                let hd = damping / 2.0;
                for i in 0..8 {
                    reads[i] = ref_hist[ref_fb[i].position()];
                    filtered[i] = (1.0 - hd) * reads[i] + hd * ref_prev[i];
                }
                let gains = LENGTHS.map(|l| 10.0_f64.powf(-3.0 * (l as f64 / 48000.0) / decay));
                let mut writes = [0.0; 8];
                for i in 0..8 {
                    let mut projected = 0.0;
                    for (c, &value) in u.iter().enumerate().take(ch) {
                        projected += hadamard[i][c] * value;
                    }
                    let mut fb = 0.0;
                    for (j, &value) in filtered.iter().enumerate() {
                        fb += hadamard[i][j] * value;
                    }
                    writes[i] = projected + gains[i] * fb;
                }
                let mut expected = [0.0; 2];
                for c in 0..ch {
                    let mut wet = 0.0;
                    for (i, &value) in reads.iter().enumerate() {
                        wet += hadamard[i][c] * value;
                    }
                    expected[c] = (1.0 - mix) * raw[c] + mix * wet;
                }
                for (c, channel) in ref_pre.iter_mut().enumerate().take(ch) {
                    for (stage, ring) in channel.iter_mut().enumerate() {
                        if ring.length != 0 {
                            ref_hist[ring.position()] = prewrites[c][stage];
                            ring.index = (ring.index + 1) % ring.length;
                        }
                    }
                }
                for (i, ring) in ref_fb.iter_mut().enumerate() {
                    ref_hist[ring.position()] = writes[i];
                    ring.index = (ring.index + 1) % ring.length;
                }
                ref_prev = reads;

                assert_eq!(
                    actual[0].to_bits(),
                    expected[0].to_bits(),
                    "ch={ch}, frame={frame} L"
                );
                assert_eq!(
                    actual[1].to_bits(),
                    expected[1].to_bits(),
                    "ch={ch}, frame={frame} R"
                );
            }
        }
    }
}
