//! One-click offline Freeze: render any AU/CLAP plugin-hosted node or master
//! chain to a pinned `pcm_f32le_interleaved/1` asset and wire it atomically
//! into the `.maac` source via `maac::editing`, so pure MaaC CLI, CI, and AI
//! agents render the exact audio bit-for-bit without needing the plugin.

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use maac::bundle::{sha256_digest, SourceBundle};
use maac::dsp::{DspEngine, HostBlockContext, HostNoteEvent, HostProcessor, RenderSpan};
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::music::{TempoPoint as ExactTempoPoint, TempoShape};
use maac::plan::{EventKind, Interpolation, PlanLimits, PortRef};
use maac::tempo::RampTempoMap;
use maac::{PlanArtifact, Rational, WindowedEvent};
use num_traits::{ToPrimitive, Zero};
use serde_json::{json, Value};

use super::rack_file::RackFile;
use super::{HostRack, PluginDescriptor, SlotTarget};
use crate::project::{build_edit_context, EditedBundle};

/// Safe raw-PCM ceiling so JSON-serialized `audio_assets[].bytes` (~3.6x bytes)
/// plus the rest of a full song's `PlanArtifact` JSON stays safely under
/// `PlanLimits::MAX_JSON_BYTES` (4 MiB). (~2.5s stereo / ~5s mono @ 48 kHz f32.)
const MAX_INLINE_ASSET_BYTES: usize = 950_000;
const FREEZE_CHUNK_FRAMES: u64 = 512;

#[derive(Clone, Debug)]
struct TempoSegment {
    frame: u64,
    seconds: f64,
    bpm: f64,
    slope: f64,
    next_bpm: Option<f64>,
}

/// Frame-indexed tempo evaluator derived from a compiled `PlanArtifact`'s tempo map.
/// Handles constant, step-changing, and linear-in-score ramp tempo curves.
#[derive(Clone, Debug)]
struct TempoTimeline {
    segments: Vec<TempoSegment>,
    sample_rate_hz: u32,
}

impl TempoTimeline {
    fn from_plan(plan: &PlanArtifact) -> Self {
        let output = plan.output();
        let rate = output.sample_rate_hz.max(1);
        let tempo = plan.tempo();
        let fallback_bpm = tempo
            .points
            .first()
            .and_then(|p| p.bpm.to_f64())
            .filter(|b| b.is_finite() && *b > 0.0)
            .unwrap_or(120.0);

        let exact_points: Vec<ExactTempoPoint> = tempo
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

        let Ok(ramp_map) = RampTempoMap::new(exact_points) else {
            return Self {
                segments: vec![TempoSegment {
                    frame: 0,
                    seconds: 0.0,
                    bpm: fallback_bpm,
                    slope: 0.0,
                    next_bpm: None,
                }],
                sample_rate_hz: rate,
            };
        };

        let origin = &output.score_start_q;
        let end = &output.score_end_q;
        let mut knots: Vec<&Rational> = Vec::with_capacity(tempo.points.len() + 1);
        knots.push(origin);
        for p in &tempo.points {
            if &p.q > origin && &p.q < end && knots.last() != Some(&&p.q) {
                knots.push(&p.q);
            }
        }

        let mut segments = Vec::with_capacity(knots.len());
        for q in knots {
            let index = tempo
                .points
                .partition_point(|p| &p.q <= q)
                .saturating_sub(1);
            let point = &tempo.points[index];
            let (slope_r, next_bpm_f) = if q >= &point.q
                && point.shape == Interpolation::Linear
                && index + 1 < tempo.points.len()
            {
                let next = &tempo.points[index + 1];
                let dq = &next.q - &point.q;
                if dq.is_zero() {
                    (Rational::zero(), None)
                } else {
                    (
                        (&next.bpm - &point.bpm) / dq,
                        next.bpm.to_f64().filter(|b| b.is_finite() && *b > 0.0),
                    )
                }
            } else {
                (Rational::zero(), None)
            };
            let bpm_r = &point.bpm + &slope_r * (q - &point.q);
            let bpm = bpm_r
                .to_f64()
                .filter(|b| b.is_finite() && *b > 0.0)
                .unwrap_or(fallback_bpm);
            let slope = slope_r.to_f64().filter(|s| s.is_finite()).unwrap_or(0.0);

            let (seconds, frame) = if q == origin {
                (0.0, 0)
            } else {
                match ramp_map.seconds_between(origin, q) {
                    Ok(tv) => {
                        let secs = tv.approximate_seconds().unwrap_or(0.0).max(0.0);
                        let frame = tv
                            .ceil_frames(u64::from(rate))
                            .ok()
                            .and_then(|f| f.to_u64())
                            .unwrap_or_else(|| (secs * f64::from(rate)).ceil() as u64);
                        (secs, frame)
                    }
                    Err(_) => continue,
                }
            };
            segments.push(TempoSegment {
                frame,
                seconds,
                bpm,
                slope,
                next_bpm: next_bpm_f,
            });
        }

        if segments.is_empty() {
            segments.push(TempoSegment {
                frame: 0,
                seconds: 0.0,
                bpm: fallback_bpm,
                slope: 0.0,
                next_bpm: None,
            });
        }

        Self {
            segments,
            sample_rate_hz: rate,
        }
    }

    fn bpm_at_frame(&self, frame: u64) -> f64 {
        let Some(seg) = self
            .segments
            .iter()
            .rev()
            .find(|s| s.frame <= frame)
            .or_else(|| self.segments.first())
        else {
            return 120.0;
        };
        if seg.slope == 0.0 {
            return seg.bpm;
        }
        let t = frame as f64 / f64::from(self.sample_rate_hz);
        let dt = (t - seg.seconds).max(0.0);
        let raw = seg.bpm * ((seg.slope / 60.0) * dt).exp();
        if !raw.is_finite() || raw <= 0.0 {
            return seg.bpm;
        }
        if let Some(next_bpm) = seg.next_bpm {
            let lo = seg.bpm.min(next_bpm);
            let hi = seg.bpm.max(next_bpm);
            raw.clamp(lo, hi)
        } else {
            raw
        }
    }
}

fn check_pcm_budget(bytes: usize, rate: u32, channels: usize) -> Result<(), String> {
    if bytes > MAX_INLINE_ASSET_BYTES {
        let mib = bytes as f64 / (1024.0 * 1024.0);
        let max_s =
            MAX_INLINE_ASSET_BYTES as f64 / (f64::from(rate) * channels.max(1) as f64 * 4.0);
        return Err(format!(
            "Frozen stem is {mib:.2} MiB (exceeds MaaC's ~0.9 MiB inline PCM budget inside the 4 MiB Plan JSON limit ≈ {max_s:.1}s at {rate} Hz {channels}ch). Set a shorter Loop range to freeze inline, or use Export WAV."
        ));
    }
    Ok(())
}

fn hit_key_to_midi(key: &str) -> u8 {
    let lower = key.to_ascii_lowercase();
    if lower.contains("kick") || lower == "bd" {
        36
    } else if lower.contains("rim") || lower.contains("sidestick") {
        37
    } else if lower.contains("clap") {
        39
    } else if lower.contains("snare") || lower == "sd" {
        38
    } else if lower.contains("open") && (lower.contains("hat") || lower.contains("hh")) {
        46
    } else if lower.contains("pedal") && (lower.contains("hat") || lower.contains("hh")) {
        44
    } else if lower.contains("hat") || lower.contains("hh") {
        42
    } else if lower.contains("crash") {
        49
    } else if lower.contains("ride") {
        51
    } else if lower.contains("low") && lower.contains("tom") {
        45
    } else if lower.contains("high") && lower.contains("tom") {
        50
    } else if lower.contains("tom") {
        47
    } else if lower.contains("cowbell") {
        56
    } else if lower.contains("tamb") {
        54
    } else if lower.contains("shaker") {
        70
    } else {
        36
    }
}

/// Collect note-on / note-off events overlapping `span` for `node_id`.
/// Sustained notes that started before `span.start` and ring past `span.start`
/// are clamped to `span.start` (offset 0 of the first frozen block) so hosted
/// instruments sound them cleanly rather than dropping them.
fn collect_span_note_events(
    all_events: &[WindowedEvent],
    node_id: &str,
    span: RenderSpan,
) -> Vec<(u64, bool, u8, f32, f64)> {
    let mut raw_evs: Vec<(u64, bool, u8, f32, f64)> = Vec::new();
    for ev in all_events {
        if ev.target.node != node_id {
            continue;
        }
        match &ev.kind {
            EventKind::Note {
                pitch_hz, velocity, ..
            } => {
                let midi = if *pitch_hz > 0.0 {
                    (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                        .round()
                        .clamp(0.0, 127.0) as u8
                } else {
                    60
                };
                let vel = velocity.to_f32().unwrap_or(0.7).clamp(0.0, 1.0);
                if ev.on_frame >= span.start && ev.on_frame < span.end {
                    raw_evs.push((ev.on_frame, true, midi, vel, *pitch_hz));
                    if let Some(off) = ev.off_frame {
                        if off >= ev.on_frame && off < span.end {
                            raw_evs.push((off, false, midi, 0.0, *pitch_hz));
                        }
                    }
                } else if ev.on_frame < span.start
                    && ev.off_frame.is_none_or(|off| off > span.start)
                {
                    // Sustained note entering `span` across `span.start`.
                    raw_evs.push((span.start, true, midi, vel, *pitch_hz));
                    if let Some(off) = ev.off_frame {
                        if off < span.end {
                            raw_evs.push((off, false, midi, 0.0, *pitch_hz));
                        }
                    }
                }
            }
            EventKind::Hit { key, velocity } => {
                if ev.on_frame >= span.start && ev.on_frame < span.end {
                    let midi = hit_key_to_midi(key);
                    let pitch_hz = 440.0 * 2.0_f64.powf((f64::from(midi) - 69.0) / 12.0);
                    let vel = velocity.to_f32().unwrap_or(0.7).clamp(0.0, 1.0);
                    raw_evs.push((ev.on_frame, true, midi, vel, pitch_hz));
                    if ev.on_frame + 1 < span.end {
                        raw_evs.push((ev.on_frame + 1, false, midi, 0.0, pitch_hz));
                    }
                }
            }
            EventKind::Message { .. } => {}
        }
    }
    raw_evs
}

/// Find all upstream node IDs that feed `target_node` through `connections`.
fn upstream_nodes_of(plan_json: &Value, target_node: &str) -> BTreeSet<String> {
    let mut upstream = BTreeSet::new();
    let Some(conns) = plan_json.get("connections").and_then(|v| v.as_array()) else {
        return upstream;
    };
    let mut queue = VecDeque::from([target_node.to_owned()]);
    let mut visited = BTreeSet::from([target_node.to_owned()]);
    while let Some(cur) = queue.pop_front() {
        for conn in conns {
            if conn.pointer("/to/node").and_then(|v| v.as_str()) == Some(cur.as_str()) {
                if let Some(from_node) = conn.pointer("/from/node").and_then(|v| v.as_str()) {
                    if visited.insert(from_node.to_owned()) {
                        upstream.insert(from_node.to_owned());
                        queue.push_back(from_node.to_owned());
                    }
                }
            }
        }
    }
    upstream
}

/// Retarget a compiled `PlanArtifact` so `output.output` taps `node_id:out`
/// with `channels`, allowing `DspEngine::render_chunk_with_host` to render
/// upstream hosted instruments and inserts into `node_id:out`.
fn retarget_plan_output(
    plan_json: &Value,
    node_id: &str,
    channels: usize,
    limits: &PlanLimits,
) -> Result<PlanArtifact, String> {
    let mut cloned = plan_json.clone();
    let Some(output_obj) = cloned.get_mut("output").and_then(|v| v.as_object_mut()) else {
        return Err("plan JSON missing output object".into());
    };
    output_obj.insert("channels".into(), json!(channels as u8));
    output_obj.insert("output".into(), json!({ "node": node_id, "port": "out" }));
    let bytes = serde_json::to_vec(&cloned)
        .map_err(|err| format!("failed to encode retargeted freeze plan: {err}"))?;
    PlanArtifact::from_json_with_limits(&bytes, limits)
        .map_err(|err| format!("failed to validate retargeted freeze plan: {}", err.message))
}

/// Adapter that exposes only upstream hosted plugins (excluding `target_node`'s
/// own `NodeInsert` and any `MasterInsert`) while rendering upstream audio into
/// `target_node:out`.
struct UpstreamOnlyHost<'a, H: HostProcessor + ?Sized> {
    inner: &'a mut H,
    excluded_node: &'a str,
    upstream_nodes: &'a BTreeSet<String>,
}

impl<H: HostProcessor + ?Sized> HostProcessor for UpstreamOnlyHost<'_, H> {
    fn has_any_active(&self) -> bool {
        self.upstream_nodes
            .iter()
            .any(|n| self.inner.has_instrument_override(n) || self.inner.has_node_insert(n))
    }

    fn has_instrument_override(&self, node_id: &str) -> bool {
        self.upstream_nodes.contains(node_id) && self.inner.has_instrument_override(node_id)
    }

    fn has_node_insert(&self, node_id: &str) -> bool {
        node_id != self.excluded_node
            && self.upstream_nodes.contains(node_id)
            && self.inner.has_node_insert(node_id)
    }

    fn has_master_insert(&self) -> bool {
        false
    }

    fn process_instrument(
        &mut self,
        node_id: &str,
        ctx: HostBlockContext,
        events: &[HostNoteEvent],
        channels: usize,
        out: &mut [f64],
    ) {
        self.inner
            .process_instrument(node_id, ctx, events, channels, out);
    }

    fn process_node_insert(
        &mut self,
        node_id: &str,
        ctx: HostBlockContext,
        channels: usize,
        io: &mut [f64],
    ) {
        self.inner.process_node_insert(node_id, ctx, channels, io);
    }

    fn process_master_insert(&mut self, _ctx: HostBlockContext, _channels: usize, _io: &mut [f64]) {
    }

    fn reset(&mut self, sample_rate_hz: f64, max_block_frames: usize) {
        self.inner.reset(sample_rate_hz, max_block_frames);
    }
}

fn write_pcm_file(full_path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
    }
    let existed = full_path.exists();
    if let Err(err) = std::fs::write(full_path, bytes) {
        if !existed {
            let _ = std::fs::remove_file(full_path);
        }
        return Err(format!("failed to write {}: {err}", full_path.display()));
    }
    Ok(())
}

#[derive(Clone)]
pub struct FreezeOutcome {
    pub edited: EditedBundle,
    pub pcm_rel_path: String,
    pub frozen_node_id: String,
    pub frames: usize,
    pub bytes: usize,
    pub summary: String,
}

impl std::fmt::Debug for FreezeOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreezeOutcome")
            .field("pcm_rel_path", &self.pcm_rel_path)
            .field("frozen_node_id", &self.frozen_node_id)
            .field("frames", &self.frames)
            .field("bytes", &self.bytes)
            .field("summary", &self.summary)
            .finish()
    }
}

fn sanitize_ident(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, 'n');
    }
    out
}

fn update_production_deliveries(
    objects: &serde_json::Map<String, Value>,
    source_node: Option<&str>,
    include_master_role: bool,
    audio_id: &str,
    ops: &mut Vec<Operation>,
) {
    let new_ref = json!({ "t": "ref", "path": [audio_id], "port": "out" });
    for (obj_id, obj_val) in objects {
        if obj_val.get("kind").and_then(|k| k.as_str()) != Some("extension") {
            continue;
        }
        let ns = obj_val
            .pointer("/fields/namespace/v")
            .and_then(|v| v.as_str());
        if ns != Some("maac.production/1") {
            continue;
        }
        let Some(deliveries) = obj_val
            .pointer("/fields/data/fields/deliveries/fields")
            .and_then(|v| v.as_object())
        else {
            continue;
        };
        for (deliv_name, deliv_val) in deliveries {
            let Some(targets) = deliv_val
                .pointer("/fields/targets/fields")
                .and_then(|v| v.as_object())
            else {
                continue;
            };
            for (tgt_name, tgt_val) in targets {
                let role_matches = include_master_role
                    && tgt_val.pointer("/fields/role/v").and_then(|v| v.as_str()) == Some("master");
                let output_matches = source_node.is_some_and(|node_id| {
                    let out_path = tgt_val
                        .pointer("/fields/output/path")
                        .and_then(|v| v.as_array());
                    let out_port = tgt_val
                        .pointer("/fields/output/port")
                        .and_then(|v| v.as_str());
                    out_path.is_some_and(|arr| arr.len() == 1 && arr[0].as_str() == Some(node_id))
                        && out_port == Some("out")
                });
                if role_matches || output_matches {
                    ops.push(Operation::Set {
                        object: vec![obj_id.clone()],
                        field: vec![
                            "data".into(),
                            "deliveries".into(),
                            deliv_name.clone(),
                            "targets".into(),
                            tgt_name.clone(),
                            "output".into(),
                        ],
                        value: new_ref.clone(),
                        expect: None,
                        expect_absent: false,
                    });
                }
            }
        }
    }
}

fn unique_id(objects: &serde_json::Map<String, Value>, base: &str) -> String {
    if !objects.contains_key(base) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if !objects.contains_key(&cand) {
            return cand;
        }
    }
    format!("{base}_frozen")
}

/// Probe channel width of `target` without rendering the full span.
fn probe_target_channels<'a>(
    plan: &'a PlanArtifact,
    limits: &PlanLimits,
    target: &SlotTarget,
) -> Result<(usize, Option<DspEngine<'a>>), String> {
    let output = plan.output();
    match target {
        SlotTarget::MasterInsert => Ok((usize::from(output.channels), None)),
        SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) => {
            let port = PortRef {
                node: node_id.clone(),
                port: "out".into(),
            };
            let mut engine = DspEngine::new_artifact_with_limits(plan, limits)
                .map_err(|err| format!("freeze engine init failed: {err}"))?;
            let mut ch = usize::from(output.channels);
            engine
                .render_ports_span(
                    std::slice::from_ref(&port),
                    RenderSpan { start: 0, end: 1 },
                    |outs| {
                        ch = outs[0].len().max(1);
                        Ok(())
                    },
                )
                .map_err(|err| format!("freeze port probe failed: {err}"))?;
            engine.reset();
            Ok((ch, Some(engine)))
        }
    }
}

/// Offline-render a plugin-hosted target (`TrackInstrument`, `NodeInsert`, or
/// `MasterInsert`) into `frozen/<name>.pcm` under `project_root` and atomically
/// wire it into `bundle`'s entry `.maac` document via Protocol 2 editing.
#[allow(clippy::too_many_arguments)]
pub fn freeze_target_to_maac(
    bundle: &SourceBundle,
    plan: &PlanArtifact,
    limits: &PlanLimits,
    project_root: &Path,
    rack_file: &RackFile,
    catalog: &[PluginDescriptor],
    target: &SlotTarget,
    span_opt: Option<RenderSpan>,
) -> Result<FreezeOutcome, String> {
    let output = plan.output();
    let rate = output.sample_rate_hz;
    let total = output.total_frames;
    let span = span_opt
        .map(|s| RenderSpan {
            start: s.start.min(total.saturating_sub(1)),
            end: s.end.min(total),
        })
        .unwrap_or(RenderSpan {
            start: 0,
            end: total,
        });
    if span.start >= span.end {
        return Err("freeze span is empty".into());
    }

    // Verify at least one active (non-bypassed) slot targets `target` itself.
    let has_direct_slot = rack_file.slots.iter().any(|s| {
        !s.bypassed
            && match target {
                SlotTarget::TrackInstrument(node) | SlotTarget::NodeInsert(node) => {
                    matches!(&s.target, SlotTarget::TrackInstrument(n) | SlotTarget::NodeInsert(n) if n == node)
                }
                SlotTarget::MasterInsert => true,
            }
    });
    if !has_direct_slot {
        return Err("no active (non-bypassed) plugins on target to freeze".into());
    }

    // Check channel width and inline PCM budget BEFORE instantiating plugins or rendering!
    let frames = (span.end - span.start) as usize;
    let (channels, probed_engine) = probe_target_channels(plan, limits, target)?;
    let expected_bytes = frames.saturating_mul(channels).saturating_mul(4);
    check_pcm_budget(expected_bytes, rate, channels)?;

    // For a downstream `NodeInsert` (without an instrument override on `node` itself),
    // also load any active upstream hosted `TrackInstrument` / `NodeInsert` slots feeding it
    // so freezing a mix bus or effect captures upstream hosted plugin audio accurately.
    let plan_json: Option<Value> = plan
        .to_json_with_limits(limits)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let upstream_nodes = match target {
        SlotTarget::NodeInsert(node) => {
            let direct_inst = rack_file.slots.iter().any(|s| {
                !s.bypassed && matches!(&s.target, SlotTarget::TrackInstrument(n) if n == node)
            });
            if direct_inst {
                BTreeSet::new()
            } else {
                plan_json
                    .as_ref()
                    .map(|j| upstream_nodes_of(j, node))
                    .unwrap_or_default()
            }
        }
        SlotTarget::TrackInstrument(_) | SlotTarget::MasterInsert => BTreeSet::new(),
    };

    // Build an isolated offline HostRack containing slots relevant to `target` (plus upstream
    // hosted slots when freezing a downstream `NodeInsert`).
    let filtered = RackFile {
        version: rack_file.version,
        slots: rack_file
            .slots
            .iter()
            .filter(|s| {
                !s.bypassed
                    && match target {
                        SlotTarget::TrackInstrument(node) | SlotTarget::NodeInsert(node) => {
                            matches!(
                                &s.target,
                                SlotTarget::TrackInstrument(n) | SlotTarget::NodeInsert(n)
                                if n == node || upstream_nodes.contains(n)
                            )
                        }
                        SlotTarget::MasterInsert => true,
                    }
            })
            .cloned()
            .collect(),
    };

    let mut offline_rack = HostRack::new(f64::from(rate), FREEZE_CHUNK_FRAMES as usize);
    let warnings = offline_rack.load_rack_file(&filtered, catalog);
    offline_rack.set_offline_render(true);
    let target_loaded = match target {
        SlotTarget::TrackInstrument(node) => offline_rack.has_instrument_override(node),
        SlotTarget::NodeInsert(node) => {
            offline_rack.has_node_insert(node) || offline_rack.has_instrument_override(node)
        }
        SlotTarget::MasterInsert => offline_rack.has_any_active(),
    };
    if !warnings.is_empty() && (offline_rack.is_empty() || !target_loaded) {
        return Err(warnings.join("; "));
    }
    offline_rack.reset(f64::from(rate), FREEZE_CHUNK_FRAMES as usize);

    freeze_target_with_host(
        bundle,
        plan,
        plan_json.as_ref(),
        limits,
        project_root,
        &mut offline_rack,
        target,
        span,
        channels,
        probed_engine,
        &upstream_nodes,
    )
}

#[allow(clippy::too_many_arguments)]
fn freeze_target_with_host(
    bundle: &SourceBundle,
    plan: &PlanArtifact,
    plan_json: Option<&Value>,
    limits: &PlanLimits,
    project_root: &Path,
    host: &mut dyn HostProcessor,
    target: &SlotTarget,
    span: RenderSpan,
    channels: usize,
    probed_engine: Option<DspEngine<'_>>,
    upstream_nodes: &BTreeSet<String>,
) -> Result<FreezeOutcome, String> {
    let output = plan.output();
    let rate = output.sample_rate_hz;
    if span.start >= span.end {
        return Err("freeze span is empty".into());
    }
    let frames = (span.end - span.start) as usize;

    // Enforce the inline PCM budget up front before any DSP or plugin rendering.
    let expected_bytes = frames.saturating_mul(channels).saturating_mul(4);
    check_pcm_budget(expected_bytes, rate, channels)?;

    // Parse entry document early so invalid/missing targets fail before rendering.
    // Note: in MaaC 1, imported `.maac` files are strictly `library` documents;
    // all project-level `node`, `connect`, `audio`, and `project` objects live
    // in `bundle.entry`.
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

    if let SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) = target {
        if !objects.contains_key(node_id) {
            return Err(format!(
                "target node `{node_id}` is not declared in entry document `{}`",
                bundle.entry
            ));
        }
    }

    let tempo_timeline = TempoTimeline::from_plan(plan);
    let rendered_f64: Vec<f64> = match target {
        SlotTarget::MasterInsert => {
            let mut engine = DspEngine::new_artifact_with_limits(plan, limits)
                .map_err(|err| format!("freeze engine init failed: {err}"))?;
            let mut out = Vec::with_capacity(frames * channels);
            let mut pos = span.start;
            while pos < span.end {
                let end = (pos + FREEZE_CHUNK_FRAMES).min(span.end);
                let chunk = RenderSpan { start: pos, end };
                let cb = |frame: &[f64]| {
                    out.extend_from_slice(frame);
                    Ok(())
                };
                if span.start > 0 {
                    engine
                        .render_preview_chunk_with_host(chunk, host, cb)
                        .map_err(|err| format!("freeze render failed: {err}"))?;
                } else {
                    engine
                        .render_chunk_with_host(chunk, host, cb)
                        .map_err(|err| format!("freeze render failed: {err}"))?;
                }
                pos = end;
            }
            out
        }
        SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) => {
            let port = PortRef {
                node: node_id.clone(),
                port: "out".into(),
            };
            let has_inst = host.has_instrument_override(node_id);
            let mut buf: Vec<f64> = Vec::new();
            if has_inst {
                let all_events = plan
                    .query_events_score_window_with_limits(
                        &output.score_start_q,
                        &output.score_end_q,
                        limits,
                    )
                    .map_err(|err| format!("failed to query events: {}", err.message))?;
                let raw_evs = collect_span_note_events(&all_events, node_id, span);

                buf.resize(frames * channels, 0.0);
                let mut pos = span.start;
                while pos < span.end {
                    let end = (pos + FREEZE_CHUNK_FRAMES).min(span.end);
                    let fcount = (end - pos) as usize;
                    let mut block_evs: Vec<HostNoteEvent> = raw_evs
                        .iter()
                        .filter(|(f, ..)| *f >= pos && *f < end)
                        .map(|&(f, is_on, midi, vel, hz)| HostNoteEvent {
                            frame_offset: (f - pos) as usize,
                            is_note_on: is_on,
                            midi_note: midi,
                            velocity: vel,
                            pitch_hz: hz,
                        })
                        .collect();
                    block_evs.sort_by_key(|e| (e.frame_offset, e.is_note_on));
                    let ctx = HostBlockContext {
                        start_frame: pos,
                        frames: fcount,
                        sample_rate_hz: f64::from(rate),
                        tempo_bpm: tempo_timeline.bpm_at_frame(pos),
                    };
                    let start_idx = (pos - span.start) as usize * channels;
                    let slice = &mut buf[start_idx..start_idx + fcount * channels];
                    host.process_instrument(node_id, ctx, &block_evs, channels, slice);
                    if host.has_node_insert(node_id) {
                        host.process_node_insert(node_id, ctx, channels, slice);
                    }
                    pos = end;
                }
            } else {
                let upstream_has_hosted = upstream_nodes
                    .iter()
                    .any(|n| host.has_instrument_override(n) || host.has_node_insert(n));
                if upstream_has_hosted {
                    let owned_json;
                    let json_ref = match plan_json {
                        Some(j) => j,
                        None => {
                            let bytes = plan
                                .to_json_with_limits(limits)
                                .map_err(|err| format!("freeze plan serialize failed: {err}"))?;
                            owned_json = serde_json::from_slice(&bytes)
                                .map_err(|err| format!("freeze plan JSON parse failed: {err}"))?;
                            &owned_json
                        }
                    };
                    let retargeted_plan =
                        retarget_plan_output(json_ref, node_id, channels, limits)?;
                    let mut up_engine =
                        DspEngine::new_artifact_with_limits(&retargeted_plan, limits)
                            .map_err(|err| format!("freeze upstream engine init failed: {err}"))?;
                    let mut upstream_host = UpstreamOnlyHost {
                        inner: host,
                        excluded_node: node_id,
                        upstream_nodes,
                    };
                    buf.reserve(frames * channels);
                    let mut pos = span.start;
                    while pos < span.end {
                        let end = (pos + FREEZE_CHUNK_FRAMES).min(span.end);
                        let chunk = RenderSpan { start: pos, end };
                        let cb = |frame: &[f64]| {
                            buf.extend_from_slice(frame);
                            Ok(())
                        };
                        if span.start > 0 {
                            up_engine
                                .render_preview_chunk_with_host(chunk, &mut upstream_host, cb)
                                .map_err(|err| format!("freeze upstream render failed: {err}"))?;
                        } else {
                            up_engine
                                .render_chunk_with_host(chunk, &mut upstream_host, cb)
                                .map_err(|err| format!("freeze upstream render failed: {err}"))?;
                        }
                        pos = end;
                    }
                } else {
                    let mut engine = match probed_engine {
                        Some(e) => e,
                        None => DspEngine::new_artifact_with_limits(plan, limits)
                            .map_err(|err| format!("freeze engine init failed: {err}"))?,
                    };
                    buf.reserve(frames * channels);
                    engine
                        .render_ports_span(std::slice::from_ref(&port), span, |outs| {
                            buf.extend_from_slice(&outs[0]);
                            Ok(())
                        })
                        .map_err(|err| format!("freeze node capture failed: {err}"))?;
                }
                let mut pos = span.start;
                while pos < span.end {
                    let end = (pos + FREEZE_CHUNK_FRAMES).min(span.end);
                    let fcount = (end - pos) as usize;
                    let ctx = HostBlockContext {
                        start_frame: pos,
                        frames: fcount,
                        sample_rate_hz: f64::from(rate),
                        tempo_bpm: tempo_timeline.bpm_at_frame(pos),
                    };
                    let start_idx = (pos - span.start) as usize * channels;
                    let slice = &mut buf[start_idx..start_idx + fcount * channels];
                    host.process_node_insert(node_id, ctx, channels, slice);
                    pos = end;
                }
            }
            buf
        }
    };

    // Encode as exact `pcm_f32le_interleaved/1`.
    let mut pcm_bytes = Vec::with_capacity(rendered_f64.len() * 4);
    for &sample in &rendered_f64 {
        let finite = if sample.is_finite() {
            sample as f32
        } else {
            0.0
        };
        pcm_bytes.extend_from_slice(&finite.to_le_bytes());
    }
    check_pcm_budget(pcm_bytes.len(), rate, channels)?;

    let digest = sha256_digest(&pcm_bytes);
    let short_hash = digest
        .strip_prefix("sha256:")
        .unwrap_or(&digest)
        .chars()
        .take(8)
        .collect::<String>();
    let target_label = match target {
        SlotTarget::TrackInstrument(n) | SlotTarget::NodeInsert(n) => sanitize_ident(n),
        SlotTarget::MasterInsert => "master".into(),
    };
    let rel_path = format!("frozen/{target_label}_{short_hash}.pcm");
    let full_path = project_root.join(&rel_path);
    let pcm_len = pcm_bytes.len();

    // Atomically validate & edit the `.maac` entry document in memory BEFORE
    // writing `.pcm` to disk so failed transactions never leave orphan files.
    let mut staged_bundle = bundle.clone();
    staged_bundle.assets.insert(rel_path.clone(), pcm_bytes);

    let asset_id = unique_id(&objects, &format!("frozen_{target_label}_pcm"));
    let audio_id = unique_id(&objects, &format!("frozen_{target_label}"));

    let asset_obj = json!({
        "kind": "asset",
        "fields": {
            "kind": { "t": "symbol", "v": "audio" },
            "path": { "t": "string", "v": rel_path },
            "hash": { "t": "string", "v": digest },
            "format": { "t": "string", "v": "pcm_f32le_interleaved/1" },
            "rate": { "t": "quantity", "n": rate.to_string(), "d": "1", "u": "Hz" },
            "channels": { "t": "number", "n": channels.to_string(), "d": "1" },
            "frames": { "t": "number", "n": frames.to_string(), "d": "1" }
        },
        "children": {}
    });

    let at_val = if span.start == 0 {
        json!({ "t": "quantity", "n": "0", "d": "1", "u": "s" })
    } else {
        json!({
            "t": "quantity",
            "n": span.start.to_string(),
            "d": rate.to_string(),
            "u": "s"
        })
    };
    let owning_track_id = match target {
        SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) => objects
            .iter()
            .find(|(_, v)| {
                v.get("kind").and_then(|k| k.as_str()) == Some("track")
                    && v.pointer("/fields/target/path")
                        .and_then(|p| p.as_array())
                        .is_some_and(|arr| {
                            arr.len() == 1 && arr[0].as_str() == Some(node_id.as_str())
                        })
            })
            .map(|(tid, _)| tid.clone()),
        SlotTarget::MasterInsert => None,
    };

    let mut audio_fields = serde_json::Map::new();
    audio_fields.insert(
        "asset".into(),
        json!({ "t": "ref", "path": [asset_id], "port": null }),
    );
    audio_fields.insert("at".into(), at_val);
    audio_fields.insert(
        "source".into(),
        json!({
            "t": "list",
            "items": [
                { "t": "quantity", "n": "0", "d": "1", "u": "frame" },
                { "t": "quantity", "n": frames.to_string(), "d": "1", "u": "frame" }
            ]
        }),
    );
    audio_fields.insert("mode".into(), json!({ "t": "symbol", "v": "rate" }));
    if let Some(track_id) = owning_track_id {
        audio_fields.insert(
            "track".into(),
            json!({ "t": "ref", "path": [track_id], "port": null }),
        );
    }
    let audio_obj = json!({
        "kind": "audio",
        "fields": Value::Object(audio_fields),
        "children": {}
    });

    let mut ops = vec![
        Operation::InsertObject {
            parent: Vec::new(),
            id: asset_id.clone(),
            object_value: asset_obj,
        },
        Operation::InsertObject {
            parent: Vec::new(),
            id: audio_id.clone(),
            object_value: audio_obj,
        },
    ];

    match target {
        SlotTarget::TrackInstrument(node_id) | SlotTarget::NodeInsert(node_id) => {
            // Rewire every connection sourcing from `&<node_id>:out` to `&<audio_id>:out`.
            let mut rewired_project_output = false;
            for (obj_id, obj_val) in &objects {
                if obj_val.get("kind").and_then(|k| k.as_str()) == Some("connect") {
                    let from_path = obj_val
                        .pointer("/fields/from/path")
                        .and_then(|v| v.as_array());
                    let from_port = obj_val
                        .pointer("/fields/from/port")
                        .and_then(|v| v.as_str());
                    if from_path.is_some_and(|arr| {
                        arr.len() == 1 && arr[0].as_str() == Some(node_id.as_str())
                    }) && from_port == Some("out")
                    {
                        ops.push(Operation::Set {
                            object: vec![obj_id.clone()],
                            field: vec!["from".into()],
                            value: json!({ "t": "ref", "path": [audio_id], "port": "out" }),
                            expect: None,
                            expect_absent: false,
                        });
                    }
                } else if obj_val.get("kind").and_then(|k| k.as_str()) == Some("project") {
                    let out_path = obj_val
                        .pointer("/fields/output/path")
                        .and_then(|v| v.as_array());
                    if out_path.is_some_and(|arr| {
                        arr.len() == 1 && arr[0].as_str() == Some(node_id.as_str())
                    }) {
                        ops.push(Operation::Set {
                            object: vec![obj_id.clone()],
                            field: vec!["output".into()],
                            value: json!({ "t": "ref", "path": [audio_id], "port": "out" }),
                            expect: None,
                            expect_absent: false,
                        });
                        rewired_project_output = true;
                    }
                }
            }
            update_production_deliveries(
                &objects,
                Some(node_id.as_str()),
                rewired_project_output,
                &audio_id,
                &mut ops,
            );
        }
        SlotTarget::MasterInsert => {
            // Point `project.output` (and any `maac.production/1` master delivery target) to `&<audio_id>:out`.
            for (obj_id, obj_val) in &objects {
                if obj_val.get("kind").and_then(|k| k.as_str()) == Some("project") {
                    ops.push(Operation::Set {
                        object: vec![obj_id.clone()],
                        field: vec!["output".into()],
                        value: json!({ "t": "ref", "path": [audio_id], "port": "out" }),
                        expect: None,
                        expect_absent: false,
                    });
                }
            }
            update_production_deliveries(&objects, None, true, &audio_id, &mut ops);
        }
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(&staged_bundle, &doc, limits, None)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    // Transaction validated & compiled cleanly: now commit the `.pcm` file to disk.
    if let Some(bytes) = staged_bundle.assets.get(&rel_path) {
        write_pcm_file(&full_path, bytes)?;
    }

    staged_bundle
        .sources
        .insert(staged_bundle.entry.clone(), doc.source().to_owned());

    let secs = frames as f64 / f64::from(rate);
    let kib = pcm_len / 1024;
    let summary = format!("Froze {target_label} ({secs:.1}s, {kib} KiB) → {rel_path}");
    Ok(FreezeOutcome {
        edited: EditedBundle {
            bundle: staged_bundle,
            compiled_plan,
        },
        pcm_rel_path: rel_path,
        frozen_node_id: audio_id,
        frames,
        bytes: pcm_len,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{load_and_compile, load_from_bundle};

    struct RecordingHost {
        instrument_node: Option<String>,
        insert_node: Option<String>,
        master_insert: bool,
        recorded_tempos: Vec<(u64, f64)>,
        recorded_events: Vec<(u64, HostNoteEvent)>,
        render_calls: usize,
        instrument_level: f64,
        insert_gain: f64,
    }

    impl RecordingHost {
        fn new() -> Self {
            Self {
                instrument_node: None,
                insert_node: None,
                master_insert: false,
                recorded_tempos: Vec::new(),
                recorded_events: Vec::new(),
                render_calls: 0,
                instrument_level: 0.4,
                insert_gain: 1.0,
            }
        }
    }

    impl HostProcessor for RecordingHost {
        fn has_any_active(&self) -> bool {
            self.instrument_node.is_some() || self.insert_node.is_some() || self.master_insert
        }

        fn has_instrument_override(&self, node_id: &str) -> bool {
            self.instrument_node.as_deref() == Some(node_id)
        }

        fn has_node_insert(&self, node_id: &str) -> bool {
            self.insert_node.as_deref() == Some(node_id)
        }

        fn has_master_insert(&self) -> bool {
            self.master_insert
        }

        fn process_instrument(
            &mut self,
            _node_id: &str,
            ctx: HostBlockContext,
            events: &[HostNoteEvent],
            _channels: usize,
            out: &mut [f64],
        ) {
            self.render_calls += 1;
            self.recorded_tempos.push((ctx.start_frame, ctx.tempo_bpm));
            for &ev in events {
                self.recorded_events.push((ctx.start_frame, ev));
            }
            out.fill(self.instrument_level);
        }

        fn process_node_insert(
            &mut self,
            _node_id: &str,
            ctx: HostBlockContext,
            _channels: usize,
            io: &mut [f64],
        ) {
            self.render_calls += 1;
            self.recorded_tempos.push((ctx.start_frame, ctx.tempo_bpm));
            for sample in io.iter_mut() {
                *sample *= self.insert_gain;
            }
        }

        fn process_master_insert(
            &mut self,
            ctx: HostBlockContext,
            _channels: usize,
            io: &mut [f64],
        ) {
            self.render_calls += 1;
            self.recorded_tempos.push((ctx.start_frame, ctx.tempo_bpm));
            for sample in io.iter_mut() {
                *sample *= self.insert_gain;
            }
        }

        fn reset(&mut self, _sample_rate_hz: f64, _max_block_frames: usize) {}
    }

    fn compile_inline(src: &str) -> crate::project::ProjectData {
        let bundle = SourceBundle::new("song.maac", src.to_owned());
        let root = std::env::temp_dir();
        load_from_bundle(root.join("song.maac"), root, bundle).expect("compile inline song")
    }

    #[test]
    fn freeze_rejects_oversized_span_up_front_without_rendering() {
        let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&entry).expect("compile hello");
        let tmp_dir = std::env::temp_dir().join(format!(
            "maac-studio-freeze-budget-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let mut host = RecordingHost::new();
        host.instrument_node = Some("piano".into());
        // Full song of hello.maac (~14.4s stereo @ 48kHz = ~5.5 MiB >> 950 KiB budget).
        let full_span = RenderSpan {
            start: 0,
            end: data.total_frames,
        };
        let err = freeze_target_with_host(
            &data.bundle,
            &data.plan,
            data.plan_json.as_deref(),
            &data.limits,
            &tmp_dir,
            &mut host,
            &SlotTarget::TrackInstrument("piano".into()),
            full_span,
            2,
            None,
            &BTreeSet::new(),
        )
        .expect_err("oversized freeze must be rejected");
        assert!(err.contains("inline PCM budget"), "unexpected error: {err}");
        assert_eq!(
            host.render_calls, 0,
            "oversized freeze must fail before calling host render"
        );
        assert!(
            !tmp_dir.join("frozen").exists(),
            "oversized freeze must not write any files to disk"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn freeze_passes_non_120_project_tempo_and_step_changes_to_host() {
        // Tempo changes from 90 BPM at 0q to 150 BPM at 1q (at 48kHz: 1q @ 90bpm = 32_000 frames).
        let src = r#"
maac 1;
project tempo_test {
  score = [0q, 4q]; rate = 48000Hz; tail = 0s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 90bpm, step), (1q, 150bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node lead { type = "core.sine/1"; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }
connect c1 { from = &lead:out; to = &mix:in; }
track t1 { target = &lead:events; }
pattern p { length = 4q; note n1 { at = 0q; dur = 3q; pitch = A4; velocity = 0.8; } }
place pl { pattern = &p; track = &t1; at = 0q; }
"#;
        let data = compile_inline(src);
        let tmp_dir = std::env::temp_dir().join(format!(
            "maac-studio-freeze-tempo-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        // 1. TrackInstrument path: verify 90 BPM before frame 32_000 and 150 BPM at/after frame 32_000.
        let mut inst_host = RecordingHost::new();
        inst_host.instrument_node = Some("lead".into());
        let span = RenderSpan {
            start: 0,
            end: 48_000,
        };
        freeze_target_with_host(
            &data.bundle,
            &data.plan,
            data.plan_json.as_deref(),
            &data.limits,
            &tmp_dir,
            &mut inst_host,
            &SlotTarget::TrackInstrument("lead".into()),
            span,
            1,
            None,
            &BTreeSet::new(),
        )
        .expect("freeze instrument with multi-tempo");
        assert!(!inst_host.recorded_tempos.is_empty());
        assert!(
            inst_host
                .recorded_tempos
                .iter()
                .filter(|&&(f, _)| f < 32_000)
                .all(|&(_, bpm)| (bpm - 90.0).abs() < 1e-6),
            "expected 90 BPM before frame 32_000, got {:?}",
            inst_host.recorded_tempos
        );
        assert!(
            inst_host
                .recorded_tempos
                .iter()
                .any(|&(f, bpm)| f >= 32_000 && (bpm - 150.0).abs() < 1e-6),
            "expected 150 BPM at/after frame 32_000, got {:?}",
            inst_host.recorded_tempos
        );

        // 2. NodeInsert path: verify non-120 BPM tempo also reaches NodeInsert effects.
        let mut fx_host = RecordingHost::new();
        fx_host.insert_node = Some("lead".into());
        freeze_target_with_host(
            &data.bundle,
            &data.plan,
            data.plan_json.as_deref(),
            &data.limits,
            &tmp_dir,
            &mut fx_host,
            &SlotTarget::NodeInsert("lead".into()),
            span,
            1,
            None,
            &BTreeSet::new(),
        )
        .expect("freeze node insert with multi-tempo");
        assert!(fx_host
            .recorded_tempos
            .iter()
            .any(|&(f, bpm)| f < 32_000 && (bpm - 90.0).abs() < 1e-6));
        assert!(fx_host
            .recorded_tempos
            .iter()
            .any(|&(f, bpm)| f >= 32_000 && (bpm - 150.0).abs() < 1e-6));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn freeze_includes_sustained_notes_crossing_span_start() {
        // 120 BPM => 1q = 24_000 frames @ 48 kHz.
        // Note 1 (C4 = MIDI 60): 0q..1q (0..24_000) -> ends AT span.start=24_000, must NOT trigger.
        // Note 2 (E4 = MIDI 64): 0q..3q (0..72_000) -> crosses span.start=24_000 and ends at 72_000!
        // Note 3 (G4 = MIDI 67): 2q..3q (48_000..72_000) -> starts inside span [24_000, 80_000).
        let src = r#"
maac 1;
project sustain_test {
  score = [0q, 4q]; rate = 48000Hz; tail = 0s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node synth { type = "core.sine/1"; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }
connect c1 { from = &synth:out; to = &mix:in; }
track t1 { target = &synth:events; }
pattern p {
  length = 4q;
  note ended { at = 0q; dur = 1q; pitch = C4; velocity = 0.7; }
  note held  { at = 0q; dur = 3q; pitch = E4; velocity = 0.8; }
  note inner { at = 2q; dur = 1q; pitch = G4; velocity = 0.6; }
}
place pl { pattern = &p; track = &t1; at = 0q; }
"#;
        let data = compile_inline(src);
        let tmp_dir = std::env::temp_dir().join(format!(
            "maac-studio-freeze-sustain-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let mut host = RecordingHost::new();
        host.instrument_node = Some("synth".into());
        let span = RenderSpan {
            start: 24_000,
            end: 80_000,
        };
        freeze_target_with_host(
            &data.bundle,
            &data.plan,
            data.plan_json.as_deref(),
            &data.limits,
            &tmp_dir,
            &mut host,
            &SlotTarget::TrackInstrument("synth".into()),
            span,
            1,
            None,
            &BTreeSet::new(),
        )
        .expect("freeze sustained span");

        // MIDI 64 (E4) must be triggered at offset 0 of the first block (start_frame == 24_000)
        // and released at frame 72_000.
        assert!(
            host.recorded_events.iter().any(|&(block_start, ev)| {
                block_start == 24_000 && ev.frame_offset == 0 && ev.is_note_on && ev.midi_note == 64
            }),
            "expected sustained E4 (MIDI 64) clamped to span start, got {:?}",
            host.recorded_events
        );
        assert!(
            host.recorded_events.iter().any(|&(block_start, ev)| {
                block_start + ev.frame_offset as u64 == 72_000
                    && !ev.is_note_on
                    && ev.midi_note == 64
            }),
            "expected sustained E4 note-off at frame 72_000, got {:?}",
            host.recorded_events
        );
        // MIDI 60 (C4) ended at frame 24_000 and must NOT appear at all.
        assert!(
            !host
                .recorded_events
                .iter()
                .any(|&(_, ev)| ev.midi_note == 60),
            "note ending at span.start must not trigger, got {:?}",
            host.recorded_events
        );
        // MIDI 67 (G4) starts at frame 48_000 inside the span.
        assert!(host.recorded_events.iter().any(|&(block_start, ev)| {
            block_start + ev.frame_offset as u64 == 48_000 && ev.is_note_on && ev.midi_note == 67
        }));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn freeze_node_insert_on_bus_captures_upstream_hosted_instrument() {
        let src = r#"
maac 1;
project bus_test {
  score = [0q, 2q]; rate = 48000Hz; tail = 0s;
  tempo = &clock; meter = &metre; output = &bus:out;
}
tempo clock { points = [(0q, 100bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node synth { type = "core.sine/1"; }
node bus { type = "core.sum/1"; config = { channels = 1; }; }
connect c1 { from = &synth:out; to = &bus:in; }
track t1 { target = &synth:events; }
pattern p { length = 2q; note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.8; } }
place pl { pattern = &p; track = &t1; at = 0q; }
"#;
        let data = compile_inline(src);
        let tmp_dir = std::env::temp_dir().join(format!(
            "maac-studio-freeze-upstream-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let mut host = RecordingHost::new();
        host.instrument_node = Some("synth".into());
        host.insert_node = Some("bus".into());
        host.instrument_level = 0.25;
        host.insert_gain = 2.0;

        let upstream = upstream_nodes_of(data.plan_json.as_deref().unwrap(), "bus");
        assert!(upstream.contains("synth"));

        let outcome = freeze_target_with_host(
            &data.bundle,
            &data.plan,
            data.plan_json.as_deref(),
            &data.limits,
            &tmp_dir,
            &mut host,
            &SlotTarget::NodeInsert("bus".into()),
            RenderSpan {
                start: 0,
                end: 1_024,
            },
            1,
            None,
            &upstream,
        )
        .expect("freeze bus with upstream hosted instrument");

        let pcm = std::fs::read(tmp_dir.join(&outcome.pcm_rel_path)).expect("read frozen pcm");
        let first_sample = f32::from_le_bytes([pcm[0], pcm[1], pcm[2], pcm[3]]);
        assert!(
            (first_sample - 0.5).abs() < 1e-4,
            "expected upstream 0.25 * bus insert 2.0 = 0.5, got {first_sample}"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn failed_freeze_transaction_leaves_zero_orphan_pcm_files() {
        // Score is [0q, 1q] (24_000 frames @ 120 BPM) with 1s tail (48_000 frames => total 72_000).
        // Freezing a span starting inside the tail (start = 30_000 >= score_end = 24_000) causes
        // Protocol-2 compile validation (`doc.apply`) to reject `audio.at` with `E_INTERVAL`.
        let src = r#"
maac 1;
project fail_tx_test {
  score = [0q, 1q]; rate = 48000Hz; tail = 1s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node lead { type = "core.sine/1"; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }
connect c1 { from = &lead:out; to = &mix:in; }
track t1 { target = &lead:events; }
pattern p { length = 1q; note n1 { at = 0q; dur = 1q; pitch = A4; velocity = 0.8; } }
place pl { pattern = &p; track = &t1; at = 0q; }
"#;
        let data = compile_inline(src);
        let tmp_dir = std::env::temp_dir().join(format!(
            "maac-studio-freeze-orphan-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        let mut host = RecordingHost::new();
        host.instrument_node = Some("lead".into());
        let res = freeze_target_with_host(
            &data.bundle,
            &data.plan,
            data.plan_json.as_deref(),
            &data.limits,
            &tmp_dir,
            &mut host,
            &SlotTarget::TrackInstrument("lead".into()),
            RenderSpan {
                start: 30_000,
                end: 34_096,
            },
            1,
            None,
            &BTreeSet::new(),
        );
        assert!(res.is_err(), "freeze starting past score end must fail");
        let frozen_dir = tmp_dir.join("frozen");
        let orphan_count = if frozen_dir.exists() {
            std::fs::read_dir(&frozen_dir).unwrap().count()
        } else {
            0
        };
        assert_eq!(
            orphan_count, 0,
            "failed freeze transaction must leave zero orphan .pcm files on disk"
        );
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn freezes_au_delay_on_hello_into_valid_pure_maac_bundle() {
        let entry = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&entry).expect("compile hello");
        let catalog = crate::plugins::scan_installed_plugins();
        let delay = catalog
            .iter()
            .find(|p| p.name.contains("AUDelay"))
            .expect("Apple AUDelay");

        let mut rack = HostRack::new(f64::from(data.sample_rate_hz), 512);
        rack.add_slot(SlotTarget::NodeInsert("piano".into()), delay)
            .expect("add AUDelay to piano");
        let rack_file = rack.to_rack_file();

        let tmp_dir =
            std::env::temp_dir().join(format!("maac-studio-freeze-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).unwrap();

        // Freeze 2 seconds (96,000 frames stereo f32 = 768 KiB < 4 MiB).
        let outcome = freeze_target_to_maac(
            &data.bundle,
            &data.plan,
            &data.limits,
            &tmp_dir,
            &rack_file,
            &catalog,
            &SlotTarget::NodeInsert("piano".into()),
            Some(RenderSpan {
                start: 0,
                end: 96_000,
            }),
        )
        .expect("freeze piano + AUDelay to pure .maac");

        assert!(outcome.edited.compiled_plan.is_some());
        assert!(tmp_dir.join(&outcome.pcm_rel_path).is_file());
        assert!(outcome.frames == 96_000);
        // Verify pure MaaC compiler compiles the frozen bundle independently without any plugin host!
        let pure_plan = maac::compiler::compile_bundle_artifact_with_limits(
            &outcome.edited.bundle,
            &data.limits,
        )
        .expect("pure MaaC must compile frozen bundle without plugins");
        let mut engine = DspEngine::new_artifact_with_limits(&pure_plan, &data.limits).unwrap();
        let mut peak = 0.0_f64;
        engine
            .render_span(
                RenderSpan {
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
        assert!(peak > 1e-4, "expected audible frozen piano stem");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
}
