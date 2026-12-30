//! Track-accurate real-time audition & live MIDI preview renderer.
//!
//! Renders individual notes or drum hits through the selected track's actual
//! MaaC instrument / drum kit (or a mounted external AU/CLAP/VST3 instrument in
//! `HostRack`) on a dedicated background worker thread with an LRU clip cache,
//! then hands pre-rendered stereo `Arc<Vec<[f64; 2]>>` clips to `AudioEngine`
//! for zero-allocation playback inside the `cpal` callback.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use maac::dsp::{DspEngine, RenderError};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::json;

use crate::audio::{PreviewClip, PreviewHandle};
use crate::plugins::HostRack;

const MAX_CACHED_CLIPS: usize = 64;
const MAX_COALESCE_DRAIN: usize = 512;

/// Audition & live MIDI preview sound source mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuditionMode {
    /// Play notes/hits using the active track's actual MaaC synth/kit or hosted plugin.
    TrackTimbre,
    /// Play notes using the ultra-low-latency built-in polyphonic preview synth.
    BuiltinSynth,
    /// Audition disabled.
    Off,
}

impl AuditionMode {
    pub fn next(self) -> Self {
        match self {
            Self::TrackTimbre => Self::BuiltinSynth,
            Self::BuiltinSynth => Self::Off,
            Self::Off => Self::TrackTimbre,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::TrackTimbre => "Aud:Track",
            Self::BuiltinSynth => "Aud:Synth",
            Self::Off => "Aud:Off",
        }
    }

    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum CacheKey {
    Note {
        plan_id: u64,
        track_name: String,
        midi: u8,
        vel_bucket: u8,
        sustained: bool,
    },
    Hit {
        plan_id: u64,
        track_name: String,
        key: String,
        vel_bucket: u8,
    },
}

enum WorkerMsg {
    SetProject {
        plan_id: u64,
        plan_json: Option<Arc<serde_json::Value>>,
        limits: Box<PlanLimits>,
        sample_rate_hz: u32,
    },
    InvalidateCache,
    RenderNote {
        track_name: String,
        midi: u8,
        velocity: f32,
        sustained: bool,
        fallback_to_synth: bool,
    },
    RenderHit {
        track_name: String,
        key: String,
        velocity: f32,
    },
}

#[derive(Clone, Debug)]
struct PreviewSkeleton {
    plan: serde_json::Value,
    sample_rate_hz: u64,
    version: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum CoalesceKey {
    OneShotNote(String),
    SustainedNote(String, u8),
    Hit(String),
}

pub struct TrackPreviewService {
    tx: Sender<WorkerMsg>,
}

impl TrackPreviewService {
    pub fn new(preview_handle: PreviewHandle, host_rack: Arc<Mutex<HostRack>>) -> Self {
        let (tx, rx) = mpsc::channel::<WorkerMsg>();
        std::thread::Builder::new()
            .name("maac-studio-preview".into())
            .spawn(move || {
                let mut plan_id: u64 = 0;
                let mut skeleton: Option<PreviewSkeleton> = None;
                let mut limits = PlanLimits::song();
                let mut sample_rate_hz: u32 = 48_000;
                let mut cache: HashMap<CacheKey, PreviewClip> = HashMap::new();
                let mut lru: VecDeque<CacheKey> = VecDeque::new();

                while let Ok(first_msg) = rx.recv() {
                    let batch = drain_and_coalesce_messages(first_msg, &rx);
                    for msg in batch {
                        match msg {
                            WorkerMsg::SetProject {
                                plan_id: pid,
                                plan_json: pj,
                                limits: lim,
                                sample_rate_hz: sr,
                            } => {
                                plan_id = pid;
                                skeleton = pj.as_deref().map(build_preview_skeleton);
                                limits = *lim;
                                sample_rate_hz = sr.max(8_000);
                                cache.clear();
                                lru.clear();
                            }
                            WorkerMsg::InvalidateCache => {
                                cache.clear();
                                lru.clear();
                            }
                            WorkerMsg::RenderNote {
                                track_name,
                                midi,
                                velocity,
                                sustained,
                                fallback_to_synth,
                            } => {
                                let vel_bucket =
                                    ((velocity.clamp(0.05, 1.0) * 8.0).round() as u8).clamp(1, 8);
                                let cache_key = CacheKey::Note {
                                    plan_id,
                                    track_name: track_name.clone(),
                                    midi,
                                    vel_bucket,
                                    sustained,
                                };

                                if let Some(clip) = cache.get(&cache_key) {
                                    preview_handle.play_clip(clip.clone(), midi, sustained);
                                    continue;
                                }

                                // 1. Prefer hosted AU/CLAP/VST3 instrument when mounted on this track
                                //    (only when transport is not actively locking the rack for playback).
                                let plugin_clip = if !preview_handle.is_playing() {
                                    host_rack.try_lock().ok().and_then(|mut rack| {
                                        let hold_ms = if sustained { 900 } else { 240 };
                                        let total_ms = if sustained { 1500 } else { 900 };
                                        let hold = ((sample_rate_hz as usize) * hold_ms) / 1000;
                                        let total = ((sample_rate_hz as usize) * total_ms) / 1000;
                                        rack.render_instrument_preview(
                                            &track_name,
                                            midi,
                                            velocity,
                                            hold,
                                            total,
                                        )
                                        .map(
                                            |(sr, samples)| PreviewClip {
                                                sample_rate: sr,
                                                samples: Arc::new(samples),
                                            },
                                        )
                                    })
                                } else {
                                    None
                                };

                                let rendered = if let Some(clip) = plugin_clip {
                                    Ok(clip)
                                } else if let Some(skel) = skeleton.as_ref() {
                                    render_maac_track_note_from_skeleton(
                                        skel,
                                        &limits,
                                        &track_name,
                                        midi,
                                        velocity,
                                        sustained,
                                    )
                                } else {
                                    Err("no project loaded".into())
                                };

                                match rendered {
                                    Ok(clip) if !clip.samples.is_empty() => {
                                        insert_lru(&mut cache, &mut lru, cache_key, clip.clone());
                                        preview_handle.play_clip(clip, midi, sustained);
                                    }
                                    _ => {
                                        if fallback_to_synth {
                                            if sustained {
                                                preview_handle.midi_note_on(midi, velocity);
                                            } else {
                                                preview_handle.audition_note(midi, velocity, 220);
                                            }
                                        }
                                    }
                                }
                            }
                            WorkerMsg::RenderHit {
                                track_name,
                                key,
                                velocity,
                            } => {
                                let vel_bucket =
                                    ((velocity.clamp(0.05, 1.0) * 8.0).round() as u8).clamp(1, 8);
                                let cache_key = CacheKey::Hit {
                                    plan_id,
                                    track_name: track_name.clone(),
                                    key: key.clone(),
                                    vel_bucket,
                                };
                                if let Some(clip) = cache.get(&cache_key) {
                                    preview_handle.play_clip(clip.clone(), 255, false);
                                    continue;
                                }
                                if let Some(skel) = skeleton.as_ref() {
                                    if let Ok(clip) = render_maac_track_hit_from_skeleton(
                                        skel,
                                        &limits,
                                        &track_name,
                                        &key,
                                        velocity,
                                    ) {
                                        if !clip.samples.is_empty() {
                                            insert_lru(
                                                &mut cache,
                                                &mut lru,
                                                cache_key,
                                                clip.clone(),
                                            );
                                            preview_handle.play_clip(clip, 255, false);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            })
            .ok();
        Self { tx }
    }

    pub fn update_project(
        &self,
        plan_id: u64,
        plan_json: Option<Arc<serde_json::Value>>,
        limits: PlanLimits,
        sample_rate_hz: u32,
    ) {
        let _ = self.tx.send(WorkerMsg::SetProject {
            plan_id,
            plan_json,
            limits: Box::new(limits),
            sample_rate_hz,
        });
    }

    pub fn invalidate_cache(&self) {
        let _ = self.tx.send(WorkerMsg::InvalidateCache);
    }

    pub fn audition_note(
        &self,
        track_name: String,
        midi: u8,
        velocity: f32,
        sustained: bool,
        fallback_to_synth: bool,
    ) {
        let _ = self.tx.send(WorkerMsg::RenderNote {
            track_name,
            midi: midi.min(127),
            velocity,
            sustained,
            fallback_to_synth,
        });
    }

    pub fn audition_hit(&self, track_name: String, key: String, velocity: f32) {
        let _ = self.tx.send(WorkerMsg::RenderHit {
            track_name,
            key,
            velocity,
        });
    }
}

fn insert_lru(
    cache: &mut HashMap<CacheKey, PreviewClip>,
    lru: &mut VecDeque<CacheKey>,
    key: CacheKey,
    clip: PreviewClip,
) {
    if cache.len() >= MAX_CACHED_CLIPS {
        if let Some(oldest) = lru.pop_front() {
            cache.remove(&oldest);
        }
    }
    lru.push_back(key.clone());
    cache.insert(key, clip);
}

/// Drain immediately pending messages (up to `MAX_COALESCE_DRAIN`) and coalesce
/// redundant requests so rapid note drags across many pitches never queue a
/// backlog of sequential synth renders.
fn drain_and_coalesce_messages(first: WorkerMsg, rx: &Receiver<WorkerMsg>) -> Vec<WorkerMsg> {
    let mut raw = vec![first];
    while raw.len() < MAX_COALESCE_DRAIN {
        match rx.try_recv() {
            Ok(m) => raw.push(m),
            Err(_) => break,
        }
    }
    coalesce_worker_messages(raw)
}

fn coalesce_worker_messages(messages: Vec<WorkerMsg>) -> Vec<WorkerMsg> {
    if messages.len() <= 1 {
        return messages;
    }

    // If a newer SetProject arrived, supersede any earlier SetProject,
    // InvalidateCache, or stale renders targeting the previous project.
    let start_idx = messages
        .iter()
        .rposition(|m| matches!(m, WorkerMsg::SetProject { .. }))
        .unwrap_or(0);

    let mut out = Vec::new();
    let mut saw_invalidate = false;
    let mut renders: Vec<(CoalesceKey, WorkerMsg)> = Vec::new();

    for msg in messages.into_iter().skip(start_idx) {
        match msg {
            WorkerMsg::SetProject { .. } => {
                out.push(msg);
            }
            WorkerMsg::InvalidateCache => {
                if !saw_invalidate {
                    saw_invalidate = true;
                    out.push(msg);
                }
            }
            WorkerMsg::RenderNote {
                ref track_name,
                midi,
                sustained,
                ..
            } => {
                let key = if sustained {
                    CoalesceKey::SustainedNote(track_name.clone(), midi)
                } else {
                    CoalesceKey::OneShotNote(track_name.clone())
                };
                renders.retain(|(k, _)| k != &key);
                renders.push((key, msg));
            }
            WorkerMsg::RenderHit { ref track_name, .. } => {
                let key = CoalesceKey::Hit(track_name.clone());
                renders.retain(|(k, _)| k != &key);
                renders.push((key, msg));
            }
        }
    }

    for (_, render_msg) in renders {
        out.push(render_msg);
    }
    out
}

/// Render a single note through `track_name`'s actual MaaC instrument & graph.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_maac_track_note(
    plan_json: &serde_json::Value,
    limits: &PlanLimits,
    track_name: &str,
    midi: u8,
    velocity: f32,
    sustained: bool,
) -> Result<PreviewClip, String> {
    let skeleton = build_preview_skeleton(plan_json);
    render_maac_track_note_from_skeleton(&skeleton, limits, track_name, midi, velocity, sustained)
}

fn render_maac_track_note_from_skeleton(
    skeleton: &PreviewSkeleton,
    limits: &PlanLimits,
    track_name: &str,
    midi: u8,
    velocity: f32,
    sustained: bool,
) -> Result<PreviewClip, String> {
    let mut cloned = skeleton.plan.clone();
    let sr = skeleton.sample_rate_hz;

    // At 120 BPM: 1q = 0.5 s.
    // Sustained MIDI preview holds 1.0 s (2q) + 0.5 s tail; one-shot holds 0.25 s (1/2q) + 0.75 s tail.
    let (score_end_q, tail_s, total_frames, off_q, off_s, off_frame) = if sustained {
        ("2/1", "1/2", (sr * 3) / 2, "2/1", "1/1", sr)
    } else {
        ("1/1", "1/2", sr, "1/2", "1/4", sr / 4)
    };

    apply_preview_timing(&mut cloned, score_end_q, tail_s, total_frames);

    let pitch_hz = 440.0 * 2.0_f64.powf((f64::from(midi) - 69.0) / 12.0);
    let vel_str = reduced_velocity_rational(velocity);

    let mut event = json!({
        "address": "studio_preview/note_0",
        "source": { "object": "note", "path": ["preview"] },
        "target": { "node": track_name, "port": "events" },
        "kind": {
            "kind": "note",
            "pitch_hz": pitch_hz,
            "velocity": vel_str
        },
        "score_on_q": "0/1",
        "score_off_q": off_q,
        "onset_offset_seconds": "0/1",
        "release_offset_seconds": "0/1",
        "release_velocity": 0.0,
        "on_frame": 0,
        "off_frame": off_frame,
        "order": 0
    });
    if skeleton.version <= 2 {
        if let Some(obj) = event.as_object_mut() {
            obj.insert("on_seconds".into(), json!("0/1"));
            obj.insert("off_seconds".into(), json!(off_s));
        }
    }
    cloned["events"] = json!([event]);

    render_preview_plan(&cloned, limits, sr as u32, off_frame as usize)
}

/// Render a single drum hit (`key`) through `track_name`'s actual MaaC drum kit & graph.
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_maac_track_hit(
    plan_json: &serde_json::Value,
    limits: &PlanLimits,
    track_name: &str,
    key: &str,
    velocity: f32,
) -> Result<PreviewClip, String> {
    let skeleton = build_preview_skeleton(plan_json);
    render_maac_track_hit_from_skeleton(&skeleton, limits, track_name, key, velocity)
}

fn render_maac_track_hit_from_skeleton(
    skeleton: &PreviewSkeleton,
    limits: &PlanLimits,
    track_name: &str,
    key: &str,
    velocity: f32,
) -> Result<PreviewClip, String> {
    let mut cloned = skeleton.plan.clone();
    let sr = skeleton.sample_rate_hz;

    let total_frames = sr; // 1.0 s max for drum one-shots (early-stopped once silent)
    apply_preview_timing(&mut cloned, "1/1", "1/2", total_frames);

    let vel_str = reduced_velocity_rational(velocity);

    let mut event = json!({
        "address": "studio_preview/hit_0",
        "source": { "object": "hit", "path": ["preview"] },
        "target": { "node": track_name, "port": "events" },
        "kind": {
            "kind": "hit",
            "key": key,
            "velocity": vel_str
        },
        "score_on_q": "0/1",
        "score_off_q": null,
        "onset_offset_seconds": "0/1",
        "release_offset_seconds": "0/1",
        "release_velocity": 0.0,
        "on_frame": 0,
        "off_frame": null,
        "order": 0
    });
    if skeleton.version <= 2 {
        if let Some(obj) = event.as_object_mut() {
            obj.insert("on_seconds".into(), json!("0/1"));
            obj.insert("off_seconds".into(), json!(null));
        }
    }
    cloned["events"] = json!([event]);

    render_preview_plan(&cloned, limits, sr as u32, (sr / 8) as usize)
}

fn reduced_velocity_rational(velocity: f32) -> String {
    let mut n = (velocity.clamp(0.05, 1.0) * 100.0).round() as u64;
    let mut d = 100u64;
    let (mut a, mut b) = (n, d);
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    let g = a.max(1);
    n /= g;
    d /= g;
    format!("{n}/{d}")
}

/// Build a minimal preview skeleton once per project without cloning the full
/// song's `events`, `automation`, `regions`, `source_mappings`, or audio-clip
/// `audio_assets`.
///
/// Audio/warp clip nodes are replaced with silent `core/sum` nodes of matching
/// channel width so downstream FX/mix connections remain valid while allowing
/// all clip-only PCM assets to be stripped from `audio_assets`. Assets actually
/// referenced by sample `kit` nodes or `instruments.samples` are preserved.
fn build_preview_skeleton(plan_json: &serde_json::Value) -> PreviewSkeleton {
    let mut out = serde_json::Map::new();
    if let Some(src) = plan_json.as_object() {
        for key in [
            "version",
            "output",
            "nodes",
            "connections",
            "modulations",
            "instruments",
        ] {
            if let Some(val) = src.get(key) {
                out.insert(key.to_owned(), val.clone());
            }
        }
        for empty_key in ["regions", "automation", "audio_clips", "clip_sets"] {
            if src.contains_key(empty_key) {
                out.insert(empty_key.to_owned(), json!([]));
            }
        }
    }

    out.insert(
        "tempo".into(),
        json!({
            "points": [
                { "q": "0/1", "bpm": "120/1", "shape": "step" }
            ]
        }),
    );
    out.insert("events".into(), json!([]));

    // Replace audio/warp/clip transport nodes with silent `core/sum` nodes so
    // they neither play during note preview nor require their inline PCM assets.
    let mut referenced_assets: HashSet<String> = HashSet::new();
    if let Some(nodes) = out.get_mut("nodes").and_then(|v| v.as_array_mut()) {
        for node in nodes {
            let kind = node
                .pointer("/processor/kind")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match kind {
                "audio" | "warp_rate" | "clips" => {
                    let ch = node
                        .pointer("/processor/clip/channels")
                        .or_else(|| node.pointer("/processor/channels"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(2)
                        .clamp(1, 8);
                    if let Some(node_obj) = node.as_object_mut() {
                        node_obj.insert(
                            "processor".into(),
                            json!({
                                "kind": "core",
                                "processor": { "kind": "sum", "channels": ch }
                            }),
                        );
                        node_obj.remove("params");
                    }
                }
                "kit" => {
                    if let Some(samples) = node
                        .pointer("/processor/samples")
                        .and_then(|v| v.as_array())
                    {
                        for sample in samples {
                            if let Some(asset_id) = sample.get("asset").and_then(|v| v.as_str()) {
                                referenced_assets.insert(asset_id.to_owned());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(samples) = out
        .get("instruments")
        .and_then(|v| v.get("samples"))
        .and_then(|v| v.as_array())
    {
        for sample in samples {
            if let Some(asset_id) = sample.pointer("/asset/id").and_then(|v| v.as_str()) {
                referenced_assets.insert(asset_id.to_owned());
            }
        }
    }

    if let Some(src_assets) = plan_json.get("audio_assets").and_then(|v| v.as_array()) {
        let kept: Vec<serde_json::Value> = if referenced_assets.is_empty() {
            Vec::new()
        } else {
            src_assets
                .iter()
                .filter(|asset| {
                    asset
                        .get("id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|id| referenced_assets.contains(id))
                })
                .cloned()
                .collect()
        };
        out.insert("audio_assets".into(), serde_json::Value::Array(kept));
    }

    let mut plan = serde_json::Value::Object(out);
    let sample_rate_hz = plan
        .pointer("/output/sample_rate_hz")
        .and_then(|v| v.as_u64())
        .unwrap_or(48_000)
        .max(8_000);
    let version = plan.get("version").and_then(|v| v.as_u64()).unwrap_or(5);
    apply_preview_timing(&mut plan, "1/1", "1/2", sample_rate_hz);

    PreviewSkeleton {
        plan,
        sample_rate_hz,
        version,
    }
}

fn apply_preview_timing(
    plan: &mut serde_json::Value,
    score_end_q: &str,
    tail_seconds: &str,
    total_frames: u64,
) {
    if let Some(output) = plan.get_mut("output").and_then(|v| v.as_object_mut()) {
        output.insert("score_start_q".into(), json!("0/1"));
        output.insert("score_end_q".into(), json!(score_end_q));
        output.insert("tail_seconds".into(), json!(tail_seconds));
        output.insert("total_frames".into(), json!(total_frames));
    }
}

fn render_preview_plan(
    plan_json: &serde_json::Value,
    limits: &PlanLimits,
    sample_rate: u32,
    min_frames_before_silence_cut: usize,
) -> Result<PreviewClip, String> {
    let bytes = serde_json::to_vec(plan_json)
        .map_err(|e| format!("failed to serialize preview plan: {e}"))?;
    let artifact = PlanArtifact::from_json_with_limits(&bytes, limits)
        .map_err(|e| format!("{}: {}", e.code, e.message))?;
    let mut engine = DspEngine::new_artifact_with_limits(&artifact, limits)
        .map_err(|e| format!("preview engine init failed: {e}"))?;
    engine.set_render_threads(1);

    let max_frames = artifact.output().total_frames as usize;
    let mut samples: Vec<[f64; 2]> = Vec::with_capacity(max_frames.min(72_000));
    let silence_run_limit = (sample_rate as usize / 16).max(1_024);
    let mut silent_frames = 0usize;
    let mut peak = 0.0_f64;

    let res = engine.render(|frame| {
        let l = frame.first().copied().unwrap_or(0.0);
        let r = frame.get(1).copied().unwrap_or(l);
        let l = if l.is_finite() { l } else { 0.0 };
        let r = if r.is_finite() { r } else { 0.0 };
        let amp = l.abs().max(r.abs());
        peak = peak.max(amp);
        samples.push([l, r]);

        if samples.len() > min_frames_before_silence_cut {
            if amp < 2.5e-4 {
                silent_frames += 1;
                if silent_frames >= silence_run_limit {
                    return Err(RenderError::Callback("preview_done".into()));
                }
            } else {
                silent_frames = 0;
            }
        }
        Ok(())
    });

    match res {
        Ok(()) => {}
        Err(RenderError::Callback(msg)) if msg == "preview_done" => {}
        Err(err) => return Err(format!("preview render failed: {err}")),
    }

    if peak < 1e-5 {
        return Err("track preview produced silence".into());
    }

    // Apply a tiny 5 ms tail fade-out to guarantee click-free endings if truncated.
    let fade = (sample_rate as usize / 200).min(samples.len());
    let start = samples.len().saturating_sub(fade);
    for (i, s) in samples[start..].iter_mut().enumerate() {
        let g = 1.0 - (i as f64 / fade.max(1) as f64);
        s[0] *= g;
        s[1] *= g;
    }

    Ok(PreviewClip {
        sample_rate,
        samples: Arc::new(samples),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_and_compile;
    use std::path::PathBuf;

    #[test]
    fn renders_real_maac_piano_note_and_drum_hits_from_hello() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("hello.maac compiles");
        let pj = proj.plan_json.as_deref().expect("plan json available");

        let piano = render_maac_track_note(pj, &proj.limits, "piano", 60, 0.75, false)
            .expect("piano preview renders");
        assert_eq!(piano.sample_rate, 48_000);
        assert!(piano.samples.len() >= 12_000);
        let piano_peak = piano
            .samples
            .iter()
            .fold(0.0_f64, |m, s| m.max(s[0].abs()).max(s[1].abs()));
        assert!(
            piano_peak > 0.02,
            "expected audible piano peak, got {piano_peak}"
        );

        let kick = render_maac_track_hit(pj, &proj.limits, "drums", "kick", 0.8)
            .expect("kick preview renders");
        let snare = render_maac_track_hit(pj, &proj.limits, "drums", "snare", 0.8)
            .expect("snare preview renders");
        assert!(!kick.samples.is_empty() && !snare.samples.is_empty());
        assert_ne!(
            kick.samples.len().min(512),
            0,
            "drum clips must have frames"
        );
        let diff: f64 = kick
            .samples
            .iter()
            .zip(snare.samples.iter())
            .take(1_024)
            .map(|(a, b)| (a[0] - b[0]).abs())
            .sum();
        assert!(
            diff > 0.5,
            "kick and snare previews should sound distinct, diff={diff}"
        );
    }

    #[test]
    fn preview_skeleton_strips_clip_audio_assets_and_preserves_kit_assets() {
        let synthetic = json!({
            "version": 7,
            "output": {
                "score_start_q": "0/1",
                "score_end_q": "16/1",
                "tail_seconds": "2/1",
                "sample_rate_hz": 48_000,
                "channels": 2,
                "total_frames": 480_000,
                "output": { "node": "mix", "port": "out" }
            },
            "tempo": { "points": [{ "q": "0/1", "bpm": "128/1", "shape": "step" }] },
            "nodes": [
                {
                    "id": "vocal_clip",
                    "processor": {
                        "kind": "audio",
                        "clip": { "asset": "vocal_pcm", "channels": 2, "start_frame": 0, "end_frame": 96_000 }
                    },
                    "params": {}
                },
                {
                    "id": "kit",
                    "processor": {
                        "kind": "kit",
                        "channels": 1,
                        "voices": 4,
                        "samples": [{ "key": "kick", "asset": "kick_pcm" }]
                    },
                    "params": { "level": "1/1" }
                },
                {
                    "id": "mix",
                    "processor": { "kind": "core", "processor": { "kind": "sum", "channels": 2 } },
                    "params": {}
                }
            ],
            "audio_assets": [
                { "id": "vocal_pcm", "format": "pcm_f32le_interleaved/1", "rate_hz": 48_000, "channels": 2, "frames": 2, "hash": "sha256:aa", "bytes": [0, 1, 2, 3] },
                { "id": "kick_pcm", "format": "pcm_f32le_interleaved/1", "rate_hz": 48_000, "channels": 1, "frames": 1, "hash": "sha256:bb", "bytes": [0, 0, 0, 0] }
            ],
            "connections": [],
            "modulations": [],
            "automation": [{ "id": "auto0" }],
            "regions": [{ "id": "intro" }],
            "source_mappings": [{ "object": "n0", "path": ["p", "n0"] }],
            "events": [{ "address": "song/e0" }, { "address": "song/e1" }]
        });

        let skel = build_preview_skeleton(&synthetic);
        assert_eq!(skel.plan["events"].as_array().unwrap().len(), 0);
        assert_eq!(skel.plan["automation"].as_array().unwrap().len(), 0);
        assert_eq!(skel.plan["regions"].as_array().unwrap().len(), 0);
        assert!(skel.plan.get("source_mappings").is_none());

        // Audio clip node replaced by silent core/sum.
        let vocal = skel.plan["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "vocal_clip")
            .unwrap();
        assert_eq!(vocal.pointer("/processor/kind").unwrap(), "core");
        assert_eq!(vocal.pointer("/processor/processor/kind").unwrap(), "sum");
        assert_eq!(vocal.pointer("/processor/processor/channels").unwrap(), 2);

        // Clip-only PCM asset stripped; kit sample asset preserved.
        let assets = skel.plan["audio_assets"].as_array().unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["id"], "kick_pcm");

        // Real project test: examples/audio-clips.maac has 3 audio clips + kit + sine tone.
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/audio-clips.maac");
        let proj = load_and_compile(&path).expect("audio-clips.maac compiles");
        let pj = proj.plan_json.as_deref().expect("plan json");
        let real_skel = build_preview_skeleton(pj);
        let tone =
            render_maac_track_note_from_skeleton(&real_skel, &proj.limits, "tone", 60, 0.8, false)
                .expect("tone renders cleanly with stripped clip nodes");
        assert!(!tone.samples.is_empty());
        let kit_hit =
            render_maac_track_hit_from_skeleton(&real_skel, &proj.limits, "kit", "kick", 0.8)
                .expect("kit kick renders cleanly with preserved kit sample asset");
        assert!(!kit_hit.samples.is_empty());
    }

    #[test]
    fn coalesces_queued_preview_requests_latest_wins_per_track() {
        // 1. Dragging a note across 20 pitches on the same track collapses to 1 latest render.
        let mut drag_msgs = Vec::new();
        for midi in 50..70u8 {
            drag_msgs.push(WorkerMsg::RenderNote {
                track_name: "piano".into(),
                midi,
                velocity: 0.75,
                sustained: false,
                fallback_to_synth: true,
            });
        }
        drag_msgs.push(WorkerMsg::RenderNote {
            track_name: "bass".into(),
            midi: 40,
            velocity: 0.8,
            sustained: false,
            fallback_to_synth: true,
        });
        let coalesced = coalesce_worker_messages(drag_msgs);
        assert_eq!(coalesced.len(), 2, "expected 1 per track");
        assert!(matches!(
            &coalesced[0],
            WorkerMsg::RenderNote { track_name, midi: 69, sustained: false, .. } if track_name == "piano"
        ));
        assert!(matches!(
            &coalesced[1],
            WorkerMsg::RenderNote { track_name, midi: 40, sustained: false, .. } if track_name == "bass"
        ));

        // 2. Live sustained MIDI chord preserves distinct pitches while collapsing duplicates.
        let chord_msgs = vec![
            WorkerMsg::RenderNote {
                track_name: "piano".into(),
                midi: 60,
                velocity: 0.7,
                sustained: true,
                fallback_to_synth: true,
            },
            WorkerMsg::RenderNote {
                track_name: "piano".into(),
                midi: 64,
                velocity: 0.7,
                sustained: true,
                fallback_to_synth: true,
            },
            WorkerMsg::RenderNote {
                track_name: "piano".into(),
                midi: 67,
                velocity: 0.7,
                sustained: true,
                fallback_to_synth: true,
            },
            WorkerMsg::RenderNote {
                track_name: "piano".into(),
                midi: 60,
                velocity: 0.9,
                sustained: true,
                fallback_to_synth: true,
            },
        ];
        let chord_out = coalesce_worker_messages(chord_msgs);
        assert_eq!(
            chord_out.len(),
            3,
            "chord notes 64, 67, and latest 60 preserved"
        );

        // 3. Rapid drum hit scrubs collapse to latest per track, and newer SetProject supersedes stale renders.
        let mixed = vec![
            WorkerMsg::RenderNote {
                track_name: "piano".into(),
                midi: 60,
                velocity: 0.7,
                sustained: false,
                fallback_to_synth: true,
            },
            WorkerMsg::SetProject {
                plan_id: 1,
                plan_json: None,
                limits: Box::new(PlanLimits::song()),
                sample_rate_hz: 48_000,
            },
            WorkerMsg::SetProject {
                plan_id: 2,
                plan_json: None,
                limits: Box::new(PlanLimits::song()),
                sample_rate_hz: 48_000,
            },
            WorkerMsg::RenderHit {
                track_name: "drums".into(),
                key: "kick".into(),
                velocity: 0.8,
            },
            WorkerMsg::RenderHit {
                track_name: "drums".into(),
                key: "snare".into(),
                velocity: 0.85,
            },
        ];
        let mixed_out = coalesce_worker_messages(mixed);
        assert_eq!(mixed_out.len(), 2);
        assert!(matches!(
            mixed_out[0],
            WorkerMsg::SetProject { plan_id: 2, .. }
        ));
        assert!(matches!(
            &mixed_out[1],
            WorkerMsg::RenderHit { track_name, key, .. } if track_name == "drums" && key == "snare"
        ));
    }
}
