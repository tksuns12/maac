//! Batch game-SFX exporter: slices named `region`s (or the whole score),
//! optionally trims leading/trailing silence, generates deterministic seed and
//! micro-pitch variations, and publishes WAV (`float32`/`pcm16`) or Ogg Vorbis
//! (`.ogg`) files plus an optional `sfx-manifest.json`.

use std::fs;
use std::path::PathBuf;

use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use serde::Serialize;

use crate::bundle::SourceBundle;
use crate::compiler;
use crate::diagnostic::{Diagnostics, Span};
use crate::dsp::DspEngine;
use crate::exact::Rational;
use crate::export::{self, ExportError, WavFormat};
use crate::plan::{PlanError, PlanLimits};
use crate::plan_v3::TimingContext;
use crate::syntax::{parse, Object, Value, ValueKind};

/// Output encoding for `maac export-sfx`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SfxFormat {
    Float32,
    Pcm16,
    Ogg,
}

impl SfxFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Float32 => "float32",
            Self::Pcm16 => "pcm16",
            Self::Ogg => "ogg",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Float32 | Self::Pcm16 => "wav",
            Self::Ogg => "ogg",
        }
    }
}

/// Configuration for batch SFX slicing, trimming, and variation export.
#[derive(Clone, Debug)]
pub struct SfxExportOptions {
    pub output_dir: PathBuf,
    pub format: SfxFormat,
    /// Specific region IDs to export (empty = all declared regions, or full score).
    pub regions: Vec<String>,
    /// Number of deterministic variations per clip (`1..=64`).
    pub variations: u32,
    /// Integer offset applied to every `seed = N` field per variation step.
    pub seed_stride: u32,
    /// Optional deterministic micro-pitch jitter (±cents) applied to variations
    /// `2..=N` (variation 1 stays at exact authored pitch).
    pub pitch_jitter_cents: f64,
    /// Trim dead leading and trailing silence for zero-latency game playback.
    pub trim_silence: bool,
    /// Amplitude threshold in dBFS below which samples count as silence (default `-60.0`).
    pub silence_threshold_db: f64,
    /// Trailing decay pad kept after the last active sample when trimming (default `10.0` ms).
    pub pad_ms: f64,
    /// Write `sfx-manifest.json` inside `output_dir`.
    pub manifest: bool,
    /// Allow replacing existing output files.
    pub force: bool,
    /// Default stem name when the score declares no `region`s.
    pub fallback_stem: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct SfxClipReport {
    pub id: String,
    pub variation: u32,
    pub file: String,
    pub format: &'static str,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub frames: u64,
    pub seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_dbfs: Option<f64>,
    pub trimmed_leading_frames: u64,
    pub trimmed_trailing_frames: u64,
    pub pitch_shift_cents: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SfxExportReport {
    pub schema: &'static str,
    pub output_dir: String,
    pub format: &'static str,
    pub regions: usize,
    pub variations: u32,
    pub rewritten_seeds: usize,
    pub trim_silence: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_file: Option<String>,
    pub clips: Vec<SfxClipReport>,
}

#[derive(Clone, Debug)]
pub struct SfxExportError {
    pub code: String,
    pub message: String,
}

impl SfxExportError {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    fn from_diags(diags: &Diagnostics) -> Self {
        if let Some(first) = diags.first() {
            Self::new(first.code.as_str(), first.message.clone())
        } else {
            Self::new("E_SYNTAX", "SFX compilation failed")
        }
    }

    fn from_plan(err: PlanError) -> Self {
        Self::new(err.code, format!("{}: {}", err.path, err.message))
    }

    fn from_export(err: ExportError) -> Self {
        let code = err.code().to_owned();
        let raw = err.to_string();
        let msg = raw
            .strip_prefix(&code)
            .and_then(|rest| rest.strip_prefix(": ").or_else(|| rest.strip_prefix(' ')))
            .unwrap_or(&raw)
            .to_owned();
        Self::new(code, msg)
    }
}

/// AST-exact deterministic rewrite of every integer `seed = N` field (both on
/// `vary` objects and inside `config = { seed = N; ... }` records) by `+ delta`.
/// Returns `(rewritten_source, rewritten_seed_count)`.
pub fn rewrite_source_seeds(source: &str, delta: u64) -> Result<(String, usize), SfxExportError> {
    let doc = parse(source).map_err(|d| SfxExportError::from_diags(&d))?;
    let mut edits: Vec<(Span, String)> = Vec::new();
    for obj in doc.objects.values() {
        collect_seed_edits_object(obj, delta, &mut edits);
    }
    let count = edits.len();
    if delta == 0 || count == 0 {
        return Ok((source.to_owned(), count));
    }
    edits.sort_by_key(|a| std::cmp::Reverse(a.0.start));
    let mut out = source.to_owned();
    for (span, replacement) in edits {
        if span.end <= out.len() && span.start <= span.end {
            out.replace_range(span.start..span.end, &replacement);
        }
    }
    Ok((out, count))
}

fn collect_seed_edits_object(obj: &Object, delta: u64, edits: &mut Vec<(Span, String)>) {
    for (name, field) in &obj.fields {
        if name == "seed" {
            maybe_push_seed_edit(&field.value, delta, edits);
        } else {
            collect_seed_edits_value(&field.value, delta, edits);
        }
    }
    for child in obj.children.values() {
        collect_seed_edits_object(child, delta, edits);
    }
}

fn collect_seed_edits_value(value: &Value, delta: u64, edits: &mut Vec<(Span, String)>) {
    match &value.kind {
        ValueKind::Record(fields) => {
            for (name, field) in fields {
                if name == "seed" {
                    maybe_push_seed_edit(&field.value, delta, edits);
                } else {
                    collect_seed_edits_value(&field.value, delta, edits);
                }
            }
        }
        ValueKind::List(items) | ValueKind::Tuple(items) => {
            for item in items {
                collect_seed_edits_value(item, delta, edits);
            }
        }
        _ => {}
    }
}

fn maybe_push_seed_edit(value: &Value, delta: u64, edits: &mut Vec<(Span, String)>) {
    if let ValueKind::Number(rat) = &value.kind {
        if rat.is_integer() {
            let shifted = rat.to_integer() + BigInt::from(delta);
            edits.push((value.span, shifted.to_string()));
        }
    }
}

/// Deterministic splitmix64 PRNG for repeatable micro-pitch variation offsets.
fn deterministic_jitter_cents(clip_id: &str, variation: u32, max_cents: f64) -> f64 {
    if variation == 0 || max_cents <= 0.0 {
        return 0.0;
    }
    let mut h: u64 =
        0x9E37_79B9_7F4A_7C15 ^ u64::from(variation).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    for b in clip_id.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
        h ^= h >> 31;
    }
    // SplitMix64 finalizer -> uniform [-1.0, 1.0].
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 31;
    let unit = ((h >> 11) as f64) / ((1u64 << 53) as f64); // [0, 1)
    let signed = unit * 2.0 - 1.0; // [-1, 1)
    (signed * max_cents * 100.0).round() / 100.0
}

/// Resample interleaved `f64` audio by pitch shift in cents using Catmull-Rom
/// cubic interpolation (preserves crisp transients without ringing).
fn resample_pitch_cents(samples: &[f64], channels: usize, cents: f64) -> Vec<f64> {
    if cents.abs() < 1e-6 || samples.is_empty() {
        return samples.to_vec();
    }
    let in_frames = samples.len() / channels;
    if in_frames < 2 {
        return samples.to_vec();
    }
    let ratio = 2.0_f64.powf(cents / 1200.0);
    let out_frames = ((in_frames as f64) / ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_frames * channels);
    for f in 0..out_frames {
        let src_pos = (f as f64) * ratio;
        let idx = src_pos.floor() as isize;
        let t = src_pos - (idx as f64);
        let t2 = t * t;
        let t3 = t2 * t;
        for c in 0..channels {
            let sample_at = |i: isize| -> f64 {
                let clamped = i.clamp(0, (in_frames - 1) as isize) as usize;
                samples[clamped * channels + c]
            };
            let y0 = sample_at(idx - 1);
            let y1 = sample_at(idx);
            let y2 = sample_at(idx + 1);
            let y3 = sample_at(idx + 2);
            let val = 0.5
                * ((2.0 * y1)
                    + (-y0 + y2) * t
                    + (2.0 * y0 - 5.0 * y1 + 4.0 * y2 - y3) * t2
                    + (-y0 + 3.0 * y1 - 3.0 * y2 + y3) * t3);
            out.push(val);
        }
    }
    out
}

/// Trim dead leading and trailing silence below `threshold_db` dBFS, keeping
/// `pad_ms` of trailing decay and applying a gentle 2 ms fade-out if truncated
/// mid-tail to guarantee zero click.
fn trim_clip_silence(
    samples: &[f64],
    channels: usize,
    sample_rate_hz: u32,
    threshold_db: f64,
    pad_ms: f64,
) -> (Vec<f64>, u64, u64) {
    let total_frames = samples.len() / channels;
    if total_frames == 0 {
        return (Vec::new(), 0, 0);
    }
    let thresh = 10.0_f64.powf(threshold_db / 20.0);
    let frame_active = |f: usize| -> bool {
        let base = f * channels;
        (0..channels).any(|c| samples[base + c].abs() >= thresh)
    };
    let Some(first_active) = (0..total_frames).find(|&f| frame_active(f)) else {
        // Completely silent clip: keep 1 frame so WAV/OGG remains valid.
        return (
            samples[..channels].to_vec(),
            0,
            total_frames.saturating_sub(1) as u64,
        );
    };
    let last_active = (first_active..total_frames)
        .rev()
        .find(|&f| frame_active(f))
        .unwrap_or(first_active);
    let pad_frames = ((pad_ms.max(0.0) / 1000.0) * f64::from(sample_rate_hz)).round() as usize;
    let end_frame = (last_active + 1 + pad_frames).min(total_frames);
    let mut trimmed = samples[first_active * channels..end_frame * channels].to_vec();
    let trimmed_trailing = (total_frames - end_frame) as u64;
    // Apply a 2 ms fade-out when truncated before natural end to guarantee zero click.
    if trimmed_trailing > 0 {
        let fade_frames =
            ((0.002 * f64::from(sample_rate_hz)).round() as usize).min(trimmed.len() / channels);
        let out_frames = trimmed.len() / channels;
        for i in 0..fade_frames {
            let gain = 1.0 - ((i + 1) as f64 / fade_frames as f64);
            let f = out_frames - fade_frames + i;
            for c in 0..channels {
                trimmed[f * channels + c] *= gain;
            }
        }
    }
    (trimmed, first_active as u64, trimmed_trailing)
}

fn sanitize_filename_stem(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() {
        "sfx".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn peak_dbfs(samples: &[f64]) -> Option<f64> {
    let peak = samples.iter().fold(0.0_f64, |acc, &s| acc.max(s.abs()));
    if peak > 0.0 {
        Some(round3(20.0 * peak.log10()))
    } else {
        None
    }
}

/// Export batched SFX clips (by declared `region`s or whole score) with
/// deterministic seed/pitch variations and optional silence trimming.
pub fn export_sfx_bundle(
    bundle: &SourceBundle,
    options: &SfxExportOptions,
    limits: &PlanLimits,
) -> Result<SfxExportReport, SfxExportError> {
    if options.variations == 0 || options.variations > 64 {
        return Err(SfxExportError::new(
            "E_USAGE",
            "--variations must be between 1 and 64",
        ));
    }
    if !options.pitch_jitter_cents.is_finite()
        || options.pitch_jitter_cents < 0.0
        || options.pitch_jitter_cents > 200.0
    {
        return Err(SfxExportError::new(
            "E_USAGE",
            "--pitch-jitter-cents must be between 0 and 200",
        ));
    }
    if !options.silence_threshold_db.is_finite() || options.silence_threshold_db > 0.0 {
        return Err(SfxExportError::new(
            "E_USAGE",
            "--silence-threshold-db must be a finite value <= 0 dBFS",
        ));
    }
    if !options.pad_ms.is_finite() || options.pad_ms < 0.0 || options.pad_ms > 5000.0 {
        return Err(SfxExportError::new(
            "E_USAGE",
            "--pad-ms must be between 0 and 5000 ms",
        ));
    }

    let entry_source = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| SfxExportError::new("E_REFERENCE", "bundle entry source is missing"))?
        .clone();

    // Compile baseline once to validate regions and preflight destination files before rendering!
    let base_plan = compiler::compile_bundle_artifact_with_limits(bundle, limits)
        .map_err(|d| SfxExportError::from_diags(&d))?;
    let base_view = base_plan.view();
    let rate = base_view.output.sample_rate_hz;
    let channels = base_view.output.channels;
    let ch = usize::from(channels);
    let total_frames = base_view.output.total_frames;

    let timing = TimingContext::new_with_limits(base_view.tempo, base_view.output, limits)
        .map_err(SfxExportError::from_plan)?;
    let frame_at = |q: &Rational| -> Result<u64, SfxExportError> {
        let frame = timing
            .frame_at_score(q, &Rational::zero(), u64::from(rate))
            .map_err(SfxExportError::from_plan)?;
        Ok(frame.to_u64().unwrap_or(0).min(total_frames))
    };

    // Resolve slice list: declared regions (in score order) or whole score fallback.
    let mut slices: Vec<(String, u64, u64)> = Vec::new();
    if options.regions.is_empty() && base_view.regions.is_empty() {
        slices.push((
            sanitize_filename_stem(&options.fallback_stem),
            0,
            total_frames,
        ));
    } else if options.regions.is_empty() {
        let mut sorted: Vec<_> = base_view.regions.iter().collect();
        sorted.sort_by(|a, b| (&a.start_q, &a.id).cmp(&(&b.start_q, &b.id)));
        let max_end_q = sorted.iter().map(|r| &r.end_q).max().cloned();
        for reg in sorted {
            let start_f = frame_at(&reg.start_q)?;
            let mut end_f = frame_at(&reg.end_q)?;
            // Let the final region reaching score_end_q carry the project's decay tail.
            if Some(&reg.end_q) == max_end_q.as_ref() && reg.end_q == base_view.output.score_end_q {
                end_f = total_frames;
            }
            if end_f > start_f {
                slices.push((sanitize_filename_stem(&reg.id), start_f, end_f));
            }
        }
    } else {
        let max_end_q = base_view.regions.iter().map(|r| &r.end_q).max().cloned();
        for req_id in &options.regions {
            let reg = base_view
                .regions
                .iter()
                .find(|r| &r.id == req_id)
                .ok_or_else(|| {
                    SfxExportError::new("E_REFERENCE", format!("no region `{req_id}` to export"))
                })?;
            let start_f = frame_at(&reg.start_q)?;
            let mut end_f = frame_at(&reg.end_q)?;
            if Some(&reg.end_q) == max_end_q.as_ref() && reg.end_q == base_view.output.score_end_q {
                end_f = total_frames;
            }
            if end_f > start_f {
                slices.push((sanitize_filename_stem(&reg.id), start_f, end_f));
            }
        }
    }
    if slices.is_empty() {
        return Err(SfxExportError::new(
            "E_RANGE",
            "no non-empty SFX slices to export",
        ));
    }

    let ext = options.format.extension();
    let filename_for = |id: &str, variation: u32| -> String {
        if options.variations == 1 {
            format!("{id}.{ext}")
        } else {
            format!("{id}_{:02}.{ext}", variation + 1)
        }
    };

    // Preflight all destination paths BEFORE rendering any audio.
    if !options.force {
        for (id, _, _) in &slices {
            for v in 0..options.variations {
                let dest = options.output_dir.join(filename_for(id, v));
                if export::path_exists(&dest).map_err(SfxExportError::from_export)? {
                    return Err(SfxExportError::from_export(ExportError::OutputExists {
                        path: dest,
                    }));
                }
            }
        }
        if options.manifest {
            let mpath = options.output_dir.join("sfx-manifest.json");
            if export::path_exists(&mpath).map_err(SfxExportError::from_export)? {
                return Err(SfxExportError::from_export(ExportError::OutputExists {
                    path: mpath,
                }));
            }
        }
    }

    fs::create_dir_all(&options.output_dir).map_err(|err| {
        SfxExportError::new(
            "E_IO",
            format!(
                "failed to create output directory {}: {err}",
                options.output_dir.display()
            ),
        )
    })?;

    let (_, rewritten_seeds) = rewrite_source_seeds(&entry_source, 0)?;
    let mut clips: Vec<SfxClipReport> =
        Vec::with_capacity(slices.len() * options.variations as usize);

    for v in 0..options.variations {
        let plan = if v == 0 || rewritten_seeds == 0 {
            base_plan.clone()
        } else {
            let delta = u64::from(v) * u64::from(options.seed_stride.max(1));
            let (variant_src, _) = rewrite_source_seeds(&entry_source, delta)?;
            let mut variant_bundle = bundle.clone();
            variant_bundle
                .sources
                .insert(bundle.entry.clone(), variant_src);
            compiler::compile_bundle_artifact_with_limits(&variant_bundle, limits)
                .map_err(|d| SfxExportError::from_diags(&d))?
        };

        // Render the entire score once for this variation, then slice every SFX region.
        let mut engine = DspEngine::new_artifact_with_limits(&plan, limits)
            .map_err(|err| SfxExportError::new(err.code(), err.to_string()))?;
        let mut full_pcm = Vec::with_capacity((total_frames as usize) * ch);
        engine
            .render(|frame| {
                full_pcm.extend_from_slice(frame);
                Ok(())
            })
            .map_err(|err| SfxExportError::new(err.code(), err.to_string()))?;

        for (id, start_f, end_f) in &slices {
            let s_idx = (*start_f as usize) * ch;
            let e_idx = ((*end_f as usize) * ch).min(full_pcm.len());
            let mut clip_pcm = full_pcm[s_idx..e_idx].to_vec();

            let (trimmed_leading, trimmed_trailing) = if options.trim_silence {
                let (trimmed, lead, trail) = trim_clip_silence(
                    &clip_pcm,
                    ch,
                    rate,
                    options.silence_threshold_db,
                    options.pad_ms,
                );
                clip_pcm = trimmed;
                (lead, trail)
            } else {
                (0, 0)
            };

            let pitch_cents = deterministic_jitter_cents(id, v, options.pitch_jitter_cents);
            if pitch_cents.abs() > 0.0 {
                clip_pcm = resample_pitch_cents(&clip_pcm, ch, pitch_cents);
            }

            let file_name = filename_for(id, v);
            let dest = options.output_dir.join(&file_name);
            let written_frames = match options.format {
                SfxFormat::Float32 => {
                    export::write_f64_buffer_to_wav_path(
                        &dest,
                        rate,
                        channels,
                        WavFormat::Float32,
                        options.force,
                        &clip_pcm,
                        false,
                    )
                    .map_err(SfxExportError::from_export)?
                    .frames
                }
                SfxFormat::Pcm16 => {
                    export::write_f64_buffer_to_wav_path(
                        &dest,
                        rate,
                        channels,
                        WavFormat::Pcm16,
                        options.force,
                        &clip_pcm,
                        false,
                    )
                    .map_err(SfxExportError::from_export)?
                    .frames
                }
                SfxFormat::Ogg => export::write_f64_buffer_to_ogg_path(
                    &dest,
                    rate,
                    channels,
                    options.force,
                    &clip_pcm,
                    false,
                )
                .map_err(SfxExportError::from_export)?,
            };

            clips.push(SfxClipReport {
                id: id.clone(),
                variation: v + 1,
                file: file_name,
                format: options.format.as_str(),
                sample_rate_hz: rate,
                channels,
                frames: written_frames,
                seconds: round3(written_frames as f64 / f64::from(rate)),
                peak_dbfs: peak_dbfs(&clip_pcm),
                trimmed_leading_frames: trimmed_leading,
                trimmed_trailing_frames: trimmed_trailing,
                pitch_shift_cents: pitch_cents,
            });
        }
    }

    let manifest_file = if options.manifest {
        let name = "sfx-manifest.json".to_owned();
        let report_for_disk = SfxExportReport {
            schema: "maac.sfx-manifest/1",
            output_dir: options.output_dir.display().to_string(),
            format: options.format.as_str(),
            regions: slices.len(),
            variations: options.variations,
            rewritten_seeds,
            trim_silence: options.trim_silence,
            manifest_file: Some(name.clone()),
            clips: clips.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&report_for_disk)
            .map_err(|err| SfxExportError::new("E_IO", format!("manifest JSON error: {err}")))?;
        export::atomic_write(options.output_dir.join(&name), &bytes, options.force)
            .map_err(SfxExportError::from_export)?;
        Some(name)
    } else {
        None
    };

    Ok(SfxExportReport {
        schema: "maac.sfx-manifest/1",
        output_dir: options.output_dir.display().to_string(),
        format: options.format.as_str(),
        regions: slices.len(),
        variations: options.variations,
        rewritten_seeds,
        trim_silence: options.trim_silence,
        manifest_file,
        clips,
    })
}

/// Render, slice, optionally trim, and pitch-jitter a single SFX clip (either a
/// named `region` or the whole score when `region_id` is `None`) in memory for
/// a given 0-based `variation_index`. Useful for browser/WASM auditioning and
/// in-memory exports without touching the filesystem.
#[allow(clippy::too_many_arguments)]
pub fn render_sfx_clip_pcm(
    bundle: &SourceBundle,
    region_id: Option<&str>,
    variation_index: u32,
    seed_stride: u32,
    pitch_jitter_cents: f64,
    trim_silence: bool,
    silence_threshold_db: f64,
    pad_ms: f64,
    format: SfxFormat,
    limits: &PlanLimits,
) -> Result<(SfxClipReport, Vec<f64>), SfxExportError> {
    if !pitch_jitter_cents.is_finite() || !(0.0..=200.0).contains(&pitch_jitter_cents) {
        return Err(SfxExportError::new(
            "E_USAGE",
            "pitch_jitter_cents must be between 0 and 200",
        ));
    }
    if !silence_threshold_db.is_finite() || silence_threshold_db > 0.0 {
        return Err(SfxExportError::new(
            "E_USAGE",
            "silence_threshold_db must be a finite value <= 0 dBFS",
        ));
    }
    if !pad_ms.is_finite() || !(0.0..=5000.0).contains(&pad_ms) {
        return Err(SfxExportError::new(
            "E_USAGE",
            "pad_ms must be between 0 and 5000 ms",
        ));
    }

    let entry_source = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| SfxExportError::new("E_REFERENCE", "bundle entry source is missing"))?
        .clone();
    let (_, rewritten_seeds) = rewrite_source_seeds(&entry_source, 0)?;

    let plan = if variation_index == 0 || rewritten_seeds == 0 {
        compiler::compile_bundle_artifact_with_limits(bundle, limits)
            .map_err(|d| SfxExportError::from_diags(&d))?
    } else {
        let delta = u64::from(variation_index) * u64::from(seed_stride.max(1));
        let (variant_src, _) = rewrite_source_seeds(&entry_source, delta)?;
        let mut variant_bundle = bundle.clone();
        variant_bundle
            .sources
            .insert(bundle.entry.clone(), variant_src);
        compiler::compile_bundle_artifact_with_limits(&variant_bundle, limits)
            .map_err(|d| SfxExportError::from_diags(&d))?
    };

    let view = plan.view();
    let rate = view.output.sample_rate_hz;
    let channels = view.output.channels;
    let ch = usize::from(channels);
    let total_frames = view.output.total_frames;

    let timing = TimingContext::new_with_limits(view.tempo, view.output, limits)
        .map_err(SfxExportError::from_plan)?;
    let frame_at = |q: &Rational| -> Result<u64, SfxExportError> {
        let frame = timing
            .frame_at_score(q, &Rational::zero(), u64::from(rate))
            .map_err(SfxExportError::from_plan)?;
        Ok(frame.to_u64().unwrap_or(0).min(total_frames))
    };

    let (id, start_f, end_f) = match region_id {
        Some(req_id) => {
            let max_end_q = view.regions.iter().map(|r| &r.end_q).max().cloned();
            let reg = view
                .regions
                .iter()
                .find(|r| r.id == req_id)
                .ok_or_else(|| {
                    SfxExportError::new("E_REFERENCE", format!("no region `{req_id}` to export"))
                })?;
            let start_f = frame_at(&reg.start_q)?;
            let mut end_f = frame_at(&reg.end_q)?;
            if Some(&reg.end_q) == max_end_q.as_ref() && reg.end_q == view.output.score_end_q {
                end_f = total_frames;
            }
            (sanitize_filename_stem(&reg.id), start_f, end_f)
        }
        None => ("sfx".to_owned(), 0, total_frames),
    };
    if end_f <= start_f {
        return Err(SfxExportError::new("E_RANGE", "SFX slice is empty"));
    }

    let mut engine = DspEngine::new_artifact_with_limits(&plan, limits)
        .map_err(|err| SfxExportError::new(err.code(), err.to_string()))?;
    let mut full_pcm = Vec::with_capacity((total_frames as usize) * ch);
    engine
        .render(|frame| {
            full_pcm.extend_from_slice(frame);
            Ok(())
        })
        .map_err(|err| SfxExportError::new(err.code(), err.to_string()))?;

    let s_idx = (start_f as usize) * ch;
    let e_idx = ((end_f as usize) * ch).min(full_pcm.len());
    let mut clip_pcm = full_pcm[s_idx..e_idx].to_vec();

    let (trimmed_leading, trimmed_trailing) = if trim_silence {
        let (trimmed, lead, trail) =
            trim_clip_silence(&clip_pcm, ch, rate, silence_threshold_db, pad_ms);
        clip_pcm = trimmed;
        (lead, trail)
    } else {
        (0, 0)
    };

    let pitch_cents = deterministic_jitter_cents(&id, variation_index, pitch_jitter_cents);
    if pitch_cents.abs() > 0.0 {
        clip_pcm = resample_pitch_cents(&clip_pcm, ch, pitch_cents);
    }

    let frames = (clip_pcm.len() / ch) as u64;
    let ext = format.extension();
    let file = if variation_index == 0 {
        format!("{id}.{ext}")
    } else {
        format!("{id}_{:02}.{ext}", variation_index + 1)
    };
    let report = SfxClipReport {
        id,
        variation: variation_index + 1,
        file,
        format: format.as_str(),
        sample_rate_hz: rate,
        channels,
        frames,
        seconds: round3(frames as f64 / f64::from(rate)),
        peak_dbfs: peak_dbfs(&clip_pcm),
        trimmed_leading_frames: trimmed_leading,
        trimmed_trailing_frames: trimmed_trailing,
        pitch_shift_cents: pitch_cents,
    };
    Ok((report, clip_pcm))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_nested_config_and_vary_seeds_preserving_layout() {
        let src = r#"maac 1;
// keep seed = 999 in comment
node n { type = "synth.noise/1"; config = { seed = 11; per_note = true; }; }
vary v { seed = 42; velocity = 0.1; }
"#;
        let (out, count) = rewrite_source_seeds(src, 3).unwrap();
        assert_eq!(count, 2);
        assert!(out.contains("// keep seed = 999 in comment"));
        assert!(out.contains("seed = 14;"));
        assert!(out.contains("seed = 45;"));
    }

    #[test]
    fn trims_leading_and_trailing_silence_cleanly() {
        let rate = 48_000u32;
        let mut pcm = vec![0.0_f64; 10_000 * 2];
        for f in 1_000..2_000 {
            pcm[f * 2] = 0.5;
            pcm[f * 2 + 1] = -0.5;
        }
        let (trimmed, lead, trail) = trim_clip_silence(&pcm, 2, rate, -60.0, 10.0);
        assert_eq!(lead, 1_000);
        // Active frames 1000..2000 (1000 frames) + 10ms pad (480 frames) = 1480 frames.
        assert_eq!(trimmed.len() / 2, 1_480);
        assert_eq!(trail, 10_000 - 2_480);
        // Final sample faded cleanly to zero.
        assert_eq!(trimmed[trimmed.len() - 1], 0.0);
    }
}
