//! Pitched sample data and key zones for `synth.sample/1` voice-graph nodes.
//!
//! A library `sample` declaration either decodes one finite mono or stereo WAV
//! into the plan or names a mono or stereo core PCM file that the plan carries
//! as an ordinary (optionally disk-backed) audio asset. Either way it keeps its
//! sample rate and channel count and records a 12-TET root key and an optional
//! forward sustain loop.
//! Playback uses the core linear interpolator; no resampler, crossfade, or
//! normalization is inferred.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use num_traits::{One, Signed, ToPrimitive, Zero};

use crate::exact::Rational;
use crate::plan::PlanError;

/// Declarations per library set. Large multisample atlases share one backing
/// audio asset so increasing this limit does not multiply file descriptors.
pub const MAX_LIBRARY_SAMPLE_DECLARATIONS: usize = 2_048;
/// Zones per `synth.sample/1` node.
pub const MAX_SAMPLE_ZONES: usize = 2_048;
/// Maximum simultaneous overlapping zones activated by one `synth.sample/1` note.
pub const MAX_ACTIVE_SAMPLE_LAYERS: usize = 16;
/// Maximum round-robin cycle length per group (`2..=32`).
pub const MAX_RR_COUNT: u8 = 32;
/// Maximum byte length of a `rr_group` identifier.
pub const MAX_RR_GROUP_BYTES: usize = 64;
/// Default round-robin group name when `rr_index`/`rr_count` omits `rr_group`.
pub const DEFAULT_RR_GROUP: &str = "__default";
/// Default legato crossfade duration (`30ms`) for `on_join = crossfade`.
pub const DEFAULT_SAMPLE_JOIN_FADE_SECONDS: f64 = 0.03;
/// Encoded WAV bytes per declaration.
pub const MAX_SAMPLE_WAV_BYTES: usize = 16 * 1024 * 1024;
/// Root and zone keys use the 12-TET key numbers 0 through 127 (C-1..G9).
pub const MAX_SAMPLE_KEY: i64 = 127;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentSample {
    pub id: String,
    pub rate_hz: u32,
    /// 1 (mono) or 2 (stereo). Absent on the wire means mono, so mono
    /// payloads are unchanged.
    #[serde(default = "mono", skip_serializing_if = "is_mono")]
    pub channels: u8,
    /// Key at which the sample plays at its recorded rate.
    pub root_key: i64,
    /// Forward sustain loop `[start, end)` in slice-relative sample frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_frames: Option<[u64; 2]>,
    /// Optional crossfade width at the loop tail, in frames. Absent/zero skips
    /// crossfading so existing payloads and renders remain byte-identical.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub loop_crossfade_frames: u64,
    /// Embedded values, interleaved by channel; empty when the data is a plan
    /// audio asset.
    pub samples: Vec<f32>,
    /// Plan audio asset holding the data instead of `samples`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<SampleAsset>,
}

fn mono() -> u8 {
    1
}

fn is_mono(channels: &u8) -> bool {
    *channels == 1
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Reference from an asset-backed sample to its plan audio asset, which has
/// the sample's channel count. `offset_frames = None` selects the whole asset;
/// `Some(offset)` selects a slice `[offset, offset + frames)` within a shared
/// PCM atlas asset.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleAsset {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_frames: Option<u64>,
    pub frames: u64,
}

impl SampleAsset {
    pub fn offset(&self) -> u64 {
        self.offset_frames.unwrap_or(0)
    }
}

/// Frames an asset-backed sample may declare: the disk-media byte ceiling.
pub const MAX_SAMPLE_ASSET_FRAMES: u64 = crate::disk_media::MAX_DISK_MEDIA_TOTAL_BYTES / 4;

/// Provenance of an embedded sample, like a wavetable source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleSource {
    pub sample: String,
    pub file: String,
    pub object: String,
    pub path: String,
    pub hash: String,
}

/// Inclusive key range `[low_key, high_key]` played by one sample, with an
/// optional velocity layer, per-edge crossfade widths, and optional round-robin
/// slot assignment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleZone {
    pub sample: String,
    pub low_key: i64,
    pub high_key: i64,
    /// Velocity layer `[low, high)`; `high = 1` includes velocity 1.
    /// Absent means the whole range `[0, 1]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<SamplePair>,
    /// Fade widths in semitones inward from the low and high key edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fade: Option<SamplePair>,
    /// Fade widths inward from the low and high velocity edges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity_fade: Option<SamplePair>,
    /// Optional round-robin group name (defaults to [`DEFAULT_RR_GROUP`] when
    /// `rr_index`/`rr_count` are set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rr_group: Option<String>,
    /// Optional 0-based round-robin slot index (`0..rr_count`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rr_index: Option<u8>,
    /// Optional round-robin cycle length (`2..=32`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rr_count: Option<u8>,
}

impl SampleZone {
    pub fn effective_rr_group(&self) -> Option<&str> {
        self.rr_index
            .map(|_| self.rr_group.as_deref().unwrap_or(DEFAULT_RR_GROUP))
    }
}

/// An exact `[low, high]` pair of dimensionless rationals.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamplePair {
    #[serde(with = "crate::plan::rational_serde")]
    pub low: Rational,
    #[serde(with = "crate::plan::rational_serde")]
    pub high: Rational,
}

impl SamplePair {
    fn f64s(&self) -> (f64, f64) {
        (
            self.low.to_f64().unwrap_or(f64::NAN),
            self.high.to_f64().unwrap_or(f64::NAN),
        )
    }
}

/// Crossfade curve applied to each axis gain of a sample zone and loop crossfade.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleFadeShape {
    #[default]
    Linear,
    EqualPower,
}

impl SampleFadeShape {
    pub fn is_linear(&self) -> bool {
        *self == Self::Linear
    }
}

/// Resampling interpolation kernel used by `synth.sample/1`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleInterpolation {
    #[default]
    Linear,
    Cubic,
    Sinc8,
}

impl SampleInterpolation {
    pub fn is_linear(&self) -> bool {
        *self == Self::Linear
    }

    pub fn from_symbol(symbol: &str) -> Option<Self> {
        match symbol {
            "linear" => Some(Self::Linear),
            "cubic" => Some(Self::Cubic),
            "sinc8" => Some(Self::Sinc8),
            _ => None,
        }
    }

    pub const fn sample_work(self) -> u64 {
        match self {
            Self::Linear => 1,
            Self::Cubic => 2,
            Self::Sinc8 => 4,
        }
    }
}

/// When a `synth.sample/1` node triggers playback: at note-on (`attack`) or
/// at note-off (`release`, consuming `release_velocity`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleTrigger {
    #[default]
    Attack,
    Release,
}

impl SampleTrigger {
    pub fn is_attack(&self) -> bool {
        *self == Self::Attack
    }
}

/// How a `synth.sample/1` node handles connected notes (`NoteJoin`): glide the
/// existing layers' pitch (`pitch`) or crossfade into the joined note's zone
/// (`crossfade`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SampleJoin {
    #[default]
    Pitch,
    Crossfade,
}

impl SampleJoin {
    pub fn is_pitch(&self) -> bool {
        *self == Self::Pitch
    }
}

fn error(code: &str, path: impl Into<String>, message: impl Into<String>) -> PlanError {
    PlanError {
        code: code.into(),
        path: path.into(),
        message: message.into(),
        span: None,
    }
}

fn key_in_range(key: i64) -> bool {
    (0..=MAX_SAMPLE_KEY).contains(&key)
}

/// 12-TET frequency of a key number, with A4 = key 69 = 440 Hz.
pub fn key_hz(key: i64) -> f64 {
    440.0 * 2_f64.powf((key as f64 - 69.0) / 12.0)
}

impl InstrumentSample {
    /// Decode a finite mono or stereo PCM or binary32-float WAV. Unlike a
    /// wavetable, the WAV sample rate is the recorded playback rate.
    pub fn from_wav(
        id: impl Into<String>,
        bytes: &[u8],
        root_key: i64,
        loop_frames: Option<[u64; 2]>,
    ) -> Result<Self, PlanError> {
        if bytes.len() > MAX_SAMPLE_WAV_BYTES {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "sample.wav",
                format!("WAV input exceeds {MAX_SAMPLE_WAV_BYTES} bytes"),
            ));
        }
        let mut reader = hound::WavReader::new(Cursor::new(bytes)).map_err(wav_error)?;
        let spec = reader.spec();
        if !matches!(spec.channels, 1 | 2) {
            return Err(error(
                "E_RANGE",
                "sample.wav.channels",
                format!(
                    "sample WAV must be mono or stereo, found {} channels",
                    spec.channels
                ),
            ));
        }
        let channels = spec.channels as u8;
        // Embedded values are interleaved, so a stereo frame holds two.
        let declared = usize::try_from(reader.duration())
            .ok()
            .and_then(|frames| frames.checked_mul(usize::from(channels)))
            .ok_or_else(|| {
                error(
                    "E_RESOURCE_LIMIT",
                    "sample.samples",
                    "WAV sample count cannot be represented on this platform",
                )
            })?;
        if declared > crate::graph::MAX_EMBEDDED_SAMPLES {
            return Err(error(
                "E_RESOURCE_LIMIT",
                "sample.samples",
                format!(
                    "sample has {declared} values; the embedded limit is {}",
                    crate::graph::MAX_EMBEDDED_SAMPLES
                ),
            ));
        }
        let mut samples = Vec::with_capacity(declared);
        match (spec.sample_format, spec.bits_per_sample) {
            (hound::SampleFormat::Int, bits @ (8 | 16 | 24 | 32)) => {
                let scale = 2_f64.powi(i32::from(bits) - 1);
                for decoded in reader.samples::<i32>() {
                    samples.push((f64::from(decoded.map_err(wav_error)?) / scale) as f32);
                }
            }
            (hound::SampleFormat::Float, 32) => {
                for decoded in reader.samples::<f32>() {
                    samples.push(decoded.map_err(wav_error)?);
                }
            }
            (format, bits) => {
                return Err(error(
                    "E_CAPABILITY",
                    "sample.wav.format",
                    format!("unsupported WAV sample format {format:?}/{bits}-bit"),
                ))
            }
        }
        if samples.len() != declared {
            return Err(error(
                "E_SYNTAX",
                "sample.wav",
                format!(
                    "WAV data decoded {} samples but declared {declared}",
                    samples.len()
                ),
            ));
        }
        let sample = Self {
            id: id.into(),
            rate_hz: spec.sample_rate,
            channels,
            root_key,
            loop_frames,
            loop_crossfade_frames: 0,
            samples,
            asset: None,
        };
        sample.validate()?;
        Ok(sample)
    }

    pub fn from_wav_with_crossfade(
        id: impl Into<String>,
        bytes: &[u8],
        root_key: i64,
        loop_frames: Option<[u64; 2]>,
        loop_crossfade_frames: u64,
    ) -> Result<Self, PlanError> {
        let mut sample = Self::from_wav(id, bytes, root_key, loop_frames)?;
        sample.loop_crossfade_frames = loop_crossfade_frames;
        sample.validate()?;
        Ok(sample)
    }

    pub fn validate(&self) -> Result<(), PlanError> {
        if self.rate_hz == 0 {
            return Err(error(
                "E_RANGE",
                "sample.rate_hz",
                "sample rate must be positive",
            ));
        }
        if !matches!(self.channels, 1 | 2) {
            return Err(error(
                "E_RANGE",
                "sample.channels",
                "sample channels must be 1 or 2",
            ));
        }
        if !self
            .samples
            .len()
            .is_multiple_of(usize::from(self.channels))
        {
            return Err(error(
                "E_RANGE",
                "sample.samples",
                "embedded values must hold whole interleaved frames",
            ));
        }
        match &self.asset {
            None if self.samples.is_empty()
                || self.samples.len() > crate::graph::MAX_EMBEDDED_SAMPLES =>
            {
                return Err(error(
                    if self.samples.is_empty() {
                        "E_RANGE"
                    } else {
                        "E_RESOURCE_LIMIT"
                    },
                    "sample.samples",
                    format!(
                        "sample must have 1 through {} values",
                        crate::graph::MAX_EMBEDDED_SAMPLES
                    ),
                ));
            }
            None => {}
            Some(asset) => {
                crate::plan::validate_identifier(&asset.id, "sample.asset.id")?;
                let end = asset.offset().checked_add(asset.frames);
                if !self.samples.is_empty()
                    || asset.frames == 0
                    || end.is_none_or(|end| end > MAX_SAMPLE_ASSET_FRAMES)
                {
                    return Err(error(
                        "E_RANGE",
                        "sample.asset",
                        "an asset-backed sample has no embedded values and a positive bounded frame slice",
                    ));
                }
            }
        }
        if let Some(index) = self.samples.iter().position(|value| !value.is_finite()) {
            return Err(error(
                "E_NONFINITE",
                format!("sample.samples[{index}]"),
                "sample values must be finite",
            ));
        }
        if !key_in_range(self.root_key) {
            return Err(error(
                "E_RANGE",
                "sample.root_key",
                format!("root key must be 0 through {MAX_SAMPLE_KEY}"),
            ));
        }
        if let Some([start, end]) = self.loop_frames {
            if start >= end || end > self.frames() {
                return Err(error(
                    "E_RANGE",
                    "sample.loop_frames",
                    "loop must satisfy 0 <= start < end <= frames",
                ));
            }
            if self.loop_crossfade_frames > 0 {
                let max_xfade = start.min((end - start) / 2);
                if self.loop_crossfade_frames > max_xfade {
                    return Err(error(
                        "E_RANGE",
                        "sample.loop_crossfade_frames",
                        "loop_crossfade must satisfy 0 <= crossfade <= min(loop_start, (loop_end - loop_start) / 2)",
                    ));
                }
            }
        } else if self.loop_crossfade_frames > 0 {
            return Err(error(
                "E_RANGE",
                "sample.loop_crossfade_frames",
                "loop_crossfade requires a sustain loop",
            ));
        }
        Ok(())
    }

    pub fn root_hz(&self) -> f64 {
        key_hz(self.root_key)
    }

    /// Recorded frames, embedded or in the referenced asset.
    pub fn frames(&self) -> u64 {
        self.asset.as_ref().map_or(
            (self.samples.len() / usize::from(self.channels.max(1))) as u64,
            |asset| asset.frames,
        )
    }
}

/// Fixed 5-band × 257-phase × 8-tap Hann-windowed sinc interpolation table.
/// Built deterministically once in binary64 with exact unity DC normalization.
const SINC8_BANDS: [f64; 5] = [1.0, std::f64::consts::FRAC_1_SQRT_2, 0.5, 0.25, 0.125];
const SINC8_PHASES: usize = 256;
const SINC8_TAPS: usize = 8;

struct Sinc8Table {
    /// `[band][phase][tap]` with `phase ∈ 0..=256` (`phi = phase / 256.0`) and
    /// `tap` corresponding to `k = -3..=4`.
    weights: [[[f64; SINC8_TAPS]; SINC8_PHASES + 1]; 5],
}

static SINC8_TABLE: OnceLock<Sinc8Table> = OnceLock::new();

impl Sinc8Table {
    fn build() -> Self {
        let mut weights = [[[0.0; SINC8_TAPS]; SINC8_PHASES + 1]; 5];
        for (band_weights, &fc) in weights.iter_mut().zip(SINC8_BANDS.iter()) {
            for (phase, phase_weights) in band_weights.iter_mut().enumerate() {
                let phi = phase as f64 / SINC8_PHASES as f64;
                let mut raw = [0.0; SINC8_TAPS];
                let mut sum = 0.0;
                for (tap_idx, slot) in raw.iter_mut().enumerate() {
                    let k = tap_idx as i32 - 3;
                    let u = f64::from(k) - phi;
                    let window = if u.abs() < 4.0 {
                        0.5 * (1.0 + (std::f64::consts::PI * u / 4.0).cos())
                    } else {
                        0.0
                    };
                    let sinc = if u == 0.0 {
                        1.0
                    } else {
                        let x = std::f64::consts::PI * fc * u;
                        x.sin() / x
                    };
                    let val = fc * sinc * window;
                    *slot = val;
                    sum += val;
                }
                for (slot, &val) in phase_weights.iter_mut().zip(raw.iter()) {
                    *slot = val / sum;
                }
            }
        }
        Self { weights }
    }

    fn select_band(step: f64) -> usize {
        let target_fc = if step <= 1.0 {
            1.0
        } else {
            (0.9 / step).min(1.0)
        };
        SINC8_BANDS
            .iter()
            .position(|&fc| fc <= target_fc)
            .unwrap_or(SINC8_BANDS.len() - 1)
    }
}

/// Runtime sample data: embedded values or a shared, possibly disk-backed,
/// audio buffer with the sample's channel count and optional atlas offset.
#[derive(Debug)]
pub(crate) struct SamplePlayback {
    sample: InstrumentSample,
    buffer: Option<Arc<crate::audio_buffer::AudioBuffer>>,
    offset_frames: u64,
}

impl SamplePlayback {
    pub(crate) fn embedded(sample: InstrumentSample) -> Self {
        Self {
            sample,
            buffer: None,
            offset_frames: 0,
        }
    }

    /// Bind an asset-backed sample (whole asset or atlas slice) to its
    /// validated buffer.
    pub(crate) fn from_buffer(
        sample: InstrumentSample,
        buffer: Arc<crate::audio_buffer::AudioBuffer>,
    ) -> Result<Self, PlanError> {
        let asset_ref = sample.asset.as_ref().ok_or_else(|| {
            error(
                "E_ASSET",
                "instruments.samples.asset",
                "asset-backed playback requires a sample asset reference",
            )
        })?;
        let offset_frames = asset_ref.offset();
        let frames_ok = match asset_ref.offset_frames {
            None => buffer.frames() == asset_ref.frames,
            Some(offset) => {
                asset_ref.frames > 0
                    && offset
                        .checked_add(asset_ref.frames)
                        .is_some_and(|end| end <= buffer.frames())
            }
        };
        if buffer.channels() != sample.channels || buffer.rate_hz() != sample.rate_hz || !frames_ok
        {
            return Err(error(
                "E_ASSET",
                "instruments.samples.asset",
                "sample asset must have the declared channels, rate and frames",
            ));
        }
        Ok(Self {
            sample,
            buffer: Some(buffer),
            offset_frames,
        })
    }

    pub(crate) fn sample(&self) -> &InstrumentSample {
        &self.sample
    }

    /// Compute the initial slice-relative sample position for a note-on
    /// `offset_seconds`. Wraps inside the sustain loop when the offset lands at
    /// or past the loop end; past the end of an unlooped sample yields silence.
    pub(crate) fn initial_position(&self, offset_seconds: f64) -> f64 {
        if offset_seconds == 0.0 {
            return 0.0;
        }
        let pos = offset_seconds * f64::from(self.sample.rate_hz);
        match self.sample.loop_frames {
            Some([start, end]) if pos >= end as f64 => {
                let (start, end) = (start as f64, end as f64);
                start + (pos - start).rem_euclid(end - start)
            }
            _ => pos,
        }
    }

    fn frame_index(&self, slice_frame: i64, wrap_loop: bool) -> Option<u64> {
        if wrap_loop {
            if let Some([start, end]) = self.sample.loop_frames {
                let (a, b) = (start as i64, end as i64);
                let wrapped = a + (slice_frame - a).rem_euclid(b - a);
                return Some(self.offset_frames + wrapped as u64);
            }
        }
        if slice_frame >= 0 && (slice_frame as u64) < self.sample.frames() {
            Some(self.offset_frames + slice_frame as u64)
        } else {
            None
        }
    }

    fn at_pair(
        &self,
        left: Option<u64>,
        right: Option<u64>,
        channel: usize,
    ) -> Result<(f64, f64), PlanError> {
        match &self.buffer {
            Some(buffer) => buffer.sample_pair(left, right, channel),
            None => {
                let ch = usize::from(self.sample.channels);
                let l = match left {
                    Some(i) => f64::from(self.sample.samples[i as usize * ch + channel]),
                    None => 0.0,
                };
                let r = match right {
                    Some(i) => f64::from(self.sample.samples[i as usize * ch + channel]),
                    None => 0.0,
                };
                Ok((l, r))
            }
        }
    }

    fn read_window<const N: usize>(
        &self,
        indices: [Option<u64>; N],
        channel: usize,
    ) -> Result<[f64; N], PlanError> {
        match &self.buffer {
            Some(buffer) => buffer.sample_window(indices, channel),
            None => {
                let ch = usize::from(self.sample.channels);
                let mut out = [0.0; N];
                for (slot, index) in out.iter_mut().zip(indices) {
                    if let Some(i) = index {
                        *slot = f64::from(self.sample.samples[i as usize * ch + channel]);
                    }
                }
                Ok(out)
            }
        }
    }

    fn read_kernel(
        &self,
        position: f64,
        channel: usize,
        interpolation: SampleInterpolation,
        step: f64,
        wrap_loop: bool,
    ) -> Result<f64, PlanError> {
        let floor = position.floor();
        let frac = position - floor;
        let base = floor as i64;
        match interpolation {
            SampleInterpolation::Linear => {
                let left = self.frame_index(base, wrap_loop);
                let right = self.frame_index(base + 1, wrap_loop);
                let (l, r) = self.at_pair(left, right, channel)?;
                Ok((1.0 - frac) * l + frac * r)
            }
            SampleInterpolation::Cubic => {
                let indices = [
                    self.frame_index(base - 1, wrap_loop),
                    self.frame_index(base, wrap_loop),
                    self.frame_index(base + 1, wrap_loop),
                    self.frame_index(base + 2, wrap_loop),
                ];
                let v = self.read_window(indices, channel)?;
                let c0 = v[1];
                let c1 = 0.5 * (v[2] - v[0]);
                let c2 = v[0] - 2.5 * v[1] + 2.0 * v[2] - 0.5 * v[3];
                let c3 = 0.5 * (v[3] - v[0]) + 1.5 * (v[1] - v[2]);
                Ok(((c3 * frac + c2) * frac + c1) * frac + c0)
            }
            SampleInterpolation::Sinc8 => {
                let indices = [
                    self.frame_index(base - 3, wrap_loop),
                    self.frame_index(base - 2, wrap_loop),
                    self.frame_index(base - 1, wrap_loop),
                    self.frame_index(base, wrap_loop),
                    self.frame_index(base + 1, wrap_loop),
                    self.frame_index(base + 2, wrap_loop),
                    self.frame_index(base + 3, wrap_loop),
                    self.frame_index(base + 4, wrap_loop),
                ];
                let v = self.read_window(indices, channel)?;
                let table = SINC8_TABLE.get_or_init(Sinc8Table::build);
                let band = Sinc8Table::select_band(step);
                let scaled = frac * SINC8_PHASES as f64;
                let phase_idx = (scaled.floor() as usize).min(SINC8_PHASES - 1);
                let phase_mix = scaled - phase_idx as f64;
                let row0 = &table.weights[band][phase_idx];
                let row1 = &table.weights[band][phase_idx + 1];
                let mut sum = 0.0;
                for tap in 0..SINC8_TAPS {
                    let w = row0[tap] + (row1[tap] - row0[tap]) * phase_mix;
                    sum += w * v[tap];
                }
                Ok(sum)
            }
        }
    }

    /// Core linear interpolation of one channel at a nonnegative source
    /// position (preserved for existing callers and bit-identity tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn value(&self, position: f64, channel: usize) -> Result<f64, PlanError> {
        self.value_with(
            position,
            channel,
            SampleInterpolation::Linear,
            SampleFadeShape::Linear,
            1.0,
        )
    }

    /// Interpolate one channel at `position` with the chosen kernel and loop
    /// crossfade curve. `step` is the current playback increment in source
    /// frames per engine frame (used by `Sinc8` anti-aliasing band selection).
    pub(crate) fn value_with(
        &self,
        position: f64,
        channel: usize,
        interpolation: SampleInterpolation,
        fade_shape: SampleFadeShape,
        step: f64,
    ) -> Result<f64, PlanError> {
        let xfade = self.sample.loop_crossfade_frames;
        if xfade > 0 {
            if let Some([start, end]) = self.sample.loop_frames {
                let tail_start = (end - xfade) as f64;
                if position >= tail_start && position < end as f64 {
                    let d = position - tail_start;
                    let u = d / xfade as f64;
                    let tail = self.read_kernel(position, channel, interpolation, step, false)?;
                    let lead = self.read_kernel(
                        (start - xfade) as f64 + d,
                        channel,
                        interpolation,
                        step,
                        false,
                    )?;
                    return Ok(match fade_shape {
                        SampleFadeShape::Linear => (1.0 - u) * tail + u * lead,
                        SampleFadeShape::EqualPower => {
                            (std::f64::consts::FRAC_PI_2 * u).cos() * tail
                                + (std::f64::consts::FRAC_PI_2 * u).sin() * lead
                        }
                    });
                }
                // With loop crossfade active, `[start - xfade, start)` smoothly
                // feeds into `start`, so multi-tap kernels read actual pre-loop
                // samples instead of wrapping across a raw discontinuity.
                return self.read_kernel(position, channel, interpolation, step, false);
            }
        }
        let wrap_loop = matches!(
            self.sample.loop_frames,
            Some([start, end]) if position >= start as f64 && position < end as f64
        );
        self.read_kernel(position, channel, interpolation, step, wrap_loop)
    }

    /// Advance a playback position by a positive step, wrapping inside the
    /// sustain loop once it has been reached.
    pub(crate) fn advance(&self, position: f64, step: f64) -> f64 {
        let next = position + step;
        match self.sample.loop_frames {
            Some([start, end]) if next >= end as f64 => {
                let (start, end) = (start as f64, end as f64);
                start + (next - start).rem_euclid(end - start)
            }
            _ => next,
        }
    }
}

/// Validate a node's zones against the sample identifiers. `channels_of`
/// returns a known sample's channel count, which must equal the node's
/// `channels`. Zones may overlap: every zone containing a note plays at its
/// crossfade gain.
pub fn validate_zones(
    zones: &[SampleZone],
    channels: u8,
    path: &str,
    channels_of: impl Fn(&str) -> Option<u8>,
) -> Result<(), PlanError> {
    if !matches!(channels, 1 | 2) {
        return Err(error(
            "E_RANGE",
            format!("{path}.channels"),
            "sample node channels must be 1 or 2",
        ));
    }
    if zones.is_empty() || zones.len() > MAX_SAMPLE_ZONES {
        return Err(error(
            if zones.is_empty() {
                "E_RANGE"
            } else {
                "E_RESOURCE_LIMIT"
            },
            format!("{path}.zones"),
            format!("sample nodes require 1 through {MAX_SAMPLE_ZONES} zones"),
        ));
    }
    let mut rr_groups: BTreeMap<&str, (u8, Vec<bool>)> = BTreeMap::new();
    for (index, zone) in zones.iter().enumerate() {
        let zone_path = format!("{path}.zones[{index}]");
        if !key_in_range(zone.low_key)
            || !key_in_range(zone.high_key)
            || zone.low_key > zone.high_key
        {
            return Err(error(
                "E_RANGE",
                zone_path,
                format!("zone keys must satisfy 0 <= low <= high <= {MAX_SAMPLE_KEY}"),
            ));
        }
        let (v0, v1) = velocity_bounds(zone);
        if v0.is_negative() || v0 >= v1 || v1 > Rational::one() {
            return Err(error(
                "E_RANGE",
                format!("{zone_path}.velocity"),
                "zone velocity must satisfy 0 <= low < high <= 1",
            ));
        }
        let key_span = Rational::from_integer((zone.high_key - zone.low_key + 1).into());
        for (fade, span, name) in [
            (&zone.key_fade, key_span, "key_fade"),
            (&zone.velocity_fade, &v1 - &v0, "velocity_fade"),
        ] {
            if let Some(fade) = fade {
                if fade.low.is_negative()
                    || fade.high.is_negative()
                    || &fade.low + &fade.high > span
                {
                    return Err(error(
                        "E_RANGE",
                        format!("{zone_path}.{name}"),
                        format!("{name} widths must be nonnegative and fit inside the zone"),
                    ));
                }
            }
        }
        if zone.rr_index.is_some() != zone.rr_count.is_some() {
            return Err(error(
                "E_RANGE",
                format!("{zone_path}.rr_index"),
                "rr_index and rr_count must be declared together",
            ));
        }
        if zone.rr_group.is_some() && zone.rr_index.is_none() {
            return Err(error(
                "E_RANGE",
                format!("{zone_path}.rr_group"),
                "rr_group requires rr_index and rr_count",
            ));
        }
        if let Some(group) = &zone.rr_group {
            if group.is_empty()
                || group.len() > MAX_RR_GROUP_BYTES
                || !group
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(error(
                    "E_RANGE",
                    format!("{zone_path}.rr_group"),
                    format!("rr_group must be 1..={MAX_RR_GROUP_BYTES} ASCII identifier bytes"),
                ));
            }
        }
        if let (Some(rr_index), Some(rr_count)) = (zone.rr_index, zone.rr_count) {
            if !(2..=MAX_RR_COUNT).contains(&rr_count) {
                return Err(error(
                    "E_RANGE",
                    format!("{zone_path}.rr_count"),
                    format!("rr_count must be from 2 through {MAX_RR_COUNT}"),
                ));
            }
            if rr_index >= rr_count {
                return Err(error(
                    "E_RANGE",
                    format!("{zone_path}.rr_index"),
                    format!("rr_index {rr_index} must be less than rr_count {rr_count}"),
                ));
            }
            let group_name = zone.rr_group.as_deref().unwrap_or(DEFAULT_RR_GROUP);
            let entry = rr_groups
                .entry(group_name)
                .or_insert_with(|| (rr_count, vec![false; usize::from(rr_count)]));
            if entry.0 != rr_count {
                return Err(error(
                    "E_RANGE",
                    format!("{zone_path}.rr_count"),
                    format!(
                        "rr_group `{group_name}` declares conflicting rr_count {} and {rr_count}",
                        entry.0
                    ),
                ));
            }
            entry.1[usize::from(rr_index)] = true;
        }
        match channels_of(&zone.sample) {
            None => {
                return Err(error(
                    "E_REFERENCE",
                    format!("{zone_path}.sample"),
                    "zone refers to a missing embedded sample",
                ))
            }
            Some(found) if found != channels => {
                return Err(error(
                    "E_PORT_TYPE",
                    format!("{zone_path}.sample"),
                    format!("zone sample has {found} channels but the node has {channels}"),
                ))
            }
            Some(_) => {}
        }
    }
    for (group_name, (count, seen)) in rr_groups {
        if let Some(missing) = seen.iter().position(|&present| !present) {
            return Err(error(
                "E_RANGE",
                format!("{path}.zones"),
                format!("rr_group `{group_name}` is missing rr_index {missing} of {count}"),
            ));
        }
    }
    Ok(())
}

fn velocity_bounds(zone: &SampleZone) -> (Rational, Rational) {
    zone.velocity.as_ref().map_or_else(
        || (Rational::zero(), Rational::one()),
        |pair| (pair.low.clone(), pair.high.clone()),
    )
}

/// Gain of one axis: zero outside `[a, b)`, rising over `fade_low` from `a`
/// and falling over `fade_high` towards `b`, the lower of the two ramps.
fn axis_gain(
    x: f64,
    a: f64,
    b: f64,
    inside: bool,
    fades: (f64, f64),
    shape: SampleFadeShape,
) -> f64 {
    if !inside {
        return 0.0;
    }
    let (fade_low, fade_high) = fades;
    let mut gain: f64 = 1.0;
    if fade_low > 0.0 {
        gain = gain.min((x - a) / fade_low);
    }
    if fade_high > 0.0 {
        gain = gain.min((b - x) / fade_high);
    }
    let gain = gain.clamp(0.0, 1.0);
    match shape {
        SampleFadeShape::Linear => gain,
        SampleFadeShape::EqualPower => (std::f64::consts::FRAC_PI_2 * gain).sin(),
    }
}

/// Compute a single zone's positive gain at `(key_position, velocity)`.
fn single_zone_gain(
    zone: &SampleZone,
    key_position: f64,
    velocity: f64,
    shape: SampleFadeShape,
) -> f64 {
    let (a, b) = (zone.low_key as f64 - 0.5, zone.high_key as f64 + 0.5);
    let key_fades = zone.key_fade.as_ref().map_or((0.0, 0.0), SamplePair::f64s);
    let key = axis_gain(
        key_position,
        a,
        b,
        key_position >= a && key_position < b,
        key_fades,
        shape,
    );
    let (v0, v1) = velocity_bounds(zone);
    let (v0, top) = (v0.to_f64().unwrap_or(f64::NAN), v1.is_one());
    let v1 = v1.to_f64().unwrap_or(f64::NAN);
    let inside = velocity >= v0 && (velocity < v1 || (top && velocity == v1));
    let velocity_fades = zone
        .velocity_fade
        .as_ref()
        .map_or((0.0, 0.0), SamplePair::f64s);
    key * axis_gain(velocity, v0, v1, inside, velocity_fades, shape)
}

/// Every zone that plays a note, with its gain (ignoring round-robin slots).
pub fn zone_gains(
    zones: &[SampleZone],
    frequency_hz: f64,
    velocity: f64,
    shape: SampleFadeShape,
) -> Vec<(usize, f64)> {
    let position = 69.0 + 12.0 * (frequency_hz / 440.0).log2();
    zones
        .iter()
        .enumerate()
        .filter_map(|(index, zone)| {
            let gain = single_zone_gain(zone, position, velocity, shape);
            (gain > 0.0).then_some((index, gain))
        })
        .collect()
}

/// Distinct round-robin groups `(group_name -> rr_count)` that have at least
/// one zone matching `(frequency_hz, velocity)` with positive gain.
pub(crate) fn matched_rr_groups(
    zones: &[SampleZone],
    frequency_hz: f64,
    velocity: f64,
    shape: SampleFadeShape,
) -> BTreeMap<String, u8> {
    let position = 69.0 + 12.0 * (frequency_hz / 440.0).log2();
    let mut matched = BTreeMap::new();
    for zone in zones {
        let (Some(group), Some(count)) = (zone.effective_rr_group(), zone.rr_count) else {
            continue;
        };
        if !matched.contains_key(group) && single_zone_gain(zone, position, velocity, shape) > 0.0 {
            matched.insert(group.to_owned(), count);
        }
    }
    matched
}

/// Every zone that plays a note under the chosen round-robin slot per group.
/// Zones without round-robin tags always participate normally.
pub(crate) fn zone_gains_with_rr(
    zones: &[SampleZone],
    frequency_hz: f64,
    velocity: f64,
    shape: SampleFadeShape,
    selected_rr: &BTreeMap<String, u8>,
) -> Vec<(usize, f64)> {
    let position = 69.0 + 12.0 * (frequency_hz / 440.0).log2();
    zones
        .iter()
        .enumerate()
        .filter_map(|(index, zone)| {
            if let (Some(group), Some(rr_index)) = (zone.effective_rr_group(), zone.rr_index) {
                if selected_rr.get(group).copied() != Some(rr_index) {
                    return None;
                }
            }
            let gain = single_zone_gain(zone, position, velocity, shape);
            (gain > 0.0).then_some((index, gain))
        })
        .collect()
}

/// Expand the defaults of each zone of a `synth.sample/1` config, a
/// normalized typed record: `velocity = [0, 1]` and zero `key_fade` and
/// `velocity_fade`. The declaration gives the defaults of its other keys.
/// Shared by the editing and execution views.
pub(crate) fn expand_zone_defaults(config: &mut serde_json::Map<String, serde_json::Value>) {
    use serde_json::json;
    let number = |n: i64| json!({"t": "number", "n": n.to_string(), "d": "1"});
    let pair = |low: i64, high: i64| json!({"t": "list", "items": [number(low), number(high)]});
    if let Some(items) = config
        .get_mut("zones")
        .and_then(|zones| zones.get_mut("items"))
        .and_then(serde_json::Value::as_array_mut)
    {
        for zone in items {
            if let Some(fields) = zone
                .get_mut("fields")
                .and_then(serde_json::Value::as_object_mut)
            {
                fields.entry("velocity").or_insert_with(|| pair(0, 1));
                fields.entry("key_fade").or_insert_with(|| pair(0, 0));
                fields.entry("velocity_fade").or_insert_with(|| pair(0, 0));
            }
        }
    }
}

fn wav_error(source: hound::Error) -> PlanError {
    match source {
        unsupported @ (hound::Error::TooWide
        | hound::Error::Unsupported
        | hound::Error::InvalidSampleFormat) => error(
            "E_CAPABILITY",
            "sample.wav.format",
            format!("unsupported WAV data: {unsupported}"),
        ),
        malformed => error(
            "E_SYNTAX",
            "sample.wav",
            format!("malformed WAV: {malformed}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audio_asset::{AudioAsset, CORE_AUDIO_FORMAT},
        audio_buffer::AudioBuffer,
        bundle::sha256_digest,
    };

    #[test]
    fn disk_backed_sample_playback_matches_embedded_and_reference_bit_for_bit() {
        let frames = 4096usize;
        let mut samples = Vec::with_capacity(frames * 2);
        for f in 0..frames {
            let t = f as f32 / 48_000.0;
            samples.push((std::f32::consts::TAU * 220.0 * t).sin());
            samples.push((std::f32::consts::TAU * 330.0 * t).cos());
        }
        let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
        let asset = AudioAsset {
            id: "stereo_loop".into(),
            format: CORE_AUDIO_FORMAT.into(),
            rate_hz: 48_000,
            channels: 2,
            frames: frames as u64,
            hash: sha256_digest(&bytes),
            bytes,
            disk: None,
        };
        let disk_buf = Arc::new(AudioBuffer::from_asset_disk(&asset).unwrap());
        let embedded_sample = InstrumentSample {
            id: "stereo_loop".into(),
            channels: 2,
            rate_hz: 48_000,
            root_key: 60,
            loop_frames: Some([100, 3500]),
            loop_crossfade_frames: 0,
            samples,
            asset: None,
        };
        let disk_sample = InstrumentSample {
            samples: Vec::new(),
            asset: Some(SampleAsset {
                id: "stereo_loop".into(),
                offset_frames: None,
                frames: frames as u64,
            }),
            ..embedded_sample.clone()
        };
        let embedded = SamplePlayback::embedded(embedded_sample);
        let disk = SamplePlayback::from_buffer(disk_sample, Arc::clone(&disk_buf)).unwrap();

        let positions = [
            0.0, 0.25, 99.75, 100.0, 2047.5, 2048.0, 3498.5, 3499.0, 3499.625, 4094.5, 4095.0,
            4095.5, 4096.0,
        ];
        for pos in positions {
            for ch in 0..2 {
                let d_val = disk.value(pos, ch).unwrap();
                let e_val = embedded.value(pos, ch).unwrap();
                assert_eq!(d_val.to_bits(), e_val.to_bits(), "pos={pos} ch={ch}");
                // Verify against the previous interpolate(index, 0.0, ch) reference formula.
                let idx = pos.floor() as u64;
                let frac = pos - pos.floor();
                let right = if idx + 1 == 3500 { 100 } else { idx + 1 };
                let ref_at = |i: u64| {
                    if i >= frames as u64 {
                        0.0
                    } else {
                        disk_buf.interpolate(i, 0.0, ch).unwrap()
                    }
                };
                let ref_val = (1.0 - frac) * ref_at(idx) + frac * ref_at(right);
                assert_eq!(d_val.to_bits(), ref_val.to_bits(), "ref pos={pos} ch={ch}");
            }
        }
    }
}
