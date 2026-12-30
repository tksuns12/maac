//! Zero-latency deterministic non-uniform partitioned convolution (NUPC) in
//! `binary64` with copy-on-write (`Arc`) frequency-domain delay lines (FDL).
//!
//! Shared by Tier 1 (`synth.convolve/1`, up to 8,192 frames) and Tier 2
//! (`fx.convolve/1`, up to 480,000 frames, mono / stereo / true-stereo pair).

use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::dsp::{RenderError, Result as DspResult};
use crate::plan::PlanError;
use crate::sample_instrument::SampleAsset;

/// Exact required sample rate for all impulse responses (no silent resampling).
pub const CONVOLVE_RATE_HZ: u32 = 48_000;
/// Maximum `impulse` declarations across one `LibrarySet`.
pub const MAX_LIBRARY_IMPULSES: usize = 64;
/// Maximum IR frames for `synth.convolve/1` (~170.7 ms at 48 kHz).
pub const MAX_SYNTH_CONVOLVE_FRAMES: u64 = 8_192;
/// Maximum IR frames for `fx.convolve/1` (10 s at 48 kHz).
pub const MAX_FX_CONVOLVE_FRAMES: u64 = 480_000;
/// Maximum aggregate IR channel-frames across all convolver nodes in one plan.
pub const MAX_CONVOLUTION_IR_CELLS: u64 = 4_194_304;
/// Maximum `fx.convolve/1` predelay frames (250 ms at 48 kHz).
pub const MAX_FX_CONVOLVE_PREDELAY_FRAMES: u32 = 12_000;
/// Maximum WAV file size for embedded `impulse` declarations (matches samples).
pub const MAX_IMPULSE_WAV_BYTES: usize = crate::bundle::MAX_BUNDLE_FILE_BYTES;

/// Direct time-domain FIR head length (guarantees strict 0-sample latency).
pub const HEAD_FIR_FRAMES: usize = 128;

#[derive(Clone, Copy, Debug)]
struct StageSpec {
    offset: usize,
    block_size: usize,
    max_partitions: usize,
}

const STAGES: [StageSpec; 4] = [
    // 128 .. 640 (4 × 128, FFT 256)
    StageSpec {
        offset: 128,
        block_size: 128,
        max_partitions: 4,
    },
    // 640 .. 2,688 (4 × 512, FFT 1,024)
    StageSpec {
        offset: 640,
        block_size: 512,
        max_partitions: 4,
    },
    // 2,688 .. 10,880 (4 × 2,048, FFT 4,096)
    StageSpec {
        offset: 2_688,
        block_size: 2_048,
        max_partitions: 4,
    },
    // 10,880 .. 486,016 (58 × 8,192, FFT 16,384; covers full 480,000 frames)
    StageSpec {
        offset: 10_880,
        block_size: 8_192,
        max_partitions: 58,
    },
];

/// Compute the deterministic per-frame work charge for a convolver node with
/// `frames` IR length and `paths` convolution paths (`1` mono, `2` stereo,
/// `4` true-stereo).
pub const fn convolve_sample_work(frames: u64, paths: u64) -> u64 {
    if frames == 0 || paths == 0 {
        return 1;
    }
    let head = if frames < HEAD_FIR_FRAMES as u64 {
        frames
    } else {
        HEAD_FIR_FRAMES as u64
    };
    let head_work = (paths * head).div_ceil(16);
    let mut tail_partitions = 0u64;
    let mut i = 0;
    while i < STAGES.len() {
        let spec = STAGES[i];
        let offset = spec.offset as u64;
        if frames > offset {
            let remaining = frames - offset;
            let block = spec.block_size as u64;
            let needed = remaining.div_ceil(block);
            let max_p = spec.max_partitions as u64;
            tail_partitions += if needed < max_p { needed } else { max_p };
        }
        i += 1;
    }
    let tail_work = paths * tail_partitions * 2;
    let total = head_work + tail_work;
    if total == 0 {
        1
    } else {
        total
    }
}

/// Embedded or audio-asset-backed impulse response carried in
/// `InstrumentResources`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpulseResponse {
    pub id: String,
    pub rate_hz: u32,
    pub channels: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<SampleAsset>,
}

/// Source provenance for one embedded or asset-backed `impulse` declaration,
/// mirroring `SampleSource` and `WavetableSource`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpulseSource {
    pub impulse: String,
    pub file: String,
    pub object: String,
    pub path: String,
    pub hash: String,
}

fn error(code: &str, path: impl Into<String>, message: impl Into<String>) -> PlanError {
    PlanError {
        code: code.into(),
        path: path.into(),
        message: message.into(),
        span: None,
    }
}

fn wav_error(err: hound::Error) -> PlanError {
    error("E_SYNTAX", "impulse.wav", format!("invalid WAV: {err}"))
}

impl ImpulseResponse {
    /// Decode a finite mono or stereo 48 kHz PCM or binary32-float WAV into an
    /// embedded impulse response.
    pub fn from_wav(id: impl Into<String>, bytes: &[u8]) -> Result<Self, PlanError> {
        if bytes.len() > MAX_IMPULSE_WAV_BYTES {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "impulse.wav",
                format!("WAV input exceeds {MAX_IMPULSE_WAV_BYTES} bytes"),
            ));
        }
        let mut reader = hound::WavReader::new(Cursor::new(bytes)).map_err(wav_error)?;
        let spec = reader.spec();
        if !matches!(spec.channels, 1 | 2) {
            return Err(error(
                "E_RANGE",
                "impulse.wav.channels",
                format!(
                    "impulse WAV must be mono or stereo, found {} channels",
                    spec.channels
                ),
            ));
        }
        if spec.sample_rate != CONVOLVE_RATE_HZ {
            return Err(error(
                "E_RANGE",
                "impulse.wav.rate",
                format!(
                    "impulse sample rate must be {CONVOLVE_RATE_HZ}Hz, found {}Hz",
                    spec.sample_rate
                ),
            ));
        }
        match spec.sample_format {
            hound::SampleFormat::Int if matches!(spec.bits_per_sample, 8 | 16 | 24 | 32) => {}
            hound::SampleFormat::Float if spec.bits_per_sample == 32 => {}
            _ => {
                return Err(error(
                    "E_CAPABILITY",
                    "impulse.wav.format",
                    format!(
                        "unsupported WAV sample format {:?}/{}-bit",
                        spec.sample_format, spec.bits_per_sample
                    ),
                ));
            }
        }
        let channels = spec.channels as u8;
        let frames = u64::from(reader.duration());
        if frames == 0 {
            return Err(error(
                "E_RANGE",
                "impulse.samples",
                "impulse WAV must contain at least 1 frame",
            ));
        }
        if frames > MAX_SYNTH_CONVOLVE_FRAMES {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "impulse.frames",
                format!(
                    "impulse has {frames} frames, exceeding the {MAX_SYNTH_CONVOLVE_FRAMES}-frame limit"
                ),
            ));
        }
        let declared_values = usize::try_from(frames)
            .ok()
            .and_then(|f| f.checked_mul(usize::from(channels)))
            .ok_or_else(|| error("E_RESOURCE_LIMIT", "impulse.samples", "impulse too large"))?;
        if declared_values > crate::graph::MAX_EMBEDDED_SAMPLES {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "impulse.samples",
                format!(
                    "impulse exceeds the {}-value embedded sample limit",
                    crate::graph::MAX_EMBEDDED_SAMPLES
                ),
            ));
        }
        let mut samples = Vec::with_capacity(declared_values);
        match spec.sample_format {
            hound::SampleFormat::Int => {
                let scale = 2_f64.powi(i32::from(spec.bits_per_sample) - 1);
                for decoded in reader.samples::<i32>() {
                    samples.push((decoded.map_err(wav_error)? as f64 / scale) as f32);
                }
            }
            hound::SampleFormat::Float => {
                for decoded in reader.samples::<f32>() {
                    let value = decoded.map_err(wav_error)?;
                    if !value.is_finite() {
                        return Err(error(
                            "E_NONFINITE",
                            format!("impulse.samples[{}]", samples.len()),
                            "impulse sample must be finite",
                        ));
                    }
                    samples.push(value);
                }
            }
        }
        if samples.len() != declared_values {
            return Err(error(
                "E_SYNTAX",
                "impulse.wav",
                format!(
                    "WAV data decoded {} values but declared {declared_values}",
                    samples.len()
                ),
            ));
        }
        let impulse = Self {
            id: id.into(),
            rate_hz: spec.sample_rate,
            channels,
            samples,
            asset: None,
        };
        impulse.validate(MAX_SYNTH_CONVOLVE_FRAMES)?;
        Ok(impulse)
    }

    pub fn frames(&self) -> u64 {
        self.asset.as_ref().map_or(
            (self.samples.len() / usize::from(self.channels.max(1))) as u64,
            |asset| asset.frames,
        )
    }

    pub fn validate(&self, max_frames: u64) -> Result<(), PlanError> {
        crate::plan::validate_identifier(&self.id, "impulse.id")?;
        if self.rate_hz != CONVOLVE_RATE_HZ {
            return Err(error(
                "E_RANGE",
                "impulse.rate_hz",
                format!(
                    "impulse sample rate must be {CONVOLVE_RATE_HZ}Hz, found {}Hz",
                    self.rate_hz
                ),
            ));
        }
        if !matches!(self.channels, 1 | 2) {
            return Err(error(
                "E_RANGE",
                "impulse.channels",
                "impulse channels must be 1 or 2",
            ));
        }
        if !self
            .samples
            .len()
            .is_multiple_of(usize::from(self.channels))
        {
            return Err(error(
                "E_RANGE",
                "impulse.samples",
                "embedded impulse values must hold whole interleaved frames",
            ));
        }
        match &self.asset {
            None => {
                if self.samples.is_empty() {
                    return Err(error(
                        "E_RANGE",
                        "impulse.samples",
                        "impulse must have at least 1 frame",
                    ));
                }
                if self.samples.len() > crate::graph::MAX_EMBEDDED_SAMPLES {
                    return Err(error(
                        "E_RESOURCE_LIMIT",
                        "impulse.samples",
                        format!(
                            "impulse exceeds {} embedded values",
                            crate::graph::MAX_EMBEDDED_SAMPLES
                        ),
                    ));
                }
            }
            Some(asset) => {
                crate::plan::validate_identifier(&asset.id, "impulse.asset.id")?;
                let end = asset.offset().checked_add(asset.frames);
                if !self.samples.is_empty()
                    || asset.frames == 0
                    || end.is_none_or(|end| end > crate::sample_instrument::MAX_SAMPLE_ASSET_FRAMES)
                {
                    return Err(error(
                        "E_RANGE",
                        "impulse.asset",
                        "an asset-backed impulse has no embedded values and a positive bounded frame slice",
                    ));
                }
            }
        }
        if let Some(index) = self.samples.iter().position(|v| !v.is_finite()) {
            return Err(error(
                "E_NONFINITE",
                format!("impulse.samples[{index}]"),
                "impulse values must be finite",
            ));
        }
        let frames = self.frames();
        if frames == 0 {
            return Err(error(
                "E_RANGE",
                "impulse.frames",
                "impulse must contain at least 1 frame",
            ));
        }
        if frames > max_frames {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "impulse.frames",
                format!("impulse has {frames} frames, exceeding the {max_frames}-frame limit"),
            ));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Deterministic pure-Rust binary64 Complex & Real FFT (no FMA / mul_add)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    #[inline(always)]
    const fn new(re: f64, im: f64) -> Self {
        Self { re, im }
    }

    #[inline(always)]
    fn add(self, rhs: Self) -> Self {
        Self {
            re: self.re + rhs.re,
            im: self.im + rhs.im,
        }
    }

    #[inline(always)]
    fn sub(self, rhs: Self) -> Self {
        Self {
            re: self.re - rhs.re,
            im: self.im - rhs.im,
        }
    }

    #[inline(always)]
    fn mul(self, rhs: Self) -> Self {
        Self {
            re: self.re * rhs.re - self.im * rhs.im,
            im: self.re * rhs.im + self.im * rhs.re,
        }
    }

    #[inline(always)]
    fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }

    #[inline(always)]
    fn is_finite(self) -> bool {
        self.re.is_finite() && self.im.is_finite()
    }
}

struct RealFftPlan {
    /// Complex FFT size `M` (= `block_size`; real FFT size is `2 * M`).
    half: usize,
    bit_rev: Vec<usize>,
    /// Stage twiddles for forward complex FFT of size `M`.
    /// `stage_twiddles[stage][j] = exp(-i * 2*pi * j / len)`.
    stage_twiddles: Vec<Vec<Complex>>,
    /// Real unpack twiddles for `k = 0..M`: `exp(-i * pi * k / M)`.
    real_twiddles: Vec<Complex>,
    inv_half: f64,
}

impl RealFftPlan {
    fn new(block_size: usize) -> Self {
        debug_assert!(block_size.is_power_of_two() && block_size >= 2);
        let half = block_size;
        let bits = half.trailing_zeros();
        let bit_rev: Vec<usize> = (0..half)
            .map(|i| i.reverse_bits() >> (usize::BITS - bits))
            .collect();

        let mut stage_twiddles = Vec::new();
        let mut len = 2usize;
        while len <= half {
            let step = len / 2;
            let mut tw = Vec::with_capacity(step);
            for j in 0..step {
                let angle = std::f64::consts::TAU * (j as f64) / (len as f64);
                tw.push(Complex::new(angle.cos(), -angle.sin()));
            }
            stage_twiddles.push(tw);
            len *= 2;
        }

        let mut real_twiddles = Vec::with_capacity(half);
        for k in 0..half {
            let angle = std::f64::consts::PI * (k as f64) / (half as f64);
            real_twiddles.push(Complex::new(angle.cos(), -angle.sin()));
        }

        Self {
            half,
            bit_rev,
            stage_twiddles,
            real_twiddles,
            inv_half: 1.0 / (half as f64),
        }
    }

    fn complex_fft(&self, buf: &mut [Complex], inverse: bool) {
        let m = self.half;
        debug_assert_eq!(buf.len(), m);
        for (i, &j) in self.bit_rev.iter().enumerate() {
            if i < j {
                buf.swap(i, j);
            }
        }
        let mut len = 2usize;
        for twiddles in &self.stage_twiddles {
            let step = len / 2;
            let mut base = 0usize;
            while base < m {
                for (j, &tw_fwd) in twiddles.iter().enumerate() {
                    let w = if inverse { tw_fwd.conj() } else { tw_fwd };
                    let u = buf[base + j];
                    let t = w.mul(buf[base + j + step]);
                    buf[base + j] = u.add(t);
                    buf[base + j + step] = u.sub(t);
                }
                base += len;
            }
            len *= 2;
        }
        if inverse {
            let scale = self.inv_half;
            for c in buf.iter_mut() {
                c.re *= scale;
                c.im *= scale;
            }
        }
    }

    /// Real-to-complex FFT of length `2 * M`, writing `M + 1` bins into `out`.
    fn rfft(&self, input: &[f64], out: &mut [Complex], scratch: &mut [Complex]) {
        let m = self.half;
        debug_assert_eq!(input.len(), 2 * m);
        debug_assert_eq!(out.len(), m + 1);
        debug_assert_eq!(scratch.len(), m);

        for k in 0..m {
            scratch[k] = Complex::new(input[2 * k], input[2 * k + 1]);
        }
        self.complex_fft(scratch, false);

        out[0] = Complex::new(scratch[0].re + scratch[0].im, 0.0);
        out[m] = Complex::new(scratch[0].re - scratch[0].im, 0.0);
        for k in 1..m {
            let zk = scratch[k];
            let zmk_conj = scratch[m - k].conj();
            let even = Complex::new(0.5 * (zk.re + zmk_conj.re), 0.5 * (zk.im + zmk_conj.im));
            // odd = -i/2 * (zk - zmk_conj)
            let diff = zk.sub(zmk_conj);
            let odd = Complex::new(0.5 * diff.im, -0.5 * diff.re);
            out[k] = even.add(self.real_twiddles[k].mul(odd));
        }
    }

    /// Complex-to-real inverse FFT from `M + 1` bins into `2 * M` real samples.
    fn irfft(&self, spectrum: &[Complex], out: &mut [f64], scratch: &mut [Complex]) {
        let m = self.half;
        debug_assert_eq!(spectrum.len(), m + 1);
        debug_assert_eq!(out.len(), 2 * m);
        debug_assert_eq!(scratch.len(), m);

        scratch[0] = Complex::new(
            0.5 * (spectrum[0].re + spectrum[m].re),
            0.5 * (spectrum[0].re - spectrum[m].re),
        );
        for k in 1..m {
            let ak = spectrum[k];
            let amk_conj = spectrum[m - k].conj();
            let even = Complex::new(0.5 * (ak.re + amk_conj.re), 0.5 * (ak.im + amk_conj.im));
            let diff = Complex::new(0.5 * (ak.re - amk_conj.re), 0.5 * (ak.im - amk_conj.im));
            let odd = self.real_twiddles[k].conj().mul(diff);
            // Z[k] = even + i * odd
            scratch[k] = Complex::new(even.re - odd.im, even.im + odd.re);
        }
        self.complex_fft(scratch, true);
        for (k, &z) in scratch.iter().enumerate() {
            out[2 * k] = z.re;
            out[2 * k + 1] = z.im;
        }
    }
}

struct FftPlans {
    plans: [RealFftPlan; 4],
}

static FFT_PLANS: OnceLock<FftPlans> = OnceLock::new();

fn fft_plans() -> &'static FftPlans {
    FFT_PLANS.get_or_init(|| FftPlans {
        plans: [
            RealFftPlan::new(STAGES[0].block_size),
            RealFftPlan::new(STAGES[1].block_size),
            RealFftPlan::new(STAGES[2].block_size),
            RealFftPlan::new(STAGES[3].block_size),
        ],
    })
}

// ---------------------------------------------------------------------------
// Immutable pre-FFT'd IR (`PreparedIr`) and runtime convolver
// ---------------------------------------------------------------------------

/// Channel routing topology of a prepared impulse response.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum IrLayout {
    /// 1-channel input & output, 1 IR path (`0 -> 0`).
    Mono,
    /// 2-channel input & output, 1 shared mono IR path (`L -> L`, `R -> R`).
    MonoBroadcast,
    /// 2-channel input & output, 2 independent IR paths (`L -> L`, `R -> R`).
    Stereo,
    /// 2-channel input & output, 4 IR paths (`LL, LR, RL, RR`).
    TrueStereo,
}

impl IrLayout {
    pub const fn audio_channels(self) -> usize {
        match self {
            Self::Mono => 1,
            Self::MonoBroadcast | Self::Stereo | Self::TrueStereo => 2,
        }
    }

    pub const fn ir_paths(self) -> usize {
        match self {
            Self::Mono | Self::MonoBroadcast => 1,
            Self::Stereo => 2,
            Self::TrueStereo => 4,
        }
    }

    /// Number of active convolution paths (for work & cell accounting).
    pub const fn work_paths(self) -> u64 {
        match self {
            Self::Mono => 1,
            Self::MonoBroadcast | Self::Stereo => 2,
            Self::TrueStereo => 4,
        }
    }

    /// `(in_ch, ir_path)` pairs contributing to `out_ch`, in deterministic order.
    fn contributors(self, out_ch: usize) -> &'static [(usize, usize)] {
        match (self, out_ch) {
            (Self::Mono, 0) => &[(0, 0)],
            (Self::MonoBroadcast, 0) => &[(0, 0)],
            (Self::MonoBroadcast, 1) => &[(1, 0)],
            (Self::Stereo, 0) => &[(0, 0)],
            (Self::Stereo, 1) => &[(1, 1)],
            (Self::TrueStereo, 0) => &[(0, 0), (1, 2)], // L*LL + R*RL
            (Self::TrueStereo, 1) => &[(0, 1), (1, 3)], // L*LR + R*RR
            _ => &[],
        }
    }
}

#[derive(Debug)]
struct PreparedStage {
    stage_idx: usize,
    block_size: usize,
    /// `offset - block_size` (`0, 128, 640, 2688`).
    delay: usize,
    /// `block_size + delay == offset` (`128, 640, 2688, 10880`).
    out_ring_len: usize,
    partitions: usize,
    /// `[ir_path][partition][bin]` (`bin` length `block_size + 1`).
    spectra: Vec<Vec<Box<[Complex]>>>,
}

/// Immutable pre-FFT'd partition spectra of one impulse response, shared
/// across voices/instances and cached in `CompiledResources` (0 bytes cloned
/// per checkpoint).
#[derive(Debug)]
pub struct PreparedIr {
    layout: IrLayout,
    frames: usize,
    head_len: usize,
    /// `[ir_path][0..head_len]`
    head: Vec<Vec<f64>>,
    stages: Vec<PreparedStage>,
    /// Power-of-two shared input ring length covering both head and longest FFT.
    in_ring_len: usize,
}

impl PreparedIr {
    /// Build a `PreparedIr` from per-path `f64` time-domain IR vectors.
    /// Each path must have identical length in `1..=MAX_FX_CONVOLVE_FRAMES` and
    /// contain only finite values.
    pub fn from_paths(layout: IrLayout, paths: &[Vec<f64>]) -> Result<Self, PlanError> {
        if paths.len() != layout.ir_paths() {
            return Err(error(
                "E_PORT_TYPE",
                "convolve.ir",
                format!(
                    "IR path count {} does not match layout {:?} (expected {})",
                    paths.len(),
                    layout,
                    layout.ir_paths()
                ),
            ));
        }
        let frames = paths[0].len();
        if frames == 0 {
            return Err(error(
                "E_RANGE",
                "convolve.ir",
                "impulse response must contain at least 1 frame",
            ));
        }
        if frames as u64 > MAX_FX_CONVOLVE_FRAMES {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "convolve.ir",
                format!("impulse response has {frames} frames, exceeding {MAX_FX_CONVOLVE_FRAMES}"),
            ));
        }
        for (p_idx, path) in paths.iter().enumerate() {
            if path.len() != frames {
                return Err(error(
                    "E_RANGE",
                    "convolve.ir",
                    format!("IR path {p_idx} length differs from path 0"),
                ));
            }
            if path.iter().any(|v| !v.is_finite()) {
                return Err(error(
                    "E_NONFINITE",
                    "convolve.ir",
                    "impulse response contains a nonfinite sample",
                ));
            }
        }

        let head_len = frames.min(HEAD_FIR_FRAMES);
        let head: Vec<Vec<f64>> = paths.iter().map(|p| p[..head_len].to_vec()).collect();

        let plans = fft_plans();
        let mut stages = Vec::new();
        let mut max_block = 0usize;

        for (stage_idx, spec) in STAGES.iter().enumerate() {
            if frames <= spec.offset {
                break;
            }
            let remaining = frames - spec.offset;
            let partitions = remaining.div_ceil(spec.block_size).min(spec.max_partitions);
            if partitions == 0 {
                continue;
            }
            max_block = max_block.max(spec.block_size);
            let plan = &plans.plans[stage_idx];
            let mut time_buf = vec![0.0_f64; 2 * spec.block_size];
            let mut fft_scratch = vec![Complex::default(); spec.block_size];

            let mut spectra = Vec::with_capacity(paths.len());
            for path in paths {
                let mut path_parts = Vec::with_capacity(partitions);
                for p in 0..partitions {
                    let start = spec.offset + p * spec.block_size;
                    let end = (start + spec.block_size).min(frames);
                    time_buf.fill(0.0);
                    if start < end {
                        time_buf[..end - start].copy_from_slice(&path[start..end]);
                    }
                    let mut bins = vec![Complex::default(); spec.block_size + 1];
                    plan.rfft(&time_buf, &mut bins, &mut fft_scratch);
                    path_parts.push(bins.into_boxed_slice());
                }
                spectra.push(path_parts);
            }

            let delay = spec.offset - spec.block_size;
            stages.push(PreparedStage {
                stage_idx,
                block_size: spec.block_size,
                delay,
                out_ring_len: spec.offset,
                partitions,
                spectra,
            });
        }

        let in_ring_len = if max_block > 0 {
            2 * max_block
        } else {
            HEAD_FIR_FRAMES
        };
        debug_assert!(in_ring_len.is_power_of_two() && in_ring_len >= HEAD_FIR_FRAMES);

        Ok(Self {
            layout,
            frames,
            head_len,
            head,
            stages,
            in_ring_len,
        })
    }

    /// Build a `PreparedIr` from interleaved `f32` mono or stereo samples for
    /// a node of `node_channels` (`1` or `2`).
    pub fn from_interleaved_f32(
        node_channels: u8,
        ir_channels: u8,
        interleaved: &[f32],
    ) -> Result<Self, PlanError> {
        let layout = match (node_channels, ir_channels) {
            (1, 1) => IrLayout::Mono,
            (2, 1) => IrLayout::MonoBroadcast,
            (2, 2) => IrLayout::Stereo,
            _ => {
                let msg = format!(
                    "cannot route {ir_channels}-channel IR into {node_channels}-channel convolver"
                );
                return Err(error("E_PORT_TYPE", "convolve.ir", msg));
            }
        };
        let ch = usize::from(ir_channels);
        if !interleaved.len().is_multiple_of(ch) || interleaved.is_empty() {
            return Err(error(
                "E_RANGE",
                "convolve.ir",
                "IR buffer must hold a positive whole number of interleaved frames",
            ));
        }
        let frames = interleaved.len() / ch;
        let mut paths = vec![Vec::with_capacity(frames); ch];
        for frame in interleaved.chunks_exact(ch) {
            for (c, &v) in frame.iter().enumerate() {
                let f = f64::from(v);
                if !f.is_finite() {
                    return Err(error(
                        "E_NONFINITE",
                        "convolve.ir",
                        "IR contains a nonfinite sample",
                    ));
                }
                paths[c].push(f);
            }
        }
        Self::from_paths(layout, &paths)
    }

    /// Build a true-stereo `PreparedIr` from a pair of interleaved stereo `f32`
    /// IR buffers (`left`: LL/LR, `right`: RL/RR).
    pub fn from_true_stereo_f32(left: &[f32], right: &[f32]) -> Result<Self, PlanError> {
        if !left.len().is_multiple_of(2)
            || !right.len().is_multiple_of(2)
            || left.is_empty()
            || right.is_empty()
        {
            return Err(error(
                "E_RANGE",
                "convolve.ir",
                "true-stereo IR buffers must hold positive whole stereo frames",
            ));
        }
        let frames_l = left.len() / 2;
        let frames_r = right.len() / 2;
        let frames = frames_l.max(frames_r);
        let mut ll = Vec::with_capacity(frames);
        let mut lr = Vec::with_capacity(frames);
        let mut rl = Vec::with_capacity(frames);
        let mut rr = Vec::with_capacity(frames);
        for &[l0, l1] in left.as_chunks::<2>().0 {
            ll.push(f64::from(l0));
            lr.push(f64::from(l1));
        }
        ll.resize(frames, 0.0);
        lr.resize(frames, 0.0);
        for &[r0, r1] in right.as_chunks::<2>().0 {
            rl.push(f64::from(r0));
            rr.push(f64::from(r1));
        }
        rl.resize(frames, 0.0);
        rr.resize(frames, 0.0);
        Self::from_paths(IrLayout::TrueStereo, &[ll, lr, rl, rr])
    }

    pub fn layout(&self) -> IrLayout {
        self.layout
    }

    pub fn audio_channels(&self) -> usize {
        self.layout.audio_channels()
    }

    pub fn frames(&self) -> usize {
        self.frames
    }
}

/// Reusable FFT scratch buffers that clone as empty so checkpoints copy 0 bytes
/// of transient scratch storage.
#[derive(Debug, Default)]
struct ConvolveScratch {
    real: Vec<f64>,
    fft: Vec<Complex>,
    acc: Vec<Complex>,
}

impl Clone for ConvolveScratch {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Clone, Debug)]
struct StageState {
    /// `[in_ch][partition]` copy-on-write spectrum slots (`Arc` pointers only
    /// are cloned on checkpoint!).
    fdl: Vec<Vec<Arc<[Complex]>>>,
    fdl_head: usize,
    /// `[out_ch][0..out_ring_len]` precomputed future output frames.
    out_ring: Vec<Vec<f64>>,
}

/// Stateful zero-latency NUPC convolver instance.
///
/// Cloning for a `Checkpoint` copies only `Arc` FDL slot handles and the
/// bounded staging rings (never re-copying the pre-FFT'd IR or FDL spectra).
#[derive(Clone, Debug)]
pub struct PartitionedConvolver {
    ir: Arc<PreparedIr>,
    frame: u64,
    predelay_frames: usize,
    predelay_ring: Vec<[f64; 2]>,
    predelay_pos: usize,
    /// `[in_ch][0..ir.in_ring_len]`
    in_ring: Vec<Vec<f64>>,
    stages: Vec<StageState>,
    scratch: ConvolveScratch,
}

impl PartitionedConvolver {
    pub fn new(ir: Arc<PreparedIr>, predelay_frames: usize) -> Result<Self, PlanError> {
        if predelay_frames > MAX_FX_CONVOLVE_PREDELAY_FRAMES as usize {
            return Err(error(
                "E_RANGE",
                "convolve.predelay",
                format!(
                    "predelay {predelay_frames} frames exceeds {MAX_FX_CONVOLVE_PREDELAY_FRAMES}"
                ),
            ));
        }
        let channels = ir.audio_channels();
        let in_ring = vec![vec![0.0_f64; ir.in_ring_len]; channels];
        let mut stages = Vec::with_capacity(ir.stages.len());
        for stage in &ir.stages {
            let zero_spec: Arc<[Complex]> =
                Arc::from(vec![Complex::default(); stage.block_size + 1]);
            let fdl = (0..channels)
                .map(|_| vec![Arc::clone(&zero_spec); stage.partitions])
                .collect();
            let out_ring = vec![vec![0.0_f64; stage.out_ring_len]; channels];
            stages.push(StageState {
                fdl,
                fdl_head: 0,
                out_ring,
            });
        }
        let predelay_ring = if predelay_frames > 0 {
            vec![[0.0; 2]; predelay_frames]
        } else {
            Vec::new()
        };
        Ok(Self {
            ir,
            frame: 0,
            predelay_frames,
            predelay_ring,
            predelay_pos: 0,
            in_ring,
            stages,
            scratch: ConvolveScratch::default(),
        })
    }

    pub fn reset(&mut self) {
        self.frame = 0;
        self.predelay_pos = 0;
        self.predelay_ring.fill([0.0; 2]);
        for ch in &mut self.in_ring {
            ch.fill(0.0);
        }
        for (ir_stage, state) in self.ir.stages.iter().zip(&mut self.stages) {
            let zero_spec: Arc<[Complex]> =
                Arc::from(vec![Complex::default(); ir_stage.block_size + 1]);
            for ch_fdl in &mut state.fdl {
                for slot in ch_fdl.iter_mut() {
                    *slot = Arc::clone(&zero_spec);
                }
            }
            state.fdl_head = 0;
            for ch_out in &mut state.out_ring {
                ch_out.fill(0.0);
            }
        }
    }

    pub fn channels(&self) -> usize {
        self.ir.audio_channels()
    }

    /// Process one frame with exact 0-sample latency.
    ///
    /// When `commit == false`, computes the exact current-frame output without
    /// mutating any internal ring or FDL state (used by event-rate previews).
    pub fn process_frame(
        &mut self,
        input: [f64; 2],
        mix: f64,
        wet_gain: f64,
        commit: bool,
    ) -> DspResult<[f64; 2]> {
        let channels = self.ir.audio_channels();
        if !mix.is_finite()
            || !(0.0..=1.0).contains(&mix)
            || !wet_gain.is_finite()
            || wet_gain < 0.0
            || input[..channels].iter().any(|v| !v.is_finite())
        {
            return Err(RenderError::Nonfinite(
                "convolver input or parameter is outside its finite range".into(),
            ));
        }

        let feed = if self.predelay_frames > 0 {
            self.predelay_ring[self.predelay_pos]
        } else {
            input
        };

        let mask = self.ir.in_ring_len - 1;
        let cur = self.frame as usize;
        let head_len = self.ir.head_len;
        let layout = self.ir.layout;

        let mut wet = [0.0_f64; 2];
        for (out_ch, wet_slot) in wet.iter_mut().enumerate().take(channels) {
            let mut acc = 0.0_f64;
            for &(in_ch, ir_path) in layout.contributors(out_ch) {
                let h = &self.ir.head[ir_path];
                acc += h[0] * feed[in_ch];
                let ring = &self.in_ring[in_ch];
                for (k, &hk) in h.iter().enumerate().skip(1).take(head_len - 1) {
                    acc += hk * ring[cur.wrapping_sub(k) & mask];
                }
            }
            for (ir_stage, st) in self.ir.stages.iter().zip(&self.stages) {
                acc += st.out_ring[out_ch][cur % ir_stage.out_ring_len];
            }
            *wet_slot = acc;
        }

        let one_minus_mix = 1.0 - mix;
        let mut out = [0.0_f64; 2];
        for c in 0..channels {
            let y = one_minus_mix * input[c] + mix * (wet_gain * wet[c]);
            if !y.is_finite() {
                return Err(RenderError::Nonfinite(
                    "convolver produced a nonfinite sample".into(),
                ));
            }
            out[c] = y;
        }

        if !commit {
            return Ok(out);
        }

        // Commit state updates only after validating finiteness of output.
        if self.predelay_frames > 0 {
            self.predelay_ring[self.predelay_pos] = input;
            let next_pd = self.predelay_pos + 1;
            self.predelay_pos = if next_pd == self.predelay_frames {
                0
            } else {
                next_pd
            };
        }
        let write_idx = cur & mask;
        for (in_ch, ring) in self.in_ring.iter_mut().enumerate().take(channels) {
            ring[write_idx] = feed[in_ch];
        }

        let next_frame = self.frame + 1;
        if !self.stages.is_empty() {
            let plans = fft_plans();
            for (ir_stage, state) in self.ir.stages.iter().zip(&mut self.stages) {
                let b = ir_stage.block_size;
                if !next_frame.is_multiple_of(b as u64) {
                    continue;
                }
                let n2 = 2 * b;
                let bins = b + 1;
                if self.scratch.real.len() < n2 {
                    self.scratch.real.resize(n2, 0.0);
                }
                if self.scratch.fft.len() < b {
                    self.scratch.fft.resize(b, Complex::default());
                }
                if self.scratch.acc.len() < bins {
                    self.scratch.acc.resize(bins, Complex::default());
                }
                let plan = &plans.plans[ir_stage.stage_idx];

                // Advance FDL head backward modulo `partitions` so slot `head + p`
                // always points to the spectrum from `p` blocks ago.
                state.fdl_head = if state.fdl_head == 0 {
                    ir_stage.partitions - 1
                } else {
                    state.fdl_head - 1
                };

                // Forward real-FFT for each input channel over `[next_frame - 2B .. next_frame)`.
                let start_idx = (next_frame as usize).wrapping_sub(n2);
                for (in_ch, ring) in self.in_ring.iter().enumerate().take(channels) {
                    let real_buf = &mut self.scratch.real[..n2];
                    let first_pos = start_idx & mask;
                    let tail_len = (self.ir.in_ring_len - first_pos).min(n2);
                    real_buf[..tail_len].copy_from_slice(&ring[first_pos..first_pos + tail_len]);
                    if tail_len < n2 {
                        real_buf[tail_len..].copy_from_slice(&ring[..n2 - tail_len]);
                    }
                    let mut spec = vec![Complex::default(); bins];
                    plan.rfft(real_buf, &mut spec, &mut self.scratch.fft[..b]);
                    if spec.iter().any(|c| !c.is_finite()) {
                        return Err(RenderError::Nonfinite(
                            "convolver FFT produced a nonfinite value".into(),
                        ));
                    }
                    state.fdl[in_ch][state.fdl_head] = Arc::from(spec);
                }

                // Frequency-domain MAC + inverse real-FFT per output channel.
                let out_base = next_frame as usize + ir_stage.delay;
                let ring_len = ir_stage.out_ring_len;
                for out_ch in 0..channels {
                    let acc = &mut self.scratch.acc[..bins];
                    acc.fill(Complex::default());
                    for &(in_ch, ir_path) in layout.contributors(out_ch) {
                        let ch_fdl = &state.fdl[in_ch];
                        let h_parts = &ir_stage.spectra[ir_path];
                        for (p, h_spec) in h_parts.iter().enumerate() {
                            let slot = (state.fdl_head + p) % ir_stage.partitions;
                            let x_spec = &ch_fdl[slot];
                            for ((a, &x), &h) in
                                acc.iter_mut().zip(x_spec.iter()).zip(h_spec.iter())
                            {
                                *a = a.add(x.mul(h));
                            }
                        }
                    }
                    let real_out = &mut self.scratch.real[..n2];
                    plan.irfft(acc, real_out, &mut self.scratch.fft[..b]);
                    let valid = &real_out[b..n2];
                    if valid.iter().any(|v| !v.is_finite()) {
                        return Err(RenderError::Nonfinite(
                            "convolver IFFT produced a nonfinite sample".into(),
                        ));
                    }
                    let out_ring = &mut state.out_ring[out_ch];
                    let pos0 = out_base % ring_len;
                    let first = (ring_len - pos0).min(b);
                    out_ring[pos0..pos0 + first].copy_from_slice(&valid[..first]);
                    if first < b {
                        out_ring[..b - first].copy_from_slice(&valid[first..]);
                    }
                }
            }
        }

        self.frame = next_frame;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded_signal(len: usize, seed: u64) -> Vec<f64> {
        let mut s = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        (0..len)
            .map(|_| {
                s = s.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = s;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^= z >> 31;
                ((z >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
            })
            .collect()
    }

    fn direct_fir(input: &[f64], ir: &[f64]) -> Vec<f64> {
        let mut out = vec![0.0_f64; input.len()];
        for n in 0..input.len() {
            let max_k = (n + 1).min(ir.len());
            let mut sum = 0.0;
            for k in 0..max_k {
                sum += ir[k] * input[n - k];
            }
            out[n] = sum;
        }
        out
    }

    #[test]
    fn real_fft_roundtrip_matches_within_1e_13_for_all_stage_sizes() {
        let plans = fft_plans();
        for (idx, spec) in STAGES.iter().enumerate() {
            let n2 = 2 * spec.block_size;
            let input = seeded_signal(n2, 100 + idx as u64);
            let mut bins = vec![Complex::default(); spec.block_size + 1];
            let mut scratch = vec![Complex::default(); spec.block_size];
            let mut recovered = vec![0.0_f64; n2];
            plans.plans[idx].rfft(&input, &mut bins, &mut scratch);
            plans.plans[idx].irfft(&bins, &mut recovered, &mut scratch);
            let max_err = input
                .iter()
                .zip(&recovered)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                max_err < 1e-13,
                "FFT size {n2} roundtrip error {max_err:e} exceeds 1e-13"
            );
        }
    }

    #[test]
    fn nupc_matches_direct_fir_within_1e_12_across_all_stage_boundaries() {
        // Test IR lengths spanning every single stage boundary:
        // 1 (head only), 128 (head full), 129 (stage 0 start), 640 (stage 0 full),
        // 641 (stage 1 start), 2048 (stage 1 mid), 2689 (stage 2 start),
        // 8192 (synth.convolve max), 12000 (stage 3 active).
        for &ir_len in &[1usize, 128, 129, 640, 641, 2_048, 2_689, 8_192, 12_000] {
            let ir_data: Vec<f64> = seeded_signal(ir_len, ir_len as u64)
                .into_iter()
                .enumerate()
                .map(|(k, v)| v * (-3.0 * k as f64 / ir_len as f64).exp() * 0.1)
                .collect();
            let sig_len = (ir_len + 1_500).min(14_000);
            let x = seeded_signal(sig_len, 42 + ir_len as u64);
            let expected = direct_fir(&x, &ir_data);

            let prepared = Arc::new(PreparedIr::from_paths(IrLayout::Mono, &[ir_data]).unwrap());
            let mut conv = PartitionedConvolver::new(prepared, 0).unwrap();
            let mut actual = Vec::with_capacity(sig_len);
            for &sample in &x {
                let y = conv.process_frame([sample, 0.0], 1.0, 1.0, true).unwrap();
                actual.push(y[0]);
            }

            let max_err = expected
                .iter()
                .zip(&actual)
                .map(|(a, b)| (a - b).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                max_err < 1e-12,
                "ir_len={ir_len}: max abs error {max_err:e} exceeds 1e-12"
            );
        }
    }

    #[test]
    fn nupc_4s_true_stereo_and_predelay_match_direct_fir_and_checkpoint_bit_for_bit() {
        // 192,000-frame (4 s at 48 kHz) true-stereo IR with sparse impulses at
        // every stage offset (0, 127, 128, 639, 640, 2687, 2688, 10879, 10880,
        // 50000, 191999) so direct verification is O(N * taps) and tests all 4
        // stages + 4 paths (LL/LR/RL/RR) + predelay!
        let ir_len = 192_000usize;
        let taps: &[(usize, [f64; 4])] = &[
            (0, [0.5, 0.1, -0.1, 0.4]),
            (127, [0.2, -0.05, 0.05, 0.25]),
            (128, [-0.15, 0.08, -0.07, 0.12]),
            (639, [0.1, 0.04, -0.03, -0.11]),
            (640, [0.09, -0.06, 0.05, 0.08]),
            (2_687, [-0.07, 0.03, 0.04, -0.05]),
            (2_688, [0.06, -0.02, -0.03, 0.07]),
            (10_879, [0.05, 0.02, -0.02, 0.04]),
            (10_880, [-0.04, 0.03, 0.01, -0.06]),
            (50_000, [0.03, -0.01, 0.02, 0.03]),
            (191_999, [0.02, 0.01, -0.01, 0.02]),
        ];
        let mut paths = vec![vec![0.0_f64; ir_len]; 4];
        for &(pos, vals) in taps {
            for p in 0..4 {
                paths[p][pos] = vals[p];
            }
        }
        let prepared = Arc::new(PreparedIr::from_paths(IrLayout::TrueStereo, &paths).unwrap());
        let predelay = 37usize;
        let total = 195_000usize;
        let xl = seeded_signal(total, 1001);
        let xr = seeded_signal(total, 2002);

        let mut conv = PartitionedConvolver::new(Arc::clone(&prepared), predelay).unwrap();
        let mut checkpoint = None;
        let mut full_out = Vec::with_capacity(total);
        for n in 0..total {
            if n == 60_123 {
                checkpoint = Some(conv.clone());
            }
            let y = conv.process_frame([xl[n], xr[n]], 0.75, 1.2, true).unwrap();
            full_out.push(y);
        }

        // Verify exact match against analytical sparse FIR + predelay across all 195,000 frames.
        let mut max_err = 0.0_f64;
        for n in 0..total {
            let mut wet_l = 0.0;
            let mut wet_r = 0.0;
            for &(pos, vals) in taps {
                let d = pos + predelay;
                if n >= d {
                    let in_l = xl[n - d];
                    let in_r = xr[n - d];
                    wet_l += vals[0] * in_l + vals[2] * in_r;
                    wet_r += vals[1] * in_l + vals[3] * in_r;
                }
            }
            let exp_l = 0.25 * xl[n] + 0.75 * (1.2 * wet_l);
            let exp_r = 0.25 * xr[n] + 0.75 * (1.2 * wet_r);
            max_err = max_err
                .max((full_out[n][0] - exp_l).abs())
                .max((full_out[n][1] - exp_r).abs());
        }
        assert!(
            max_err < 1e-12,
            "4s true-stereo + predelay max error {max_err:e} exceeds 1e-12"
        );

        // Verify cloned checkpoint resumes bit-for-bit identically.
        let mut resumed = checkpoint.unwrap();
        for n in 60_123..total {
            let y = resumed
                .process_frame([xl[n], xr[n]], 0.75, 1.2, true)
                .unwrap();
            assert_eq!(y[0].to_bits(), full_out[n][0].to_bits(), "L drift at {n}");
            assert_eq!(y[1].to_bits(), full_out[n][1].to_bits(), "R drift at {n}");
        }
    }

    #[test]
    fn preview_frame_does_not_mutate_state_and_matches_committed_frame() {
        let ir = seeded_signal(1_500, 77);
        let prepared = Arc::new(PreparedIr::from_paths(IrLayout::Mono, &[ir]).unwrap());
        let mut conv = PartitionedConvolver::new(prepared, 0).unwrap();
        let x = seeded_signal(400, 88);
        for &sample in &x {
            let prev = conv.process_frame([sample, 0.0], 0.5, 1.5, false).unwrap();
            let committed = conv.process_frame([sample, 0.0], 0.5, 1.5, true).unwrap();
            assert_eq!(prev[0].to_bits(), committed[0].to_bits());
        }
    }

    #[test]
    #[ignore]
    fn bench_4s_true_stereo_convolve_ns_per_frame() {
        let ir_len = 4 * 48_000usize;
        let paths = vec![
            seeded_signal(ir_len, 11),
            seeded_signal(ir_len, 12),
            seeded_signal(ir_len, 13),
            seeded_signal(ir_len, 14),
        ];
        let t_prep = std::time::Instant::now();
        let prepared = Arc::new(PreparedIr::from_paths(IrLayout::TrueStereo, &paths).unwrap());
        let prep_ms = t_prep.elapsed().as_secs_f64() * 1e3;

        let mut conv = PartitionedConvolver::new(prepared, 480).unwrap();
        let frames = 4 * 48_000usize; // 4 seconds of audio
        let xl = seeded_signal(frames, 21);
        let xr = seeded_signal(frames, 22);
        let mut sink = 0.0_f64;
        let t_run = std::time::Instant::now();
        for i in 0..frames {
            let y = conv.process_frame([xl[i], xr[i]], 0.5, 1.0, true).unwrap();
            sink += y[0] + y[1];
        }
        let elapsed = t_run.elapsed();
        let ns_per_frame = elapsed.as_nanos() as f64 / frames as f64;
        let realtime_x = (frames as f64 / 48_000.0) / elapsed.as_secs_f64();
        let work_units = convolve_sample_work(ir_len as u64, 4);
        eprintln!(
            "BENCH 4s true-stereo (192k frames, 4 paths): prepare={prep_ms:.1} ms, render={:.2} ms ({ns_per_frame:.1} ns/frame, {realtime_x:.1}x realtime), work={work_units} units/frame, sink={sink:.3e}",
            elapsed.as_secs_f64() * 1e3
        );
        assert!(sink.is_finite());
    }
}
