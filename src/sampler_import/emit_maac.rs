//! Compile an `ImportedInstrument` (from `.sf2` or `.sfz`) into a portable,
//! validated MaaC library (`imported/<slug>/<slug>.maac` + pinned samples)
//! using `sample` declarations and `synth.sample/1`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
#[cfg(feature = "native")]
use std::io::Write;
#[cfg(feature = "native")]
use std::path::{Path, PathBuf};

#[cfg(feature = "native")]
use tempfile::NamedTempFile;

use crate::bundle::{sha256_digest, SourceBundle};
use crate::compiler::check_bundle_artifact_with_limits;
#[cfg(feature = "native")]
use crate::disk_media::DiskMediaProject;
use crate::plan::PlanLimits;
use crate::syntax::MAX_IDENTIFIER_BYTES;

use super::{sanitize_maac_ident, ImportSummary, ImportedInstrument, ImportedSample, ImportedZone};

/// MaaC `synth.sample/1` inline WAV caps (one `.wav` asset per sample).
const MAX_MAAC_SAMPLES: usize = 64;
const MAX_MAAC_ZONES: usize = 128;
/// MaaC `synth.sample/1` disk-media single-atlas caps (samples sliced from one
/// packed `.pcm` bank per distinct sample rate).
const MAX_DISK_MEDIA_SAMPLES: usize = crate::sample_instrument::MAX_LIBRARY_SAMPLE_DECLARATIONS;
const MAX_DISK_MEDIA_ZONES: usize = crate::sample_instrument::MAX_SAMPLE_ZONES;
/// Shared embedded WAV value budget per composition (`262,144` scalar values).
const EMBEDDED_SAMPLE_VALUE_BUDGET: usize = 262_144;
/// Minimum sample rate maintained when decimating for the inline WAV budget.
const MIN_DECIMATED_RATE_HZ: u32 = 8_000;

/// How imported sample audio files are emitted.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EmitMode {
    /// Emit inline-compatible `.wav` files compacted within MaaC's `262,144`
    /// scalar value budget so plain `maac build` works with no extra flags.
    #[default]
    InlineWav,
    /// Emit full-resolution `pcm_f32le_interleaved/1` `.pcm` files with no
    /// decimation or mono downmix (use with `maac build --disk-media`).
    DiskMedia,
}

/// Options controlling SoundFont/SFZ library emission.
#[derive(Clone, Debug, Default)]
pub struct EmitOptions {
    pub mode: EmitMode,
    /// Overwrite an existing `imported/<slug>/<slug>.maac` when true.
    pub force: bool,
    /// Optional explicit MaaC identifier for the emitted folder/instrument slug.
    pub slug_override: Option<String>,
}

fn encode_float32_wav(samples: &[f32], rate_hz: u32, channels: u8) -> Result<Vec<u8>, String> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(
            &mut cursor,
            hound::WavSpec {
                channels: u16::from(channels),
                sample_rate: rate_hz,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .map_err(|err| format!("WAV encoder error: {err}"))?;
        for &s in samples {
            writer
                .write_sample(if s.is_finite() { s } else { 0.0 })
                .map_err(|err| format!("WAV write error: {err}"))?;
        }
        writer
            .finalize()
            .map_err(|err| format!("WAV finalize error: {err}"))?;
    }
    Ok(cursor.into_inner())
}

#[cfg(feature = "native")]
fn encode_f32le_pcm(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        let v = if s.is_finite() { s } else { 0.0 };
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn normalize_channels(sample: &mut ImportedSample, target_ch: u8) {
    if sample.channels == target_ch {
        return;
    }
    if sample.channels == 1 && target_ch == 2 {
        let mut stereo = Vec::with_capacity(sample.samples.len() * 2);
        for &s in &sample.samples {
            stereo.push(s);
            stereo.push(s);
        }
        sample.samples = stereo;
        sample.channels = 2;
    } else if sample.channels == 2 && target_ch == 1 {
        let mut mono = Vec::with_capacity(sample.samples.len() / 2);
        for pair in sample.samples.as_chunks::<2>().0 {
            mono.push(0.5 * (pair[0] + pair[1]));
        }
        sample.samples = mono;
        sample.channels = 1;
    }
}

/// Downsample by up to integer `factor` (keeping loop points scaled and pitch
/// exact) using a boxcar anti-aliasing average when needed to stay cleanly
/// within MaaC's 262,144-value embedded WAV budget.
///
/// Caps the effective factor so `rate_hz / eff_factor >= 8_000` Hz (never
/// silently clamping a lower rate back up to 8 kHz and shifting pitch sharp).
fn decimate_sample(sample: &mut ImportedSample, factor: usize) {
    let max_factor = (sample.rate_hz / MIN_DECIMATED_RATE_HZ).max(1) as usize;
    let eff_factor = factor.min(max_factor);
    if eff_factor <= 1 {
        return;
    }
    let ch = usize::from(sample.channels.max(1));
    let frames = sample.frames();
    let target_rate = ((u64::from(sample.rate_hz) + (eff_factor as u64 / 2)) / eff_factor as u64)
        .max(u64::from(MIN_DECIMATED_RATE_HZ)) as u32;
    let ratio = f64::from(sample.rate_hz) / f64::from(target_rate);
    let new_frames = ((frames as f64) / ratio).floor() as usize;
    if new_frames < 2 {
        return;
    }

    let mut out = Vec::with_capacity(new_frames * ch);
    if sample.rate_hz.is_multiple_of(eff_factor as u32) {
        let inv = 1.0 / (eff_factor as f32);
        for out_f in 0..new_frames {
            let base = out_f * eff_factor;
            for c in 0..ch {
                let mut sum = 0.0_f32;
                for k in 0..eff_factor {
                    let s = sample.samples[(base + k) * ch + c];
                    if s.is_finite() {
                        sum += s;
                    }
                }
                out.push(sum * inv);
            }
        }
    } else {
        // Area-averaged boxcar resampling keeps the exact playback rate
        // `target_rate` with zero pitch drift even when `eff_factor` does not
        // divide `sample.rate_hz` evenly.
        for out_f in 0..new_frames {
            let t0 = out_f as f64 * ratio;
            let t1 = ((out_f + 1) as f64 * ratio).min(frames as f64);
            let i0 = t0.floor() as usize;
            let i1 = (t1.ceil() as usize).min(frames);
            for c in 0..ch {
                let mut sum = 0.0_f64;
                let mut weight = 0.0_f64;
                for i in i0..i1 {
                    let lo = t0.max(i as f64);
                    let hi = t1.min((i + 1) as f64);
                    let w = (hi - lo).max(0.0);
                    let s = f64::from(sample.samples[i * ch + c]);
                    if s.is_finite() {
                        sum += s * w;
                        weight += w;
                    }
                }
                out.push(if weight > 0.0 {
                    (sum / weight) as f32
                } else {
                    0.0
                });
            }
        }
    }

    sample.samples = out;
    sample.rate_hz = target_rate;
    if let Some((a, b)) = sample.loop_range {
        let a2 = (f64::from(a) / ratio).round() as u32;
        let b2 = ((f64::from(b) / ratio).round() as u32).min(sample.frames() as u32);
        sample.loop_range = (b2 > a2 + 1).then_some((a2, b2));
        sample.loop_crossfade_frames = match sample.loop_range {
            Some((la, lb)) if sample.loop_crossfade_frames > 0 => {
                let scaled = (f64::from(sample.loop_crossfade_frames) / ratio).round() as u32;
                scaled.min(la).min((lb - la) / 2)
            }
            _ => 0,
        };
    } else {
        sample.loop_crossfade_frames = 0;
    }
}

fn format_frac_seconds(secs: f32) -> String {
    let safe = if secs.is_finite() {
        secs.clamp(0.001, 20.0)
    } else {
        0.005
    };
    let ms = (safe * 1000.0).round().max(1.0) as i64;
    format!("{ms}ms")
}

fn format_frac_unit(val: f32) -> String {
    let safe = if val.is_finite() {
        val.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let num = (safe * 100.0).round() as i64;
    format!("{num}/100")
}

/// Format an exact velocity clause using `/128` rationals covering MIDI
/// velocities `0..=127` as half-open intervals `[low/128, (high+1)/128)` so
/// narrow (including single-value like `63..=63` or `127..=127`) layers always
/// satisfy MaaC's strict `0 <= low < high <= 1` check without collapsing.
fn format_velocity_clause(low_vel: u8, high_vel: u8) -> String {
    let lo = low_vel.min(127);
    let hi = high_vel.min(127).max(lo);
    if lo == 0 && hi == 127 {
        return String::new();
    }
    let v0 = if lo == 0 {
        "0".to_owned()
    } else {
        format!("{lo}/128")
    };
    let hi_plus = u16::from(hi) + 1;
    let v1 = if hi_plus >= 128 {
        "1".to_owned()
    } else {
        format!("{hi_plus}/128")
    };
    format!(" velocity = [{v0}, {v1}];")
}

/// Strip `\r`, `\n`, all control characters, and Unicode line separators from
/// generated line comments so untrusted instrument names cannot break out of
/// `// ...` comments and inject MaaC syntax.
fn sanitize_comment_text(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '\u{2028}' && c != '\u{2029}')
        .map(|c| if c == '"' { '\'' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

fn is_valid_maac_ident(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_IDENTIFIER_BYTES
        && id.bytes().enumerate().all(|(i, b)| {
            if i == 0 {
                b.is_ascii_alphabetic() || b == b'_'
            } else {
                b.is_ascii_alphanumeric() || b == b'_'
            }
        })
}

fn pick_evenly_spaced(sorted: &[ImportedZone], cap: usize) -> Vec<ImportedZone> {
    if cap == 0 || sorted.is_empty() {
        return Vec::new();
    }
    if sorted.len() <= cap {
        return sorted.to_vec();
    }
    if cap == 1 {
        return vec![sorted[sorted.len() / 2].clone()];
    }
    let last = sorted.len() - 1;
    let mut out = Vec::with_capacity(cap);
    for i in 0..cap {
        let idx = i * last / (cap - 1);
        out.push(sorted[idx].clone());
    }
    out
}

fn close_sorted_layer_gaps(layer: &mut [ImportedZone], orig_min: u8, orig_max: u8) {
    if layer.is_empty() {
        return;
    }
    layer[0].low_key = layer[0].low_key.min(orig_min);
    let mut covered_hi = layer[0].high_key;
    let mut max_hi_idx = 0usize;
    for i in 0..layer.len().saturating_sub(1) {
        let next_lo = layer[i + 1].low_key;
        if next_lo > covered_hi.saturating_add(1) {
            let mid = covered_hi + (next_lo - covered_hi) / 2;
            layer[max_hi_idx].high_key = mid;
            layer[i + 1].low_key = mid + 1;
        }
        if layer[i + 1].high_key >= covered_hi {
            covered_hi = layer[i + 1].high_key;
            max_hi_idx = i + 1;
        }
    }
    if covered_hi < orig_max {
        layer[max_hi_idx].high_key = orig_max;
    }
}

fn format_loop_clauses(s: &ImportedSample) -> String {
    match s.loop_range {
        Some((a, b)) => {
            let cf = s.loop_crossfade_frames.min(a).min((b - a) / 2);
            if cf > 0 {
                format!(" loop = [{a}frame, {b}frame]; loop_crossfade = {cf}frame;")
            } else {
                format!(" loop = [{a}frame, {b}frame];")
            }
        }
        None => String::new(),
    }
}

fn sanitize_rr_groups(zones: &mut [ImportedZone], warnings: &mut Vec<String>) {
    let mut group_counts: BTreeMap<String, (Option<u8>, BTreeSet<u8>, bool)> = BTreeMap::new();
    for z in zones.iter() {
        let (Some(idx), Some(count)) = (z.rr_index, z.rr_count) else {
            continue;
        };
        let group = z
            .rr_group
            .clone()
            .unwrap_or_else(|| crate::sample_instrument::DEFAULT_RR_GROUP.to_owned());
        let entry = group_counts
            .entry(group)
            .or_insert_with(|| (Some(count), BTreeSet::new(), true));
        if entry.0 != Some(count)
            || !(2..=crate::sample_instrument::MAX_RR_COUNT).contains(&count)
            || idx >= count
        {
            entry.2 = false;
        } else {
            entry.1.insert(idx);
        }
    }
    let invalid_groups: BTreeSet<String> = group_counts
        .into_iter()
        .filter_map(|(group, (count, seen, ok))| {
            let complete = ok
                && count.is_some_and(|c| {
                    seen.len() == usize::from(c) && (0..c).all(|slot| seen.contains(&slot))
                });
            (!complete).then_some(group)
        })
        .collect();
    if invalid_groups.is_empty() {
        return;
    }
    for z in zones.iter_mut() {
        if z.rr_index.is_some() != z.rr_count.is_some() {
            z.rr_group = None;
            z.rr_index = None;
            z.rr_count = None;
            continue;
        }
        if z.rr_index.is_some() {
            let group = z
                .rr_group
                .as_deref()
                .unwrap_or(crate::sample_instrument::DEFAULT_RR_GROUP);
            if invalid_groups.contains(group) {
                z.rr_group = None;
                z.rr_index = None;
                z.rr_count = None;
            }
        }
    }
    warnings.push(format!(
        "Cleared incomplete round-robin tags on group(s): {}",
        invalid_groups.into_iter().collect::<Vec<_>>().join(", ")
    ));
}

fn thin_zones_to_cap(
    mut zones: Vec<ImportedZone>,
    max_zones: usize,
    warnings: &mut Vec<String>,
) -> Vec<ImportedZone> {
    if zones.len() <= max_zones {
        return zones;
    }
    let orig_len = zones.len();
    let has_rr = zones.iter().any(|z| z.rr_count.is_some());
    if has_rr {
        // Keep complete RR bundles together when thinning.
        type RrBundleKey = (u8, u8, u8, u8, Option<String>);
        let mut bundles: BTreeMap<RrBundleKey, Vec<ImportedZone>> = BTreeMap::new();
        for z in zones {
            bundles
                .entry((
                    z.low_vel,
                    z.high_vel,
                    z.low_key,
                    z.high_key,
                    z.rr_group.clone(),
                ))
                .or_default()
                .push(z);
        }
        let bundle_list: Vec<Vec<ImportedZone>> = bundles.into_values().collect();
        let avg_bundle = (orig_len / bundle_list.len().max(1)).max(1);
        let bundle_cap = (max_zones / avg_bundle).max(1).min(bundle_list.len());
        let last = bundle_list.len() - 1;
        let mut out = Vec::with_capacity(max_zones);
        for i in 0..bundle_cap {
            let idx = if bundle_cap == 1 {
                bundle_list.len() / 2
            } else {
                i * last / (bundle_cap - 1)
            };
            if out.len() + bundle_list[idx].len() <= max_zones {
                out.extend(bundle_list[idx].clone());
            }
        }
        if out.is_empty() {
            out = bundle_list.into_iter().flatten().take(max_zones).collect();
        }
        warnings.push(format!(
            "Thinned {orig_len} zones to {} to fit MaaC's {max_zones}-zone limit",
            out.len()
        ));
        return out;
    }

    let mut groups: BTreeMap<(u8, u8), Vec<ImportedZone>> = BTreeMap::new();
    for z in &zones {
        groups
            .entry((z.low_vel, z.high_vel))
            .or_default()
            .push(z.clone());
    }

    let thinned = if groups.len() <= max_zones {
        let mut group_vec: Vec<Vec<ImportedZone>> = groups.into_values().collect();
        let mut budgets: Vec<usize> = group_vec
            .iter()
            .map(|g| (g.len() * max_zones / orig_len).max(1).min(g.len()))
            .collect();
        let mut total: usize = budgets.iter().sum();
        while total > max_zones {
            if let Some((idx, _)) = budgets
                .iter()
                .enumerate()
                .filter(|(_, &b)| b > 1)
                .max_by_key(|(_, &b)| b)
            {
                budgets[idx] -= 1;
                total -= 1;
            } else {
                break;
            }
        }
        while total < max_zones {
            if let Some((idx, _)) = budgets
                .iter()
                .enumerate()
                .filter(|&(i, &b)| b < group_vec[i].len())
                .max_by_key(|&(i, &b)| group_vec[i].len() - b)
            {
                budgets[idx] += 1;
                total += 1;
            } else {
                break;
            }
        }

        let mut out = Vec::with_capacity(max_zones);
        for (group, cap) in group_vec.iter_mut().zip(budgets) {
            group.sort_by_key(|z| (z.low_key, z.high_key));
            let orig_min = group.iter().map(|z| z.low_key).min().unwrap_or(0);
            let orig_max = group.iter().map(|z| z.high_key).max().unwrap_or(127);
            let mut picked = pick_evenly_spaced(group, cap);
            if picked.len() < group.len() {
                close_sorted_layer_gaps(&mut picked, orig_min, orig_max);
            }
            out.extend(picked);
        }
        out
    } else {
        zones.sort_by_key(|z| (z.low_key, z.high_key, z.low_vel, z.high_vel));
        pick_evenly_spaced(&zones, max_zones)
    };

    warnings.push(format!(
        "Thinned {orig_len} zones to {} to fit MaaC's {max_zones}-zone limit",
        thinned.len()
    ));
    thinned
}

/// Ensure continuous `0..=127` key coverage independently for every round-robin
/// slot (and for non-RR zones), so no RR cycle hits an uncovered key.
fn ensure_full_keyboard_coverage_by_rr(zones: &mut [ImportedZone]) {
    if zones.is_empty() {
        return;
    }
    let has_rr = zones.iter().any(|z| z.rr_index.is_some());
    if !has_rr {
        ensure_full_keyboard_coverage(zones);
        return;
    }
    let mut buckets: BTreeMap<(Option<String>, Option<u8>), Vec<usize>> = BTreeMap::new();
    for (idx, z) in zones.iter().enumerate() {
        let key = if z.rr_index.is_some() {
            (
                Some(
                    z.rr_group
                        .clone()
                        .unwrap_or_else(|| crate::sample_instrument::DEFAULT_RR_GROUP.to_owned()),
                ),
                z.rr_index,
            )
        } else {
            (None, None)
        };
        buckets.entry(key).or_default().push(idx);
    }
    for indices in buckets.into_values() {
        let mut slice: Vec<ImportedZone> = indices.iter().map(|&i| zones[i].clone()).collect();
        ensure_full_keyboard_coverage(&mut slice);
        for (idx, updated) in indices.into_iter().zip(slice) {
            zones[idx] = updated;
        }
    }
}

/// Guarantee continuous `0..=127` key coverage across `zones`, extending outer
/// edges to `0` and `127` and closing any interior uncovered keyboard gaps so
/// no note fails at render time with `E_RANGE`.
fn ensure_full_keyboard_coverage(zones: &mut [ImportedZone]) {
    if zones.is_empty() {
        return;
    }
    for z in zones.iter_mut() {
        z.low_key = z.low_key.min(127);
        z.high_key = z.high_key.min(127).max(z.low_key);
    }
    let min_lo = zones.iter().map(|z| z.low_key).min().unwrap_or(0);
    let max_hi = zones.iter().map(|z| z.high_key).max().unwrap_or(127);
    if min_lo > 0 {
        for z in zones.iter_mut() {
            if z.low_key == min_lo {
                z.low_key = 0;
            }
        }
    }
    if max_hi < 127 {
        for z in zones.iter_mut() {
            if z.high_key == max_hi {
                z.high_key = 127;
            }
        }
    }

    let mut covered = [false; 128];
    for z in zones.iter() {
        for slot in &mut covered[usize::from(z.low_key)..=usize::from(z.high_key)] {
            *slot = true;
        }
    }
    let mut k = 0usize;
    while k < 128 {
        if covered[k] {
            k += 1;
            continue;
        }
        let gap_start = k;
        while k < 128 && !covered[k] {
            k += 1;
        }
        let gap_end = k - 1;
        // Outer extension guarantees covered[0] and covered[127] are true.
        let left_edge = (gap_start - 1) as u8;
        let right_edge = (gap_end + 1) as u8;
        let mid = left_edge + (right_edge - left_edge) / 2;
        for z in zones.iter_mut() {
            if z.high_key == left_edge {
                z.high_key = mid;
            }
            if z.low_key == right_edge {
                z.low_key = mid + 1;
            }
        }
    }
}

struct PreparedInstrument {
    slug: String,
    lib_dir_rel: String,
    lib_rel_path: String,
    comment_name: String,
    target_ch: u8,
    disk_media: bool,
    attack_s: f32,
    decay_s: f32,
    sustain: f32,
    release_s: f32,
    kept_samples: Vec<ImportedSample>,
    kept_zones: Vec<ImportedZone>,
    kept_release_zones: Vec<ImportedZone>,
    original_zones: usize,
    total_values: usize,
    warnings: Vec<String>,
}

fn prepare_instrument(
    mut inst: ImportedInstrument,
    slug_override: Option<&str>,
    disk_media: bool,
) -> PreparedInstrument {
    let original_zones = inst.zones.len();
    let mut warnings = std::mem::take(&mut inst.warnings);
    let max_zones = if disk_media {
        MAX_DISK_MEDIA_ZONES
    } else {
        MAX_MAAC_ZONES
    };
    let max_samples = if disk_media {
        MAX_DISK_MEDIA_SAMPLES
    } else {
        MAX_MAAC_SAMPLES
    };

    for z in &mut inst.zones {
        z.low_key = z.low_key.min(127);
        z.high_key = z.high_key.min(127).max(z.low_key);
    }

    let (mut attack_zones, mut release_zones): (Vec<_>, Vec<_>) =
        inst.zones.into_iter().partition(|z| !z.trigger_release);
    if attack_zones.is_empty() && !release_zones.is_empty() {
        warnings.push("Instrument had only release-trigger zones; promoted to attack zones".into());
        for z in &mut release_zones {
            z.trigger_release = false;
        }
        attack_zones = release_zones;
        release_zones = Vec::new();
    }

    // 1. Thin zones if exceeding MaaC's mode limit, preserving velocity layers
    //    and complete round-robin sets, then validate RR completeness.
    attack_zones = thin_zones_to_cap(attack_zones, max_zones, &mut warnings);
    release_zones = thin_zones_to_cap(release_zones, max_zones, &mut warnings);
    sanitize_rr_groups(&mut attack_zones, &mut warnings);
    sanitize_rr_groups(&mut release_zones, &mut warnings);

    // 2. Collect referenced samples up to the mode's cap. Release zones MUST
    //    reference unlooped samples (`loop_range == None`).
    let mut used_old_to_new: BTreeMap<(usize, bool), usize> = BTreeMap::new();
    let mut kept_samples: Vec<ImportedSample> = Vec::new();
    let mut remap_zone = |z: &ImportedZone, strip_loop: bool| -> ImportedZone {
        let key = (z.sample_index, strip_loop);
        let new_idx = if let Some(&idx) = used_old_to_new.get(&key) {
            idx
        } else if kept_samples.len() < max_samples {
            let idx = kept_samples.len();
            let mut smp = inst.samples[z.sample_index].clone();
            if strip_loop {
                smp.loop_range = None;
                smp.loop_crossfade_frames = 0;
            }
            kept_samples.push(smp);
            used_old_to_new.insert(key, idx);
            idx
        } else {
            let target_root = inst.samples[z.sample_index].root_midi;
            kept_samples
                .iter()
                .enumerate()
                .filter(|(_, s)| !strip_loop || s.loop_range.is_none())
                .min_by_key(|(_, s)| s.root_midi.abs_diff(target_root))
                .map(|(i, _)| i)
                .unwrap_or(0)
        };
        let mut out = z.clone();
        out.sample_index = new_idx;
        out
    };
    let mut kept_zones: Vec<ImportedZone> =
        attack_zones.iter().map(|z| remap_zone(z, false)).collect();
    let mut kept_release_zones: Vec<ImportedZone> =
        release_zones.iter().map(|z| remap_zone(z, true)).collect();
    // If cap fallback matched a looped sample for a release zone, drop release zones cleanly.
    if kept_release_zones
        .iter()
        .any(|z| kept_samples[z.sample_index].loop_range.is_some())
    {
        kept_release_zones.clear();
        warnings.push(
            "Omitted release-trigger zones after hitting sample cap with looped samples".into(),
        );
    }
    if kept_samples.len() < inst.samples.len() {
        warnings.push(format!(
            "Consolidated {} source samples into {} samples ({max_samples}-sample cap)",
            inst.samples.len(),
            kept_samples.len()
        ));
    }

    // Reserve atlas asset ID prefix so generated sample IDs never collide with
    // private library atlas `asset` declarations.
    let mut used_ids: BTreeSet<String> = BTreeSet::new();
    if disk_media {
        used_ids.insert("atlas_bank".into());
        for s in &kept_samples {
            used_ids.insert(format!("atlas_bank_{}hz", s.rate_hz));
        }
    }
    for (idx, s) in kept_samples.iter_mut().enumerate() {
        if !is_valid_maac_ident(&s.id) || used_ids.contains(&s.id) {
            s.id = format!("s{}_{}", idx + 1, sanitize_maac_ident(&s.id));
        }
        used_ids.insert(s.id.clone());
    }

    let raw_stereo_values: usize = kept_samples.iter().map(|s| s.frames() * 2).sum();
    let target_ch = if inst.channels == 2
        && (disk_media || raw_stereo_values <= EMBEDDED_SAMPLE_VALUE_BUDGET)
    {
        2u8
    } else {
        if inst.channels == 2 {
            warnings.push("Mixed stereo samples to mono to fit inline sample budget".into());
        }
        1u8
    };
    for s in &mut kept_samples {
        normalize_channels(s, target_ch);
    }

    // Inline WAV mode compacts into MaaC's 262,144-value standalone plan budget.
    // Disk-media mode keeps full uncompressed sample resolution (up to 1 GiB).
    let mut total_values: usize = kept_samples.iter().map(|s| s.samples.len()).sum();
    if !disk_media && total_values > EMBEDDED_SAMPLE_VALUE_BUDGET {
        let factor = total_values.div_ceil(EMBEDDED_SAMPLE_VALUE_BUDGET).min(4);
        for s in &mut kept_samples {
            decimate_sample(s, factor);
        }
        total_values = kept_samples.iter().map(|s| s.samples.len()).sum();
        if total_values > EMBEDDED_SAMPLE_VALUE_BUDGET {
            let max_per_sample = (EMBEDDED_SAMPLE_VALUE_BUDGET / kept_samples.len().max(1))
                .max(usize::from(target_ch) * 64);
            let max_frames = max_per_sample / usize::from(target_ch);
            for s in &mut kept_samples {
                if s.frames() > max_frames {
                    s.samples.truncate(max_frames * usize::from(target_ch));
                    if let Some((a, b)) = s.loop_range {
                        let b2 = b.min(max_frames as u32);
                        s.loop_range = (b2 > a + 1).then_some((a2_clamp(a, b2), b2));
                        s.loop_crossfade_frames = match s.loop_range {
                            Some((la, lb)) => s.loop_crossfade_frames.min(la).min((lb - la) / 2),
                            None => 0,
                        };
                    }
                }
            }
            total_values = kept_samples.iter().map(|s| s.samples.len()).sum();
        }
        warnings.push(format!(
            "Compacted samples to {total_values} values to fit MaaC's inline 262,144-value budget"
        ));
    }

    // Ensure continuous 0..=127 key coverage so no score note hits `E_RANGE`.
    ensure_full_keyboard_coverage_by_rr(&mut kept_zones);
    ensure_full_keyboard_coverage_by_rr(&mut kept_release_zones);

    let slug = match slug_override {
        Some(raw) if !raw.trim().is_empty() => sanitize_maac_ident(raw),
        _ => sanitize_maac_ident(&inst.slug),
    };
    let lib_dir_rel = format!("imported/{slug}");
    let lib_rel_path = format!("{lib_dir_rel}/{slug}.maac");

    PreparedInstrument {
        slug,
        lib_dir_rel,
        lib_rel_path,
        comment_name: sanitize_comment_text(&inst.name),
        target_ch,
        disk_media,
        attack_s: inst.attack_s,
        decay_s: inst.decay_s,
        sustain: inst.sustain,
        release_s: inst.release_s,
        kept_samples,
        kept_zones,
        kept_release_zones,
        original_zones,
        total_values,
        warnings,
    }
}

fn format_zone_entries(zones: &[ImportedZone], samples: &[ImportedSample]) -> String {
    let mut entries = Vec::with_capacity(zones.len());
    for z in zones {
        let sid = &samples[z.sample_index].id;
        let vel_clause = format_velocity_clause(z.low_vel, z.high_vel);
        let rr_clause = match (z.rr_index, z.rr_count) {
            (Some(idx), Some(count)) => match &z.rr_group {
                Some(group) => {
                    format!(" rr_group = \"{group}\"; rr_index = {idx}; rr_count = {count};")
                }
                None => format!(" rr_index = {idx}; rr_count = {count};"),
            },
            _ => String::new(),
        };
        entries.push(format!(
            "      {{ sample = &{sid}; low = key({}); high = key({});{vel_clause}{rr_clause} }}",
            z.low_key, z.high_key
        ));
    }
    entries.join(",\n")
}

fn render_library_source(prep: &PreparedInstrument, sample_decls: &str) -> String {
    let attack_zones_src = format_zone_entries(&prep.kept_zones, &prep.kept_samples);

    let ch_clause = if prep.target_ch == 2 {
        " channels = 2;"
    } else {
        ""
    };
    let interp_clause = if prep.disk_media {
        " interpolation = cubic;"
    } else {
        ""
    };
    let release_str = format_frac_seconds(prep.release_s);
    // Always output stereo (`channels = 2`) so imported SF2/SFZ instruments drop
    // cleanly into any stereo MaaC mix bus without doubling mono sample budgets.
    let (pan_control, shared_stage) = if prep.target_ch == 1 {
        (
            "           control pan { target = &stage.stereo.params.pan; default = 0; }\n",
            "           shared stage {\n\
             \x20            channels = 2;\n\
             \x20            output = &stereo:out;\n\
             \x20            node stereo { type = \"synth.pan/1\"; params = { pan = 0; }; }\n\
             \x20            connect input_stereo { from = &input:out; to = &stereo:in; }\n\
             \x20          }\n",
        )
    } else {
        ("", "")
    };
    let slug = &prep.slug;
    if prep.kept_release_zones.is_empty() {
        format!(
            "maac 1;\n\
             // Imported from \"{}\" by MaaC\n\
             library {slug}_lib {{ version = \"1.0.0\"; }}\n\n\
             {sample_decls}\n\
             instrument {slug} {{\n\
               channels = 2;\n\
               control level {{ target = &v.smp.params.level; default = 8/10; }}\n\
               control release {{ target = &v.amp.params.release; default = {release_str}; }}\n\
             {pan_control}\
               voice v {{\n\
                 channels = {};\n\
                 amplitude = &amp;\n\
                 output = &smp:out;\n\
                 node amp {{ type = \"synth.adsr/1\"; params = {{ attack = {}; decay = {}; sustain = {}; release = {release_str}; }}; }}\n\
                 node smp {{ type = \"synth.sample/1\"; config = {{{ch_clause}{interp_clause} zones = [\n\
             {attack_zones_src}\n\
                 ]; }}; params = {{ level = 8/10; }}; }}\n\
               }}\n\
             {shared_stage}\
             }}\n",
            prep.comment_name,
            prep.target_ch,
            format_frac_seconds(prep.attack_s),
            format_frac_seconds(prep.decay_s),
            format_frac_unit(prep.sustain),
        )
    } else {
        let release_zones_src = format_zone_entries(&prep.kept_release_zones, &prep.kept_samples);
        let max_rel_secs = prep
            .kept_release_zones
            .iter()
            .map(|z| {
                let s = &prep.kept_samples[z.sample_index];
                s.frames() as f32 / s.rate_hz.max(1) as f32
            })
            .fold(0.0_f32, f32::max);
        let voice_release_str =
            format_frac_seconds(max_rel_secs.max(prep.release_s).clamp(0.5, 10.0));
        format!(
            "maac 1;\n\
             // Imported from \"{}\" by MaaC\n\
             library {slug}_lib {{ version = \"1.0.0\"; }}\n\n\
             {sample_decls}\n\
             instrument {slug} {{\n\
               channels = 2;\n\
               control level {{ target = &v.smp.params.level; default = 8/10; }}\n\
               control release {{ target = &v.damper.params.release; default = {release_str}; }}\n\
               control release_level {{ target = &v.rel_smp.params.level; default = 6/10; }}\n\
             {pan_control}\
               voice v {{\n\
                 channels = {ch};\n\
                 amplitude = &amp;\n\
                 output = &mix:out;\n\
                 node amp {{ type = \"synth.adsr/1\"; params = {{ attack = 0s; decay = 0s; sustain = 1; release = {voice_release_str}; }}; }}\n\
                 node damper {{ type = \"synth.adsr/1\"; params = {{ attack = {atk}; decay = {dec}; sustain = {sus}; release = {release_str}; }}; }}\n\
                 node smp {{ type = \"synth.sample/1\"; config = {{{ch_clause}{interp_clause} zones = [\n\
             {attack_zones_src}\n\
                 ]; }}; params = {{ level = 8/10; }}; }}\n\
                 node atk_gain {{ type = \"synth.gain/1\"; config = {{ channels = {ch}; }}; params = {{ level = 0; }}; }}\n\
                 connect smp_to_atk {{ from = &smp:out; to = &atk_gain:in; }}\n\
                 modulate damper_env {{ from = &damper:out; to = &atk_gain.params.level; depth = 1; }}\n\
                 node rel_smp {{ type = \"synth.sample/1\"; config = {{{ch_clause}{interp_clause} trigger = release; zones = [\n\
             {release_zones_src}\n\
                 ]; }}; params = {{ level = 6/10; }}; }}\n\
                 node mix {{ type = \"synth.mix/1\"; config = {{ channels = {ch}; }}; }}\n\
                 connect atk_to_mix {{ from = &atk_gain:out; to = &mix:in; }}\n\
                 connect rel_to_mix {{ from = &rel_smp:out; to = &mix:in; }}\n\
               }}\n\
             {shared_stage}\
             }}\n",
            prep.comment_name,
            ch = prep.target_ch,
            atk = format_frac_seconds(prep.attack_s),
            dec = format_frac_seconds(prep.decay_s),
            sus = format_frac_unit(prep.sustain),
        )
    }
}

pub type EmittedLibrary = (ImportSummary, String, BTreeMap<String, Vec<u8>>);

/// Compile an `ImportedInstrument` into a validated in-memory inline `.maac`
/// library + float32 `.wav` asset map without touching the filesystem (works in
/// both native builds and `wasm32-unknown-unknown` browser playgrounds).
pub fn emit_inline_bundle_assets(
    inst: ImportedInstrument,
    slug_override: Option<&str>,
    limits: &PlanLimits,
) -> Result<EmittedLibrary, String> {
    let prep = prepare_instrument(inst, slug_override, false);

    let mut bundle_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut sample_decls = String::new();
    for s in &prep.kept_samples {
        let loop_clause = format_loop_clauses(s);
        let wav = encode_float32_wav(&s.samples, s.rate_hz, s.channels)?;
        let hash = sha256_digest(&wav);
        let rel_from_lib = format!("samples/{}.wav", s.id);
        let rel_from_root = format!("{}/{rel_from_lib}", prep.lib_dir_rel);
        bundle_assets.insert(rel_from_root, wav);
        sample_decls.push_str(&format!(
            "sample {} {{ path = \"{rel_from_lib}\"; hash = \"{hash}\"; root = key({});{loop_clause} }}\n",
            s.id, s.root_midi
        ));
    }

    let lib_source = render_library_source(&prep, &sample_decls);
    let library_hash = sha256_digest(lib_source.as_bytes());
    let test_bundle = SourceBundle {
        entry: prep.lib_rel_path.clone(),
        sources: BTreeMap::from([(prep.lib_rel_path.clone(), lib_source.clone())]),
        assets: bundle_assets.clone(),
    };
    check_bundle_artifact_with_limits(&test_bundle, limits).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;

    Ok((
        ImportSummary {
            library_rel_path: prep.lib_rel_path,
            library_hash,
            alias: prep.slug.clone(),
            instrument_name: prep.slug,
            emitted_samples: prep.kept_samples.len(),
            emitted_zones: prep.kept_zones.len() + prep.kept_release_zones.len(),
            original_zones: prep.original_zones,
            total_values: prep.total_values,
            disk_media: false,
            warnings: prep.warnings,
        },
        lib_source,
        bundle_assets,
    ))
}

#[cfg(feature = "native")]
fn destination_exists_no_follow(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("failed to inspect {}: {err}", path.display())),
    }
}

#[cfg(feature = "native")]
fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "refusing to write through symlink at {}",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("failed to inspect {}: {err}", path.display())),
    }
}

#[cfg(feature = "native")]
fn create_dir_no_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "refusing to write through symlinked directory at {}",
            path.display()
        )),
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(format!(
            "destination directory path is not a directory: {}",
            path.display()
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(path)
            .map_err(|e| format!("failed to create {}: {e}", path.display())),
        Err(err) => Err(format!("failed to inspect {}: {err}", path.display())),
    }
}

#[cfg(feature = "native")]
fn stage_temp_bytes(parent: &Path, bytes: &[u8]) -> Result<NamedTempFile, String> {
    let mut temp = NamedTempFile::new_in(parent)
        .map_err(|err| format!("failed to create temp file in {}: {err}", parent.display()))?;
    temp.as_file_mut()
        .write_all(bytes)
        .map_err(|err| format!("failed to write temp file in {}: {err}", parent.display()))?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|err| format!("failed to sync temp file in {}: {err}", parent.display()))?;
    Ok(temp)
}

#[cfg(feature = "native")]
fn stage_temp_copy(parent: &Path, src: &Path) -> Result<NamedTempFile, String> {
    let mut reader = std::fs::File::open(src)
        .map_err(|err| format!("failed to read staged file {}: {err}", src.display()))?;
    let mut temp = NamedTempFile::new_in(parent)
        .map_err(|err| format!("failed to create temp file in {}: {err}", parent.display()))?;
    std::io::copy(&mut reader, temp.as_file_mut())
        .map_err(|err| format!("failed to stage file in {}: {err}", parent.display()))?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|err| format!("failed to sync temp file in {}: {err}", parent.display()))?;
    Ok(temp)
}

/// Emit `imported/<slug>/<slug>.maac` + pinned inline `.wav` files under
/// `project_root`, validate with `maac::compiler`, and return
/// `(ImportSummary, library_source, assets)`. Overwrites existing target files.
#[cfg(feature = "native")]
pub fn emit_maac_library(
    inst: ImportedInstrument,
    project_root: &Path,
    limits: &PlanLimits,
) -> Result<EmittedLibrary, String> {
    emit_maac_library_with_options(
        inst,
        project_root,
        limits,
        &EmitOptions {
            mode: EmitMode::InlineWav,
            force: true,
            slug_override: None,
        },
    )
}

/// Emit `imported/<slug>/<slug>.maac` + pinned `.wav` (inline) or `.pcm`
/// (`--disk-media`, full studio quality without decimation) files under
/// `project_root`, validate the emitted library, and return its summary and
/// source/asset payload.
#[cfg(feature = "native")]
pub fn emit_maac_library_with_options(
    inst: ImportedInstrument,
    project_root: &Path,
    limits: &PlanLimits,
    options: &EmitOptions,
) -> Result<EmittedLibrary, String> {
    let disk_media = options.mode == EmitMode::DiskMedia;
    let prep = prepare_instrument(inst, options.slug_override.as_deref(), disk_media);

    let imported_dir = project_root.join("imported");
    let full_lib_dir = project_root.join(&prep.lib_dir_rel);
    let full_samples_dir = full_lib_dir.join("samples");
    let full_lib_path = project_root.join(&prep.lib_rel_path);

    // 1. Check destination existence via symlink_metadata (never following
    //    dangling symlinks) and refuse any symlink along target output paths.
    if !options.force && destination_exists_no_follow(&full_lib_path)? {
        return Err(format!(
            "E_OUTPUT_EXISTS: destination already exists at {}",
            full_lib_path.display()
        ));
    }
    ensure_not_symlink(&imported_dir)?;
    ensure_not_symlink(&full_lib_dir)?;
    ensure_not_symlink(&full_samples_dir)?;
    ensure_not_symlink(&full_lib_path)?;

    // Pack DiskMedia samples into one concatenated PCM atlas per distinct
    // sample rate (typically a single `samples/bank.pcm` file and 1 FD).
    let mut disk_rate_groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    if disk_media {
        for (idx, s) in prep.kept_samples.iter().enumerate() {
            disk_rate_groups.entry(s.rate_hz).or_default().push(idx);
        }
    }
    let single_rate_bank = disk_rate_groups.len() <= 1;
    let target_sample_paths: Vec<PathBuf> = if disk_media {
        disk_rate_groups
            .keys()
            .map(|&rate| {
                let filename = if single_rate_bank {
                    "bank.pcm".to_owned()
                } else {
                    format!("bank_{rate}hz.pcm")
                };
                full_samples_dir.join(filename)
            })
            .collect()
    } else {
        prep.kept_samples
            .iter()
            .map(|s| full_samples_dir.join(format!("{}.wav", s.id)))
            .collect()
    };
    for p in &target_sample_paths {
        ensure_not_symlink(p)?;
    }

    // 2. Encode and validate completely BEFORE creating or writing any files in
    //    `project_root` (in-memory for InlineWav, private TempDir for DiskMedia).
    let mut bundle_assets: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut sample_decls = String::new();
    let mut disk_stage_dir: Option<tempfile::TempDir> = None;
    let mut disk_staged_samples: Vec<(PathBuf, PathBuf)> = Vec::new();

    if disk_media {
        let stage = tempfile::tempdir()
            .map_err(|err| format!("failed to create validation staging directory: {err}"))?;
        let stage_samples_dir = stage.path().join(&prep.lib_dir_rel).join("samples");
        std::fs::create_dir_all(&stage_samples_dir).map_err(|err| {
            format!(
                "failed to create staging dir {}: {err}",
                stage_samples_dir.display()
            )
        })?;
        let mut slice_decls: Vec<Option<String>> = vec![None; prep.kept_samples.len()];
        for ((&rate_hz, sample_indices), final_path) in
            disk_rate_groups.iter().zip(&target_sample_paths)
        {
            let asset_id = if single_rate_bank {
                "atlas_bank".to_owned()
            } else {
                format!("atlas_bank_{rate_hz}hz")
            };
            let filename = if single_rate_bank {
                "bank.pcm".to_owned()
            } else {
                format!("bank_{rate_hz}hz.pcm")
            };
            let rel_from_lib = format!("samples/{filename}");
            let total_frames: u64 = sample_indices
                .iter()
                .map(|&idx| prep.kept_samples[idx].frames() as u64)
                .sum();
            let total_bytes = (total_frames as usize)
                .saturating_mul(usize::from(prep.target_ch))
                .saturating_mul(4);
            let mut bank_pcm = Vec::with_capacity(total_bytes);
            let mut cursor_frames = 0u64;
            for &idx in sample_indices {
                let s = &prep.kept_samples[idx];
                let frames = s.frames() as u64;
                let start = cursor_frames;
                let end = cursor_frames + frames;
                bank_pcm.extend_from_slice(&encode_f32le_pcm(&s.samples));
                cursor_frames = end;
                let loop_clause = format_loop_clauses(s);
                slice_decls[idx] = Some(format!(
                    "sample {} {{ asset = &{asset_id}; slice = [{start}frame, {end}frame]; root = key({});{loop_clause} }}\n",
                    s.id, s.root_midi
                ));
            }
            let hash = sha256_digest(&bank_pcm);
            let staged_path = stage_samples_dir.join(&filename);
            std::fs::write(&staged_path, &bank_pcm)
                .map_err(|err| format!("failed to stage {rel_from_lib}: {err}"))?;
            disk_staged_samples.push((staged_path, final_path.clone()));
            sample_decls.push_str(&format!(
                "asset {asset_id} {{ kind = audio; path = \"{rel_from_lib}\"; hash = \"{hash}\"; format = \"pcm_f32le_interleaved/1\"; rate = {rate_hz}Hz; channels = {}; frames = {total_frames}; }}\n",
                prep.target_ch
            ));
        }
        for decl in slice_decls.into_iter().flatten() {
            sample_decls.push_str(&decl);
        }
        disk_stage_dir = Some(stage);
    } else {
        for s in &prep.kept_samples {
            let loop_clause = format_loop_clauses(s);
            let wav = encode_float32_wav(&s.samples, s.rate_hz, s.channels)?;
            let hash = sha256_digest(&wav);
            let rel_from_lib = format!("samples/{}.wav", s.id);
            let rel_from_root = format!("{}/{rel_from_lib}", prep.lib_dir_rel);
            bundle_assets.insert(rel_from_root, wav);
            sample_decls.push_str(&format!(
                "sample {} {{ path = \"{rel_from_lib}\"; hash = \"{hash}\"; root = key({});{loop_clause} }}\n",
                s.id, s.root_midi
            ));
        }
    }

    let lib_source = render_library_source(&prep, &sample_decls);
    let library_hash = sha256_digest(lib_source.as_bytes());

    if let Some(stage) = &disk_stage_dir {
        let stage_lib_path = stage.path().join(&prep.lib_rel_path);
        std::fs::write(&stage_lib_path, &lib_source)
            .map_err(|err| format!("failed to stage {}: {err}", prep.lib_rel_path))?;
        validate_disk_media_library(
            stage.path(),
            &prep.lib_rel_path,
            &library_hash,
            &prep.slug,
            limits,
        )?;
    } else {
        let test_bundle = SourceBundle {
            entry: prep.lib_rel_path.clone(),
            sources: BTreeMap::from([(prep.lib_rel_path.clone(), lib_source.clone())]),
            assets: bundle_assets.clone(),
        };
        check_bundle_artifact_with_limits(&test_bundle, limits).map_err(|diags| {
            diags
                .iter()
                .map(|d| d.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })?;
    }

    // 3. Commit atomically to `project_root` via same-directory temp files +
    //    rename (`persist` / `persist_noclobber`), committing `<slug>.maac` last.
    if !destination_exists_no_follow(project_root)? {
        std::fs::create_dir_all(project_root)
            .map_err(|err| format!("failed to create {}: {err}", project_root.display()))?;
    }
    create_dir_no_symlink(&imported_dir)?;
    create_dir_no_symlink(&full_lib_dir)?;
    create_dir_no_symlink(&full_samples_dir)?;
    ensure_not_symlink(&full_lib_path)?;
    for p in &target_sample_paths {
        ensure_not_symlink(p)?;
    }

    let mut pending_samples: Vec<(NamedTempFile, PathBuf)> =
        Vec::with_capacity(prep.kept_samples.len());
    if disk_media {
        for (staged_src, final_path) in &disk_staged_samples {
            let temp = stage_temp_copy(&full_samples_dir, staged_src)?;
            pending_samples.push((temp, final_path.clone()));
        }
    } else {
        for (s, final_path) in prep.kept_samples.iter().zip(&target_sample_paths) {
            let rel_from_root = format!("{}/samples/{}.wav", prep.lib_dir_rel, s.id);
            let bytes = bundle_assets
                .get(&rel_from_root)
                .ok_or_else(|| format!("missing encoded asset {rel_from_root}"))?;
            let temp = stage_temp_bytes(&full_samples_dir, bytes)?;
            pending_samples.push((temp, final_path.clone()));
        }
    }
    let lib_temp = stage_temp_bytes(&full_lib_dir, lib_source.as_bytes())?;

    for (temp, final_path) in pending_samples {
        temp.persist(&final_path)
            .map_err(|err| format!("failed to commit {}: {}", final_path.display(), err.error))?;
    }
    if options.force {
        lib_temp.persist(&full_lib_path).map_err(|err| {
            format!(
                "failed to commit {}: {}",
                full_lib_path.display(),
                err.error
            )
        })?;
    } else {
        lib_temp.persist_noclobber(&full_lib_path).map_err(|err| {
            if destination_exists_no_follow(&full_lib_path).unwrap_or(false) {
                format!(
                    "E_OUTPUT_EXISTS: destination already exists at {}",
                    full_lib_path.display()
                )
            } else {
                format!(
                    "failed to commit {}: {}",
                    full_lib_path.display(),
                    err.error
                )
            }
        })?;
    }

    drop(disk_stage_dir);

    Ok((
        ImportSummary {
            library_rel_path: prep.lib_rel_path,
            library_hash,
            alias: prep.slug.clone(),
            instrument_name: prep.slug,
            emitted_samples: prep.kept_samples.len(),
            emitted_zones: prep.kept_zones.len() + prep.kept_release_zones.len(),
            original_zones: prep.original_zones,
            total_values: prep.total_values,
            disk_media,
            warnings: prep.warnings,
        },
        lib_source,
        bundle_assets,
    ))
}

fn a2_clamp(a: u32, b2: u32) -> u32 {
    a.min(b2.saturating_sub(1))
}

/// Validate a `--disk-media` emitted library end-to-end through `DiskMediaProject`
/// using an auto-deleted temporary probe score inside `project_root`.
#[cfg(feature = "native")]
fn validate_disk_media_library(
    project_root: &Path,
    lib_rel_path: &str,
    lib_hash: &str,
    slug: &str,
    limits: &PlanLimits,
) -> Result<(), String> {
    let probe_src = format!(
        "maac 1;\n\
         project __probe {{ score = [0q, 1/4q]; rate = 48000Hz; tempo = &__c; meter = &__m; output = &__k:out; }}\n\
         tempo __c {{ points = [(0q, 120bpm, step)]; }}\n\
         meter __m {{ points = [(0q, 4, 4)]; }}\n\
         import __lib {{ path = \"{lib_rel_path}\"; hash = \"{lib_hash}\"; }}\n\
         node __k {{ instrument = &__lib.{slug}; }}\n\
         pattern __p {{ length = 1/4q; note __n {{ at = 0q; dur = 1/4q; pitch = C4; velocity = 8/10; }} }}\n\
         track __t {{ target = &__k:events; }}\n\
         place __pl {{ pattern = &__p; track = &__t; at = 0q; }}\n"
    );
    let mut probe_file = NamedTempFile::new_in(project_root)
        .map_err(|err| format!("failed to create disk-media validation probe: {err}"))?;
    std::io::Write::write_all(&mut probe_file, probe_src.as_bytes())
        .map_err(|err| format!("failed to write disk-media validation probe: {err}"))?;
    let project = DiskMediaProject::load(probe_file.path(), project_root).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    project.build_with_limits(limits).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sampler_import::sf2;
    #[cfg(feature = "native")]
    use crate::sampler_import::sfz;

    fn make_sine_i16(frames: usize, freq: f64, rate: f64) -> Vec<i16> {
        (0..frames)
            .map(|i| ((std::f64::consts::TAU * freq * i as f64 / rate).sin() * 20000.0) as i16)
            .collect()
    }

    fn write_chunk(buf: &mut Vec<u8>, id: &[u8; 4], body: &[u8]) {
        buf.extend_from_slice(id);
        buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
        buf.extend_from_slice(body);
        if body.len() % 2 == 1 {
            buf.push(0);
        }
    }

    fn write_list(buf: &mut Vec<u8>, list_type: &[u8; 4], body: &[u8]) {
        let mut inner = Vec::with_capacity(4 + body.len());
        inner.extend_from_slice(list_type);
        inner.extend_from_slice(body);
        write_chunk(buf, b"LIST", &inner);
    }

    fn build_synthetic_sf2() -> Vec<u8> {
        let pcm = make_sine_i16(2400, 440.0, 24_000.0);
        let mut smpl_bytes = Vec::with_capacity(pcm.len() * 2);
        for s in &pcm {
            smpl_bytes.extend_from_slice(&s.to_le_bytes());
        }

        let mut sdta = Vec::new();
        write_chunk(&mut sdta, b"smpl", &smpl_bytes);

        let mut phdr = Vec::new();
        let mut rec = [0u8; 38];
        rec[..10].copy_from_slice(b"Warm Piano");
        phdr.extend_from_slice(&rec);
        let mut eop = [0u8; 38];
        eop[..3].copy_from_slice(b"EOP");
        eop[24..26].copy_from_slice(&1u16.to_le_bytes());
        phdr.extend_from_slice(&eop);

        let mut pbag = Vec::new();
        pbag.extend_from_slice(&0u16.to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());
        pbag.extend_from_slice(&1u16.to_le_bytes());
        pbag.extend_from_slice(&0u16.to_le_bytes());

        let mut pgen = Vec::new();
        pgen.extend_from_slice(&41u16.to_le_bytes()); // instrument = 0
        pgen.extend_from_slice(&0u16.to_le_bytes());

        let mut inst = Vec::new();
        let mut irec = [0u8; 22];
        irec[..5].copy_from_slice(b"Piano");
        inst.extend_from_slice(&irec);
        let mut eoi = [0u8; 22];
        eoi[..3].copy_from_slice(b"EOI");
        eoi[20..22].copy_from_slice(&1u16.to_le_bytes());
        inst.extend_from_slice(&eoi);

        let mut ibag = Vec::new();
        ibag.extend_from_slice(&0u16.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());
        ibag.extend_from_slice(&3u16.to_le_bytes());
        ibag.extend_from_slice(&0u16.to_le_bytes());

        let mut igen = Vec::new();
        igen.extend_from_slice(&43u16.to_le_bytes()); // keyRange 0..127
        igen.extend_from_slice(&(127u16 << 8).to_le_bytes());
        igen.extend_from_slice(&54u16.to_le_bytes()); // sampleModes = loop
        igen.extend_from_slice(&1u16.to_le_bytes());
        igen.extend_from_slice(&53u16.to_le_bytes()); // sampleID = 0
        igen.extend_from_slice(&0u16.to_le_bytes());

        let mut shdr = Vec::new();
        let mut srec = [0u8; 46];
        srec[..6].copy_from_slice(b"A4Tone");
        srec[20..24].copy_from_slice(&0u32.to_le_bytes());
        srec[24..28].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
        srec[28..32].copy_from_slice(&200u32.to_le_bytes());
        srec[32..36].copy_from_slice(&1800u32.to_le_bytes());
        srec[36..40].copy_from_slice(&24_000u32.to_le_bytes());
        srec[40] = 69; // A4
        srec[44..46].copy_from_slice(&1u16.to_le_bytes()); // mono
        shdr.extend_from_slice(&srec);
        let mut eos = [0u8; 46];
        eos[..3].copy_from_slice(b"EOS");
        shdr.extend_from_slice(&eos);

        let mut pdta = Vec::new();
        write_chunk(&mut pdta, b"phdr", &phdr);
        write_chunk(&mut pdta, b"pbag", &pbag);
        write_chunk(&mut pdta, b"pgen", &pgen);
        write_chunk(&mut pdta, b"inst", &inst);
        write_chunk(&mut pdta, b"ibag", &ibag);
        write_chunk(&mut pdta, b"igen", &igen);
        write_chunk(&mut pdta, b"shdr", &shdr);

        let mut body = Vec::new();
        body.extend_from_slice(b"sfbk");
        write_list(&mut body, b"sdta", &sdta);
        write_list(&mut body, b"pdta", &pdta);

        let mut riff = Vec::new();
        riff.extend_from_slice(b"RIFF");
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    #[test]
    fn imports_synthetic_sf2_in_memory_without_disk_io() {
        let bytes = build_synthetic_sf2();
        let presets = sf2::list_sf2_presets_bytes(&bytes).expect("list bytes presets");
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "Warm Piano");
        let inst = sf2::parse_sf2_preset_bytes(&bytes, 0, 0, "fallback").expect("parse bytes");
        let limits = PlanLimits::song();
        let (summary, lib_src, assets) =
            emit_inline_bundle_assets(inst, Some("ext_sf2"), &limits).expect("emit in memory");
        assert_eq!(summary.instrument_name, "ext_sf2");
        assert_eq!(summary.emitted_samples, 1);
        assert!(!assets.is_empty());
        assert!(lib_src.contains("instrument ext_sf2"));
    }

    #[cfg(feature = "native")]
    #[test]
    fn imports_synthetic_sf2_and_sfz_into_inline_and_disk_media_maac_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path();

        // 1. Inline SF2 roundtrip -> compile & render.
        let sf2_path = tmp.join("warm.sf2");
        std::fs::write(&sf2_path, build_synthetic_sf2()).unwrap();
        let presets = sf2::list_sf2_presets(&sf2_path).expect("list sf2 presets");
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].name, "Warm Piano");

        let parsed_sf2 = sf2::parse_sf2_preset(&sf2_path, 0, 0).expect("parse sf2 preset");
        let limits = PlanLimits::song();
        let (summary, lib_src, lib_assets) =
            emit_maac_library(parsed_sf2.clone(), tmp, &limits).expect("emit SF2 MaaC library");
        assert_eq!(summary.emitted_samples, 1);
        assert_eq!(summary.emitted_zones, 1);
        assert!(!summary.disk_media);

        let song_src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             import wp {{ path = \"{}\"; hash = \"{}\"; }}\n\
             node k {{ instrument = &wp.{}; }}\n\
             pattern pat {{ length = 2q; note n1 {{ at = 0q; dur = 1q; pitch = C4; velocity = 8/10; }} }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n",
            summary.library_rel_path, summary.library_hash, summary.instrument_name
        );
        let mut sources = BTreeMap::new();
        sources.insert("main.maac".into(), song_src);
        sources.insert(summary.library_rel_path.clone(), lib_src);
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources,
            assets: lib_assets,
        };
        let plan = crate::compiler::compile_bundle_artifact_with_limits(&bundle, &limits)
            .expect("compile");
        let mut engine = crate::dsp::DspEngine::new_artifact_with_limits(&plan, &limits).unwrap();
        let mut peak = 0.0_f64;
        engine
            .render_span(
                crate::dsp::RenderSpan {
                    start: 0,
                    end: 4_096,
                },
                |frame| {
                    for &s in frame {
                        peak = peak.max(s.abs());
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert!(peak > 1e-3, "expected audible SF2 render, got peak={peak}");

        // 2. Disk-media SF2 roundtrip (full PCM without decimation).
        let (dm_summary, _, _) = emit_maac_library_with_options(
            parsed_sf2,
            tmp,
            &limits,
            &EmitOptions {
                mode: EmitMode::DiskMedia,
                force: false,
                slug_override: Some("warm_hq".into()),
            },
        )
        .expect("emit disk-media SF2 library");
        assert!(dm_summary.disk_media);
        assert_eq!(dm_summary.instrument_name, "warm_hq");
        assert!(tmp.join(&dm_summary.library_rel_path).exists());

        // 3. SFZ roundtrip.
        let wav_bytes = encode_float32_wav(
            &make_sine_i16(2400, 440.0, 24_000.0)
                .iter()
                .map(|&v| f32::from(v) / 32768.0)
                .collect::<Vec<_>>(),
            24_000,
            1,
        )
        .unwrap();
        std::fs::write(tmp.join("bell.wav"), wav_bytes).unwrap();
        let sfz_path = tmp.join("bell.sfz");
        std::fs::write(
            &sfz_path,
            "<global>\nampeg_attack=0.01\nampeg_release=0.3\n<region>\nsample=bell.wav\nlokey=48 hikey=84 pitch_keycenter=69\n",
        )
        .unwrap();
        let parsed_sfz = sfz::parse_sfz(&sfz_path).expect("parse sfz");
        let (sfz_sum, _, _) =
            emit_maac_library(parsed_sfz, tmp, &limits).expect("emit SFZ MaaC library");
        assert_eq!(sfz_sum.emitted_samples, 1);
        assert_eq!(sfz_sum.emitted_zones, 1);
    }

    fn estimate_sine_freq_hz(samples: &[f32], rate_hz: u32) -> f64 {
        let mut crossings = Vec::new();
        for i in 1..samples.len() {
            let a = samples[i - 1];
            let b = samples[i];
            if a <= 0.0 && b > 0.0 {
                let frac = f64::from(-a) / f64::from(b - a);
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(crossings.len() >= 4, "not enough zero crossings");
        let avg_period =
            (crossings.last().unwrap() - crossings.first().unwrap()) / (crossings.len() - 1) as f64;
        f64::from(rate_hz) / avg_period
    }

    fn make_basic_instrument(
        name: &str,
        samples: Vec<ImportedSample>,
        zones: Vec<ImportedZone>,
    ) -> ImportedInstrument {
        ImportedInstrument {
            slug: sanitize_maac_ident(name),
            name: name.to_owned(),
            channels: 1,
            attack_s: 0.005,
            decay_s: 0.25,
            sustain: 0.85,
            release_s: 0.25,
            samples,
            zones,
            warnings: Vec::new(),
        }
    }

    #[test]
    fn decimate_sample_preserves_exact_pitch_and_boxcar_filters_aliasing() {
        // 1. 22,050 Hz sine at 440 Hz with requested factor=4 must cap to factor=2
        //    (11,025 Hz), NOT clamp 5,512 Hz up to 8,000 Hz (+6.45 semitones sharp).
        let rate_in = 22_050u32;
        let sine: Vec<f32> = (0..4_410)
            .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / f64::from(rate_in)).sin() as f32)
            .collect();
        let mut smp = ImportedSample {
            id: "s1_sine".into(),
            rate_hz: rate_in,
            channels: 1,
            root_midi: 69,
            loop_range: Some((200, 3_600)),
            loop_crossfade_frames: 40,
            samples: sine,
        };
        decimate_sample(&mut smp, 4);
        assert_eq!(smp.rate_hz, 11_025);
        assert_eq!(smp.frames(), 2_205);
        assert_eq!(smp.loop_range, Some((100, 1_800)));
        assert_eq!(smp.loop_crossfade_frames, 20);
        let freq = estimate_sine_freq_hz(&smp.samples, smp.rate_hz);
        assert!(
            (freq - 440.0).abs() < 0.5,
            "expected ~440 Hz after decimation, got {freq} Hz"
        );

        // 2. Boxcar averaging attenuates Nyquist alternating (+1, -1) energy instead of aliasing to DC.
        let mut nyq = ImportedSample {
            id: "s2_nyq".into(),
            rate_hz: 22_050,
            channels: 1,
            root_midi: 69,
            loop_range: None,
            loop_crossfade_frames: 0,
            samples: (0..200)
                .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
                .collect(),
        };
        decimate_sample(&mut nyq, 2);
        assert_eq!(nyq.rate_hz, 11_025);
        let peak = nyq
            .samples
            .iter()
            .copied()
            .map(f32::abs)
            .fold(0.0_f32, f32::max);
        assert!(
            peak < 1e-6,
            "expected boxcar to cancel Nyquist, got peak={peak}"
        );

        // 3. 11,025 Hz sample with factor=4 cannot stay >= 8 kHz if decimated -> stays 11,025 Hz.
        let mut low_rate = ImportedSample {
            id: "s3_low".into(),
            rate_hz: 11_025,
            channels: 1,
            root_midi: 69,
            loop_range: None,
            loop_crossfade_frames: 0,
            samples: vec![0.5; 512],
        };
        decimate_sample(&mut low_rate, 4);
        assert_eq!(low_rate.rate_hz, 11_025);
        assert_eq!(low_rate.frames(), 512);

        // 4. Non-divisible rate (32,000 Hz, factor=3 -> 10,667 Hz) preserves exact pitch.
        let sine32: Vec<f32> = (0..6_400)
            .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / 32_000.0).sin() as f32)
            .collect();
        let mut smp32 = ImportedSample {
            id: "s4_32k".into(),
            rate_hz: 32_000,
            channels: 1,
            root_midi: 69,
            loop_range: None,
            loop_crossfade_frames: 0,
            samples: sine32,
        };
        decimate_sample(&mut smp32, 3);
        assert_eq!(smp32.rate_hz, 10_667);
        let freq32 = estimate_sine_freq_hz(&smp32.samples, smp32.rate_hz);
        assert!(
            (freq32 - 440.0).abs() < 0.5,
            "expected ~440 Hz after non-integer boxcar decimation, got {freq32} Hz"
        );
    }

    #[test]
    fn thinned_zones_cover_entire_0_to_127_keyboard_continuously() {
        let base_pcm: Vec<f32> = make_sine_i16(256, 440.0, 24_000.0)
            .iter()
            .map(|&v| f32::from(v) / 32768.0)
            .collect();
        let samples = vec![ImportedSample {
            id: "s1_tone".into(),
            rate_hz: 24_000,
            channels: 1,
            root_midi: 69,
            loop_range: Some((16, 200)),
            loop_crossfade_frames: 0,
            samples: base_pcm,
        }];

        // 88 keys (21..=108) x 2 velocity layers = 176 zones > 128.
        let mut zones = Vec::new();
        for key in 21u8..=108 {
            zones.push(ImportedZone {
                sample_index: 0,
                low_key: key,
                high_key: key,
                low_vel: 0,
                high_vel: 63,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            });
            zones.push(ImportedZone {
                sample_index: 0,
                low_key: key,
                high_key: key,
                low_vel: 64,
                high_vel: 127,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            });
        }
        let inst = make_basic_instrument("Piano176", samples, zones);
        let prep = prepare_instrument(inst.clone(), None, false);
        assert!(prep.kept_zones.len() <= MAX_MAAC_ZONES);
        for key in 0u8..=127 {
            let soft_hit = prep.kept_zones.iter().any(|z| {
                z.low_key <= key && key <= z.high_key && z.low_vel <= 32 && 32 <= z.high_vel
            });
            let loud_hit = prep.kept_zones.iter().any(|z| {
                z.low_key <= key && key <= z.high_key && z.low_vel <= 100 && 100 <= z.high_vel
            });
            assert!(soft_hit, "soft velocity layer missing key {key}");
            assert!(loud_hit, "loud velocity layer missing key {key}");
        }

        // Also validate full inline emission, compilation, and rendering across
        // interior keys (including odd/even keys that naive stride thinning drops).
        let limits = PlanLimits::song();
        let (summary, lib_src, lib_assets) =
            emit_inline_bundle_assets(inst, None, &limits).expect("emit thinned 176-zone piano");
        assert!(summary.emitted_zones <= MAX_MAAC_ZONES);

        let song_src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             import p176 {{ path = \"{}\"; hash = \"{}\"; }}\n\
             node k {{ instrument = &p176.{}; }}\n\
             pattern pat {{ length = 2q;\n\
               note n1 {{ at = 0q; dur = 1/2q; pitch = C#4; velocity = 3/10; }}\n\
               note n2 {{ at = 1/2q; dur = 1/2q; pitch = D4; velocity = 8/10; }}\n\
               note n3 {{ at = 1q; dur = 1/2q; pitch = D#4; velocity = 3/10; }}\n\
               note n4 {{ at = 3/2q; dur = 1/2q; pitch = E4; velocity = 8/10; }}\n\
             }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n",
            summary.library_rel_path, summary.library_hash, summary.instrument_name
        );
        let mut sources = BTreeMap::new();
        sources.insert("main.maac".into(), song_src);
        sources.insert(summary.library_rel_path, lib_src);
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources,
            assets: lib_assets,
        };
        let plan = crate::compiler::compile_bundle_artifact_with_limits(&bundle, &limits)
            .expect("compile");
        let mut engine =
            crate::dsp::DspEngine::new_artifact_with_limits(&plan, &limits).expect("engine");
        let mut peak = 0.0_f64;
        engine
            .render_span(
                crate::dsp::RenderSpan {
                    start: 0,
                    end: 48_000,
                },
                |frame| {
                    for &s in frame {
                        peak = peak.max(s.abs());
                    }
                    Ok(())
                },
            )
            .expect("render interior thinned keys without E_RANGE");
        assert!(
            peak > 1e-3,
            "expected audible thinned render, got peak={peak}"
        );
    }

    #[test]
    fn narrow_velocity_layers_satisfy_strict_low_lt_high() {
        let base_pcm = vec![0.25_f32; 128];
        let samples = vec![ImportedSample {
            id: "s1_vel".into(),
            rate_hz: 24_000,
            channels: 1,
            root_midi: 60,
            loop_range: None,
            loop_crossfade_frames: 0,
            samples: base_pcm,
        }];
        // Include single-value layers 0..=0, 63..=63 (previously collapsed to [50/100, 50/100]),
        // and 127..=127 (previously collapsed to [100/100, 1]).
        let zones = vec![
            ImportedZone {
                sample_index: 0,
                low_key: 0,
                high_key: 127,
                low_vel: 0,
                high_vel: 0,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            },
            ImportedZone {
                sample_index: 0,
                low_key: 0,
                high_key: 127,
                low_vel: 1,
                high_vel: 62,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            },
            ImportedZone {
                sample_index: 0,
                low_key: 0,
                high_key: 127,
                low_vel: 63,
                high_vel: 63,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            },
            ImportedZone {
                sample_index: 0,
                low_key: 0,
                high_key: 127,
                low_vel: 64,
                high_vel: 126,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            },
            ImportedZone {
                sample_index: 0,
                low_key: 0,
                high_key: 127,
                low_vel: 127,
                high_vel: 127,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            },
        ];
        let inst = make_basic_instrument("NarrowVel", samples, zones);
        let limits = PlanLimits::song();
        let (_, lib_src, _) =
            emit_inline_bundle_assets(inst, None, &limits).expect("emit narrow velocity layers");
        assert!(lib_src.contains("velocity = [0, 1/128];"), "{lib_src}");
        assert!(
            lib_src.contains("velocity = [63/128, 64/128];"),
            "{lib_src}"
        );
        assert!(lib_src.contains("velocity = [127/128, 1];"), "{lib_src}");
    }

    #[test]
    fn comment_newlines_and_overlong_identifiers_compile_cleanly() {
        let long_slug = format!("{}suffix_a", "extremely_long_instrument_name_".repeat(8));
        let long_smp_id = format!("{}sample_a", "extremely_long_sample_name_".repeat(8));
        assert!(long_slug.len() > MAX_IDENTIFIER_BYTES);
        assert!(long_smp_id.len() > MAX_IDENTIFIER_BYTES);

        let samples = vec![ImportedSample {
            id: long_smp_id,
            rate_hz: 24_000,
            channels: 1,
            root_midi: 60,
            loop_range: None,
            loop_crossfade_frames: 0,
            samples: vec![0.25_f32; 128],
        }];
        let zones = vec![ImportedZone {
            sample_index: 0,
            low_key: 0,
            high_key: 127,
            low_vel: 0,
            high_vel: 127,
            rr_group: None,
            rr_index: None,
            rr_count: None,
            trigger_release: false,
        }];
        let evil_name = "Warm Pad\"\r\nproject hacked { score = [0q, 1q]; }\x07\n// tail";
        let inst = make_basic_instrument(evil_name, samples, zones);
        let limits = PlanLimits::song();
        let (summary, lib_src, _) = emit_inline_bundle_assets(inst, Some(&long_slug), &limits)
            .expect("emit sanitized comment and capped identifiers");

        assert!(summary.instrument_name.len() <= crate::sampler_import::MAX_SANITIZED_IDENT_BYTES);
        let comment_line = lib_src.lines().nth(1).expect("comment line");
        assert!(comment_line.starts_with("// Imported from \""));
        assert!(!comment_line.chars().any(|c| c.is_control()));
        assert!(
            !lib_src
                .lines()
                .any(|l| l.trim_start().starts_with("project hacked")),
            "newline broke out of comment:\n{lib_src}"
        );
    }

    #[cfg(feature = "native")]
    #[test]
    fn validate_before_write_leaves_no_partial_files_on_failure() {
        // Invalid root_midi (200 > 127) fails MaaC compiler validation in both
        // InlineWav and DiskMedia modes.
        let samples = vec![ImportedSample {
            id: "s1_tone".into(),
            rate_hz: 24_000,
            channels: 1,
            root_midi: 200,
            loop_range: None,
            loop_crossfade_frames: 0,
            samples: vec![0.25_f32; 256],
        }];
        let zones = vec![ImportedZone {
            sample_index: 0,
            low_key: 0,
            high_key: 127,
            low_vel: 0,
            high_vel: 127,
            rr_group: None,
            rr_index: None,
            rr_count: None,
            trigger_release: false,
        }];
        let inst = make_basic_instrument("AtomicFail", samples, zones);
        let limits = PlanLimits::song();

        // InlineWav mode: validation fails before any file/dir is created.
        let inline_dir = tempfile::tempdir().unwrap();
        let err_inline = emit_maac_library_with_options(
            inst.clone(),
            inline_dir.path(),
            &limits,
            &EmitOptions {
                mode: EmitMode::InlineWav,
                force: false,
                slug_override: None,
            },
        )
        .expect_err("expected inline validation failure");
        assert!(!err_inline.is_empty());
        assert_eq!(
            std::fs::read_dir(inline_dir.path()).unwrap().count(),
            0,
            "inline validation failure must leave project_root completely clean"
        );

        // DiskMedia mode: validation fails in staging dir before touching project_root.
        let dm_dir = tempfile::tempdir().unwrap();
        let err_dm = emit_maac_library_with_options(
            inst,
            dm_dir.path(),
            &limits,
            &EmitOptions {
                mode: EmitMode::DiskMedia,
                force: false,
                slug_override: None,
            },
        )
        .expect_err("expected disk-media validation failure");
        assert!(!err_dm.is_empty());
        assert_eq!(
            std::fs::read_dir(dm_dir.path()).unwrap().count(),
            0,
            "disk-media validation failure must leave project_root completely clean"
        );
    }

    #[cfg(all(feature = "native", unix))]
    #[test]
    fn dangling_symlink_destination_is_never_followed_or_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_target = outside_dir.path().join("do_not_create.maac");

        let lib_dir = dir.path().join("imported").join("sym_test");
        std::fs::create_dir_all(&lib_dir).unwrap();
        let dangling_link = lib_dir.join("sym_test.maac");
        std::os::unix::fs::symlink(&outside_target, &dangling_link).unwrap();
        assert!(!dangling_link.exists(), "link should be dangling");
        assert!(std::fs::symlink_metadata(&dangling_link).is_ok());

        let inst = make_basic_instrument(
            "sym_test",
            vec![ImportedSample {
                id: "s1_tone".into(),
                rate_hz: 24_000,
                channels: 1,
                root_midi: 60,
                loop_range: None,
                loop_crossfade_frames: 0,
                samples: vec![0.25_f32; 128],
            }],
            vec![ImportedZone {
                sample_index: 0,
                low_key: 0,
                high_key: 127,
                low_vel: 0,
                high_vel: 127,
                rr_group: None,
                rr_index: None,
                rr_count: None,
                trigger_release: false,
            }],
        );
        let limits = PlanLimits::song();

        // force: false must detect dangling symlink via symlink_metadata and report E_OUTPUT_EXISTS.
        let err_no_force = emit_maac_library_with_options(
            inst.clone(),
            dir.path(),
            &limits,
            &EmitOptions {
                mode: EmitMode::InlineWav,
                force: false,
                slug_override: None,
            },
        )
        .expect_err("dangling symlink must be rejected when force=false");
        assert!(
            err_no_force.starts_with("E_OUTPUT_EXISTS:"),
            "unexpected error: {err_no_force}"
        );
        assert!(
            !outside_target.exists(),
            "dangling symlink target was created!"
        );

        // force: true must still refuse to follow/overwrite a symlink.
        let err_force = emit_maac_library_with_options(
            inst,
            dir.path(),
            &limits,
            &EmitOptions {
                mode: EmitMode::InlineWav,
                force: true,
                slug_override: None,
            },
        )
        .expect_err("dangling symlink must be refused even when force=true");
        assert!(
            err_force.contains("symlink"),
            "unexpected error: {err_force}"
        );
        assert!(
            !outside_target.exists(),
            "dangling symlink target was created!"
        );
    }

    #[cfg(feature = "native")]
    #[test]
    fn disk_media_emits_256_stereo_samples_into_one_atlas_bank_with_cubic_interp() {
        let dir = tempfile::tempdir().unwrap();
        let mut samples = Vec::with_capacity(256);
        let mut zones = Vec::with_capacity(256);
        for key in 0u8..128 {
            for layer in 0u8..2 {
                let idx = usize::from(key) * 2 + usize::from(layer);
                let amp = (idx as f32 + 1.0) / 512.0;
                let pcm: Vec<f32> = (0..128).flat_map(|_| [amp, -amp * 0.5]).collect();
                samples.push(ImportedSample {
                    id: format!("k{key}_v{layer}"),
                    rate_hz: 48_000,
                    channels: 2,
                    root_midi: key,
                    loop_range: Some((16, 112)),
                    loop_crossfade_frames: 0,
                    samples: pcm,
                });
                zones.push(ImportedZone {
                    sample_index: idx,
                    low_key: key,
                    high_key: key,
                    low_vel: if layer == 0 { 0 } else { 64 },
                    high_vel: if layer == 0 { 63 } else { 127 },
                    rr_group: None,
                    rr_index: None,
                    rr_count: None,
                    trigger_release: false,
                });
            }
        }
        let mut inst = make_basic_instrument("Grand256", samples, zones);
        inst.channels = 2;
        let limits = PlanLimits::song();
        let (summary, lib_src, _) = emit_maac_library_with_options(
            inst,
            dir.path(),
            &limits,
            &EmitOptions {
                mode: EmitMode::DiskMedia,
                force: false,
                slug_override: Some("grand256".into()),
            },
        )
        .expect("emit 256-sample stereo disk-media atlas");

        assert!(summary.disk_media);
        assert_eq!(summary.emitted_samples, 256);
        assert_eq!(summary.emitted_zones, 256);
        assert!(lib_src.contains("asset atlas_bank {"), "{lib_src}");
        assert!(lib_src.contains("interpolation = cubic;"), "{lib_src}");
        assert!(lib_src.contains("slice = [0frame, 128frame];"), "{lib_src}");

        // Exactly ONE .pcm bank file exists on disk (1 FD, not 256).
        let samples_dir = dir.path().join("imported/grand256/samples");
        let files: Vec<_> = std::fs::read_dir(&samples_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, vec![std::ffi::OsString::from("bank.pcm")]);
    }

    #[cfg(feature = "native")]
    #[test]
    fn sfz_with_round_robin_and_release_trigger_emits_and_renders_distinct_takes() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path();

        let write_dc_wav = |name: &str, value: f32, frames: usize| {
            let wav = encode_float32_wav(&vec![value; frames], 48_000, 1).unwrap();
            std::fs::write(tmp.join(name), wav).unwrap();
        };
        write_dc_wav("atk0.wav", 0.25, 16_000);
        write_dc_wav("atk1.wav", 0.75, 16_000);
        write_dc_wav("rel0.wav", -0.5, 4_800);

        let sfz_path = tmp.join("rr_rel.sfz");
        std::fs::write(
            &sfz_path,
            "<global> ampeg_attack=0.001 ampeg_decay=0.001 ampeg_sustain=100 ampeg_release=0.005\n\
             <group> seq_length=2\n\
             <region> sample=atk0.wav seq_position=1 lokey=48 hikey=72 pitch_keycenter=60\n\
             <region> sample=atk1.wav seq_position=2 lokey=48 hikey=72 pitch_keycenter=60\n\
             <group> trigger=release\n\
             <region> sample=rel0.wav lokey=48 hikey=72 pitch_keycenter=60\n",
        )
        .unwrap();

        let parsed = sfz::parse_sfz(&sfz_path).expect("parse rr+release sfz");
        let limits = PlanLimits::song();
        let (summary, lib_src, lib_assets) =
            emit_maac_library(parsed, tmp, &limits).expect("emit rr+release library");
        assert_eq!(summary.emitted_samples, 3);
        assert_eq!(summary.emitted_zones, 3);
        assert!(lib_src.contains("rr_group = \"rr2\";"), "{lib_src}");
        assert!(lib_src.contains("trigger = release;"), "{lib_src}");

        let song_src = format!(
            "maac 1;\n\
             project p {{ score = [0q, 2q]; rate = 48000Hz; tempo = &c; meter = &m; output = &k:out; }}\n\
             tempo c {{ points = [(0q, 120bpm, step)]; }}\n\
             meter m {{ points = [(0q, 4, 4)]; }}\n\
             import rr {{ path = \"{}\"; hash = \"{}\"; }}\n\
             node k {{ instrument = &rr.{}; }}\n\
             pattern pat {{ length = 2q;\n\
               note n1 {{ at = 0q; dur = 1/4q; pitch = C4; velocity = 1; }}\n\
               note n2 {{ at = 1q; dur = 1/4q; pitch = C4; velocity = 1; }}\n\
             }}\n\
             track t {{ target = &k:events; }}\n\
             place pl {{ pattern = &pat; track = &t; at = 0q; }}\n",
            summary.library_rel_path, summary.library_hash, summary.instrument_name
        );
        let mut sources = BTreeMap::new();
        sources.insert("main.maac".into(), song_src);
        sources.insert(summary.library_rel_path, lib_src);
        let bundle = SourceBundle {
            entry: "main.maac".into(),
            sources,
            assets: lib_assets,
        };
        let plan = crate::compiler::compile_bundle_artifact_with_limits(&bundle, &limits)
            .expect("compile");
        let mut engine =
            crate::dsp::DspEngine::new_artifact_with_limits(&plan, &limits).expect("engine");
        let mut left = Vec::new();
        engine
            .render_span(
                crate::dsp::RenderSpan {
                    start: 0,
                    end: 40_000,
                },
                |frame| {
                    left.push(frame[0]);
                    Ok(())
                },
            )
            .expect("render rr+release");

        // At 120 bpm: 1q = 24_000 frames, 1/4q = 6_000 frames.
        // Note 1 attack (slot 0 = +0.25) at frame 1_000; Note 2 attack (slot 1 = +0.75) at frame 25_000.
        let n1_atk = left[1_000];
        let n2_atk = left[25_000];
        assert!(
            n1_atk > 0.05 && n2_atk > 2.5 * n1_atk,
            "RR failed: n1={n1_atk}, n2={n2_atk}"
        );
        // After note 1 key-off (frame 6_000) + damper release (5ms = 240 frames), release sample (-0.5) dominates.
        let n1_rel = left[6_500];
        assert!(
            n1_rel < -0.05,
            "expected negative release sample at frame 6500, got {n1_rel}"
        );
    }
}
