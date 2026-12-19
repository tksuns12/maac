//! Native MaaC `audio` clip extraction (with PCM waveform envelopes), WAV
//! import, microphone recording import, and atomic Protocol-2 clip editing.
//!
//! Every imported or recorded clip writes a pinned `pcm_f32le_interleaved/1`
//! asset under `audio/` and wires `asset`, `audio`, and `connect` into the
//! entry `.maac` document via `maac::editing` so pure MaaC CLI/CI renders
//! bit-identically.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use maac::analyze::meter_of;
use maac::bundle::{sha256_digest, SourceBundle};
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::music::{MeterMap, TempoPoint as ExactTempoPoint, TempoShape};
use maac::plan::{Interpolation, PlanLimits};
use maac::tempo::RampTempoMap;
use maac::{parse_rational, PlanArtifact, Rational};
use num_traits::ToPrimitive;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

/// Safe raw-PCM ceiling so JSON-serialized `audio_assets[].bytes` stays well
/// within MaaC's 4 MiB `PlanLimits::MAX_JSON_BYTES` inline budget.
const MAX_INLINE_PCM_BYTES: usize = 900_000;
const WAVEFORM_BINS: usize = 96;
const WAVEFORM_PEAK_CACHE_CAPACITY: usize = 256;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct WaveformCacheKey {
    asset_len: usize,
    asset_digest: String,
    channels: usize,
    start_frame: usize,
    end_frame: usize,
    reverse: bool,
    bins: usize,
}

struct WaveformPeakCache {
    entries: HashMap<WaveformCacheKey, Vec<f32>>,
    order: VecDeque<WaveformCacheKey>,
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    misses: usize,
}

impl WaveformPeakCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
        }
    }

    fn get_or_compute(&mut self, key: WaveformCacheKey, bytes: &[u8]) -> Vec<f32> {
        if let Some(cached) = self.entries.get(&key) {
            #[cfg(test)]
            {
                self.hits += 1;
            }
            return cached.clone();
        }
        #[cfg(test)]
        {
            self.misses += 1;
        }
        let peaks = compute_pcm_f32le_peaks(
            bytes,
            key.channels,
            key.start_frame,
            key.end_frame,
            key.reverse,
            key.bins,
        );
        if self.entries.len() >= WAVEFORM_PEAK_CACHE_CAPACITY {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, peaks.clone());
        peaks
    }
}

fn waveform_peak_cache() -> &'static Mutex<WaveformPeakCache> {
    static CACHE: OnceLock<Mutex<WaveformPeakCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(WaveformPeakCache::new()))
}

fn cached_pcm_f32le_peaks(
    bytes: &[u8],
    authored_digest: Option<&str>,
    channels: usize,
    start_frame: usize,
    end_frame: usize,
    reverse: bool,
    bins: usize,
) -> Vec<f32> {
    let asset_digest = match authored_digest.filter(|s| !s.is_empty()) {
        Some(d) => d.to_owned(),
        None => sha256_digest(bytes),
    };
    let key = WaveformCacheKey {
        asset_len: bytes.len(),
        asset_digest,
        channels,
        start_frame,
        end_frame,
        reverse,
        bins,
    };
    let mut cache = waveform_peak_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.get_or_compute(key, bytes)
}

/// Visual + authored summary of one `audio` clip for the Studio timeline lane
/// and sidebar inspector.
#[derive(Clone, Debug)]
pub struct AudioClipVisual {
    pub id: String,
    pub asset_id: String,
    pub start_frame: u64,
    pub end_frame: u64,
    pub source_start_frame: u64,
    pub source_end_frame: u64,
    pub asset_frames: u64,
    pub asset_rate: u32,
    pub gain: f32,
    pub reverse: bool,
    pub speed: f32,
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
    /// Normalized peak envelope (`0.0..=1.0`) across the active clip interval.
    pub peaks: Vec<f32>,
}

/// Atomic edits supported on a top-level `audio` clip in the entry `.maac` document.
#[derive(Clone, Debug)]
pub enum AudioClipEdit {
    ShiftAtSeconds(f64),
    SetAtSeconds(f64),
    SetGain(f32),
    ToggleReverse,
    SetSpeed(i64, i64),
    TrimStartByFrames(i64),
    TrimEndByFrames(i64),
    TrimLeftTo {
        new_at_seconds: f64,
        new_source_start: u64,
    },
    TrimRightTo {
        new_source_end: u64,
    },
    SetFadeInMs(u32),
    SetFadeOutMs(u32),
    ResetTrim,
    Delete,
}

/// Decode any PCM/IEEE-float `.wav` file into `(sample_rate_hz, channels, interleaved_f32)`.
pub fn read_wav_to_pcm_f32(path: &Path) -> Result<(u32, u16, Vec<f32>), String> {
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("failed to open WAV {}: {e}", path.display()))?;
    let spec = reader.spec();
    let channels = spec.channels.max(1);
    let rate = spec.sample_rate.max(1);

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|r| {
                r.map(|v| if v.is_finite() { v } else { 0.0 })
                    .map_err(|e| format!("WAV float decode error: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.clamp(1, 32);
            let denom = ((1_i64 << (bits - 1)) - 1).max(1) as f32;
            reader
                .samples::<i32>()
                .map(|r| {
                    r.map(|v| (v as f32 / denom).clamp(-1.0, 1.0))
                        .map_err(|e| format!("WAV int decode error: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    if samples.len() < usize::from(channels) {
        return Err("WAV file contains no audio frames".into());
    }
    Ok((rate, channels, samples))
}

/// Extract all top-level `audio` clips from `bundle` + compiled `plan_json`,
/// computing normalized waveform peak envelopes directly from the PCM assets.
#[cfg_attr(not(test), allow(dead_code))]
pub fn extract_audio_clips(
    bundle: &SourceBundle,
    plan_json: Option<&Value>,
    sample_rate_hz: u32,
    total_frames: u64,
) -> Vec<AudioClipVisual> {
    let Some(entry_src) = bundle.sources.get(&bundle.entry) else {
        return Vec::new();
    };
    let Ok(doc) = SourceDocument::parse(entry_src) else {
        return Vec::new();
    };
    extract_audio_clips_with_tree(
        bundle,
        doc.authored().tree(),
        plan_json,
        sample_rate_hz,
        total_frames,
    )
}

/// Extract all top-level `audio` clips using an already-parsed authored entry
/// tree and cached PCM waveform peaks.
pub fn extract_audio_clips_with_tree(
    bundle: &SourceBundle,
    authored_tree: &Value,
    plan_json: Option<&Value>,
    sample_rate_hz: u32,
    total_frames: u64,
) -> Vec<AudioClipVisual> {
    let mut out = Vec::new();
    let Some(objects) = authored_tree.get("objects").and_then(|v| v.as_object()) else {
        return out;
    };

    // Index certified `(start_frame, end_frame)` by clip object ID from compiled plan JSON.
    let mut plan_bounds: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    if let Some(nodes) = plan_json
        .and_then(|j| j.get("nodes"))
        .and_then(|v| v.as_array())
    {
        for node in nodes {
            let Some(clip) = node.pointer("/processor/clip") else {
                continue;
            };
            let id = clip
                .pointer("/source/object")
                .and_then(|v| v.as_str())
                .or_else(|| node.get("id").and_then(|v| v.as_str()));
            if let (Some(id), Some(sf), Some(ef)) = (
                id,
                clip.get("start_frame").and_then(|v| v.as_u64()),
                clip.get("end_frame").and_then(|v| v.as_u64()),
            ) {
                plan_bounds.insert(id.to_owned(), (sf, ef));
            }
        }
    }

    for (obj_id, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("audio") {
            continue;
        }
        let Some(asset_id) = obj.pointer("/fields/asset/path/0").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(asset_obj) = objects.get(asset_id) else {
            continue;
        };
        let asset_path = asset_obj
            .pointer("/fields/path/v")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let asset_rate = asset_obj
            .pointer("/fields/rate")
            .and_then(read_rat_f64)
            .map(|r| r.round().max(1.0) as u32)
            .unwrap_or(sample_rate_hz);
        let asset_channels = asset_obj
            .pointer("/fields/channels")
            .and_then(read_rat_f64)
            .map(|c| c.round().clamp(1.0, 8.0) as usize)
            .unwrap_or(2);
        let asset_frames = asset_obj
            .pointer("/fields/frames")
            .and_then(read_rat_f64)
            .map(|f| f.round().max(1.0) as u64)
            .unwrap_or(1);

        let src_items = obj
            .pointer("/fields/source/items")
            .and_then(|v| v.as_array());
        let source_start_frame = src_items
            .and_then(|arr| arr.first())
            .and_then(read_rat_f64)
            .map(|v| v.round().max(0.0) as u64)
            .unwrap_or(0)
            .min(asset_frames.saturating_sub(1));
        let source_end_frame = src_items
            .and_then(|arr| arr.get(1))
            .and_then(read_rat_f64)
            .map(|v| v.round().max(1.0) as u64)
            .unwrap_or(asset_frames)
            .clamp(source_start_frame + 1, asset_frames);

        let speed = obj
            .pointer("/fields/speed")
            .and_then(read_rat_f64)
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);
        let gain = obj
            .pointer("/fields/gain")
            .and_then(read_rat_f64)
            .map(|v| v as f32)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(1.0);
        let reverse = obj
            .pointer("/fields/reverse/v")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let fade_in_ms = read_duration_ms(obj.pointer("/fields/fade_in")).unwrap_or(0.0);
        let fade_out_ms = read_duration_ms(obj.pointer("/fields/fade_out")).unwrap_or(0.0);

        let (start_frame, end_frame) = plan_bounds.get(obj_id).copied().unwrap_or_else(|| {
            let dur_s = (source_end_frame - source_start_frame) as f64
                / (f64::from(asset_rate) * f64::from(speed));
            let dur_frames = (dur_s * f64::from(sample_rate_hz)).round().max(1.0) as u64;
            (0, dur_frames.min(total_frames.max(1)))
        });

        let asset_hash = asset_obj.pointer("/fields/hash/v").and_then(|v| v.as_str());
        let peaks = bundle
            .assets
            .get(asset_path)
            .map(|bytes| {
                cached_pcm_f32le_peaks(
                    bytes,
                    asset_hash,
                    asset_channels,
                    source_start_frame as usize,
                    source_end_frame as usize,
                    reverse,
                    WAVEFORM_BINS,
                )
            })
            .unwrap_or_else(|| vec![0.3; 16]);

        out.push(AudioClipVisual {
            id: obj_id.clone(),
            asset_id: asset_id.to_owned(),
            start_frame,
            end_frame: end_frame.max(start_frame + 1),
            source_start_frame,
            source_end_frame,
            asset_frames,
            asset_rate,
            gain,
            reverse,
            speed,
            fade_in_ms,
            fade_out_ms,
            peaks,
        });
    }

    out.sort_by_key(|c| (c.start_frame, c.id.clone()));
    out
}

/// Write raw interleaved `f32` PCM (from an imported `.wav` or live microphone
/// recording) to `audio/<slug>_<hash>.pcm` under `project_root` and atomically
/// wire `asset` + `audio` + `connect` into `bundle`'s entry `.maac` document.
#[allow(clippy::too_many_arguments)]
pub fn import_pcm_as_audio_clip(
    bundle: &SourceBundle,
    project_root: &Path,
    label: &str,
    sample_rate: u32,
    src_channels: u16,
    samples_f32: &[f32],
    at_frame: u64,
    project_rate_hz: u32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, PathBuf, String, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let objects = doc
        .authored()
        .tree()
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "entry document has no objects".to_string())?
        .clone();

    let (sum_bus_id, bus_channels) = find_sum_bus_and_channels(&objects).ok_or_else(|| {
        "project has no `core.sum/1` mix bus to connect audio clip into".to_string()
    })?;

    // Match the destination mix bus channel count (1 or 2).
    let mut pcm = crate::audio::RecordedAudio {
        device_name: String::new(),
        sample_rate,
        channels: src_channels.max(1),
        samples: samples_f32.to_vec(),
    }
    .to_interleaved_f32_channels(bus_channels);
    let mut rate = sample_rate.max(8_000);
    let mut note_suffix = String::new();

    // Fit cleanly inside MaaC's inline PlanArtifact JSON budget (~900 KiB raw PCM).
    let max_samples = MAX_INLINE_PCM_BYTES / 4;
    if pcm.len() > max_samples {
        // First downsample toward 16 kHz to preserve full clip duration when possible.
        let ch = usize::from(bus_channels).max(1);
        if rate > 16_000 {
            let src_frames = pcm.len() / ch;
            let max_frames = max_samples / ch;
            let desired_rate = ((f64::from(rate) * (max_frames as f64 / src_frames.max(1) as f64))
                .floor() as u32)
                .clamp(16_000, rate);
            if desired_rate < rate {
                pcm = resample_interleaved_linear(&pcm, ch, rate, desired_rate);
                rate = desired_rate;
                note_suffix.push_str(&format!(" (resampled to {rate} Hz)"));
            }
        }
        if pcm.len() > max_samples {
            let trimmed_frames = max_samples / ch;
            pcm.truncate(trimmed_frames * ch);
            let secs = trimmed_frames as f64 / f64::from(rate);
            note_suffix.push_str(&format!(" (trimmed to {secs:.1}s inline budget)"));
        }
    }

    let frames = pcm.len() / usize::from(bus_channels);
    if frames == 0 {
        return Err("audio clip is empty after conversion".into());
    }

    let mut pcm_bytes = Vec::with_capacity(pcm.len() * 4);
    for s in &pcm {
        let v = if s.is_finite() { *s } else { 0.0 };
        pcm_bytes.extend_from_slice(&v.to_le_bytes());
    }

    let digest = sha256_digest(&pcm_bytes);
    let short_hash: String = digest
        .strip_prefix("sha256:")
        .unwrap_or(&digest)
        .chars()
        .take(8)
        .collect();
    let slug = slugify_clip_ident(label, "clip");
    let rel_path = format!("audio/{slug}_{short_hash}.pcm");
    let full_path = project_root.join(&rel_path);

    let mut staged = bundle.clone();
    staged.assets.insert(rel_path.clone(), pcm_bytes);

    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let asset_id = reserve_id(&mut reserved, &format!("{slug}_pcm"));
    let clip_id = reserve_id(&mut reserved, &slug);
    let conn_id = reserve_id(&mut reserved, &format!("{clip_id}_{sum_bus_id}"));

    let asset_obj = json!({
        "kind": "asset",
        "fields": {
            "kind": { "t": "symbol", "v": "audio" },
            "path": { "t": "string", "v": rel_path },
            "hash": { "t": "string", "v": digest },
            "format": { "t": "string", "v": "pcm_f32le_interleaved/1" },
            "rate": { "t": "quantity", "n": rate.to_string(), "d": "1", "u": "Hz" },
            "channels": { "t": "number", "n": bus_channels.to_string(), "d": "1" },
            "frames": { "t": "number", "n": frames.to_string(), "d": "1" }
        },
        "children": {}
    });

    let at_ms = ((at_frame as f64 / f64::from(project_rate_hz.max(1))) * 1000.0).round() as u64;
    let at_val = if at_ms == 0 {
        json!({ "t": "quantity", "n": "0", "d": "1", "u": "s" })
    } else {
        json!({ "t": "quantity", "n": at_ms.to_string(), "d": "1000", "u": "s" })
    };

    let audio_obj = json!({
        "kind": "audio",
        "fields": {
            "asset": { "t": "ref", "path": [asset_id], "port": null },
            "at": at_val,
            "source": {
                "t": "list",
                "items": [
                    { "t": "quantity", "n": "0", "d": "1", "u": "frame" },
                    { "t": "quantity", "n": frames.to_string(), "d": "1", "u": "frame" }
                ]
            },
            "mode": { "t": "symbol", "v": "rate" },
            "gain": { "t": "number", "n": "1", "d": "1" },
            "fade_in": { "t": "quantity", "n": "5", "d": "1", "u": "ms" },
            "fade_out": { "t": "quantity", "n": "10", "d": "1", "u": "ms" }
        },
        "children": {}
    });

    let conn_obj = json!({
        "kind": "connect",
        "fields": {
            "from": { "t": "ref", "path": [clip_id], "port": "out" },
            "to": { "t": "ref", "path": [sum_bus_id], "port": "in" }
        },
        "children": {}
    });

    let ops = vec![
        Operation::InsertObject {
            parent: Vec::new(),
            id: asset_id,
            object_value: asset_obj,
        },
        Operation::InsertObject {
            parent: Vec::new(),
            id: clip_id.clone(),
            object_value: audio_obj,
        },
        Operation::InsertObject {
            parent: Vec::new(),
            id: conn_id,
            object_value: conn_obj,
        },
    ];
    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = build_edit_context(&staged, &doc, limits, base_plan)?;
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = ctx.take_compiled_artifact(doc.authored());

    // Transaction validated & compiled cleanly: now write `.pcm` to disk so
    // failed transactions never leave orphan `.pcm` files behind.
    if let Some(bytes) = staged.assets.get(&rel_path) {
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let existed = full_path.exists();
        if let Err(e) = std::fs::write(&full_path, bytes) {
            if !existed {
                let _ = std::fs::remove_file(&full_path);
            }
            return Err(format!("failed to write {}: {e}", full_path.display()));
        }
    }

    staged
        .sources
        .insert(staged.entry.clone(), doc.source().to_owned());
    let dur_s = frames as f64 / f64::from(rate);
    let summary = format!(
        "Added audio clip `{clip_id}` ({dur_s:.2}s, {bus_channels}ch @ {rate} Hz){note_suffix}"
    );
    Ok((
        EditedBundle {
            bundle: staged,
            compiled_plan,
        },
        full_path,
        clip_id,
        summary,
    ))
}

/// Apply an atomic Protocol-2 edit to an existing top-level `audio` clip.
pub fn apply_audio_clip_edit(
    bundle: &SourceBundle,
    clip_id: &str,
    edit: AudioClipEdit,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let objects = doc
        .authored()
        .tree()
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "entry document has no objects".to_string())?
        .clone();
    let clip_obj = objects
        .get(clip_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("audio"))
        .ok_or_else(|| format!("audio clip `{clip_id}` not found in entry document"))?;

    let asset_id = clip_obj
        .pointer("/fields/asset/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("audio clip `{clip_id}` missing asset reference"))?;
    let asset_frames = objects
        .get(asset_id)
        .and_then(|a| a.pointer("/fields/frames"))
        .and_then(read_rat_f64)
        .map(|f| f.round().max(1.0) as u64)
        .unwrap_or(1);

    let (ops, summary) = match edit {
        AudioClipEdit::ShiftAtSeconds(delta_s) => {
            let meter = maac::parse(entry_src).ok().and_then(|d| meter_of(&d));
            let tempo_map = resolve_tempo_map(&objects, base_plan, meter.as_ref());
            let min_s = base_plan
                .zip(tempo_map.as_ref())
                .and_then(|(plan, tm)| tm.seconds_at(&plan.output().score_start_q).ok())
                .and_then(|tv| tv.approximate_seconds().ok())
                .unwrap_or(0.0);
            let cur_s =
                read_at_seconds(clip_obj, tempo_map.as_ref(), meter.as_ref()).unwrap_or(min_s);
            let next_ms = ((cur_s + delta_s).max(min_s) * 1000.0).round() as i64;
            let op = set_at_ms_op(clip_id, next_ms);
            (
                vec![op],
                format!("Moved `{clip_id}` → {:.2}s", next_ms as f64 / 1000.0),
            )
        }
        AudioClipEdit::SetAtSeconds(at_s) => {
            let next_ms = (at_s.max(0.0) * 1000.0).round() as i64;
            let op = set_at_ms_op(clip_id, next_ms);
            (
                vec![op],
                format!("Moved `{clip_id}` → {:.2}s", next_ms as f64 / 1000.0),
            )
        }
        AudioClipEdit::SetGain(gain) => {
            let clamped = (gain.clamp(0.0, 2.0) * 100.0).round() as i64;
            let op = Operation::Set {
                object: vec![clip_id.to_owned()],
                field: vec!["gain".into()],
                value: json!({
                    "t": "number",
                    "n": clamped.to_string(),
                    "d": "100"
                }),
                expect: None,
                expect_absent: false,
            };
            (
                vec![op],
                format!("`{clip_id}` gain → {:.2}", clamped as f64 / 100.0),
            )
        }
        AudioClipEdit::ToggleReverse => {
            let cur = clip_obj
                .pointer("/fields/reverse/v")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let next = !cur;
            let op = Operation::Set {
                object: vec![clip_id.to_owned()],
                field: vec!["reverse".into()],
                value: json!({ "t": "boolean", "v": next }),
                expect: None,
                expect_absent: false,
            };
            (
                vec![op],
                format!("`{clip_id}` reverse → {}", if next { "ON" } else { "OFF" }),
            )
        }
        AudioClipEdit::SetSpeed(n, d) => {
            let num = n.max(1);
            let den = d.max(1);
            let op = Operation::Set {
                object: vec![clip_id.to_owned()],
                field: vec!["speed".into()],
                value: json!({
                    "t": "number",
                    "n": num.to_string(),
                    "d": den.to_string()
                }),
                expect: None,
                expect_absent: false,
            };
            (vec![op], format!("`{clip_id}` speed → {num}/{den}×"))
        }
        AudioClipEdit::TrimStartByFrames(delta) => {
            let (s, e) = read_source_frames(clip_obj, asset_frames);
            let next_s = (s as i64 + delta).clamp(0, (e as i64 - 1).max(0)) as u64;
            let op = set_source_frames_op(clip_id, next_s, e);
            (vec![op], format!("Trimmed `{clip_id}` start → {next_s}f"))
        }
        AudioClipEdit::TrimEndByFrames(delta) => {
            let (s, e) = read_source_frames(clip_obj, asset_frames);
            let next_e = (e as i64 + delta).clamp(s as i64 + 1, asset_frames as i64) as u64;
            let op = set_source_frames_op(clip_id, s, next_e);
            (vec![op], format!("Trimmed `{clip_id}` end → {next_e}f"))
        }
        AudioClipEdit::TrimLeftTo {
            new_at_seconds,
            new_source_start,
        } => {
            let (_s, e) = read_source_frames(clip_obj, asset_frames);
            let clamped_s = new_source_start.min(e.saturating_sub(1));
            let next_ms = (new_at_seconds.max(0.0) * 1000.0).round() as i64;
            (
                vec![
                    set_at_ms_op(clip_id, next_ms),
                    set_source_frames_op(clip_id, clamped_s, e),
                ],
                format!(
                    "Trimmed `{clip_id}` left → {:.2}s ({clamped_s}f)",
                    next_ms as f64 / 1000.0
                ),
            )
        }
        AudioClipEdit::TrimRightTo { new_source_end } => {
            let (s, _e) = read_source_frames(clip_obj, asset_frames);
            let clamped_e = new_source_end.clamp(s + 1, asset_frames);
            let op = set_source_frames_op(clip_id, s, clamped_e);
            (
                vec![op],
                format!("Trimmed `{clip_id}` right → {clamped_e}f"),
            )
        }
        AudioClipEdit::SetFadeInMs(ms) => {
            let has_field = clip_obj.pointer("/fields/fade_in").is_some();
            let op = set_or_clear_fade_op(clip_id, "fade_in", ms, has_field);
            (vec![op], format!("`{clip_id}` fade-in → {ms}ms"))
        }
        AudioClipEdit::SetFadeOutMs(ms) => {
            let has_field = clip_obj.pointer("/fields/fade_out").is_some();
            let op = set_or_clear_fade_op(clip_id, "fade_out", ms, has_field);
            (vec![op], format!("`{clip_id}` fade-out → {ms}ms"))
        }
        AudioClipEdit::ResetTrim => {
            let op = set_source_frames_op(clip_id, 0, asset_frames);
            (vec![op], format!("Reset `{clip_id}` trim to full asset"))
        }
        AudioClipEdit::Delete => {
            let mut ops = Vec::new();
            for (oid, oval) in &objects {
                if oval.get("kind").and_then(|k| k.as_str()) == Some("connect") {
                    let from_id = oval.pointer("/fields/from/path/0").and_then(|v| v.as_str());
                    if from_id == Some(clip_id) {
                        ops.push(Operation::DeleteObject {
                            object: vec![oid.clone()],
                            expect_object: None,
                        });
                    }
                }
            }
            ops.push(Operation::DeleteObject {
                object: vec![clip_id.to_owned()],
                expect_object: None,
            });
            (ops, format!("Deleted audio clip `{clip_id}`"))
        }
    };

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = ctx.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        summary,
    ))
}

fn read_rat_f64(v: &Value) -> Option<f64> {
    let n: f64 = v.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = v.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn read_duration_ms(v: Option<&Value>) -> Option<f32> {
    let obj = v?;
    let unit = obj.get("u")?.as_str()?;
    let val = read_rat_f64(obj)?;
    match unit {
        "ms" => Some(val.max(0.0) as f32),
        "s" => Some((val * 1000.0).max(0.0) as f32),
        _ => None,
    }
}

fn set_at_ms_op(clip_id: &str, ms: i64) -> Operation {
    Operation::Set {
        object: vec![clip_id.to_owned()],
        field: vec!["at".into()],
        value: json!({
            "t": "quantity",
            "n": ms.max(0).to_string(),
            "d": "1000",
            "u": "s"
        }),
        expect: None,
        expect_absent: false,
    }
}

fn set_or_clear_fade_op(clip_id: &str, field_name: &str, ms: u32, has_field: bool) -> Operation {
    if ms == 0 && has_field {
        Operation::Unset {
            object: vec![clip_id.to_owned()],
            field: vec![field_name.to_owned()],
            expect: None,
        }
    } else {
        Operation::Set {
            object: vec![clip_id.to_owned()],
            field: vec![field_name.to_owned()],
            value: json!({
                "t": "quantity",
                "n": ms.to_string(),
                "d": "1",
                "u": "ms"
            }),
            expect: None,
            expect_absent: false,
        }
    }
}

fn read_exact_rational(v: &Value) -> Option<Rational> {
    let n = v.get("n")?.as_str()?;
    let d = v.get("d")?.as_str()?;
    parse_rational(&format!("{n}/{d}")).ok()
}

fn read_bar_q(v: &Value, meter: Option<&MeterMap>) -> Option<Rational> {
    if v.get("t").and_then(Value::as_str) != Some("call")
        || v.get("fn").and_then(Value::as_str) != Some("bar")
    {
        return None;
    }
    let args = v.get("args")?.as_array()?;
    let bar = read_exact_rational(args.first()?)?.to_integer().to_i64()?;
    let beat = read_exact_rational(args.get(1)?)?;
    meter?.bar_to_q(bar, &beat).ok()
}

fn resolve_tempo_map(
    objects: &serde_json::Map<String, Value>,
    base_plan: Option<&PlanArtifact>,
    meter: Option<&MeterMap>,
) -> Option<RampTempoMap> {
    if let Some(plan) = base_plan {
        let points: Vec<ExactTempoPoint> = plan
            .tempo()
            .points
            .iter()
            .map(|p| {
                let shape = match p.shape {
                    Interpolation::Linear => TempoShape::Linear,
                    Interpolation::Step | Interpolation::Exponential => TempoShape::Step,
                };
                ExactTempoPoint::new(p.q.clone(), p.bpm.clone(), shape)
            })
            .collect();
        if let Ok(map) = RampTempoMap::new(points) {
            return Some(map);
        }
    }

    let tempo_id = objects
        .values()
        .find(|o| o.get("kind").and_then(Value::as_str) == Some("project"))
        .and_then(|p| p.pointer("/fields/tempo/path/0"))
        .and_then(Value::as_str)?;
    let tempo_obj = objects.get(tempo_id)?;
    let raw_points = tempo_obj.pointer("/fields/points/items")?.as_array()?;
    let mut points = Vec::with_capacity(raw_points.len());
    for pt in raw_points {
        let items = pt.get("items")?.as_array()?;
        let pos_val = items.first()?;
        let q = if pos_val.get("u").and_then(Value::as_str) == Some("q") {
            read_exact_rational(pos_val)?
        } else {
            read_bar_q(pos_val, meter)?
        };
        let bpm = read_exact_rational(items.get(1)?)?;
        let shape = match items
            .get(2)
            .and_then(|s| s.get("v"))
            .and_then(Value::as_str)
        {
            Some("linear") => TempoShape::Linear,
            _ => TempoShape::Step,
        };
        points.push(ExactTempoPoint::new(q, bpm, shape));
    }
    RampTempoMap::new(points).ok()
}

fn read_at_seconds(
    clip_obj: &Value,
    tempo_map: Option<&RampTempoMap>,
    meter: Option<&MeterMap>,
) -> Option<f64> {
    let at = clip_obj.pointer("/fields/at")?;
    if at.get("t").and_then(Value::as_str) == Some("call") {
        let q = read_bar_q(at, meter)?;
        return tempo_map
            .and_then(|tm| tm.seconds_at(&q).ok())
            .and_then(|tv| tv.approximate_seconds().ok());
    }
    let unit = at.get("u")?.as_str()?;
    match unit {
        "s" => read_rat_f64(at),
        "ms" => read_rat_f64(at).map(|val| val / 1000.0),
        "q" => {
            if let (Some(tm), Some(q)) = (tempo_map, read_exact_rational(at)) {
                if let Ok(secs) = tm.seconds_at(&q).and_then(|tv| tv.approximate_seconds()) {
                    return Some(secs);
                }
            }
            read_rat_f64(at).map(|val| val * 0.5)
        }
        _ => None,
    }
}

fn read_source_frames(clip_obj: &Value, asset_frames: u64) -> (u64, u64) {
    let items = clip_obj
        .pointer("/fields/source/items")
        .and_then(|v| v.as_array());
    let s = items
        .and_then(|a| a.first())
        .and_then(read_rat_f64)
        .map(|v| v.round().max(0.0) as u64)
        .unwrap_or(0)
        .min(asset_frames.saturating_sub(1));
    let e = items
        .and_then(|a| a.get(1))
        .and_then(read_rat_f64)
        .map(|v| v.round().max(1.0) as u64)
        .unwrap_or(asset_frames)
        .clamp(s + 1, asset_frames);
    (s, e)
}

fn set_source_frames_op(clip_id: &str, start: u64, end: u64) -> Operation {
    Operation::Set {
        object: vec![clip_id.to_owned()],
        field: vec!["source".into()],
        value: json!({
            "t": "list",
            "items": [
                { "t": "quantity", "n": start.to_string(), "d": "1", "u": "frame" },
                { "t": "quantity", "n": end.to_string(), "d": "1", "u": "frame" }
            ]
        }),
        expect: None,
        expect_absent: false,
    }
}

fn compute_pcm_f32le_peaks(
    bytes: &[u8],
    channels: usize,
    start_frame: usize,
    end_frame: usize,
    reverse: bool,
    bins: usize,
) -> Vec<f32> {
    let ch = channels.max(1);
    let total_frames = bytes.len() / (4 * ch);
    if total_frames == 0 || bins == 0 {
        return vec![0.0; bins.max(1)];
    }
    let s = start_frame.min(total_frames.saturating_sub(1));
    let e = end_frame.clamp(s + 1, total_frames);
    let span = e - s;
    let bin_count = bins.min(span).max(1);
    let mut peaks = Vec::with_capacity(bin_count);

    for b in 0..bin_count {
        let f0 = s + (b * span) / bin_count;
        let f1 = (s + ((b + 1) * span) / bin_count).max(f0 + 1).min(e);
        // Stride inside very dense bins to stay instant on large files.
        let step = ((f1 - f0) / 64).max(1);
        let mut peak = 0.0_f32;
        let mut f = f0;
        while f < f1 {
            for c in 0..ch {
                let off = (f * ch + c) * 4;
                if off + 4 <= bytes.len() {
                    let v = f32::from_le_bytes([
                        bytes[off],
                        bytes[off + 1],
                        bytes[off + 2],
                        bytes[off + 3],
                    ]);
                    if v.is_finite() {
                        peak = peak.max(v.abs());
                    }
                }
            }
            f += step;
        }
        peaks.push(peak.min(1.0));
    }
    if reverse {
        peaks.reverse();
    }
    peaks
}

fn resample_interleaved_linear(
    samples: &[f32],
    channels: usize,
    from_rate: u32,
    to_rate: u32,
) -> Vec<f32> {
    let ch = channels.max(1);
    let src_frames = samples.len() / ch;
    if src_frames < 2 || from_rate == to_rate {
        return samples.to_vec();
    }
    let ratio = f64::from(from_rate) / f64::from(to_rate.max(1));
    let dst_frames = ((src_frames as f64) / ratio).floor().max(1.0) as usize;
    let mut out = Vec::with_capacity(dst_frames * ch);
    for df in 0..dst_frames {
        let pos = df as f64 * ratio;
        let i0 = (pos.floor() as usize).min(src_frames - 1);
        let i1 = (i0 + 1).min(src_frames - 1);
        let frac = (pos - i0 as f64) as f32;
        for c in 0..ch {
            let a = samples[i0 * ch + c];
            let b = samples[i1 * ch + c];
            out.push(a + (b - a) * frac);
        }
    }
    out
}

fn find_sum_bus_and_channels(objects: &serde_json::Map<String, Value>) -> Option<(String, u16)> {
    let is_sum = |id: &str| {
        objects.get(id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.sum/1")
        })
    };
    let bus_channels = |id: &str| -> u16 {
        objects
            .get(id)
            .and_then(|o| o.pointer("/fields/config/fields/channels"))
            .and_then(read_rat_f64)
            .map(|c| c.round().clamp(1.0, 2.0) as u16)
            .unwrap_or(2)
    };

    if let Some(out_node) = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/output/path/0"))
        .and_then(|v| v.as_str())
    {
        let mut queue = VecDeque::from([out_node.to_owned()]);
        let mut seen = BTreeSet::new();
        while let Some(cur) = queue.pop_front() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if is_sum(&cur) {
                return Some((cur.clone(), bus_channels(&cur)));
            }
            for obj in objects.values() {
                if obj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
                    continue;
                }
                if obj.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(cur.as_str()) {
                    if let Some(from_id) =
                        obj.pointer("/fields/from/path/0").and_then(|v| v.as_str())
                    {
                        queue.push_back(from_id.to_owned());
                    }
                }
            }
        }
    }

    objects
        .keys()
        .find(|id| is_sum(id))
        .map(|id| (id.clone(), bus_channels(id)))
}

fn slugify_clip_ident(label: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_us = false;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
        } else if !prev_us && !out.is_empty() {
            out.push('_');
            prev_us = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else if trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
    {
        trimmed.to_owned()
    } else {
        format!("{fallback}_{trimmed}")
    }
}

fn reserve_id(reserved: &mut BTreeSet<String>, base: &str) -> String {
    if reserved.insert(base.to_owned()) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if reserved.insert(cand.clone()) {
            return cand;
        }
    }
    let cand = format!("{base}_clip");
    reserved.insert(cand.clone());
    cand
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{load_and_compile, load_from_edited};

    #[test]
    fn extracts_waveform_clips_from_audio_clips_example() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/audio-clips.maac");
        let data = load_and_compile(&path).expect("compile audio-clips.maac");
        let clips = extract_audio_clips(
            &data.bundle,
            data.plan_json.as_deref(),
            data.sample_rate_hz,
            data.total_frames,
        );
        assert_eq!(clips.len(), 3, "expected 3 clips in audio-clips.maac");
        assert!(clips.iter().any(|c| c.id == "forward" && !c.reverse));
        assert!(clips.iter().any(|c| c.id == "backward" && c.reverse));
        assert!(clips
            .iter()
            .any(|c| c.id == "slow_slice" && (c.speed - 0.5).abs() < 1e-4));
        for c in &clips {
            assert!(c.end_frame > c.start_frame);
            assert!(
                c.peaks.iter().copied().fold(0.0_f32, f32::max) > 0.05,
                "expected non-zero waveform peaks for {}",
                c.id
            );
        }
    }

    #[test]
    fn imports_wav_and_edits_and_deletes_audio_clip_on_hello() {
        let dir = std::env::temp_dir().join(format!(
            "maac-studio-audio-clip-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        // Write a synthetic 0.25s 440 Hz sine WAV via hound.
        let wav_path = dir.join("vocal_take.wav");
        {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 48_000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut writer = hound::WavWriter::create(&wav_path, spec).expect("create wav");
            for i in 0..12_000 {
                let s = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.6;
                writer.write_sample((s * i16::MAX as f32) as i16).unwrap();
            }
            writer.finalize().unwrap();
        }

        let (rate, ch, samples) = read_wav_to_pcm_f32(&wav_path).expect("decode wav");
        assert_eq!(rate, 48_000);
        assert_eq!(ch, 1);
        assert_eq!(samples.len(), 12_000);

        let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&hello_path).expect("compile hello");

        let (edited, pcm_path, clip_id, _) = import_pcm_as_audio_clip(
            &proj.bundle,
            &dir,
            "vocal_take",
            rate,
            ch,
            &samples,
            24_000,
            proj.sample_rate_hz,
            &proj.limits,
            Some(&proj.plan),
        )
        .expect("import wav clip into hello");
        assert!(pcm_path.is_file());

        let reloaded = load_from_edited(proj.entry_path.clone(), dir.clone(), edited)
            .expect("reload with audio clip");
        let clips = extract_audio_clips(
            &reloaded.bundle,
            reloaded.plan_json.as_deref(),
            reloaded.sample_rate_hz,
            reloaded.total_frames,
        );
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].id, clip_id);
        assert!(clips[0].start_frame >= 23_900 && clips[0].start_frame <= 24_100);

        // Toggle reverse + set gain + direct move + left/right trim + fades + delete
        let (e2, _) = apply_audio_clip_edit(
            &reloaded.bundle,
            &clip_id,
            AudioClipEdit::ToggleReverse,
            &proj.limits,
            Some(&reloaded.plan),
        )
        .expect("reverse clip");
        let (e3, _) = apply_audio_clip_edit(
            &e2.bundle,
            &clip_id,
            AudioClipEdit::SetGain(0.5),
            &proj.limits,
            e2.compiled_plan.as_ref(),
        )
        .expect("set gain");
        let (e3b, _) = apply_audio_clip_edit(
            &e3.bundle,
            &clip_id,
            AudioClipEdit::SetAtSeconds(0.75),
            &proj.limits,
            e3.compiled_plan.as_ref(),
        )
        .expect("set absolute at");
        let (e3c, _) = apply_audio_clip_edit(
            &e3b.bundle,
            &clip_id,
            AudioClipEdit::TrimLeftTo {
                new_at_seconds: 0.80,
                new_source_start: 2_400,
            },
            &proj.limits,
            e3b.compiled_plan.as_ref(),
        )
        .expect("trim left");
        let (e3d, _) = apply_audio_clip_edit(
            &e3c.bundle,
            &clip_id,
            AudioClipEdit::TrimRightTo {
                new_source_end: 9_600,
            },
            &proj.limits,
            e3c.compiled_plan.as_ref(),
        )
        .expect("trim right");
        let (e3e, _) = apply_audio_clip_edit(
            &e3d.bundle,
            &clip_id,
            AudioClipEdit::SetFadeInMs(25),
            &proj.limits,
            e3d.compiled_plan.as_ref(),
        )
        .expect("set fade in");
        let (e3f, _) = apply_audio_clip_edit(
            &e3e.bundle,
            &clip_id,
            AudioClipEdit::SetFadeOutMs(40),
            &proj.limits,
            e3e.compiled_plan.as_ref(),
        )
        .expect("set fade out");
        let mid_clips = extract_audio_clips(&e3f.bundle, None, 48_000, proj.total_frames);
        assert_eq!(mid_clips.len(), 1);
        assert_eq!(mid_clips[0].source_start_frame, 2_400);
        assert_eq!(mid_clips[0].source_end_frame, 9_600);
        assert!((mid_clips[0].fade_in_ms - 25.0).abs() < 1e-3);
        assert!((mid_clips[0].fade_out_ms - 40.0).abs() < 1e-3);

        let (e3g, _) = apply_audio_clip_edit(
            &e3f.bundle,
            &clip_id,
            AudioClipEdit::SetFadeInMs(0),
            &proj.limits,
            e3f.compiled_plan.as_ref(),
        )
        .expect("clear fade in");
        let (e4, _) = apply_audio_clip_edit(
            &e3g.bundle,
            &clip_id,
            AudioClipEdit::Delete,
            &proj.limits,
            e3g.compiled_plan.as_ref(),
        )
        .expect("delete clip");
        let final_clips = extract_audio_clips(&e4.bundle, None, 48_000, proj.total_frames);
        assert!(final_clips.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_long_low_rate_wavs_without_panicking() {
        let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&hello_path).expect("compile hello");
        let max_samples = MAX_INLINE_PCM_BYTES / 4;

        for low_rate in [8_000_u32, 11_025_u32] {
            let dir = std::env::temp_dir().join(format!(
                "maac-studio-low-rate-{low_rate}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("mkdir");

            // Exceed `MAX_INLINE_PCM_BYTES / 4` mono samples so the inline budget guard runs.
            let samples: Vec<f32> = (0..(max_samples + 40_000))
                .map(|i| ((i as f32) * 0.01).sin() * 0.4)
                .collect();

            let (edited, pcm_path, clip_id, summary) = import_pcm_as_audio_clip(
                &proj.bundle,
                &dir,
                &format!("low_rate_{low_rate}"),
                low_rate,
                1,
                &samples,
                0,
                proj.sample_rate_hz,
                &proj.limits,
                Some(&proj.plan),
            )
            .unwrap_or_else(|e| panic!("import {low_rate} Hz WAV failed: {e}"));

            assert!(pcm_path.is_file());
            assert!(
                summary.contains("trimmed"),
                "expected trim note for {low_rate} Hz: {summary}"
            );
            assert!(
                !summary.contains("resampled"),
                "should not upsample/resample {low_rate} Hz: {summary}"
            );

            let reloaded = load_from_edited(proj.entry_path.clone(), dir.clone(), edited)
                .expect("reload low-rate audio clip");
            let clips = extract_audio_clips(
                &reloaded.bundle,
                reloaded.plan_json.as_deref(),
                reloaded.sample_rate_hz,
                reloaded.total_frames,
            );
            assert_eq!(clips.len(), 1);
            assert_eq!(clips[0].id, clip_id);
            assert_eq!(clips[0].asset_rate, low_rate);

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn waveform_peak_cache_hits_by_asset_digest_and_bounds_capacity() {
        let mut pcm_bytes = Vec::with_capacity(4_096 * 4);
        for i in 0..4_096usize {
            let v = ((i as f32 * 0.05).sin() * 0.75).clamp(-1.0, 1.0);
            pcm_bytes.extend_from_slice(&v.to_le_bytes());
        }
        let digest = sha256_digest(&pcm_bytes);
        let key = WaveformCacheKey {
            asset_len: pcm_bytes.len(),
            asset_digest: digest.clone(),
            channels: 1,
            start_frame: 0,
            end_frame: 4_096,
            reverse: false,
            bins: WAVEFORM_BINS,
        };

        let mut cache = WaveformPeakCache::new();
        let first = cache.get_or_compute(key.clone(), &pcm_bytes);
        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 0);

        // Second lookup with the same asset digest & slice hits cache without re-decoding.
        let second = cache.get_or_compute(key.clone(), &pcm_bytes);
        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 1);
        assert_eq!(first, second);

        // Changing reverse or digest misses cleanly.
        let mut rev_key = key.clone();
        rev_key.reverse = true;
        let reversed = cache.get_or_compute(rev_key, &pcm_bytes);
        assert_eq!(cache.misses, 2);
        assert_eq!(cache.hits, 1);
        let mut expected_rev = first.clone();
        expected_rev.reverse();
        assert_eq!(reversed, expected_rev);

        // Verify bounded eviction never exceeds WAVEFORM_PEAK_CACHE_CAPACITY.
        for i in 0..(WAVEFORM_PEAK_CACHE_CAPACITY + 24) {
            let k = WaveformCacheKey {
                asset_len: pcm_bytes.len(),
                asset_digest: format!("sha256:synthetic-{i}"),
                channels: 1,
                start_frame: 0,
                end_frame: 4_096,
                reverse: false,
                bins: 8,
            };
            let _ = cache.get_or_compute(k, &pcm_bytes);
        }
        assert!(cache.entries.len() <= WAVEFORM_PEAK_CACHE_CAPACITY);

        // Also verify global cache hit via cached_pcm_f32le_peaks on a unique digest.
        let unique_digest = format!("sha256:test-hit-{}", std::process::id());
        let p1 = cached_pcm_f32le_peaks(&pcm_bytes, Some(&unique_digest), 1, 0, 4_096, false, 32);
        let hits_before = waveform_peak_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hits;
        let p2 = cached_pcm_f32le_peaks(&pcm_bytes, Some(&unique_digest), 1, 0, 4_096, false, 32);
        let hits_after = waveform_peak_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hits;
        assert_eq!(p1, p2);
        assert!(
            hits_after > hits_before,
            "expected global waveform peak cache hit ({hits_before} -> {hits_after})"
        );
    }

    #[test]
    fn shift_at_seconds_respects_90_and_150_bpm_for_quarter_note_clips() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let kick_bytes =
            std::fs::read(repo_root.join("examples/sounds/core-kit/kick.pcm")).expect("kick.pcm");
        let kick_hash = sha256_digest(&kick_bytes);

        let make_song = |bpm: u32, at_expr: &str| {
            let src = format!(
                r#"
maac 1;
project tempo_shift {{
  score = [0q, 16q]; rate = 48000Hz; tail = 1s;
  tempo = &clock; meter = &metre; output = &mix:out;
}}
tempo clock {{ points = [(0q, {bpm}bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
asset kick_sample {{
  kind = audio;
  path = "kick.pcm";
  hash = "{kick_hash}";
  format = "pcm_f32le_interleaved/1";
  rate = 24000Hz; channels = 1; frames = 4800;
}}
audio hit {{
  asset = &kick_sample;
  at = {at_expr};
  source = [0frame, 4800frame];
  mode = rate;
}}
node mix {{ type = "core.sum/1"; config = {{ channels = 1; }}; }}
connect c1 {{ from = &hit:out; to = &mix:in; }}
"#
            );
            let mut bundle = SourceBundle::new("tempo_shift.maac", src);
            bundle.assets.insert("kick.pcm".into(), kick_bytes.clone());
            crate::project::load_from_bundle(
                repo_root.join("tempo_shift.maac"),
                repo_root.clone(),
                bundle,
            )
            .expect("compile tempo_shift")
        };

        // 90 BPM: 4q = 4 * 60 / 90 = 2.6667s (128_000 frames @ 48 kHz).
        // Shifting +0.5s must land at ~3.167s (~152_016 frames), NOT 2.500s (120 BPM jump)!
        let proj_90 = make_song(90, "4q");
        let (edited_90, _) = apply_audio_clip_edit(
            &proj_90.bundle,
            "hit",
            AudioClipEdit::ShiftAtSeconds(0.5),
            &proj_90.limits,
            Some(&proj_90.plan),
        )
        .expect("shift 90bpm clip with plan");
        let reloaded_90 = load_from_edited(
            proj_90.entry_path.clone(),
            proj_90.project_root.clone(),
            edited_90,
        )
        .expect("reload 90bpm");
        let clips_90 = extract_audio_clips(
            &reloaded_90.bundle,
            reloaded_90.plan_json.as_deref(),
            reloaded_90.sample_rate_hz,
            reloaded_90.total_frames,
        );
        let expected_90 = ((8.0_f64 / 3.0 + 0.5) * 48_000.0).round() as u64;
        assert!(
            clips_90[0].start_frame.abs_diff(expected_90) <= 48,
            "90 BPM shifted start_frame={}, expected ~{expected_90}",
            clips_90[0].start_frame
        );

        // Also verify `base_plan = None` parses the project tempo map directly from source!
        let (edited_90_no_plan, _) = apply_audio_clip_edit(
            &proj_90.bundle,
            "hit",
            AudioClipEdit::ShiftAtSeconds(0.5),
            &proj_90.limits,
            None,
        )
        .expect("shift 90bpm clip without base_plan");
        let reloaded_90_np = load_from_edited(
            proj_90.entry_path.clone(),
            proj_90.project_root.clone(),
            edited_90_no_plan,
        )
        .expect("reload 90bpm no plan");
        let clips_90_np = extract_audio_clips(
            &reloaded_90_np.bundle,
            reloaded_90_np.plan_json.as_deref(),
            reloaded_90_np.sample_rate_hz,
            reloaded_90_np.total_frames,
        );
        assert!(
            clips_90_np[0].start_frame.abs_diff(expected_90) <= 48,
            "90 BPM (no base_plan) shifted start_frame={}, expected ~{expected_90}",
            clips_90_np[0].start_frame
        );

        // 150 BPM: 4q = 4 * 60 / 150 = 1.600s (76_800 frames @ 48 kHz).
        // Shifting +0.5s must land at exactly 2.100s (100_800 frames).
        let proj_150 = make_song(150, "4q");
        let (edited_150, _) = apply_audio_clip_edit(
            &proj_150.bundle,
            "hit",
            AudioClipEdit::ShiftAtSeconds(0.5),
            &proj_150.limits,
            Some(&proj_150.plan),
        )
        .expect("shift 150bpm clip");
        let reloaded_150 = load_from_edited(
            proj_150.entry_path.clone(),
            proj_150.project_root.clone(),
            edited_150,
        )
        .expect("reload 150bpm");
        let clips_150 = extract_audio_clips(
            &reloaded_150.bundle,
            reloaded_150.plan_json.as_deref(),
            reloaded_150.sample_rate_hz,
            reloaded_150.total_frames,
        );
        assert_eq!(
            clips_150[0].start_frame, 100_800,
            "150 BPM 4q + 0.5s must be 2.1s = 100_800 frames"
        );

        // Bar-positioned clip (`bar(2, 1)` = 4q in 4/4) at 90 BPM also shifts accurately.
        let proj_bar = make_song(90, "bar(2, 1)");
        let (edited_bar, _) = apply_audio_clip_edit(
            &proj_bar.bundle,
            "hit",
            AudioClipEdit::ShiftAtSeconds(0.5),
            &proj_bar.limits,
            Some(&proj_bar.plan),
        )
        .expect("shift bar(2,1) clip");
        let reloaded_bar = load_from_edited(
            proj_bar.entry_path.clone(),
            proj_bar.project_root.clone(),
            edited_bar,
        )
        .expect("reload bar(2,1)");
        let clips_bar = extract_audio_clips(
            &reloaded_bar.bundle,
            reloaded_bar.plan_json.as_deref(),
            reloaded_bar.sample_rate_hz,
            reloaded_bar.total_frames,
        );
        assert!(
            clips_bar[0].start_frame.abs_diff(expected_90) <= 48,
            "bar(2,1) @ 90 BPM shifted start_frame={}, expected ~{expected_90}",
            clips_bar[0].start_frame
        );
    }

    #[test]
    fn failed_import_transaction_leaves_zero_orphan_pcm_files() {
        let dir = std::env::temp_dir().join(format!(
            "maac-studio-audio-clip-orphan-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&hello_path).expect("compile hello");
        let samples: Vec<f32> = (0..4_800).map(|i| (i as f32 * 0.05).sin() * 0.4).collect();

        // Placing the clip far beyond `project.score` triggers `E_INTERVAL` during `doc.apply`.
        let res = import_pcm_as_audio_clip(
            &proj.bundle,
            &dir,
            "orphan_check",
            48_000,
            1,
            &samples,
            proj.total_frames.saturating_add(480_000),
            proj.sample_rate_hz,
            &proj.limits,
            Some(&proj.plan),
        );
        assert!(res.is_err(), "import past project score end must fail");
        let audio_dir = dir.join("audio");
        let orphan_count = if audio_dir.exists() {
            std::fs::read_dir(&audio_dir).unwrap().count()
        } else {
            0
        };
        assert_eq!(
            orphan_count, 0,
            "failed audio clip import must leave zero orphan .pcm files on disk"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
