//! Batch game-SFX exporter: slices named `region`s (or the whole score),
//! optionally trims leading/trailing silence, generates deterministic seed and
//! micro-pitch variations, and publishes WAV (`float32`/`pcm16`) or Ogg Vorbis
//! (`.ogg`) files plus an optional `sfx-manifest.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};
use serde::Serialize;

use crate::bundle::{
    discover_document_references, sha256_digest, Declared, ImportReference, SourceBundle,
};
use crate::compiler;
use crate::diagnostic::{Diagnostics, Span};
use crate::dsp::{self, DspEngine, RenderSpan};
use crate::exact::Rational;
use crate::export::{self, ExportError, WavFormat};
use crate::plan::{PlanError, PlanLimits};
use crate::plan_v3::TimingContext;
use crate::syntax::{parse, Object, Value, ValueKind};
use crate::PlanArtifact;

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
            let modulus = BigInt::from(u32::MAX);
            let offset = rat.to_integer() + BigInt::from(delta) - BigInt::from(1u8);
            let rem = ((offset % &modulus) + &modulus) % &modulus;
            let wrapped = rem + BigInt::from(1u8);
            edits.push((value.span, wrapped.to_string()));
        }
    }
}

/// Rewrite every integer `seed = N` field across all local `.maac` sources in
/// `bundle` (both entry and imported local libraries), wrapping rewritten seeds
/// safely into `1..=u32::MAX` and re-pinning in-memory local `import` hashes in
/// bottom-up topological order so the variant bundle compiles cleanly.
pub fn rewrite_bundle_seeds(
    bundle: &SourceBundle,
    delta: u64,
) -> Result<(SourceBundle, usize), SfxExportError> {
    let mut total_count = 0usize;
    if delta == 0 {
        for src in bundle.sources.values() {
            let (_, count) = rewrite_source_seeds(src, 0)?;
            total_count += count;
        }
        return Ok((bundle.clone(), total_count));
    }

    let mut rewritten_sources: BTreeMap<String, String> = BTreeMap::new();
    for (path, src) in &bundle.sources {
        let (rewritten, count) = rewrite_source_seeds(src, delta)?;
        total_count += count;
        rewritten_sources.insert(path.clone(), rewritten);
    }
    if total_count == 0 {
        return Ok((bundle.clone(), 0));
    }

    if rewritten_sources.len() > 1 {
        resync_bundle_import_hashes(&bundle.entry, &mut rewritten_sources)?;
    }

    Ok((
        SourceBundle {
            entry: bundle.entry.clone(),
            sources: rewritten_sources,
            assets: bundle.assets.clone(),
        },
        total_count,
    ))
}

fn resync_bundle_import_hashes(
    entry: &str,
    sources: &mut BTreeMap<String, String>,
) -> Result<(), SfxExportError> {
    let mut imports_by_file: BTreeMap<String, Vec<(String, String, Span)>> = BTreeMap::new();
    for (path, src) in sources.iter() {
        let doc = parse(src).map_err(|d| SfxExportError::from_diags(&d))?;
        let refs = discover_document_references(path, &doc, path == entry)
            .map_err(|d| SfxExportError::from_diags(&d))?;
        let mut local_imports = Vec::new();
        for imp in refs.imports {
            let ImportReference::Local(reference) = imp else {
                continue;
            };
            let target = reference
                .target_path(path)
                .map_err(|d| SfxExportError::from_diags(&d))?;
            if let Some(span) = reference.declared.as_ref().map(Declared::hash_span) {
                local_imports.push((target, reference.hash, span));
            }
        }
        imports_by_file.insert(path.clone(), local_imports);
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut visiting: BTreeSet<String> = BTreeSet::new();
    let mut order: Vec<String> = Vec::with_capacity(sources.len());

    fn visit(
        node: &str,
        imports_by_file: &BTreeMap<String, Vec<(String, String, Span)>>,
        visited: &mut BTreeSet<String>,
        visiting: &mut BTreeSet<String>,
        order: &mut Vec<String>,
    ) {
        if visited.contains(node) || !visiting.insert(node.to_owned()) {
            return;
        }
        if let Some(deps) = imports_by_file.get(node) {
            for (target, _, _) in deps {
                if imports_by_file.contains_key(target) {
                    visit(target, imports_by_file, visited, visiting, order);
                }
            }
        }
        visiting.remove(node);
        visited.insert(node.to_owned());
        order.push(node.to_owned());
    }

    let keys: Vec<String> = sources.keys().cloned().collect();
    for key in &keys {
        visit(
            key,
            &imports_by_file,
            &mut visited,
            &mut visiting,
            &mut order,
        );
    }

    let mut effective_hashes: BTreeMap<String, String> = BTreeMap::new();
    for path in order {
        let mut edits: Vec<(Span, String)> = Vec::new();
        if let Some(deps) = imports_by_file.get(&path) {
            for (target, old_hash, span) in deps {
                if let Some(actual) = effective_hashes.get(target) {
                    if actual != old_hash {
                        edits.push((*span, format!("\"{actual}\"")));
                    }
                }
            }
        }
        let src = sources.get_mut(&path).expect("path came from sources keys");
        if !edits.is_empty() {
            edits.sort_by_key(|(span, _)| std::cmp::Reverse((span.start, span.end)));
            let mut last_start = usize::MAX;
            for (span, replacement) in edits {
                if span.end <= src.len()
                    && span.start <= span.end
                    && span.end <= last_start
                    && src.is_char_boundary(span.start)
                    && src.is_char_boundary(span.end)
                {
                    src.replace_range(span.start..span.end, &replacement);
                    last_start = span.start;
                }
            }
        }
        effective_hashes.insert(path, sha256_digest(src.as_bytes()));
    }
    Ok(())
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

    if !bundle.sources.contains_key(&bundle.entry) {
        return Err(SfxExportError::new(
            "E_REFERENCE",
            "bundle entry source is missing",
        ));
    }

    // Compile baseline once to validate regions and preflight destination files before rendering!
    let base_plan = compiler::compile_bundle_artifact_with_limits(bundle, limits)
        .map_err(|d| SfxExportError::from_diags(&d))?;
    let base_view = base_plan.view();
    let rate = base_view.output.sample_rate_hz;
    let channels = base_view.output.channels;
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
    let mut raw_slices: Vec<(String, String, u64, u64)> = Vec::new();
    if options.regions.is_empty() && base_view.regions.is_empty() {
        raw_slices.push((
            options.fallback_stem.clone(),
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
                raw_slices.push((
                    reg.id.clone(),
                    sanitize_filename_stem(&reg.id),
                    start_f,
                    end_f,
                ));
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
                raw_slices.push((
                    reg.id.clone(),
                    sanitize_filename_stem(&reg.id),
                    start_f,
                    end_f,
                ));
            }
        }
    }
    if raw_slices.is_empty() {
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

    // Preflight duplicate planned output filenames unconditionally (even with --force)
    // BEFORE creating directories or rendering/writing any audio.
    let mut planned_files: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (orig_id, stem, _, _) in &raw_slices {
        for v in 0..options.variations {
            let file_name = filename_for(stem, v);
            let key = file_name.to_ascii_lowercase();
            if let Some((prev_id, prev_file)) =
                planned_files.insert(key, (orig_id.clone(), file_name.clone()))
            {
                let message = if prev_id == *orig_id {
                    format!(
                        "duplicate SFX output filename `{file_name}` (region `{orig_id}` specified more than once)"
                    )
                } else if prev_file == file_name {
                    format!(
                        "duplicate SFX output filename `{file_name}`: regions `{prev_id}` and `{orig_id}` collide after filename sanitization"
                    )
                } else {
                    format!(
                        "colliding SFX output filenames `{prev_file}` and `{file_name}` from regions `{prev_id}` and `{orig_id}`"
                    )
                };
                return Err(SfxExportError::new("E_USAGE", message));
            }
        }
    }

    let slices: Vec<(String, u64, u64)> = raw_slices
        .into_iter()
        .map(|(_, stem, start_f, end_f)| (stem, start_f, end_f))
        .collect();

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

    let (_, rewritten_seeds) = rewrite_bundle_seeds(bundle, 0)?;
    let max_end_f = slices
        .iter()
        .map(|&(_, _, end_f)| end_f)
        .max()
        .unwrap_or(0)
        .min(total_frames);
    let clips = render_and_export_sfx_variations(
        bundle,
        base_plan,
        &slices,
        max_end_f,
        rate,
        channels,
        rewritten_seeds,
        options,
        limits,
        #[cfg(test)]
        None,
    )?;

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

    if !bundle.sources.contains_key(&bundle.entry) {
        return Err(SfxExportError::new(
            "E_REFERENCE",
            "bundle entry source is missing",
        ));
    }
    let (_, rewritten_seeds) = rewrite_bundle_seeds(bundle, 0)?;

    let plan = if variation_index == 0 || rewritten_seeds == 0 {
        compiler::compile_bundle_artifact_with_limits(bundle, limits)
            .map_err(|d| SfxExportError::from_diags(&d))?
    } else {
        let delta = u64::from(variation_index) * u64::from(seed_stride.max(1));
        let (variant_bundle, _) = rewrite_bundle_seeds(bundle, delta)?;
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

    let full_pcm = render_plan_prefix(
        &plan,
        end_f,
        ch,
        limits,
        #[cfg(test)]
        None,
    )?;
    let s_idx = checked_sample_offset(start_f, ch)?;
    let e_idx = checked_sample_offset(end_f, ch)?.min(full_pcm.len());
    if s_idx > e_idx {
        return Err(SfxExportError::new(
            "E_RANGE",
            "SFX slice bounds out of range",
        ));
    }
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

fn checked_sample_offset(frames: u64, ch: usize) -> Result<usize, SfxExportError> {
    usize::try_from(frames)
        .ok()
        .and_then(|count| count.checked_mul(ch))
        .ok_or_else(|| SfxExportError::new("E_RANGE", "SFX sample buffer size overflowed"))
}

fn sfx_clip_filename(id: &str, variation: u32, variations: u32, ext: &str) -> String {
    if variations == 1 {
        format!("{id}.{ext}")
    } else {
        format!("{id}_{:02}.{ext}", variation + 1)
    }
}

#[cfg(test)]
#[derive(Default)]
struct RenderMetrics {
    renders: std::sync::atomic::AtomicUsize,
    frames_rendered: std::sync::atomic::AtomicU64,
}

fn render_plan_prefix(
    plan: &PlanArtifact,
    end_frame: u64,
    ch: usize,
    limits: &PlanLimits,
    #[cfg(test)] metrics: Option<&RenderMetrics>,
) -> Result<Vec<f64>, SfxExportError> {
    let cap = checked_sample_offset(end_frame, ch)?;
    let mut engine = DspEngine::new_artifact_with_limits(plan, limits)
        .map_err(|err| SfxExportError::new(err.code(), err.to_string()))?;
    let mut full_pcm = Vec::with_capacity(cap);
    if end_frame > 0 {
        engine
            .render_span(
                RenderSpan {
                    start: 0,
                    end: end_frame,
                },
                |frame| {
                    full_pcm.extend_from_slice(frame);
                    Ok(())
                },
            )
            .map_err(|err| SfxExportError::new(err.code(), err.to_string()))?;
    }
    #[cfg(test)]
    if let Some(m) = metrics {
        m.renders.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        m.frames_rendered.fetch_add(
            (full_pcm.len() / ch) as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    Ok(full_pcm)
}

#[allow(clippy::too_many_arguments)]
fn export_single_sfx_clip(
    full_pcm: &[f64],
    id: &str,
    start_f: u64,
    end_f: u64,
    variation: u32,
    rate: u32,
    channels: u8,
    options: &SfxExportOptions,
) -> Result<SfxClipReport, SfxExportError> {
    let ch = usize::from(channels);
    let s_idx = checked_sample_offset(start_f, ch)?;
    let e_idx = checked_sample_offset(end_f, ch)?.min(full_pcm.len());
    if s_idx > e_idx {
        return Err(SfxExportError::new(
            "E_RANGE",
            "SFX slice bounds out of range",
        ));
    }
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

    let pitch_cents = deterministic_jitter_cents(id, variation, options.pitch_jitter_cents);
    if pitch_cents.abs() > 0.0 {
        clip_pcm = resample_pitch_cents(&clip_pcm, ch, pitch_cents);
    }

    let file_name = sfx_clip_filename(
        id,
        variation,
        options.variations,
        options.format.extension(),
    );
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

    Ok(SfxClipReport {
        id: id.to_owned(),
        variation: variation + 1,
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
    })
}

type SfxBatchJob = Box<dyn FnOnce() -> Result<Vec<SfxClipReport>, SfxExportError> + Send + 'static>;

#[allow(clippy::too_many_arguments)]
fn export_variation_clips(
    full_pcm: Arc<Vec<f64>>,
    slices: &[(String, u64, u64)],
    variation: u32,
    rate: u32,
    channels: u8,
    options: Arc<SfxExportOptions>,
    parallel_clips: bool,
) -> Result<Vec<SfxClipReport>, SfxExportError> {
    let workers = if parallel_clips {
        export::parallel_cap().min(slices.len())
    } else {
        1
    };
    if workers <= 1 {
        let mut out = Vec::with_capacity(slices.len());
        for (id, start_f, end_f) in slices {
            out.push(export_single_sfx_clip(
                &full_pcm, id, *start_f, *end_f, variation, rate, channels, &options,
            )?);
        }
        return Ok(out);
    }

    let chunk_size = slices.len().div_ceil(workers);
    let jobs: Vec<SfxBatchJob> = slices
        .chunks(chunk_size)
        .map(|chunk| {
            let pcm = Arc::clone(&full_pcm);
            let opts = Arc::clone(&options);
            let chunk: Vec<(String, u64, u64)> = chunk.to_vec();
            Box::new(move || {
                let mut part = Vec::with_capacity(chunk.len());
                for (id, start_f, end_f) in chunk {
                    part.push(export_single_sfx_clip(
                        &pcm, &id, start_f, end_f, variation, rate, channels, &opts,
                    )?);
                }
                Ok(part)
            }) as SfxBatchJob
        })
        .collect();
    let results = dsp::pool::map(jobs);
    let mut out = Vec::with_capacity(slices.len());
    for res in results {
        let mut part =
            res.ok_or_else(|| SfxExportError::new("E_RENDER", "SFX clip export worker failed"))??;
        out.append(&mut part);
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn render_and_export_sfx_variations(
    bundle: &SourceBundle,
    base_plan: PlanArtifact,
    slices: &[(String, u64, u64)],
    max_end_f: u64,
    rate: u32,
    channels: u8,
    rewritten_seeds: usize,
    options: &SfxExportOptions,
    limits: &PlanLimits,
    #[cfg(test)] metrics: Option<Arc<RenderMetrics>>,
) -> Result<Vec<SfxClipReport>, SfxExportError> {
    let ch = usize::from(channels);
    let shared_options = Arc::new(options.clone());

    // When no seeds are rewritten (or only 1 variation is requested), render
    // the score prefix once and reuse `full_pcm` across all variations/slices.
    if rewritten_seeds == 0 || options.variations == 1 {
        let full_pcm = Arc::new(render_plan_prefix(
            &base_plan,
            max_end_f,
            ch,
            limits,
            #[cfg(test)]
            metrics.as_deref(),
        )?);
        let total_jobs = slices.len() * options.variations as usize;
        let workers = export::parallel_cap().min(total_jobs);
        if workers <= 1 {
            let mut clips = Vec::with_capacity(total_jobs);
            for v in 0..options.variations {
                for (id, start_f, end_f) in slices {
                    clips.push(export_single_sfx_clip(
                        &full_pcm, id, *start_f, *end_f, v, rate, channels, options,
                    )?);
                }
            }
            return Ok(clips);
        }
        let mut items: Vec<(u32, String, u64, u64)> = Vec::with_capacity(total_jobs);
        for v in 0..options.variations {
            for (id, start_f, end_f) in slices {
                items.push((v, id.clone(), *start_f, *end_f));
            }
        }
        let chunk_size = items.len().div_ceil(workers);
        let jobs: Vec<SfxBatchJob> = items
            .chunks(chunk_size)
            .map(|chunk| {
                let pcm = Arc::clone(&full_pcm);
                let opts = Arc::clone(&shared_options);
                let chunk: Vec<(u32, String, u64, u64)> = chunk.to_vec();
                Box::new(move || {
                    let mut part = Vec::with_capacity(chunk.len());
                    for (v, id, start_f, end_f) in chunk {
                        part.push(export_single_sfx_clip(
                            &pcm, &id, start_f, end_f, v, rate, channels, &opts,
                        )?);
                    }
                    Ok(part)
                }) as SfxBatchJob
            })
            .collect();
        let results = dsp::pool::map(jobs);
        let mut clips = Vec::with_capacity(total_jobs);
        for res in results {
            let mut part = res.ok_or_else(|| {
                SfxExportError::new("E_RENDER", "SFX clip export worker failed")
            })??;
            clips.append(&mut part);
        }
        return Ok(clips);
    }

    // Multiple seed-rewritten variations are independent: compile, render up
    // to `max_end_f`, and export each variation in parallel via the worker
    // pool (capped at min(cores, 4)) while collecting manifest reports in
    // deterministic variation order.
    let shared_plan = Arc::new(base_plan);
    let shared_bundle = Arc::new(bundle.clone());
    let shared_slices = Arc::new(slices.to_vec());
    let shared_limits = *limits;
    let workers = export::parallel_cap().min(options.variations as usize);
    let parallel_clips = (options.variations as usize) < workers && slices.len() > 1;
    let variations: Vec<u32> = (0..options.variations).collect();
    let chunk_size = variations.len().div_ceil(workers.max(1));
    let jobs: Vec<SfxBatchJob> = variations
        .chunks(chunk_size)
        .map(|chunk| {
            let base_plan = Arc::clone(&shared_plan);
            let bundle = Arc::clone(&shared_bundle);
            let slices = Arc::clone(&shared_slices);
            let opts = Arc::clone(&shared_options);
            let limits = shared_limits;
            let chunk: Vec<u32> = chunk.to_vec();
            #[cfg(test)]
            let metrics = metrics.clone();
            Box::new(move || {
                let mut part = Vec::with_capacity(chunk.len() * slices.len());
                for v in chunk {
                    let full_pcm = if v == 0 {
                        render_plan_prefix(
                            &base_plan,
                            max_end_f,
                            ch,
                            &limits,
                            #[cfg(test)]
                            metrics.as_deref(),
                        )?
                    } else {
                        let delta = u64::from(v) * u64::from(opts.seed_stride.max(1));
                        let (variant_bundle, _) = rewrite_bundle_seeds(&bundle, delta)?;
                        let plan =
                            compiler::compile_bundle_artifact_with_limits(&variant_bundle, &limits)
                                .map_err(|d| SfxExportError::from_diags(&d))?;
                        render_plan_prefix(
                            &plan,
                            max_end_f,
                            ch,
                            &limits,
                            #[cfg(test)]
                            metrics.as_deref(),
                        )?
                    };
                    let mut variation_clips = export_variation_clips(
                        Arc::new(full_pcm),
                        &slices,
                        v,
                        rate,
                        channels,
                        Arc::clone(&opts),
                        parallel_clips,
                    )?;
                    part.append(&mut variation_clips);
                }
                Ok(part)
            }) as SfxBatchJob
        })
        .collect();

    let results = dsp::pool::map(jobs);
    let mut clips = Vec::with_capacity(slices.len() * options.variations as usize);
    for res in results {
        let mut variation_clips = res.ok_or_else(|| {
            SfxExportError::new("E_RENDER", "SFX variation export worker failed")
        })??;
        clips.append(&mut variation_clips);
    }
    Ok(clips)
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

    #[test]
    fn wraps_u32_max_seeds_safely_into_nonzero_u32_range() {
        let src = format!(
            "maac 1;\nnode n {{ type = \"synth.noise/1\"; config = {{ seed = {}; }}; }}\nvary v {{ seed = 0; }}\n",
            u32::MAX
        );
        let (out1, count1) = rewrite_source_seeds(&src, 1).unwrap();
        assert_eq!(count1, 2);
        assert!(
            out1.contains("seed = 1;"),
            "u32::MAX + 1 must wrap to 1, got:\n{out1}"
        );

        let (out7, _) = rewrite_source_seeds(&src, 7).unwrap();
        assert!(
            out7.contains("seed = 7;"),
            "u32::MAX + 7 must wrap to 7, got:\n{out7}"
        );
    }

    #[test]
    fn rejects_colliding_sanitized_region_stems_and_duplicate_regions_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let colliding_src = r#"maac 1;
project collide_sfx {
  score = [0q, 2q]; rate = 48000Hz; tail = 1/4s;
  tempo = &clock; meter = &metre; output = &n:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node n { type = "core.noise/1"; config = { channels = 1; seed = 7; }; }
region hit { span = [0q, 1q]; }
region _hit { span = [1q, 2q]; }
"#;
        let bundle = SourceBundle::new("main.maac", colliding_src);
        for force in [false, true] {
            let out_dir = dir
                .path()
                .join(if force { "out_force" } else { "out_noforce" });
            let err = export_sfx_bundle(
                &bundle,
                &SfxExportOptions {
                    output_dir: out_dir.clone(),
                    format: SfxFormat::Pcm16,
                    regions: Vec::new(),
                    variations: 1,
                    seed_stride: 1,
                    pitch_jitter_cents: 0.0,
                    trim_silence: false,
                    silence_threshold_db: -60.0,
                    pad_ms: 10.0,
                    manifest: false,
                    force,
                    fallback_stem: "sfx".into(),
                },
                &PlanLimits::default(),
            )
            .expect_err("colliding region stems must be rejected");
            assert_eq!(err.code, "E_USAGE");
            assert!(
                err.message.contains("hit.wav"),
                "expected colliding filename in message: {}",
                err.message
            );
            assert!(
                !out_dir.exists(),
                "must not create output directory or write files on collision"
            );
        }

        // Repeated `--region hit --region hit` must also be rejected before writing any files.
        let dup_out = dir.path().join("dup_region");
        let dup_err = export_sfx_bundle(
            &bundle,
            &SfxExportOptions {
                output_dir: dup_out.clone(),
                format: SfxFormat::Pcm16,
                regions: vec!["hit".into(), "hit".into()],
                variations: 1,
                seed_stride: 1,
                pitch_jitter_cents: 0.0,
                trim_silence: false,
                silence_threshold_db: -60.0,
                pad_ms: 10.0,
                manifest: false,
                force: true,
                fallback_stem: "sfx".into(),
            },
            &PlanLimits::default(),
        )
        .expect_err("repeated --region must be rejected");
        assert_eq!(dup_err.code, "E_USAGE");
        assert!(!dup_out.exists());
    }

    #[test]
    fn rewrites_seeds_across_imported_local_maac_files_with_u32_max_wrap() {
        let dir = tempfile::tempdir().unwrap();
        let lib_src = format!(
            r#"maac 1;
library sfx_lib {{
  version = "1.0.0";
}}
instrument burst {{
  channels = 1;
  voice v {{
    channels = 1;
    amplitude = &env;
    output = &noise:out;
    node env {{ type = "synth.adsr/1"; params = {{ attack = 1ms; decay = 40ms; sustain = 0; release = 10ms; }}; }}
    node noise {{ type = "synth.noise/1"; config = {{ seed = {}; }}; }}
  }}
}}
"#,
            u32::MAX
        );
        let lib_hash = sha256_digest(lib_src.as_bytes());
        let main_src = format!(
            r#"maac 1;
project imported_sfx {{
  score = [0q, 1q]; rate = 48000Hz; tail = 1/8s;
  tempo = &clock; meter = &metre; output = &inst:out;
}}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
import lib {{
  path = "lib.maac";
  hash = "{lib_hash}";
}}
node inst {{ instrument = &lib.burst; }}
pattern p {{ length = 1q; note n1 {{ at = 0q; dur = 1/4q; pitch = C4; velocity = 0.8; }} }}
track t {{ target = &inst:events; }}
place pl {{ pattern = &p; track = &t; at = 0q; }}
region hit {{ span = [0q, 1q]; }}
"#
        );

        let mut sources = BTreeMap::new();
        sources.insert("main.maac".into(), main_src);
        sources.insert("lib.maac".into(), lib_src);
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources,
            assets: BTreeMap::new(),
        };

        let out_dir = dir.path().join("out");
        let report = export_sfx_bundle(
            &bundle,
            &SfxExportOptions {
                output_dir: out_dir.clone(),
                format: SfxFormat::Pcm16,
                regions: Vec::new(),
                variations: 3,
                seed_stride: 7,
                pitch_jitter_cents: 0.0,
                trim_silence: false,
                silence_threshold_db: -60.0,
                pad_ms: 10.0,
                manifest: false,
                force: false,
                fallback_stem: "sfx".into(),
            },
            &PlanLimits::default(),
        )
        .expect("imported-file seed rewrite with u32::MAX wrap must succeed");
        assert_eq!(report.rewritten_seeds, 1);
        assert_eq!(report.clips.len(), 3);
        let v1 = fs::read(out_dir.join("hit_01.wav")).unwrap();
        let v2 = fs::read(out_dir.join("hit_02.wav")).unwrap();
        let v3 = fs::read(out_dir.join("hit_03.wav")).unwrap();
        assert_ne!(
            v1, v2,
            "variation 1 and 2 must differ from rewritten imported seed"
        );
        assert_ne!(
            v2, v3,
            "variation 2 and 3 must differ from rewritten imported seed"
        );
        assert_ne!(
            v1, v3,
            "variation 1 and 3 must differ from rewritten imported seed"
        );
    }

    #[test]
    fn rewritten_seeds_zero_renders_once_and_early_region_stops_at_max_end_f() {
        let src = r#"
maac 1;
project sfx_perf {
  score = [0q, 8q]; rate = 48000Hz; tail = 2s;
  tempo = &t; meter = &m; output = &osc:out;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node osc { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
pattern hits {
  length = 8q;
  note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.8; }
  note n2 { at = 4q; dur = 1q; pitch = E5; velocity = 0.7; }
}
track tr { target = &osc:events; }
place pl { pattern = &hits; track = &tr; at = 0q; count = 1; }
region early { span = [0q, 2q]; }
region late { span = [4q, 8q]; }
"#;
        let bundle = SourceBundle::new("sfx_perf.maac", src);
        let limits = PlanLimits::default();
        let plan = compiler::compile_bundle_artifact_with_limits(&bundle, &limits).unwrap();
        let view = plan.view();
        let rate = view.output.sample_rate_hz;
        let channels = view.output.channels;
        let total_frames = view.output.total_frames;
        let early_end_f = u64::from(rate); // 2q @ 120bpm = 1.0s
        assert!(early_end_f < total_frames);

        // 1. With rewritten_seeds == 0 and 4 variations, render happens ONCE and
        //    only up to `early_end_f` (< `total_frames`).
        let dir = tempfile::tempdir().unwrap();
        let opts = SfxExportOptions {
            output_dir: dir.path().to_path_buf(),
            format: SfxFormat::Float32,
            regions: vec!["early".into()],
            variations: 4,
            seed_stride: 1,
            pitch_jitter_cents: 15.0,
            trim_silence: false,
            silence_threshold_db: -60.0,
            pad_ms: 0.0,
            manifest: false,
            force: true,
            fallback_stem: "sfx".into(),
        };
        let metrics = Arc::new(RenderMetrics::default());
        let slices = vec![("early".to_owned(), 0u64, early_end_f)];
        let (_, rewritten_seeds) = rewrite_source_seeds(src, 0).unwrap();
        assert_eq!(rewritten_seeds, 0);
        let clips = render_and_export_sfx_variations(
            &bundle,
            plan.clone(),
            &slices,
            early_end_f,
            rate,
            channels,
            rewritten_seeds,
            &opts,
            &limits,
            Some(Arc::clone(&metrics)),
        )
        .unwrap();
        assert_eq!(
            metrics.renders.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "rewritten_seeds == 0 must render only once across 4 variations"
        );
        assert_eq!(
            metrics
                .frames_rendered
                .load(std::sync::atomic::Ordering::Relaxed),
            early_end_f,
            "must stop rendering at max_end_f instead of total_frames"
        );
        assert_eq!(clips.len(), 4);

        // Verify deterministic order and bit-identical WAV output against render_sfx_clip_pcm.
        for (v, clip) in clips.iter().enumerate() {
            assert_eq!(clip.variation, (v + 1) as u32);
            let (ref_report, ref_pcm) = render_sfx_clip_pcm(
                &bundle,
                Some("early"),
                v as u32,
                1,
                15.0,
                false,
                -60.0,
                0.0,
                SfxFormat::Float32,
                &limits,
            )
            .unwrap();
            assert_eq!(clip.frames, ref_report.frames);
            assert_eq!(
                clip.pitch_shift_cents.to_bits(),
                ref_report.pitch_shift_cents.to_bits()
            );
            let mut reader = hound::WavReader::open(dir.path().join(&clip.file)).unwrap();
            let written: Vec<f32> = reader.samples::<f32>().map(|s| s.unwrap()).collect();
            let expected: Vec<f32> = ref_pcm.iter().map(|&s| s as f32).collect();
            assert_eq!(written.len(), expected.len());
            for (a, b) in written.iter().zip(&expected) {
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }
    }
}
