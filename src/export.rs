//! Bounded streaming WAV export for validated performance plans.
//!
//! Export is deliberately a separate boundary from DSP. The renderer emits
//! binary64 interleaved frames; this module performs the explicit float32 or
//! PCM16 conversion and publishes completed files atomically.

use std::fmt;
use std::fs;
#[cfg(feature = "native")]
use std::io::Read;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use hound::{SampleFormat, WavSpec, WavWriter};
use num_traits::{ToPrimitive, Zero};
#[cfg(feature = "native")]
use sha2::{Digest, Sha256};
#[cfg(feature = "native")]
use tempfile::NamedTempFile;

#[cfg(feature = "native")]
use crate::disk_media::DiskMediaPlan;
use crate::dsp::{self, RenderError};
use crate::exact::Rational;
use crate::plan::{OutputSettings, Plan, PlanError, PlanLimits, PlanView};
use crate::plan_v3::{TimingContext, VersionedPlan};
use crate::PlanArtifact;

pub const MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// The two explicit WAV encodings supported by the foundation renderer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WavFormat {
    /// IEEE binary32 samples. Finite binary64 values that overflow binary32
    /// are rejected; no gain adjustment or normalization is applied.
    Float32,
    /// Signed little-endian PCM16. Raw binary64 samples must be finite and in
    /// `[-1, 1]`; quantization is nearest integer of `sample * 32767.0`.
    /// Thus `1.0` maps to `32767` and `-1.0` maps to `-32767`. No clipping,
    /// normalization, or dithering occurs.
    Pcm16,
}

impl WavFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::Pcm16 => "pcm16",
        }
    }

    pub const fn sample_format(self) -> SampleFormat {
        match self {
            Self::Float32 => SampleFormat::Float,
            Self::Pcm16 => SampleFormat::Int,
        }
    }
}

impl fmt::Display for WavFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for WavFormat {
    type Err = ExportError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "float32" => Ok(Self::Float32),
            "pcm16" => Ok(Self::Pcm16),
            _ => Err(ExportError::InvalidFormat(format!(
                "unsupported WAV format `{value}`"
            ))),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WavStats {
    pub frames: u64,
    pub channels: u8,
    pub format: WavFormat,
}

/// A reset-origin, half-open engine-frame interval for an offline excerpt.
///
/// The range is checked against the plan's complete frame count at the export
/// boundary. It never changes the plan or the renderer's reset origin; a
/// preview (`preroll_frames > 0`) starts the engine early from reset state and
/// stops it at the end of the range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameRange {
    pub start_frame: u64,
    pub end_frame: u64,
    /// Frames before `start_frame` from which a preview begins. Zero renders
    /// from frame 0, so the excerpt is exactly the full render's frames; a
    /// positive value starts from reset state that many frames earlier,
    /// which is fast but only approximates the full render (see
    /// [`crate::dsp::RenderSpan`]).
    pub preroll_frames: u64,
}

impl FrameRange {
    pub const fn new(start_frame: u64, end_frame: u64) -> Self {
        Self {
            start_frame,
            end_frame,
            preroll_frames: 0,
        }
    }

    /// The same range as a preview that starts `preroll_frames` early.
    pub const fn with_preroll(self, preroll_frames: u64) -> Self {
        Self {
            preroll_frames,
            ..self
        }
    }

    /// The first frame the engine renders for this range.
    fn render_start(&self) -> u64 {
        if self.preroll_frames == 0 {
            0
        } else {
            self.start_frame.saturating_sub(self.preroll_frames)
        }
    }
}

/// Export failures have stable codes for CLI and library callers.
#[derive(Debug)]
pub enum ExportError {
    Io {
        message: String,
    },
    OutputExists {
        path: PathBuf,
    },
    InvalidFormat(String),
    Nonfinite {
        frame: u64,
        channel: usize,
    },
    Pcm16Overload {
        frame: u64,
        channel: usize,
        sample: f64,
    },
    FrameShape {
        expected: usize,
        actual: usize,
    },
    Wav {
        message: String,
    },
    Render(RenderError),
}

impl ExportError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "E_IO",
            Self::OutputExists { .. } => "E_OUTPUT_EXISTS",
            Self::InvalidFormat(_) => "E_FORMAT",
            Self::Nonfinite { .. } => "E_NONFINITE",
            Self::Pcm16Overload { .. } => "E_PCM16_RANGE",
            Self::FrameShape { .. } => "E_RENDER_STATE",
            Self::Wav { .. } => "E_WAV",
            Self::Render(error) => error.code(),
        }
    }

    fn from_hound(error: hound::Error) -> Self {
        match error {
            hound::Error::IoError(error) => Self::Io {
                message: error.to_string(),
            },
            other => Self::Wav {
                message: other.to_string(),
            },
        }
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { message } => write!(f, "E_IO: {message}"),
            Self::OutputExists { path } => {
                write!(f, "E_OUTPUT_EXISTS: destination already exists: {}", path.display())
            }
            Self::InvalidFormat(message) => write!(f, "E_FORMAT: {message}"),
            Self::Nonfinite { frame, channel } => {
                write!(f, "E_NONFINITE: sample at frame {frame}, channel {channel} is nonfinite")
            }
            Self::Pcm16Overload {
                frame,
                channel,
                sample,
            } => write!(
                f,
                "E_PCM16_RANGE: sample {sample} at frame {frame}, channel {channel} is outside [-1, 1]"
            ),
            Self::FrameShape { expected, actual } => write!(
                f,
                "E_RENDER_STATE: renderer emitted {actual} channels; expected {expected}"
            ),
            Self::Wav { message } => write!(f, "E_WAV: {message}"),
            Self::Render(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<RenderError> for ExportError {
    fn from(value: RenderError) -> Self {
        Self::Render(value)
    }
}

impl From<io::Error> for ExportError {
    fn from(value: io::Error) -> Self {
        Self::Io {
            message: value.to_string(),
        }
    }
}

/// Stream a validated plan into a WAV writer. The writer must be seekable
/// because Hound patches the RIFF data length on `finalize`.
pub fn write_wav<W>(sink: W, plan: &Plan, format: WavFormat) -> Result<WavStats, ExportError>
where
    W: Write + Seek,
{
    write_wav_with_limits(sink, plan, format, &PlanLimits::default())
}

/// Stream a WAV under explicit limits, validating before writing its header.
pub fn write_wav_with_limits<W>(
    sink: W,
    plan: &Plan,
    format: WavFormat,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError>
where
    W: Write + Seek,
{
    write_wav_for_view(sink, plan.view(), format, limits, None)
}

/// Stream either plan version using the same WAV encoding and validation rules.
pub fn write_wav_versioned<W: Write + Seek>(
    sink: W,
    plan: &VersionedPlan,
    format: WavFormat,
) -> Result<WavStats, ExportError> {
    write_wav_versioned_with_limits(sink, plan, format, &PlanLimits::default())
}

/// Stream either plan version under an explicit caller allowance.
pub fn write_wav_versioned_with_limits<W: Write + Seek>(
    sink: W,
    plan: &VersionedPlan,
    format: WavFormat,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    write_wav_for_view(sink, versioned_view(plan), format, limits, None)
}

/// Stream a standalone artifact after preparing the engine before the WAV header.
pub fn write_wav_artifact<W: Write + Seek>(
    sink: W,
    plan: &PlanArtifact,
    format: WavFormat,
) -> Result<WavStats, ExportError> {
    write_wav_artifact_with_limits(sink, plan, format, &PlanLimits::default())
}
/// Stream an artifact with the same caller allowance across validation and preparation.
pub fn write_wav_artifact_with_limits<W: Write + Seek>(
    sink: W,
    plan: &PlanArtifact,
    format: WavFormat,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    write_wav_for_view(sink, plan.view(), format, limits, None)
}

/// Stream one reset-origin frame range from a standalone artifact under the
/// default caller limits. Without a preroll all frames execute and validate;
/// with one only the preview's frames do. Selected frames stream to the
/// caller's sink as they are rendered.
pub fn write_wav_artifact_range<W: Write + Seek>(
    sink: W,
    plan: &PlanArtifact,
    format: WavFormat,
    range: FrameRange,
) -> Result<WavStats, ExportError> {
    write_wav_artifact_range_with_limits(sink, plan, format, range, &PlanLimits::default())
}

/// Stream one reset-origin frame range from a standalone artifact under an
/// explicit caller allowance.
pub fn write_wav_artifact_range_with_limits<W: Write + Seek>(
    sink: W,
    plan: &PlanArtifact,
    format: WavFormat,
    range: FrameRange,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    write_wav_for_view(sink, plan.view(), format, limits, Some(range))
}

fn versioned_view(plan: &VersionedPlan) -> PlanView<'_> {
    match plan {
        VersionedPlan::Legacy(plan) => plan.view(),
        VersionedPlan::V3(plan) => plan.view(),
    }
}

fn write_wav_for_view<W: Write + Seek>(
    sink: W,
    plan: PlanView<'_>,
    format: WavFormat,
    limits: &PlanLimits,
    range: Option<FrameRange>,
) -> Result<WavStats, ExportError> {
    let range = range
        .map(|range| validate_frame_range(range, plan.output.total_frames))
        .transpose()?
        .unwrap_or_else(|| FrameRange::new(0, plan.output.total_frames));
    // Prepare once before Hound writes its RIFF header. This keeps the generic
    // writer boundary transactional for callers that supply their own sink,
    // and shares the timing allowance across validation and runtime setup.
    let mut engine = dsp::DspEngine::new_for_view(plan, limits).map_err(ExportError::Render)?;
    // An exact excerpt is a slice of a full render that must itself be valid,
    // so it renders the whole plan. A preview only needs its own frames.
    let span = dsp::RenderSpan {
        start: range.render_start(),
        end: if range.preroll_frames == 0 {
            plan.output.total_frames
        } else {
            range.end_frame
        },
    };
    write_wav_with_renderer(sink, plan.output, format, range, span.start, |callback| {
        if span.start >= span.end {
            return Ok(());
        }
        engine.render_span(span, callback)
    })
}

fn write_wav_with_renderer<W, R>(
    sink: W,
    output: &OutputSettings,
    format: WavFormat,
    range: FrameRange,
    first_frame: u64,
    render: R,
) -> Result<WavStats, ExportError>
where
    W: Write + Seek,
    R: FnOnce(&mut dyn FnMut(&[f64]) -> dsp::Result<()>) -> dsp::Result<()>,
{
    write_wav_with_renderer_shape(
        sink,
        output.sample_rate_hz,
        output.channels,
        format,
        range,
        first_frame,
        render,
    )
}

fn write_wav_with_renderer_shape<W, R>(
    sink: W,
    sample_rate_hz: u32,
    channels: u8,
    format: WavFormat,
    range: FrameRange,
    first_frame: u64,
    render: R,
) -> Result<WavStats, ExportError>
where
    W: Write + Seek,
    R: FnOnce(&mut dyn FnMut(&[f64]) -> dsp::Result<()>) -> dsp::Result<()>,
{
    let spec = WavSpec {
        channels: u16::from(channels),
        sample_rate: sample_rate_hz,
        bits_per_sample: match format {
            WavFormat::Float32 => 32,
            WavFormat::Pcm16 => 16,
        },
        sample_format: format.sample_format(),
    };
    // Hound's generic constructor intentionally does not buffer.  Keep the
    // public sink generic while avoiding one syscall per interleaved sample;
    // `finalize` flushes this buffer before it returns.
    let mut writer = WavWriter::new(BufWriter::new(sink), spec).map_err(ExportError::from_hound)?;
    let mut frames = 0u64;
    let mut render_frame = first_frame;
    let mut write_error: Option<ExportError> = None;
    let render_result = render(&mut |frame| {
        if frame.len() != usize::from(channels) {
            let error = ExportError::FrameShape {
                expected: usize::from(channels),
                actual: frame.len(),
            };
            write_error = Some(error);
            return Err(RenderError::Callback(
                "WAV frame channel count mismatch".into(),
            ));
        }
        let selected = (range.start_frame..range.end_frame).contains(&render_frame);
        for (channel, sample) in frame.iter().copied().enumerate() {
            let result = match format {
                WavFormat::Float32 => {
                    let value = sample as f32;
                    if sample.is_finite() && value.is_finite() {
                        if selected {
                            writer.write_sample(value).map_err(ExportError::from_hound)
                        } else {
                            Ok(())
                        }
                    } else {
                        Err(ExportError::Nonfinite {
                            frame: render_frame,
                            channel,
                        })
                    }
                }
                WavFormat::Pcm16 => {
                    if !sample.is_finite() {
                        Err(ExportError::Nonfinite {
                            frame: render_frame,
                            channel,
                        })
                    } else if !(-1.0..=1.0).contains(&sample) {
                        // A preview's warm-up frames are not written and only
                        // approximate the full render, so they cannot fail it.
                        if selected || range.preroll_frames == 0 {
                            Err(ExportError::Pcm16Overload {
                                frame: render_frame,
                                channel,
                                sample,
                            })
                        } else {
                            Ok(())
                        }
                    } else {
                        let value = quantize_pcm16(sample);
                        if selected {
                            writer.write_sample(value).map_err(ExportError::from_hound)
                        } else {
                            Ok(())
                        }
                    }
                }
            };
            if let Err(error) = result {
                write_error = Some(error);
                return Err(RenderError::Callback("WAV sample write failed".into()));
            }
        }
        if selected {
            frames += 1;
        }
        render_frame += 1;
        Ok(())
    });
    if let Some(error) = write_error {
        return Err(error);
    }
    render_result.map_err(ExportError::Render)?;
    writer.finalize().map_err(ExportError::from_hound)?;
    Ok(WavStats {
        frames,
        channels,
        format,
    })
}

fn validate_frame_range(range: FrameRange, total_frames: u64) -> Result<FrameRange, ExportError> {
    if range.start_frame > range.end_frame || range.end_frame > total_frames {
        return Err(ExportError::Render(RenderError::Plan(PlanError {
            code: "E_RANGE".into(),
            path: "render.frame_range".into(),
            message: format!(
                "frame range [{}, {}) must satisfy 0 <= start <= end <= {}",
                range.start_frame, range.end_frame, total_frames
            ),
            span: None,
        })));
    }
    Ok(range)
}

/// Quantize a validated PCM16 sample without clipping or dithering.  The
/// representable MaaC range maps `-1` to `-32767` and `+1` to `+32767`;
/// this symmetric policy leaves the extra two's-complement code unused.
fn quantize_pcm16(sample: f64) -> i16 {
    (sample * 32_767.0).round() as i16
}

/// Render and atomically publish a WAV file in the destination directory.
/// Existing destinations are protected unless `force` is true, and all
/// failures before publication leave the destination unchanged.
pub fn render_wav_to_path(
    plan: &Plan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
) -> Result<WavStats, ExportError> {
    render_wav_to_path_with_limits(plan, path, format, force, &PlanLimits::default())
}

/// Render and atomically publish a WAV under an explicit resource allowance.
pub fn render_wav_to_path_with_limits(
    plan: &Plan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    render_wav_for_view(plan.view(), path.as_ref(), format, force, limits, None)
}

/// Render either plan version and atomically publish a completed WAV.
pub fn render_wav_to_path_versioned(
    plan: &VersionedPlan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
) -> Result<WavStats, ExportError> {
    render_wav_to_path_versioned_with_limits(plan, path, format, force, &PlanLimits::default())
}

/// Render either plan version under caller limits with atomic publication.
pub fn render_wav_to_path_versioned_with_limits(
    plan: &VersionedPlan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    render_wav_for_view(
        versioned_view(plan),
        path.as_ref(),
        format,
        force,
        limits,
        None,
    )
}

/// Atomically publish a completed artifact render.
pub fn render_wav_to_path_artifact(
    plan: &PlanArtifact,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
) -> Result<WavStats, ExportError> {
    render_wav_to_path_artifact_with_limits(plan, path, format, force, &PlanLimits::default())
}
/// Publish an artifact render under caller limits, preserving an existing destination on failure.
pub fn render_wav_to_path_artifact_with_limits(
    plan: &PlanArtifact,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    render_wav_for_view(plan.view(), path.as_ref(), format, force, limits, None)
}

/// Render a private file-backed media plan through the ordinary WAV encoding
/// and atomic publication boundary. Disk media has no standalone wire format.
#[cfg(feature = "native")]
pub(crate) fn render_wav_to_path_disk_media(
    plan: &DiskMediaPlan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
) -> Result<WavStats, ExportError> {
    publish_wav_with(path.as_ref(), force, |file| {
        let range = FrameRange::new(0, plan.output().total_frames);
        write_wav_with_renderer(file, plan.output(), format, range, 0, |callback| {
            plan.render(callback)
        })
    })
}

#[cfg(feature = "native")]
pub(crate) fn render_wav_to_path_disk_media_range(
    plan: &DiskMediaPlan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    range: FrameRange,
) -> Result<WavStats, ExportError> {
    publish_wav_with(path.as_ref(), force, |file| {
        let output = plan.output();
        let range = validate_frame_range(range, output.total_frames)?;
        let span = dsp::RenderSpan {
            start: range.render_start(),
            end: if range.preroll_frames == 0 {
                output.total_frames
            } else {
                range.end_frame
            },
        };
        write_wav_with_renderer(file, output, format, range, span.start, |callback| {
            if span.start >= span.end {
                return Ok(());
            }
            plan.render_span(span, callback)
        })
    })
}

/// Publish a final float32 WAV rendered through a caller-owned graph path.
/// Hash the completed temporary file before the atomic no-clobber publication.
#[cfg(feature = "native")]
pub(crate) fn render_wav_callback_to_path(
    sample_rate_hz: u32,
    channels: u8,
    frames: u64,
    path: &Path,
    render: impl FnOnce(&mut dyn FnMut(&[f64]) -> dsp::Result<()>) -> dsp::Result<()>,
) -> Result<(WavStats, String), ExportError> {
    publish_wav_with(path, false, |file| {
        let range = FrameRange::new(0, frames);
        let stats = write_wav_with_renderer_shape(
            &mut *file,
            sample_rate_hz,
            channels,
            WavFormat::Float32,
            range,
            0,
            render,
        )?;
        file.seek(SeekFrom::Start(0)).map_err(ExportError::from)?;
        let mut hash = Sha256::new();
        let mut block = [0u8; 64 * 1024];
        loop {
            let count = file.read(&mut block).map_err(ExportError::from)?;
            if count == 0 {
                break;
            }
            hash.update(&block[..count]);
        }
        Ok((
            stats,
            format!("sha256:{}", crate::bundle::lower_hex(&hash.finalize())),
        ))
    })
}

/// Render and atomically publish one reset-origin frame range from a
/// standalone artifact using default caller limits.
pub fn render_wav_to_path_artifact_range(
    plan: &PlanArtifact,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    range: FrameRange,
) -> Result<WavStats, ExportError> {
    render_wav_to_path_artifact_range_with_limits(
        plan,
        path,
        format,
        force,
        range,
        &PlanLimits::default(),
    )
}

/// Render and atomically publish one reset-origin frame range from a
/// standalone artifact under caller limits.
pub fn render_wav_to_path_artifact_range_with_limits(
    plan: &PlanArtifact,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    range: FrameRange,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    render_wav_for_view(
        plan.view(),
        path.as_ref(),
        format,
        force,
        limits,
        Some(range),
    )
}

/// Exact engine frame count of `[score_start_q, score_end_q]` (excluding `tail`),
/// used by `--loop-wrap` to fold the release/reverb tail seamlessly back onto bar 1.
pub(crate) fn score_loop_frames(
    view: PlanView<'_>,
    limits: &PlanLimits,
) -> Result<u64, ExportError> {
    let timing = TimingContext::new_with_limits(view.tempo, view.output, limits)
        .map_err(|e| ExportError::Render(RenderError::Plan(e)))?;
    let frame = timing
        .frame_at_score(
            &view.output.score_end_q,
            &Rational::zero(),
            u64::from(view.output.sample_rate_hz),
        )
        .map_err(|e| ExportError::Render(RenderError::Plan(e)))?;
    let loop_frames = frame.to_u64().unwrap_or(0).min(view.output.total_frames);
    if loop_frames == 0 {
        return Err(ExportError::Render(RenderError::Plan(PlanError {
            code: "E_RANGE".into(),
            path: "output.score_end_q".into(),
            message: "loop-wrap requires a non-empty score duration".into(),
            span: None,
        })));
    }
    Ok(loop_frames)
}

/// Exact engine frame count of `[score_start_q, score_end_q]` (excluding `tail`)
/// for a compiled performance plan artifact.
pub fn score_loop_frames_artifact(
    plan: &PlanArtifact,
    limits: &PlanLimits,
) -> Result<u64, ExportError> {
    score_loop_frames(plan.view(), limits)
}

/// Append a standard RIFF WAVE `smpl` sampler loop chunk (`[0, loop_frames - 1]`,
/// infinite forward loop) to an already-finalized WAV sink and update the RIFF
/// header size. Recognized automatically by Godot, Unity, Unreal, FMOD, Wwise,
/// REAPER, and Audacity.
pub(crate) fn append_wav_smpl_loop_chunk<W: Write + Seek>(
    sink: &mut W,
    sample_rate_hz: u32,
    loop_frames: u64,
) -> Result<(), ExportError> {
    if loop_frames == 0 || loop_frames > u64::from(u32::MAX) {
        return Err(ExportError::Wav {
            message: format!("cannot encode WAV smpl loop chunk for {loop_frames} frames"),
        });
    }
    let mut end_pos = sink.seek(SeekFrom::End(0)).map_err(ExportError::from)?;
    if end_pos % 2 == 1 {
        sink.write_all(&[0u8]).map_err(ExportError::from)?;
        end_pos += 1;
    }
    let sample_period = (1_000_000_000u64 / u64::from(sample_rate_hz.max(1))) as u32;
    let loop_end = (loop_frames - 1) as u32;
    let mut chunk = [0u8; 68];
    chunk[0..4].copy_from_slice(b"smpl");
    chunk[4..8].copy_from_slice(&60u32.to_le_bytes()); // 36-byte header + 1 * 24-byte loop
    chunk[8..12].copy_from_slice(&0u32.to_le_bytes()); // manufacturer
    chunk[12..16].copy_from_slice(&0u32.to_le_bytes()); // product
    chunk[16..20].copy_from_slice(&sample_period.to_le_bytes()); // sample period (ns)
    chunk[20..24].copy_from_slice(&60u32.to_le_bytes()); // MIDI unity note (C4)
    chunk[24..28].copy_from_slice(&0u32.to_le_bytes()); // MIDI pitch fraction
    chunk[28..32].copy_from_slice(&0u32.to_le_bytes()); // SMPTE format
    chunk[32..36].copy_from_slice(&0u32.to_le_bytes()); // SMPTE offset
    chunk[36..40].copy_from_slice(&1u32.to_le_bytes()); // num sample loops
    chunk[40..44].copy_from_slice(&0u32.to_le_bytes()); // sampler data bytes
                                                        // Loop 0: forward infinite loop across the entire wrapped score.
    chunk[44..48].copy_from_slice(&0u32.to_le_bytes()); // cue point id
    chunk[48..52].copy_from_slice(&0u32.to_le_bytes()); // type: 0 = forward loop
    chunk[52..56].copy_from_slice(&0u32.to_le_bytes()); // start frame = 0
    chunk[56..60].copy_from_slice(&loop_end.to_le_bytes()); // inclusive end frame
    chunk[60..64].copy_from_slice(&0u32.to_le_bytes()); // fraction
    chunk[64..68].copy_from_slice(&0u32.to_le_bytes()); // play count: 0 = infinite
    let new_len = end_pos
        .checked_add(chunk.len() as u64)
        .ok_or_else(|| ExportError::Wav {
            message: "WAV RIFF size overflowed while appending smpl chunk".into(),
        })?;
    let riff_size = u32::try_from(new_len.saturating_sub(8)).map_err(|_| ExportError::Wav {
        message: "WAV RIFF container exceeds 4 GiB after appending smpl chunk".into(),
    })?;
    sink.write_all(&chunk).map_err(ExportError::from)?;
    sink.seek(SeekFrom::Start(4)).map_err(ExportError::from)?;
    sink.write_all(&riff_size.to_le_bytes())
        .map_err(ExportError::from)?;
    sink.seek(SeekFrom::End(0)).map_err(ExportError::from)?;
    sink.flush().map_err(ExportError::from)?;
    Ok(())
}

/// Write pre-rendered interleaved `f64` samples (`frames * channels`) to a WAV
/// sink using MaaC's exact encoding contract, optionally appending a RIFF `smpl`
/// loop chunk when `loop_smpl` is true.
pub(crate) fn write_f64_buffer_to_wav<W: Write + Seek>(
    sink: &mut W,
    sample_rate_hz: u32,
    channels: u8,
    format: WavFormat,
    samples: &[f64],
    loop_smpl: bool,
) -> Result<WavStats, ExportError> {
    let ch = usize::from(channels);
    if ch == 0 || !samples.len().is_multiple_of(ch) {
        return Err(ExportError::FrameShape {
            expected: ch,
            actual: samples.len() % ch.max(1),
        });
    }
    let frame_count = (samples.len() / ch) as u64;
    let spec = WavSpec {
        channels: u16::from(channels),
        sample_rate: sample_rate_hz,
        bits_per_sample: match format {
            WavFormat::Float32 => 32,
            WavFormat::Pcm16 => 16,
        },
        sample_format: format.sample_format(),
    };
    {
        let mut writer =
            WavWriter::new(BufWriter::new(&mut *sink), spec).map_err(ExportError::from_hound)?;
        for (frame_idx, frame) in samples.chunks_exact(ch).enumerate() {
            let frame_u64 = frame_idx as u64;
            for (channel, &sample) in frame.iter().enumerate() {
                match format {
                    WavFormat::Float32 => {
                        let value = sample as f32;
                        if !sample.is_finite() || !value.is_finite() {
                            return Err(ExportError::Nonfinite {
                                frame: frame_u64,
                                channel,
                            });
                        }
                        writer
                            .write_sample(value)
                            .map_err(ExportError::from_hound)?;
                    }
                    WavFormat::Pcm16 => {
                        if !sample.is_finite() {
                            return Err(ExportError::Nonfinite {
                                frame: frame_u64,
                                channel,
                            });
                        }
                        if !(-1.0..=1.0).contains(&sample) {
                            return Err(ExportError::Pcm16Overload {
                                frame: frame_u64,
                                channel,
                                sample,
                            });
                        }
                        writer
                            .write_sample(quantize_pcm16(sample))
                            .map_err(ExportError::from_hound)?;
                    }
                }
            }
        }
        writer.finalize().map_err(ExportError::from_hound)?;
    }
    if loop_smpl && frame_count > 0 {
        append_wav_smpl_loop_chunk(sink, sample_rate_hz, frame_count)?;
    }
    Ok(WavStats {
        frames: frame_count,
        channels,
        format,
    })
}

/// Atomically publish an interleaved `f64` buffer as a WAV file (with optional
/// RIFF `smpl` loop chunk). Shared by `--loop-wrap` and `maac analyze --write-wav`.
pub(crate) fn write_f64_buffer_to_wav_path(
    path: &Path,
    sample_rate_hz: u32,
    channels: u8,
    format: WavFormat,
    force: bool,
    samples: &[f64],
    loop_smpl: bool,
) -> Result<WavStats, ExportError> {
    publish_wav_with(path, force, |file| {
        write_f64_buffer_to_wav(file, sample_rate_hz, channels, format, samples, loop_smpl)
    })
}

/// Encode an interleaved `f64` buffer into an in-memory WAV byte vector (with
/// optional RIFF `smpl` forward-loop chunk when `loop_smpl` is true).
pub fn encode_f64_buffer_to_wav_bytes(
    sample_rate_hz: u32,
    channels: u8,
    format: WavFormat,
    samples: &[f64],
    loop_smpl: bool,
) -> Result<(Vec<u8>, WavStats), ExportError> {
    let mut cursor = io::Cursor::new(Vec::new());
    let stats = write_f64_buffer_to_wav(
        &mut cursor,
        sample_rate_hz,
        channels,
        format,
        samples,
        loop_smpl,
    )?;
    Ok((cursor.into_inner(), stats))
}

/// Default concurrency cap for auxiliary parallel work (`min(cores, 4)`),
/// matching MaaC's core render thread budget.
pub(crate) fn parallel_cap() -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *CAP.get_or_init(|| {
            std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .min(4)
        })
    }
}

/// Encode an interleaved `f64` buffer into an in-memory pure-Rust Ogg Vorbis
/// byte vector (with optional `LOOPSTART`/`LOOPLENGTH` Vorbis Comments).
pub fn encode_f64_buffer_to_ogg_bytes(
    sample_rate_hz: u32,
    channels: u8,
    samples: &[f64],
    loop_tags: bool,
) -> Result<(Vec<u8>, u64), ExportError> {
    crate::ogg_vorbis::encode_f64_buffer_to_ogg_bytes(
        sample_rate_hz,
        channels,
        samples,
        loop_tags,
        crate::ogg_vorbis::DEFAULT_VORBIS_QUALITY,
    )
}

/// Incremental single-pass WAV writer with atomic publication, used by
/// `maac analyze --write-wav` so non-wrapped renders stream in O(1) memory.
#[cfg(feature = "native")]
pub(crate) struct StreamingWavPublisher {
    path: PathBuf,
    force: bool,
    channels: u8,
    format: WavFormat,
    frames: u64,
    writer: WavWriter<BufWriter<std::fs::File>>,
    sync_file: std::fs::File,
    temp_path: tempfile::TempPath,
}

#[cfg(feature = "native")]
impl StreamingWavPublisher {
    pub(crate) fn create(
        path: &Path,
        sample_rate_hz: u32,
        channels: u8,
        format: WavFormat,
        force: bool,
    ) -> Result<Self, ExportError> {
        if !force && path_exists(path)? {
            return Err(ExportError::OutputExists {
                path: path.to_owned(),
            });
        }
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temporary = NamedTempFile::new_in(parent).map_err(ExportError::from)?;
        let (file, temp_path) = temporary.into_parts();
        let sync_file = file.try_clone().map_err(ExportError::from)?;
        let spec = WavSpec {
            channels: u16::from(channels),
            sample_rate: sample_rate_hz,
            bits_per_sample: match format {
                WavFormat::Float32 => 32,
                WavFormat::Pcm16 => 16,
            },
            sample_format: format.sample_format(),
        };
        let writer = WavWriter::new(BufWriter::new(file), spec).map_err(ExportError::from_hound)?;
        Ok(Self {
            path: path.to_owned(),
            force,
            channels,
            format,
            frames: 0,
            writer,
            sync_file,
            temp_path,
        })
    }

    pub(crate) fn push_frame(&mut self, frame: &[f64]) -> Result<(), ExportError> {
        let expected = usize::from(self.channels);
        if frame.len() != expected {
            return Err(ExportError::FrameShape {
                expected,
                actual: frame.len(),
            });
        }
        for (channel, &sample) in frame.iter().enumerate() {
            match self.format {
                WavFormat::Float32 => {
                    let value = sample as f32;
                    if !sample.is_finite() || !value.is_finite() {
                        return Err(ExportError::Nonfinite {
                            frame: self.frames,
                            channel,
                        });
                    }
                    self.writer
                        .write_sample(value)
                        .map_err(ExportError::from_hound)?;
                }
                WavFormat::Pcm16 => {
                    if !sample.is_finite() {
                        return Err(ExportError::Nonfinite {
                            frame: self.frames,
                            channel,
                        });
                    }
                    if !(-1.0..=1.0).contains(&sample) {
                        return Err(ExportError::Pcm16Overload {
                            frame: self.frames,
                            channel,
                            sample,
                        });
                    }
                    self.writer
                        .write_sample(quantize_pcm16(sample))
                        .map_err(ExportError::from_hound)?;
                }
            }
        }
        self.frames += 1;
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<WavStats, ExportError> {
        let Self {
            path,
            force,
            channels,
            format,
            frames,
            writer,
            sync_file,
            temp_path,
        } = self;
        writer.finalize().map_err(ExportError::from_hound)?;
        sync_file.sync_all().map_err(ExportError::from)?;
        drop(sync_file);
        if force {
            temp_path.persist(&path).map_err(|error| ExportError::Io {
                message: error.error.to_string(),
            })?;
        } else {
            temp_path.persist_noclobber(&path).map_err(|error| {
                if path_exists(&path).unwrap_or(false) {
                    ExportError::OutputExists { path: path.clone() }
                } else {
                    ExportError::Io {
                        message: error.error.to_string(),
                    }
                }
            })?;
        }
        Ok(WavStats {
            frames,
            channels,
            format,
        })
    }
}

#[cfg(not(feature = "native"))]
pub(crate) struct StreamingWavPublisher;

#[cfg(not(feature = "native"))]
impl StreamingWavPublisher {
    pub(crate) fn create(
        _path: &Path,
        _sample_rate_hz: u32,
        _channels: u8,
        _format: WavFormat,
        _force: bool,
    ) -> Result<Self, ExportError> {
        Err(ExportError::Io {
            message: "streaming file publication requires the `native` feature".into(),
        })
    }

    pub(crate) fn push_frame(&mut self, _frame: &[f64]) -> Result<(), ExportError> {
        Err(ExportError::Io {
            message: "streaming file publication requires the `native` feature".into(),
        })
    }

    pub(crate) fn finish(self) -> Result<WavStats, ExportError> {
        Err(ExportError::Io {
            message: "streaming file publication requires the `native` feature".into(),
        })
    }
}

/// Fold a full render's tail `[loop_frames, total_frames)` additively onto
/// `[0, loop_frames)` so reverb and release tails continue seamlessly across the
/// loop seam, then write `loop_frames` frames plus a RIFF `smpl` loop chunk.
fn write_wav_loop_wrapped_with_renderer<W, R>(
    sink: &mut W,
    sample_rate_hz: u32,
    channels: u8,
    format: WavFormat,
    loop_frames: u64,
    render: R,
) -> Result<WavStats, ExportError>
where
    W: Write + Seek,
    R: FnOnce(&mut dyn FnMut(&[f64]) -> dsp::Result<()>) -> dsp::Result<()>,
{
    let ch = usize::from(channels);
    let loop_frames_usize = usize::try_from(loop_frames).map_err(|_| ExportError::Wav {
        message: "loop-wrap frame count exceeds memory addressing".into(),
    })?;
    let total_samples = loop_frames_usize
        .checked_mul(ch)
        .ok_or_else(|| ExportError::Wav {
            message: "loop-wrap buffer size overflowed".into(),
        })?;
    let mut folded = vec![0.0_f64; total_samples];
    let mut render_frame = 0u64;
    let mut write_error: Option<ExportError> = None;
    let render_result = render(&mut |frame| {
        if frame.len() != ch {
            write_error = Some(ExportError::FrameShape {
                expected: ch,
                actual: frame.len(),
            });
            return Err(RenderError::Callback(
                "WAV frame channel count mismatch".into(),
            ));
        }
        let target_frame = (render_frame % loop_frames) as usize;
        let base = target_frame * ch;
        for (channel, &sample) in frame.iter().enumerate() {
            if !sample.is_finite() {
                write_error = Some(ExportError::Nonfinite {
                    frame: render_frame,
                    channel,
                });
                return Err(RenderError::Callback("nonfinite WAV sample".into()));
            }
            folded[base + channel] += sample;
        }
        render_frame += 1;
        Ok(())
    });
    if let Some(error) = write_error {
        return Err(error);
    }
    render_result.map_err(ExportError::Render)?;
    write_f64_buffer_to_wav(sink, sample_rate_hz, channels, format, &folded, true)
}

/// Stream a seamlessly loop-wrapped WAV from a standalone artifact (folding the
/// tail onto bar 1 and embedding a RIFF `smpl` forward-loop chunk).
pub fn write_wav_artifact_loop_wrapped_with_limits<W: Write + Seek>(
    mut sink: W,
    plan: &PlanArtifact,
    format: WavFormat,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    let view = plan.view();
    let loop_frames = score_loop_frames(view, limits)?;
    let mut engine = dsp::DspEngine::new_for_view(view, limits).map_err(ExportError::Render)?;
    write_wav_loop_wrapped_with_renderer(
        &mut sink,
        view.output.sample_rate_hz,
        view.output.channels,
        format,
        loop_frames,
        |callback| engine.render(callback),
    )
}

/// Render and atomically publish a seamlessly loop-wrapped WAV from a standalone
/// artifact (folding the tail onto bar 1 and embedding a RIFF `smpl` loop chunk).
pub fn render_wav_to_path_artifact_loop_wrapped_with_limits(
    plan: &PlanArtifact,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    publish_wav_with(path.as_ref(), force, |file| {
        write_wav_artifact_loop_wrapped_with_limits(file, plan, format, limits)
    })
}

#[cfg(feature = "native")]
pub(crate) fn render_wav_to_path_disk_media_loop_wrapped(
    plan: &DiskMediaPlan,
    path: impl AsRef<Path>,
    format: WavFormat,
    force: bool,
    limits: &PlanLimits,
) -> Result<WavStats, ExportError> {
    let loop_frames = score_loop_frames(plan.view(), limits)?;
    let output = plan.output();
    publish_wav_with(path.as_ref(), force, |file| {
        write_wav_loop_wrapped_with_renderer(
            file,
            output.sample_rate_hz,
            output.channels,
            format,
            loop_frames,
            |callback| plan.render(callback),
        )
    })
}

/// Atomically publish an interleaved `f64` buffer as a pure-Rust Ogg Vorbis
/// (`.ogg`) file, optionally embedding `LOOPSTART=0` and `LOOPLENGTH=<frames>`
/// Vorbis Comments when `loop_tags` is true.
pub(crate) fn write_f64_buffer_to_ogg_path(
    path: &Path,
    sample_rate_hz: u32,
    channels: u8,
    force: bool,
    samples: &[f64],
    loop_tags: bool,
) -> Result<u64, ExportError> {
    publish_wav_with(path, force, |file| {
        crate::ogg_vorbis::write_f64_buffer_to_ogg(
            file,
            sample_rate_hz,
            channels,
            samples,
            loop_tags,
            crate::ogg_vorbis::DEFAULT_VORBIS_QUALITY,
        )
    })
}

/// Publish planar `f32` PCM (`channels` vectors of equal length) atomically to
/// an Ogg Vorbis (`.ogg`) file, releasing the PCM buffer as soon as Vorbis
/// packet encoding finishes.
pub(crate) fn write_planar_f32_to_ogg_path(
    path: &Path,
    sample_rate_hz: u32,
    channels: u8,
    force: bool,
    planar: Vec<Vec<f32>>,
    loop_tags: bool,
) -> Result<u64, ExportError> {
    publish_wav_with(path, force, |file| {
        crate::ogg_vorbis::write_planar_f32_to_ogg(
            file,
            sample_rate_hz,
            channels,
            planar,
            loop_tags,
            crate::ogg_vorbis::DEFAULT_VORBIS_QUALITY,
        )
    })
}

fn collect_planar_f32_frames_with_renderer<R>(
    channels: u8,
    total_frames: u64,
    loop_frames: Option<u64>,
    range: Option<FrameRange>,
    render_start: u64,
    render: R,
) -> Result<Vec<Vec<f32>>, ExportError>
where
    R: FnOnce(&mut dyn FnMut(&[f64]) -> dsp::Result<()>) -> dsp::Result<()>,
{
    let ch = usize::from(channels);
    if let Some(loop_len) = loop_frames {
        let loop_usize = usize::try_from(loop_len).map_err(|_| ExportError::Wav {
            message: "loop-wrap frame count exceeds memory addressing".into(),
        })?;
        let total_samples = loop_usize.checked_mul(ch).ok_or_else(|| ExportError::Wav {
            message: "loop-wrap buffer size overflowed".into(),
        })?;
        let mut folded = vec![0.0_f64; total_samples];
        let mut frame_idx = 0u64;
        let mut cb_err: Option<ExportError> = None;
        let res = render(&mut |frame| {
            if frame.len() != ch {
                cb_err = Some(ExportError::FrameShape {
                    expected: ch,
                    actual: frame.len(),
                });
                return Err(RenderError::Callback(
                    "audio frame channel count mismatch".into(),
                ));
            }
            let target = (frame_idx % loop_len) as usize;
            let base = target * ch;
            for (c, &s) in frame.iter().enumerate() {
                if !s.is_finite() {
                    cb_err = Some(ExportError::Nonfinite {
                        frame: frame_idx,
                        channel: c,
                    });
                    return Err(RenderError::Callback("nonfinite audio sample".into()));
                }
                folded[base + c] += s;
            }
            frame_idx += 1;
            Ok(())
        });
        if let Some(err) = cb_err {
            return Err(err);
        }
        res.map_err(ExportError::Render)?;

        let mut planar: Vec<Vec<f32>> = (0..ch).map(|_| Vec::with_capacity(loop_usize)).collect();
        for (idx, frame) in folded.chunks_exact(ch).enumerate() {
            for (c, &s) in frame.iter().enumerate() {
                let f = s as f32;
                if !s.is_finite() || !f.is_finite() {
                    return Err(ExportError::Nonfinite {
                        frame: idx as u64,
                        channel: c,
                    });
                }
                planar[c].push(f);
            }
        }
        drop(folded);
        return Ok(planar);
    }

    let (start_frame, end_frame) = match range {
        Some(r) => (r.start_frame, r.end_frame),
        None => (0, total_frames),
    };
    let out_frames = end_frame.saturating_sub(start_frame);
    let out_usize = usize::try_from(out_frames).map_err(|_| ExportError::Wav {
        message: "output frame count exceeds memory addressing".into(),
    })?;
    let mut planar: Vec<Vec<f32>> = (0..ch).map(|_| Vec::with_capacity(out_usize)).collect();
    let mut frame_idx = render_start;
    let mut cb_err: Option<ExportError> = None;
    let res = render(&mut |frame| {
        if frame.len() != ch {
            cb_err = Some(ExportError::FrameShape {
                expected: ch,
                actual: frame.len(),
            });
            return Err(RenderError::Callback(
                "audio frame channel count mismatch".into(),
            ));
        }
        if frame_idx >= start_frame && frame_idx < end_frame {
            for (c, &s) in frame.iter().enumerate() {
                let f = s as f32;
                if !s.is_finite() || !f.is_finite() {
                    cb_err = Some(ExportError::Nonfinite {
                        frame: frame_idx,
                        channel: c,
                    });
                    return Err(RenderError::Callback("nonfinite audio sample".into()));
                }
                planar[c].push(f);
            }
        }
        frame_idx += 1;
        Ok(())
    });
    if let Some(err) = cb_err {
        return Err(err);
    }
    res.map_err(ExportError::Render)?;
    Ok(planar)
}

/// Render a compiled performance plan artifact directly to a pure-Rust Ogg
/// Vorbis (`.ogg`) file, supporting optional `--loop-wrap` (with `LOOPSTART` /
/// `LOOPLENGTH` Vorbis Comments) or `--window` / frame-range excerpts.
pub fn render_ogg_to_path_artifact_with_limits(
    plan: &PlanArtifact,
    path: impl AsRef<Path>,
    force: bool,
    loop_wrap: bool,
    range: Option<FrameRange>,
    limits: &PlanLimits,
) -> Result<u64, ExportError> {
    let view = plan.view();
    let output = view.output;
    let loop_frames = if loop_wrap {
        Some(score_loop_frames(view, limits)?)
    } else {
        None
    };
    let validated_range = match range {
        Some(r) => Some(validate_frame_range(r, output.total_frames)?),
        None => None,
    };
    let path = path.as_ref();
    if !force && path_exists(path)? {
        return Err(ExportError::OutputExists {
            path: path.to_owned(),
        });
    }
    let mut engine = dsp::DspEngine::new_for_view(view, limits).map_err(ExportError::Render)?;
    let planar = if let Some(r) = validated_range {
        let span = dsp::RenderSpan {
            start: r.render_start(),
            end: if r.preroll_frames == 0 {
                output.total_frames
            } else {
                r.end_frame
            },
        };
        collect_planar_f32_frames_with_renderer(
            output.channels,
            output.total_frames,
            None,
            Some(r),
            span.start,
            |cb| {
                if span.start >= span.end {
                    return Ok(());
                }
                engine.render_span(span, cb)
            },
        )?
    } else {
        collect_planar_f32_frames_with_renderer(
            output.channels,
            output.total_frames,
            loop_frames,
            None,
            0,
            |cb| engine.render(cb),
        )?
    };
    write_planar_f32_to_ogg_path(
        path,
        output.sample_rate_hz,
        output.channels,
        force,
        planar,
        loop_wrap,
    )
}

#[cfg(feature = "native")]
pub(crate) fn render_ogg_to_path_disk_media(
    plan: &DiskMediaPlan,
    path: impl AsRef<Path>,
    force: bool,
    loop_wrap: bool,
    range: Option<FrameRange>,
    limits: &PlanLimits,
) -> Result<u64, ExportError> {
    let output = plan.output();
    let loop_frames = if loop_wrap {
        Some(score_loop_frames(plan.view(), limits)?)
    } else {
        None
    };
    let validated_range = match range {
        Some(r) => Some(validate_frame_range(r, output.total_frames)?),
        None => None,
    };
    let path = path.as_ref();
    if !force && path_exists(path)? {
        return Err(ExportError::OutputExists {
            path: path.to_owned(),
        });
    }
    let planar = if let Some(r) = validated_range {
        let span = dsp::RenderSpan {
            start: r.render_start(),
            end: if r.preroll_frames == 0 {
                output.total_frames
            } else {
                r.end_frame
            },
        };
        collect_planar_f32_frames_with_renderer(
            output.channels,
            output.total_frames,
            None,
            Some(r),
            span.start,
            |cb| {
                if span.start >= span.end {
                    return Ok(());
                }
                plan.render_span(span, cb)
            },
        )?
    } else {
        collect_planar_f32_frames_with_renderer(
            output.channels,
            output.total_frames,
            loop_frames,
            None,
            0,
            |cb| plan.render(cb),
        )?
    };
    write_planar_f32_to_ogg_path(
        path,
        output.sample_rate_hz,
        output.channels,
        force,
        planar,
        loop_wrap,
    )
}

fn render_wav_for_view(
    plan: PlanView<'_>,
    path: &Path,
    format: WavFormat,
    force: bool,
    limits: &PlanLimits,
    range: Option<FrameRange>,
) -> Result<WavStats, ExportError> {
    publish_wav_with(path, force, |file| {
        write_wav_for_view(file, plan, format, limits, range)
    })
}

#[cfg(feature = "native")]
fn publish_wav_with<T>(
    path: &Path,
    force: bool,
    write: impl FnOnce(&mut std::fs::File) -> Result<T, ExportError>,
) -> Result<T, ExportError> {
    if !force && path_exists(path)? {
        return Err(ExportError::OutputExists {
            path: path.to_owned(),
        });
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = NamedTempFile::new_in(parent).map_err(ExportError::from)?;
    let stats = write(temporary.as_file_mut())?;
    temporary
        .as_file_mut()
        .sync_all()
        .map_err(ExportError::from)?;
    if force {
        temporary.persist(path).map_err(|error| ExportError::Io {
            message: error.error.to_string(),
        })?;
    } else {
        temporary.persist_noclobber(path).map_err(|error| {
            if path_exists(path).unwrap_or(false) {
                ExportError::OutputExists {
                    path: path.to_owned(),
                }
            } else {
                ExportError::Io {
                    message: error.error.to_string(),
                }
            }
        })?;
    }
    Ok(stats)
}

#[cfg(not(feature = "native"))]
fn publish_wav_with<T>(
    _path: &Path,
    _force: bool,
    _write: impl FnOnce(&mut std::fs::File) -> Result<T, ExportError>,
) -> Result<T, ExportError> {
    Err(ExportError::Io {
        message: "atomic file publication requires the `native` feature".into(),
    })
}

/// Atomically write a completed plan or other bounded artifact. This helper
/// shares the same no-overwrite and same-directory publication policy as WAV.
#[cfg(feature = "native")]
pub fn atomic_write(path: impl AsRef<Path>, bytes: &[u8], force: bool) -> Result<(), ExportError> {
    let path = path.as_ref();
    if !force && path_exists(path)? {
        return Err(ExportError::OutputExists {
            path: path.to_owned(),
        });
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = NamedTempFile::new_in(parent).map_err(ExportError::from)?;
    temporary.write_all(bytes).map_err(ExportError::from)?;
    temporary.as_file_mut().flush().map_err(ExportError::from)?;
    temporary
        .as_file_mut()
        .sync_all()
        .map_err(ExportError::from)?;
    if force {
        temporary.persist(path).map_err(|error| ExportError::Io {
            message: error.error.to_string(),
        })?;
    } else {
        temporary.persist_noclobber(path).map_err(|error| {
            if path_exists(path).unwrap_or(false) {
                ExportError::OutputExists {
                    path: path.to_owned(),
                }
            } else {
                ExportError::Io {
                    message: error.error.to_string(),
                }
            }
        })?;
    }
    Ok(())
}

#[cfg(not(feature = "native"))]
pub fn atomic_write(
    _path: impl AsRef<Path>,
    _bytes: &[u8],
    _force: bool,
) -> Result<(), ExportError> {
    Err(ExportError::Io {
        message: "atomic file publication requires the `native` feature".into(),
    })
}

pub fn path_exists(path: &Path) -> Result<bool, ExportError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ExportError::from(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::{Node, OutputSettings, PortRef, Processor, TempoMap, TempoPoint};
    use num_rational::BigRational;

    fn rat(numerator: i64, denominator: i64) -> BigRational {
        BigRational::new(numerator.into(), denominator.into())
    }

    fn one_note_plan() -> Plan {
        Plan {
            version: 1,
            output: OutputSettings {
                score_start_q: rat(0, 1),
                score_end_q: rat(1, 1),
                tail_seconds: rat(0, 1),
                sample_rate_hz: 48_000,
                channels: 1,
                total_frames: 24_000,
                output: PortRef::new("sine", "out").unwrap(),
            },
            tempo: TempoMap {
                points: vec![TempoPoint {
                    q: rat(0, 1),
                    bpm: rat(120, 1),
                    shape: crate::plan::Interpolation::Step,
                }],
            },
            events: vec![crate::plan::ResolvedEvent {
                address: "main/0/n1".into(),
                source: crate::plan::SourceMapping {
                    object: "n1".into(),
                    path: vec!["main".into(), "n1".into()],
                    span: None,
                },
                target: PortRef::new("sine", "events").unwrap(),
                kind: crate::plan::EventKind::Note {
                    timbre_expression: None,
                    pressure_expression: None,
                    pitch_hz: 440.0,
                    velocity: rat(1, 1),
                    pitch_expression: None,
                    gain_expression: None,
                },
                score_on_q: rat(0, 1),
                score_off_q: Some(rat(1, 2)),
                onset_offset_seconds: rat(0, 1),
                release_offset_seconds: rat(0, 1),
                on_seconds: rat(0, 1),
                off_seconds: Some(rat(1, 4)),
                release_velocity: 0.0,
                on_frame: 0,
                off_frame: Some(12_000),
                order: 0,
                join: None,
            }],
            nodes: vec![Node::new("sine", Processor::sine(4)).unwrap()],
            connections: Vec::new(),
            automation: Vec::new(),
            regions: Vec::new(),
            source_mappings: Vec::new(),
            instruments: None,
            production: None,
        }
    }

    #[test]
    fn streams_a_finite_float_wav_with_a_valid_header() {
        let plan = one_note_plan();
        let mut sink = io::Cursor::new(Vec::<u8>::new());
        let stats = write_wav(&mut sink, &plan, WavFormat::Float32).unwrap();
        assert_eq!(stats.frames, 24_000);
        assert_eq!(stats.channels, 1);
        let bytes = sink.into_inner();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert!(bytes[44..].iter().any(|byte| *byte != 0));
    }

    #[test]
    fn render_ogg_planar_matches_interleaved_f64_ogg_byte_for_byte() {
        let src = r#"
maac 1;
project ogg_parity {
  score = [0q, 2q]; rate = 48000Hz; tail = 0.25s;
  tempo = &t; meter = &m; output = &osc:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node osc { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
pattern p {
  length = 2q;
  note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.8; }
}
track tr { target = &osc:events; }
place pl { pattern = &p; track = &tr; at = 0q; count = 1; }
"#;
        let limits = PlanLimits::default();
        let plan = crate::compile_bundle_artifact_with_limits(
            &crate::SourceBundle::new("ogg_parity.maac", src),
            &limits,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();

        // Direct planar non-loop-wrapped render
        let ogg_path = dir.path().join("direct.ogg");
        let frames =
            render_ogg_to_path_artifact_with_limits(&plan, &ogg_path, true, false, None, &limits)
                .unwrap();
        let direct_bytes = fs::read(&ogg_path).unwrap();

        let mut engine = dsp::DspEngine::new_for_view(plan.view(), &limits).unwrap();
        let mut ref_pcm = Vec::new();
        engine
            .render(|frame| {
                ref_pcm.extend_from_slice(frame);
                Ok(())
            })
            .unwrap();
        let (ref_bytes, ref_frames) = encode_f64_buffer_to_ogg_bytes(
            plan.output().sample_rate_hz,
            plan.output().channels,
            &ref_pcm,
            false,
        )
        .unwrap();

        assert_eq!(frames, ref_frames);
        assert_eq!(direct_bytes, ref_bytes);

        // Loop-wrapped render (folded in f64 then converted to planar f32)
        let loop_path = dir.path().join("loop.ogg");
        let loop_frames =
            render_ogg_to_path_artifact_with_limits(&plan, &loop_path, true, true, None, &limits)
                .unwrap();
        let loop_bytes = fs::read(&loop_path).unwrap();
        let expected_loop_frames = score_loop_frames(plan.view(), &limits).unwrap();
        assert_eq!(loop_frames, expected_loop_frames);
        let ch = usize::from(plan.output().channels);
        let mut folded = vec![0.0_f64; expected_loop_frames as usize * ch];
        for (frame_idx, frame) in ref_pcm.chunks_exact(ch).enumerate() {
            let base = (frame_idx % expected_loop_frames as usize) * ch;
            for c in 0..ch {
                folded[base + c] += frame[c];
            }
        }
        let (ref_loop_bytes, _) = encode_f64_buffer_to_ogg_bytes(
            plan.output().sample_rate_hz,
            plan.output().channels,
            &folded,
            true,
        )
        .unwrap();
        assert_eq!(loop_bytes, ref_loop_bytes);
    }
}
