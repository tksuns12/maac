//! Pure-Rust Format 1 Standard MIDI File (`.mid`) export from a compiled
//! [`PlanArtifact`], including sampled tempo ramps, track-level and per-note
//! MIDI expression curves (`CC1` Dynamics, `CC11` Expression, `CC74` Brightness,
//! 14-bit Pitch Bend), slur legato handoff, and same-pitch re-articulation gaps.
//!
//! Strictly offline with zero external dependencies and zero changes to MaaC's
//! deterministic DSP renderer.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use num_traits::ToPrimitive;
use serde::Serialize;

use crate::articulation::{
    resolve_articulation_switches, ArticulationMap, ArticulationNoteInput, ArticulationTrigger,
    ResolvedArticulationSwitch, SourceLabelIndex, TrackArticulationBinding,
};
use crate::interchange::MAX_LOSS_ENTRIES;
use crate::plan::{EventKind, ExpressionClock, Interpolation, PlanLimits, Rational};
use crate::plan_artifact::PlanArtifact;
use crate::syntax::{parse, ValueKind};

pub const SMF_TPQ: u16 = 480;
pub const CC_DYNAMICS: u8 = 1;
pub const CC_EXPRESSION: u8 = 11;
pub const CC_TIMBRE: u8 = 74;

const EXPR_STEP_Q: f64 = 1.0 / 16.0;
const REARTIC_GAP_Q: f64 = 1.0 / 32.0;
const SLUR_OVERLAP_Q: f64 = 0.015;
const PITCH_BEND_RANGE_CENTS: f64 = 200.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MidiControlKind {
    /// Standard 7-bit MIDI Control Change (`cc`: `0..=127`, `value`: `0.0..=1.0`).
    Cc { cc: u8, value: f32 },
    /// 14-bit MIDI Pitch Bend normalized to `0.0..=1.0` (`0.5` = center / 0 cents,
    /// using standard ±2 semitones / ±200 cents bend range).
    PitchBend { value: f32 },
}

#[derive(Clone, Debug)]
pub struct MidiExportOptions {
    pub title: String,
    pub meter_num: u32,
    pub meter_den: u32,
    pub include_expression: bool,
    /// Optional list of target node / track names to include (`None` = all tracks).
    pub tracks: Option<Vec<String>>,
    /// Optional 0-based MIDI channel overrides (`0..=15`) keyed by track name.
    pub channel_overrides: BTreeMap<String, u8>,
    /// Optional per-track articulation / keyswitch bindings keyed by track name.
    pub articulation_bindings: BTreeMap<String, TrackArticulationBinding>,
    /// Optional custom articulation maps referenced by `articulation_bindings`.
    pub custom_articulation_maps: Vec<ArticulationMap>,
    /// Optional source `label = "..."` index extracted from the entry `.maac` source.
    pub source_labels: SourceLabelIndex,
}

impl Default for MidiExportOptions {
    fn default() -> Self {
        Self {
            title: "untitled".into(),
            meter_num: 4,
            meter_den: 4,
            include_expression: true,
            tracks: None,
            channel_overrides: BTreeMap::new(),
            articulation_bindings: BTreeMap::new(),
            custom_articulation_maps: Vec::new(),
            source_labels: SourceLabelIndex::default(),
        }
    }
}

fn is_zero(v: &usize) -> bool {
    *v == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MidiTrackSummary {
    pub name: String,
    /// 1-based MIDI channel (`1..=16`, with GM drums on channel `10`).
    pub channel: u8,
    pub is_drum: bool,
    pub note_count: usize,
    pub hit_count: usize,
    pub control_count: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub keyswitch_count: usize,
}

#[derive(Clone, Debug)]
pub struct MidiExportResult {
    pub bytes: Vec<u8>,
    pub track_count: usize,
    pub note_count: usize,
    pub hit_count: usize,
    pub control_count: usize,
    pub keyswitch_count: usize,
    pub tempo_changes: usize,
    pub include_expression: bool,
    pub interchange_losses: usize,
    pub tracks: Vec<MidiTrackSummary>,
}

#[derive(Clone, Debug)]
pub struct SplitMidiTrackResult {
    pub track: MidiTrackSummary,
    pub filename: String,
    pub bytes: Vec<u8>,
    pub tempo_changes: usize,
}

#[derive(Clone, Debug)]
struct ExtractedTrack {
    name: String,
    note_count: usize,
    hit_count: usize,
    is_drum: bool,
    default_channel: u8,
}

#[derive(Clone, Debug)]
struct ExtractedEvent {
    track_idx: usize,
    start_q: f64,
    end_q: f64,
    midi_note: u8,
    velocity: f32,
    is_hit: bool,
    hit_key: Option<String>,
    address: String,
    source_object: String,
    source_path: Vec<String>,
    is_slurred: bool,
}

#[derive(Clone, Copy, Debug)]
struct ExtractedControl {
    track_idx: usize,
    at_q: f64,
    kind: MidiControlKind,
}

struct ExtractedPlanMidi {
    tracks: Vec<ExtractedTrack>,
    events: Vec<ExtractedEvent>,
    controls: Vec<ExtractedControl>,
    tempo_points: Vec<(f64, f64)>,
    initial_bpm: f64,
}

/// Read the initial `(numerator, denominator)` time signature from a `.maac`
/// source file's `meter` declaration, if present.
pub fn read_initial_meter_from_source(src: &str) -> Option<(u32, u32)> {
    let doc = parse(src).ok()?;
    let meter_obj = doc.objects.values().find(|obj| obj.kind == "meter")?;
    let points_field = meter_obj.field("points")?;
    let ValueKind::List(items) = &points_field.value.kind else {
        return None;
    };
    let first = items.first()?;
    let ValueKind::Tuple(tuple) = &first.kind else {
        return None;
    };
    if tuple.len() < 3 {
        return None;
    }
    let num = match &tuple[1].kind {
        ValueKind::Number(r) => r.to_u32()?,
        _ => return None,
    };
    let den = match &tuple[2].kind {
        ValueKind::Number(r) => r.to_u32()?,
        _ => return None,
    };
    Some((num.clamp(1, 16), den.clamp(1, 32)))
}

/// Export a compiled [`PlanArtifact`] as a single multi-track Format 1 SMF (`.mid`).
pub fn export_plan_to_midi(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    options: &MidiExportOptions,
) -> Result<MidiExportResult, String> {
    let extracted = extract_plan_midi(plan, limits)?;
    let selected_indices = select_track_indices(&extracted.tracks, options.tracks.as_deref())?;

    let interchange_losses = if options.tracks.is_none() {
        count_interchange_losses(plan)
    } else {
        0
    };

    let selected_set: BTreeSet<usize> = selected_indices.iter().copied().collect();
    let artic_inputs: Vec<ArticulationNoteInput<'_>> = if options.articulation_bindings.is_empty() {
        Vec::new()
    } else {
        extracted
            .events
            .iter()
            .filter(|ev| !ev.is_hit && selected_set.contains(&ev.track_idx))
            .map(|ev| {
                let tr = &extracted.tracks[ev.track_idx];
                let ch0 = options
                    .channel_overrides
                    .get(&tr.name)
                    .copied()
                    .unwrap_or(tr.default_channel)
                    .min(15);
                ArticulationNoteInput {
                    track_idx: ev.track_idx,
                    track_name: tr.name.as_str(),
                    channel: ch0,
                    start_q: ev.start_q,
                    end_q: ev.end_q,
                    address: ev.address.as_str(),
                    source_object: ev.source_object.as_str(),
                    source_path: &ev.source_path,
                    is_slurred: ev.is_slurred,
                }
            })
            .collect()
    };
    let artic_switches = resolve_articulation_switches(
        &artic_inputs,
        &options.articulation_bindings,
        &options.custom_articulation_maps,
        &options.source_labels,
    );

    let mut req_tracks = Vec::new();
    let mut track_summaries = Vec::new();
    let grouped = group_tracks_for_export(
        &extracted,
        &selected_indices,
        options.include_expression,
        &artic_switches,
    );
    for bucket in grouped {
        let tr = &extracted.tracks[bucket.track_idx];
        if bucket.notes.is_empty() && bucket.hits.is_empty() {
            continue;
        }
        let ch0 = options
            .channel_overrides
            .get(&tr.name)
            .copied()
            .unwrap_or(tr.default_channel)
            .min(15);
        track_summaries.push(MidiTrackSummary {
            name: tr.name.clone(),
            channel: ch0 + 1,
            is_drum: tr.is_drum,
            note_count: bucket.notes.len(),
            hit_count: bucket.hits.len(),
            control_count: bucket.controls.len(),
            keyswitch_count: bucket.keyswitches.len(),
        });
        req_tracks.push(SmfTrack {
            name: tr.name.clone(),
            channel: Some(ch0),
            notes: bucket.notes,
            keyswitches: bucket.keyswitches,
            hits: bucket.hits,
            controls: bucket.controls,
        });
    }

    if req_tracks.is_empty() {
        return Err("no MIDI notes or drum hits found for export".into());
    }

    let title = match options.tracks.as_deref() {
        Some([single]) => format!("{} - {single}", options.title),
        _ => options.title.clone(),
    };

    let smf = encode_smf_format1(&SmfRequest {
        title,
        initial_bpm: extracted.initial_bpm,
        tempo_points: extracted.tempo_points,
        meter_num: options.meter_num.clamp(1, 16) as u8,
        meter_den_exp: meter_den_to_exp(options.meter_den),
        tracks: req_tracks,
    })?;

    Ok(MidiExportResult {
        bytes: smf.bytes,
        track_count: smf.track_count,
        note_count: smf.note_count,
        hit_count: smf.hit_count,
        control_count: smf.control_count,
        keyswitch_count: smf.keyswitch_count,
        tempo_changes: smf.tempo_changes,
        include_expression: options.include_expression,
        interchange_losses,
        tracks: track_summaries,
    })
}

/// Export each selected track of a compiled [`PlanArtifact`] as its own
/// standalone Format 1 `.mid` file (conductor track + single instrument track).
pub fn export_plan_to_split_midi(
    plan: &PlanArtifact,
    limits: &PlanLimits,
    options: &MidiExportOptions,
) -> Result<Vec<SplitMidiTrackResult>, String> {
    let extracted = extract_plan_midi(plan, limits)?;
    let selected_indices = select_track_indices(&extracted.tracks, options.tracks.as_deref())?;

    let selected_set: BTreeSet<usize> = selected_indices.iter().copied().collect();
    let artic_inputs: Vec<ArticulationNoteInput<'_>> = if options.articulation_bindings.is_empty() {
        Vec::new()
    } else {
        extracted
            .events
            .iter()
            .filter(|ev| !ev.is_hit && selected_set.contains(&ev.track_idx))
            .map(|ev| {
                let tr = &extracted.tracks[ev.track_idx];
                let ch0 = options
                    .channel_overrides
                    .get(&tr.name)
                    .copied()
                    .unwrap_or(tr.default_channel)
                    .min(15);
                ArticulationNoteInput {
                    track_idx: ev.track_idx,
                    track_name: tr.name.as_str(),
                    channel: ch0,
                    start_q: ev.start_q,
                    end_q: ev.end_q,
                    address: ev.address.as_str(),
                    source_object: ev.source_object.as_str(),
                    source_path: &ev.source_path,
                    is_slurred: ev.is_slurred,
                }
            })
            .collect()
    };
    let artic_switches = resolve_articulation_switches(
        &artic_inputs,
        &options.articulation_bindings,
        &options.custom_articulation_maps,
        &options.source_labels,
    );

    let mut results = Vec::new();
    let mut file_index = 0usize;
    let grouped = group_tracks_for_export(
        &extracted,
        &selected_indices,
        options.include_expression,
        &artic_switches,
    );
    for bucket in grouped {
        let tr = &extracted.tracks[bucket.track_idx];
        if bucket.notes.is_empty() && bucket.hits.is_empty() {
            continue;
        }
        let ch0 = options
            .channel_overrides
            .get(&tr.name)
            .copied()
            .unwrap_or(tr.default_channel)
            .min(15);

        let track_summary = MidiTrackSummary {
            name: tr.name.clone(),
            channel: ch0 + 1,
            is_drum: tr.is_drum,
            note_count: bucket.notes.len(),
            hit_count: bucket.hits.len(),
            control_count: bucket.controls.len(),
            keyswitch_count: bucket.keyswitches.len(),
        };

        let smf = encode_smf_format1(&SmfRequest {
            title: format!("{} - {}", options.title, tr.name),
            initial_bpm: extracted.initial_bpm,
            tempo_points: extracted.tempo_points.clone(),
            meter_num: options.meter_num.clamp(1, 16) as u8,
            meter_den_exp: meter_den_to_exp(options.meter_den),
            tracks: vec![SmfTrack {
                name: tr.name.clone(),
                channel: Some(ch0),
                notes: bucket.notes,
                keyswitches: bucket.keyswitches,
                hits: bucket.hits,
                controls: bucket.controls,
            }],
        })?;

        file_index += 1;
        results.push(SplitMidiTrackResult {
            track: track_summary,
            filename: format!("{file_index:02}-{}.mid", sanitize_filename_stem(&tr.name)),
            bytes: smf.bytes,
            tempo_changes: smf.tempo_changes,
        });
    }

    if results.is_empty() {
        return Err("no MIDI notes or drum hits found for export".into());
    }
    Ok(results)
}

struct GroupedTrackData {
    track_idx: usize,
    notes: Vec<SmfNote>,
    hits: Vec<SmfHit>,
    controls: Vec<SmfControl>,
    keyswitches: Vec<SmfNote>,
}

/// Group extracted events, expression controls, and articulation switches into
/// per-track buckets in a single pass (`O(E + C + S)` instead of `O(T * (E + C + S))`).
fn group_tracks_for_export(
    extracted: &ExtractedPlanMidi,
    selected_indices: &[usize],
    include_expression: bool,
    artic_switches: &[ResolvedArticulationSwitch],
) -> Vec<GroupedTrackData> {
    let mut slot_of_track: Vec<Option<usize>> = vec![None; extracted.tracks.len()];
    let mut buckets: Vec<GroupedTrackData> = Vec::with_capacity(selected_indices.len());
    for (slot, &track_idx) in selected_indices.iter().enumerate() {
        slot_of_track[track_idx] = Some(slot);
        buckets.push(GroupedTrackData {
            track_idx,
            notes: Vec::new(),
            hits: Vec::new(),
            controls: Vec::new(),
            keyswitches: Vec::new(),
        });
    }
    for ev in &extracted.events {
        let Some(slot) = slot_of_track.get(ev.track_idx).copied().flatten() else {
            continue;
        };
        if ev.is_hit {
            buckets[slot].hits.push(SmfHit {
                start_q: ev.start_q,
                key: ev.hit_key.clone().unwrap_or_else(|| "snare".into()),
                velocity: ev.velocity,
            });
        } else {
            buckets[slot].notes.push(SmfNote {
                start_q: ev.start_q,
                end_q: ev.end_q,
                midi_pitch: ev.midi_note,
                velocity: ev.velocity,
            });
        }
    }
    if include_expression {
        for c in &extracted.controls {
            let Some(slot) = slot_of_track.get(c.track_idx).copied().flatten() else {
                continue;
            };
            buckets[slot].controls.push(SmfControl {
                at_q: c.at_q,
                kind: c.kind,
            });
        }
    }
    for sw in artic_switches {
        let Some(slot) = slot_of_track.get(sw.track_idx).copied().flatten() else {
            continue;
        };
        match sw.trigger {
            ArticulationTrigger::Keyswitch { note, velocity } => {
                buckets[slot].keyswitches.push(SmfNote {
                    start_q: sw.at_q,
                    end_q: sw.end_q,
                    midi_pitch: note,
                    velocity: f32::from(velocity) / 127.0,
                });
            }
            ArticulationTrigger::Cc { cc, value } => {
                buckets[slot].controls.push(SmfControl {
                    at_q: sw.at_q,
                    kind: MidiControlKind::Cc {
                        cc,
                        value: f32::from(value) / 127.0,
                    },
                });
            }
        }
    }
    buckets
}

fn interchange_midi_pitch(hz: f64) -> Option<(u8, f64)> {
    if !hz.is_finite() || hz <= 0.0 {
        return None;
    }
    let exact = 69.0 + 12.0 * (hz / 440.0).log2();
    let nearest = exact.round();
    if !(0.0..=127.0).contains(&nearest) {
        return None;
    }
    Some((nearest as u8, (exact - nearest) * 100.0))
}

fn interchange_midi_velocity(value: &Rational) -> u8 {
    let scaled = value * num_bigint::BigInt::from(127u8);
    if scaled.numer().sign() == num_bigint::Sign::Minus {
        return 0;
    }
    let two = num_bigint::BigInt::from(2u8);
    let rounded = (scaled.numer() * &two + scaled.denom()) / (scaled.denom() * two);
    rounded.to_u8().unwrap_or(127).min(127)
}

fn interchange_valid_channel_message(bytes: &[u8]) -> bool {
    let Some(&status) = bytes.first() else {
        return false;
    };
    let expected = match status >> 4 {
        0x8 | 0x9 | 0xA | 0xB | 0xE => 3,
        0xC | 0xD => 2,
        _ => return false,
    };
    bytes.len() == expected && bytes[1..].iter().all(|value| *value < 0x80)
}

fn interchange_frame_to_tick(frame: u64, rate: u32) -> (u64, bool) {
    let scaled = u128::from(frame) * 1000;
    let rate = u128::from(rate);
    let q = scaled / rate;
    let r = scaled % rate;
    let rounded = if r * 2 >= rate { q + 1 } else { q };
    (u64::try_from(rounded).unwrap_or(u64::MAX), r != 0)
}

/// Count MIDI 1.0 interchange losses matching `interchange::export_midi1_smf`
/// without validating, allocating `InterchangeLoss` strings, or encoding a
/// redundant Format 0 SMF byte stream.
fn count_interchange_losses(plan: &PlanArtifact) -> usize {
    const MAX_SMF_DELTA: u64 = 0x0fff_ffff;
    if plan.validate().is_err() {
        return 0;
    }
    let view = plan.view();
    let rate = view.output.sample_rate_hz;
    let mut count = 0usize;

    let has_events = view.events().next().is_some();
    if has_events
        && view
            .tempo
            .points
            .iter()
            .any(|point| point.shape != Interpolation::Step)
    {
        count += 1;
    }
    if view.nodes.iter().any(|node| node.processor.is_transport())
        || view.audio_assets.is_some_and(|assets| !assets.is_empty())
    {
        count += 1;
    }
    if view.nodes.len() > 0 || !view.connections.is_empty() {
        count += 1;
    }
    if view.automations().next().is_some() {
        count += 1;
    }

    let mut note_intervals: HashMap<u8, Vec<(u64, u64)>> = HashMap::new();
    let mut max_tick = 0u64;
    let mut record_tick = |tick: u64| {
        if tick > max_tick {
            max_tick = tick;
        }
    };

    for event in view.events() {
        let (on_tick, on_loss) = interchange_frame_to_tick(event.on_frame, rate);
        let mut timing_loss = on_loss;
        match event.kind {
            EventKind::Note {
                pitch_hz,
                velocity,
                pitch_expression,
                gain_expression,
                timbre_expression,
                pressure_expression,
            } => {
                let Some((key, cents)) = interchange_midi_pitch(*pitch_hz) else {
                    count += 1;
                    if count > MAX_LOSS_ENTRIES {
                        return 0;
                    }
                    continue;
                };
                if cents.abs() > 1e-7 {
                    count += 1;
                }
                if pitch_expression.is_some()
                    || gain_expression.is_some()
                    || timbre_expression.is_some()
                    || pressure_expression.is_some()
                {
                    count += 1;
                }
                if event.join.is_some() {
                    count += 1;
                }
                let Some(off_frame) = event.off_frame else {
                    return 0;
                };
                let (off_tick, off_loss) = interchange_frame_to_tick(off_frame, rate);
                timing_loss |= off_loss;
                if interchange_midi_velocity(velocity) == 0 {
                    count += 1;
                    if count > MAX_LOSS_ENTRIES {
                        return 0;
                    }
                    continue;
                }
                record_tick(on_tick);
                record_tick(off_tick);
                note_intervals
                    .entry(key)
                    .or_default()
                    .push((event.on_frame, off_frame));
            }
            EventKind::Hit { .. } => {
                count += 1;
            }
            EventKind::Message { protocol, bytes } => {
                if protocol == "midi1" && interchange_valid_channel_message(bytes) {
                    record_tick(on_tick);
                } else {
                    count += 1;
                }
            }
        }
        if timing_loss {
            count += 1;
        }
        if count > MAX_LOSS_ENTRIES {
            return 0;
        }
    }

    if max_tick > MAX_SMF_DELTA {
        let mut ticks = Vec::new();
        for event in view.events() {
            let (on_tick, _) = interchange_frame_to_tick(event.on_frame, rate);
            match event.kind {
                EventKind::Note {
                    pitch_hz, velocity, ..
                } => {
                    if interchange_midi_pitch(*pitch_hz).is_none()
                        || interchange_midi_velocity(velocity) == 0
                    {
                        continue;
                    }
                    let Some(off_frame) = event.off_frame else {
                        return 0;
                    };
                    let (off_tick, _) = interchange_frame_to_tick(off_frame, rate);
                    ticks.push(on_tick);
                    ticks.push(off_tick);
                }
                EventKind::Message { protocol, bytes }
                    if protocol == "midi1" && interchange_valid_channel_message(bytes) =>
                {
                    ticks.push(on_tick);
                }
                _ => {}
            }
        }
        ticks.sort_unstable();
        let mut last = 0u64;
        for tick in ticks {
            if tick.saturating_sub(last) > MAX_SMF_DELTA {
                return 0;
            }
            last = tick;
        }
    }

    for intervals in note_intervals.values_mut() {
        intervals.sort_unstable();
        let mut active_ends: Vec<u64> = Vec::new();
        for &(on, off) in intervals.iter() {
            active_ends.retain(|&prior_off| prior_off > on);
            count += active_ends.len();
            if count > MAX_LOSS_ENTRIES {
                return 0;
            }
            active_ends.push(off);
        }
    }

    count
}

fn select_track_indices(
    tracks: &[ExtractedTrack],
    filter: Option<&[String]>,
) -> Result<Vec<usize>, String> {
    let Some(wanted) = filter else {
        return Ok((0..tracks.len()).collect());
    };
    if wanted.is_empty() {
        return Ok((0..tracks.len()).collect());
    }
    let available: BTreeSet<&str> = tracks.iter().map(|t| t.name.as_str()).collect();
    for name in wanted {
        if !available.contains(name.as_str()) {
            let names: Vec<&str> = tracks.iter().map(|t| t.name.as_str()).collect();
            return Err(format!(
                "track `{name}` not found in score (available tracks: {})",
                if names.is_empty() {
                    "none".into()
                } else {
                    names.join(", ")
                }
            ));
        }
    }
    let wanted_set: BTreeSet<&str> = wanted.iter().map(|s| s.as_str()).collect();
    Ok(tracks
        .iter()
        .enumerate()
        .filter_map(|(i, t)| wanted_set.contains(t.name.as_str()).then_some(i))
        .collect())
}

fn meter_den_to_exp(meter_den: u32) -> u8 {
    match meter_den {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        16 => 4,
        32 => 5,
        _ => 2,
    }
}

fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "track".into()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn eval_piecewise_f64(points: &[(f64, f64, Interpolation)], coord: f64) -> f64 {
    if points.is_empty() {
        return 0.0;
    }
    if coord <= points[0].0 {
        return points[0].1;
    }
    for pair in points.windows(2) {
        let (x0, y0, shape) = pair[0];
        let (x1, y1, _) = pair[1];
        if coord <= x1 {
            if shape == Interpolation::Step || x1 <= x0 {
                return y0;
            }
            let t = ((coord - x0) / (x1 - x0)).clamp(0.0, 1.0);
            if shape == Interpolation::Exponential && y0 > 1e-6 && y1 > 1e-6 {
                return y0 * (y1 / y0).powf(t);
            }
            return y0 + t * (y1 - y0);
        }
    }
    points.last().map(|p| p.1).unwrap_or(0.0)
}

fn expression_coord(clock: ExpressionClock, frac: f64, dur_q: f64, dur_seconds: f64) -> f64 {
    match clock {
        ExpressionClock::Normalized => frac.clamp(0.0, 1.0),
        ExpressionClock::Score => frac.clamp(0.0, 1.0) * dur_q.max(0.0),
        ExpressionClock::Seconds => frac.clamp(0.0, 1.0) * dur_seconds.max(0.0),
    }
}

fn extract_sampled_tempo_points(plan: &PlanArtifact, score_end_q: f64) -> Vec<(f64, f64)> {
    let raw: Vec<(f64, f64, Interpolation)> = plan
        .tempo()
        .points
        .iter()
        .filter_map(|pt| {
            let q = pt.q.to_f64()?.max(0.0);
            let bpm = pt.bpm.to_f64()?;
            (bpm.is_finite() && bpm > 1.0).then_some((q, bpm, pt.shape))
        })
        .collect();
    if raw.is_empty() {
        return vec![(0.0, 120.0)];
    }

    let mut out: Vec<(f64, f64)> = Vec::new();
    for (idx, &(q0, bpm0, shape)) in raw.iter().enumerate() {
        let followed_by_jump = raw
            .get(idx + 1)
            .is_some_and(|&(next_q, _, _)| (next_q - q0).abs() < 1e-9);
        if !followed_by_jump {
            out.push((q0, bpm0));
        }
        if shape != Interpolation::Step {
            if let Some(&(q1, bpm1, _)) = raw.get(idx + 1) {
                let end_q = q1.min(score_end_q.max(q0));
                if end_q > q0 + 0.5 && (bpm1 - bpm0).abs() > 0.05 {
                    let steps = ((end_q - q0) / 0.5).floor() as usize;
                    for s in 1..steps {
                        let q = q0 + (s as f64) * 0.5;
                        let t = ((q - q0) / (q1 - q0)).clamp(0.0, 1.0);
                        let bpm = bpm0 + t * (bpm1 - bpm0);
                        out.push((q, bpm));
                    }
                }
            }
        }
    }
    out
}

fn eval_tempo_at_q(pts: &[(f64, f64, Interpolation)], q: f64) -> f64 {
    if pts.is_empty() {
        return 120.0;
    }
    if q < pts[0].0 {
        return pts[0].1.clamp(20.0, 360.0);
    }
    for pair in pts.windows(2) {
        let (x0, y0, shape) = pair[0];
        let (x1, y1, _) = pair[1];
        if x1 <= x0 {
            continue;
        }
        if q < x1 {
            let bpm = if shape == Interpolation::Step {
                y0
            } else {
                let t = ((q - x0) / (x1 - x0)).clamp(0.0, 1.0);
                y0 + t * (y1 - y0)
            };
            return bpm.clamp(20.0, 360.0);
        }
    }
    pts.last().map(|p| p.1).unwrap_or(120.0).clamp(20.0, 360.0)
}

fn extract_plan_midi(
    plan: &PlanArtifact,
    limits: &PlanLimits,
) -> Result<ExtractedPlanMidi, String> {
    let output = plan.output();
    let sample_rate_hz = output.sample_rate_hz.max(1);
    let total_frames = output.total_frames;
    let score_end_q = output.score_end_q.to_f64().unwrap_or(16.0).max(0.0);
    let raw_tempo_points: Vec<(f64, f64, Interpolation)> = plan
        .tempo()
        .points
        .iter()
        .filter_map(|pt| Some((pt.q.to_f64()?, pt.bpm.to_f64()?, pt.shape)))
        .collect();
    let tempo_points = extract_sampled_tempo_points(plan, score_end_q);
    let initial_bpm = tempo_points
        .first()
        .map(|p| p.1)
        .unwrap_or(120.0)
        .clamp(20.0, 360.0);
    let joins = plan.note_joins();

    let raw_events = plan
        .query_events_score_window_with_limits(&output.score_start_q, &output.score_end_q, limits)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut track_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut tracks: Vec<ExtractedTrack> = Vec::new();
    let mut events: Vec<ExtractedEvent> = Vec::new();

    type ExprCurve = (ExpressionClock, Vec<(f64, f64, Interpolation)>);

    struct NoteExprMeta {
        address: String,
        track_idx: usize,
        midi_note: u8,
        start_q: f64,
        end_q: f64,
        dur_seconds: f64,
        velocity: f32,
        pressure: Option<ExprCurve>,
        gain: Option<ExprCurve>,
        timbre: Option<ExprCurve>,
        pitch: Option<ExprCurve>,
    }

    let mut note_meta: Vec<NoteExprMeta> = Vec::new();
    let mut addr_to_pitch: BTreeMap<String, (usize, u8, usize)> = BTreeMap::new();

    for ev in raw_events {
        let name = ev.target.node.clone();
        let track_idx = match track_map.get(&name) {
            Some(&idx) => idx,
            None => {
                let idx = tracks.len();
                track_map.insert(name.clone(), idx);
                tracks.push(ExtractedTrack {
                    name: name.clone(),
                    note_count: 0,
                    hit_count: 0,
                    is_drum: false,
                    default_channel: 0,
                });
                idx
            }
        };

        let start_q = ev.score_on_q.to_f64().unwrap_or(0.0).max(0.0);

        match ev.kind {
            EventKind::Note {
                pitch_hz,
                pitch_expression,
                gain_expression,
                timbre_expression,
                pressure_expression,
                velocity,
            } => {
                let midi = if pitch_hz > 0.0 {
                    (69.0 + 12.0 * (pitch_hz / 440.0).log2())
                        .round()
                        .clamp(0.0, 127.0) as u8
                } else {
                    60
                };
                let end_q = ev
                    .score_off_q
                    .and_then(|r| r.to_f64())
                    .unwrap_or(start_q + 0.5)
                    .max(start_q + 1.0 / 48.0);
                let off_frame = ev
                    .off_frame
                    .unwrap_or_else(|| ev.on_frame.saturating_add(u64::from(sample_rate_hz) / 8))
                    .min(total_frames)
                    .max(ev.on_frame + 1);
                let dur_seconds =
                    (off_frame.saturating_sub(ev.on_frame) as f64) / f64::from(sample_rate_hz);
                let vel = velocity.to_f32().unwrap_or(0.72).clamp(0.05, 1.0);
                tracks[track_idx].note_count += 1;
                let event_idx = events.len();
                events.push(ExtractedEvent {
                    track_idx,
                    start_q,
                    end_q,
                    midi_note: midi,
                    velocity: vel,
                    is_hit: false,
                    hit_key: None,
                    address: ev.address.clone(),
                    source_object: ev.source.object.clone(),
                    source_path: ev.source.path.clone(),
                    is_slurred: false,
                });
                addr_to_pitch.insert(ev.address.clone(), (track_idx, midi, event_idx));

                let pressure = pressure_expression.map(|pe| {
                    let pts = pe
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.value.to_f64()?, p.shape)))
                        .collect();
                    (pe.clock, pts)
                });
                let gain = gain_expression.map(|ge| {
                    let pts = ge
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.gain.to_f64()?, p.shape)))
                        .collect();
                    (ge.clock, pts)
                });
                let timbre = timbre_expression.map(|te| {
                    let pts = te
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.value.to_f64()?, p.shape)))
                        .collect();
                    (te.clock, pts)
                });
                let pitch = pitch_expression.map(|pe| {
                    let pts = pe
                        .points
                        .iter()
                        .filter_map(|p| Some((p.position.to_f64()?, p.cents.to_f64()?, p.shape)))
                        .collect();
                    (pe.clock, pts)
                });
                note_meta.push(NoteExprMeta {
                    address: ev.address,
                    track_idx,
                    midi_note: midi,
                    start_q,
                    end_q,
                    dur_seconds,
                    velocity: vel,
                    pressure,
                    gain,
                    timbre,
                    pitch,
                });
            }
            EventKind::Hit { key, velocity } => {
                let midi = studio_drum_key_to_gm_note(&key);
                let end_q = start_q + 0.25;
                let vel = velocity.to_f32().unwrap_or(0.75).clamp(0.05, 1.0);
                tracks[track_idx].hit_count += 1;
                events.push(ExtractedEvent {
                    track_idx,
                    start_q,
                    end_q,
                    midi_note: midi,
                    velocity: vel,
                    is_hit: true,
                    hit_key: Some(key),
                    address: ev.address,
                    source_object: ev.source.object,
                    source_path: ev.source.path,
                    is_slurred: false,
                });
            }
            EventKind::Message { .. } => {}
        }
    }

    // Slur legato handoff (different pitch) and slur articulation tagging.
    for meta in &note_meta {
        if let Some(join) = joins.get(&meta.address) {
            if join.slur {
                if let Some(&(_, _, cur_ev_idx)) = addr_to_pitch.get(&meta.address) {
                    events[cur_ev_idx].is_slurred = true;
                }
                if let Some(&(prev_tr, prev_midi, prev_ev_idx)) = addr_to_pitch.get(&join.from) {
                    events[prev_ev_idx].is_slurred = true;
                    if prev_tr == meta.track_idx && prev_midi != meta.midi_note {
                        let prev = &mut events[prev_ev_idx];
                        if (meta.start_q - prev.end_q).abs() < 0.025 {
                            prev.end_q = (meta.start_q + SLUR_OVERLAP_Q)
                                .min(meta.end_q - 0.02)
                                .max(prev.end_q);
                        }
                    }
                }
            }
        }
    }

    // Same-pitch re-articulation guard.
    let mut note_indices_by_track: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (idx, ev) in events.iter().enumerate() {
        if !ev.is_hit {
            note_indices_by_track
                .entry(ev.track_idx)
                .or_default()
                .push(idx);
        }
    }
    for indices in note_indices_by_track.values_mut() {
        indices.sort_by(|&a, &b| {
            events[a]
                .start_q
                .total_cmp(&events[b].start_q)
                .then_with(|| events[a].midi_note.cmp(&events[b].midi_note))
        });
        let mut last_by_pitch: BTreeMap<u8, usize> = BTreeMap::new();
        for &cur_idx in indices.iter() {
            let pitch = events[cur_idx].midi_note;
            let cur_start = events[cur_idx].start_q;
            if let Some(&prev_idx) = last_by_pitch.get(&pitch) {
                let prev = &mut events[prev_idx];
                if prev.end_q > cur_start - REARTIC_GAP_Q {
                    prev.end_q = (cur_start - REARTIC_GAP_Q).max(prev.start_q + 0.02);
                }
            }
            last_by_pitch.insert(pitch, cur_idx);
        }
    }

    // Build per-track MIDI expression control events.
    let mut tracks_with_pressure: BTreeSet<usize> = BTreeSet::new();
    for m in &note_meta {
        if m.pressure.is_some() {
            tracks_with_pressure.insert(m.track_idx);
        }
    }

    let mut cc1_grid: BTreeMap<(usize, i64), f32> = BTreeMap::new();
    let mut cc11_grid: BTreeMap<(usize, i64), f32> = BTreeMap::new();
    let mut cc74_grid: BTreeMap<(usize, i64), f32> = BTreeMap::new();
    let mut raw_pitch_bends: Vec<(usize, f64, f32)> = Vec::new();

    for m in &note_meta {
        let dur_q = (m.end_q - m.start_q).max(0.02);
        let n_steps = ((dur_q / EXPR_STEP_Q).ceil() as usize).clamp(1, 2048);

        if let Some((clock, ref pts)) = m.pressure {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let p_val = eval_piecewise_f64(pts, coord).clamp(0.0, 1.0) as f32;
                    let cc1 = (0.14 + 0.86 * (0.25 * m.velocity + 0.75 * p_val)).clamp(0.10, 1.0);
                    let cc11 = (0.38 + 0.62 * (0.35 * m.velocity + 0.65 * p_val)).clamp(0.25, 1.0);
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    cc1_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = v.max(cc1))
                        .or_insert(cc1);
                    cc11_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = v.max(cc11))
                        .or_insert(cc11);
                }
            }
        } else if tracks_with_pressure.contains(&m.track_idx) {
            let cc1 = (0.15 + 0.85 * m.velocity).clamp(0.15, 1.0);
            let cc11 = (0.35 + 0.65 * m.velocity).clamp(0.35, 1.0);
            let bucket = (m.start_q / EXPR_STEP_Q).round() as i64;
            cc1_grid
                .entry((m.track_idx, bucket))
                .and_modify(|v| *v = v.max(cc1))
                .or_insert(cc1);
            cc11_grid
                .entry((m.track_idx, bucket))
                .and_modify(|v| *v = v.max(cc11))
                .or_insert(cc11);
        }

        if let Some((clock, ref pts)) = m.gain {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let g_val = eval_piecewise_f64(pts, coord).clamp(0.0, 1.0) as f32;
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    cc11_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = (*v * g_val).clamp(0.0, 1.0))
                        .or_insert(g_val);
                }
            }
        }

        if let Some((clock, ref pts)) = m.timbre {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let t_val = eval_piecewise_f64(pts, coord).clamp(0.0, 1.0) as f32;
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    cc74_grid
                        .entry((m.track_idx, bucket))
                        .and_modify(|v| *v = v.max(t_val))
                        .or_insert(t_val);
                }
            }
        }

        if let Some((clock, ref pts)) = m.pitch {
            if !pts.is_empty() {
                for step in 0..=n_steps {
                    let frac = (step as f64 / n_steps as f64).min(1.0);
                    let at_q = m.start_q + frac * dur_q;
                    let coord = expression_coord(clock, frac, dur_q, m.dur_seconds);
                    let cents = eval_piecewise_f64(pts, coord);
                    let bend =
                        (0.5 + cents / (2.0 * PITCH_BEND_RANGE_CENTS)).clamp(0.0, 1.0) as f32;
                    raw_pitch_bends.push((m.track_idx, at_q, bend));
                }
                raw_pitch_bends.push((m.track_idx, m.end_q, 0.5));
            }
        } else if let Some(join) = joins.get(&m.address) {
            if let Some(slide_s_rat) = &join.slide_seconds {
                let slide_s = slide_s_rat.to_f64().unwrap_or(0.0);
                if slide_s > 1e-4 {
                    if let Some(&(prev_tr, prev_midi, _)) = addr_to_pitch.get(&join.from) {
                        if prev_tr == m.track_idx && prev_midi != m.midi_note {
                            let delta_cents =
                                (f64::from(prev_midi) - f64::from(m.midi_note)) * 100.0;
                            let clamped_cents =
                                delta_cents.clamp(-PITCH_BEND_RANGE_CENTS, PITCH_BEND_RANGE_CENTS);
                            let local_bpm = eval_tempo_at_q(&raw_tempo_points, m.start_q);
                            let slide_q = (slide_s * local_bpm / 60.0).min(dur_q * 0.85).max(0.02);
                            let glide_steps =
                                ((slide_q / (EXPR_STEP_Q * 0.5)).ceil() as usize).clamp(4, 16);
                            for s in 0..=glide_steps {
                                let u = s as f64 / glide_steps as f64;
                                let cents = clamped_cents * (1.0 - u);
                                let bend = (0.5 + cents / (2.0 * PITCH_BEND_RANGE_CENTS))
                                    .clamp(0.0, 1.0)
                                    as f32;
                                raw_pitch_bends.push((m.track_idx, m.start_q + u * slide_q, bend));
                            }
                        }
                    }
                }
            }
        }
    }

    // Map score-clock node `level` / `gain` automations onto CC11 along active notes,
    // restricting each lane to its own active span (`pts.first().0..=pts.last().0`)
    // and composing with earlier lanes and per-note expression.
    type AutoCurvePoints = Vec<(f64, f64, Interpolation)>;
    let mut auto_lanes_by_target: BTreeMap<(usize, String), Vec<AutoCurvePoints>> = BTreeMap::new();
    for lane in plan.score_automations() {
        let port = lane.target.port.as_str();
        if port != "level" && port != "gain" {
            continue;
        }
        let Some(&track_idx) = track_map.get(&lane.target.node) else {
            continue;
        };
        let anchor_q = lane.anchor_q.to_f64().unwrap_or(0.0);
        let mut pts: Vec<(f64, f64, Interpolation)> = lane
            .points
            .iter()
            .filter_map(|p| Some((anchor_q + p.position.to_f64()?, p.value.to_f64()?, p.shape)))
            .collect();
        if pts.is_empty() {
            continue;
        }
        pts.sort_by(|a, b| a.0.total_cmp(&b.0));
        auto_lanes_by_target
            .entry((track_idx, port.to_owned()))
            .or_default()
            .push(pts);
    }

    for ((track_idx, _port), mut lanes) in auto_lanes_by_target {
        let Some(track_note_idxs) = note_indices_by_track.get(&track_idx) else {
            continue;
        };
        lanes.sort_by(|a, b| {
            a[0].0
                .total_cmp(&b[0].0)
                .then_with(|| a.last().unwrap().0.total_cmp(&b.last().unwrap().0))
        });
        let max_val = lanes
            .iter()
            .flat_map(|pts| pts.iter())
            .map(|p| p.1.abs())
            .fold(0.0_f64, f64::max)
            .max(1e-6);

        let mut target_cc11: BTreeMap<i64, f32> = BTreeMap::new();
        for pts in &lanes {
            let lane_start = pts[0].0;
            let lane_end = pts.last().unwrap().0;
            for &ev_idx in track_note_idxs {
                let ev = &events[ev_idx];
                let span_start = ev.start_q.max(lane_start);
                let span_end = ev.end_q.min(lane_end);
                if span_end < span_start - 1e-9 {
                    continue;
                }
                let span_dur = (span_end - span_start).max(0.0);
                let n_steps = if span_dur <= 1e-9 {
                    0
                } else {
                    ((span_dur / EXPR_STEP_Q).ceil() as usize).clamp(1, 256)
                };
                for step in 0..=n_steps {
                    let at_q = if n_steps == 0 {
                        span_start
                    } else {
                        span_start + (step as f64 / n_steps as f64) * span_dur
                    };
                    let val = eval_piecewise_f64(pts, at_q).max(0.0);
                    let norm = (val / max_val).clamp(0.0, 1.0) as f32;
                    let cc11 = (0.08 + 0.92 * norm).clamp(0.08, 1.0);
                    let bucket = (at_q / EXPR_STEP_Q).round() as i64;
                    target_cc11.insert(bucket, cc11);
                }
            }
        }

        for (bucket, cc11) in target_cc11 {
            cc11_grid
                .entry((track_idx, bucket))
                .and_modify(|v| *v = (*v * cc11).clamp(0.0, 1.0))
                .or_insert(cc11);
        }
    }

    let mut controls: Vec<ExtractedControl> = Vec::new();
    let emit_dedup_cc =
        |grid: &BTreeMap<(usize, i64), f32>, cc: u8, out: &mut Vec<ExtractedControl>| {
            let mut last_byte_by_track: BTreeMap<usize, u8> = BTreeMap::new();
            for (&(track_idx, bucket), &val) in grid {
                let byte = ((val.clamp(0.0, 1.0) * 127.0).round() as u8).min(127);
                if last_byte_by_track.get(&track_idx).copied() == Some(byte) {
                    continue;
                }
                last_byte_by_track.insert(track_idx, byte);
                out.push(ExtractedControl {
                    track_idx,
                    at_q: (bucket as f64 * EXPR_STEP_Q).max(0.0),
                    kind: MidiControlKind::Cc {
                        cc,
                        value: f32::from(byte) / 127.0,
                    },
                });
            }
        };
    emit_dedup_cc(&cc1_grid, CC_DYNAMICS, &mut controls);
    emit_dedup_cc(&cc11_grid, CC_EXPRESSION, &mut controls);
    emit_dedup_cc(&cc74_grid, CC_TIMBRE, &mut controls);

    raw_pitch_bends.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut last_pb_by_track: BTreeMap<usize, u16> = BTreeMap::new();
    for (track_idx, at_q, val) in raw_pitch_bends {
        let bend14 = ((val.clamp(0.0, 1.0) * 16_383.0).round() as u16).min(16_383);
        let is_center = bend14.abs_diff(8_192) <= 1;
        if let Some(&prev) = last_pb_by_track.get(&track_idx) {
            if prev == bend14 || (!is_center && prev.abs_diff(bend14) < 8) {
                continue;
            }
        }
        let snapped = if is_center { 8_192 } else { bend14 };
        last_pb_by_track.insert(track_idx, snapped);
        controls.push(ExtractedControl {
            track_idx,
            at_q: at_q.max(0.0),
            kind: MidiControlKind::PitchBend {
                value: if is_center {
                    0.5
                } else {
                    f32::from(snapped) / 16_383.0
                },
            },
        });
    }

    let mut next_melodic: u8 = 0;
    for tr in &mut tracks {
        tr.is_drum = tr.hit_count > 0 && tr.note_count == 0;
        if tr.is_drum {
            tr.default_channel = 9;
        } else {
            tr.default_channel = next_melodic;
            next_melodic = (next_melodic + 1) % 16;
            if next_melodic == 9 {
                next_melodic = 10;
            }
        }
    }

    events.sort_by(|a, b| {
        a.start_q
            .total_cmp(&b.start_q)
            .then_with(|| a.track_idx.cmp(&b.track_idx))
            .then_with(|| a.midi_note.cmp(&b.midi_note))
    });

    controls.sort_by(|a, b| {
        a.at_q
            .total_cmp(&b.at_q)
            .then_with(|| a.track_idx.cmp(&b.track_idx))
            .then_with(|| {
                let ord = |k: MidiControlKind| match k {
                    MidiControlKind::Cc { cc, .. } => (0u8, cc),
                    MidiControlKind::PitchBend { .. } => (1u8, 0),
                };
                ord(a.kind).cmp(&ord(b.kind))
            })
    });

    Ok(ExtractedPlanMidi {
        tracks,
        events,
        controls,
        tempo_points,
        initial_bpm,
    })
}

struct SmfNote {
    start_q: f64,
    end_q: f64,
    midi_pitch: u8,
    velocity: f32,
}

struct SmfHit {
    start_q: f64,
    key: String,
    velocity: f32,
}

struct SmfControl {
    at_q: f64,
    kind: MidiControlKind,
}

struct SmfTrack {
    name: String,
    channel: Option<u8>,
    notes: Vec<SmfNote>,
    keyswitches: Vec<SmfNote>,
    hits: Vec<SmfHit>,
    controls: Vec<SmfControl>,
}

struct SmfRequest {
    title: String,
    initial_bpm: f64,
    tempo_points: Vec<(f64, f64)>,
    meter_num: u8,
    meter_den_exp: u8,
    tracks: Vec<SmfTrack>,
}

struct SmfEncoded {
    bytes: Vec<u8>,
    track_count: usize,
    note_count: usize,
    hit_count: usize,
    control_count: usize,
    keyswitch_count: usize,
    tempo_changes: usize,
}

fn encode_smf_format1(req: &SmfRequest) -> Result<SmfEncoded, String> {
    let bpm = req.initial_bpm.clamp(20.0, 360.0);
    let us_per_quarter = ((60_000_000.0 / bpm).round() as u32).clamp(166_667, 3_000_000);
    let meter_num = req.meter_num.clamp(1, 16);
    let meter_den_exp = req.meter_den_exp.min(5);

    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let tempo_changes: usize;

    // Track 0: Conductor track
    {
        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new();
        let title_bytes = req.title.as_bytes();
        let mut name_meta = vec![0xFF, 0x03];
        write_vlq(&mut name_meta, title_bytes.len() as u64);
        name_meta.extend_from_slice(title_bytes);
        events.push((0, 0, name_meta));

        events.push((
            0,
            1,
            vec![0xFF, 0x58, 0x04, meter_num, meter_den_exp, 24, 8],
        ));

        let mut tempo_points: Vec<(u64, u32)> = Vec::new();
        for &(q, pt_bpm) in &req.tempo_points {
            if pt_bpm.is_finite() && pt_bpm > 1.0 {
                let tick = (q.max(0.0) * f64::from(SMF_TPQ)).round() as u64;
                let us = ((60_000_000.0 / pt_bpm).round() as u32).clamp(166_667, 3_000_000);
                tempo_points.push((tick, us));
            }
        }
        if tempo_points.is_empty() {
            tempo_points.push((0, us_per_quarter));
        }
        tempo_points.sort_by_key(|&(tick, _)| tick);
        let mut dedup_tempo: Vec<(u64, u32)> = Vec::with_capacity(tempo_points.len());
        for (tick, us) in tempo_points {
            if let Some(last) = dedup_tempo.last_mut() {
                if last.0 == tick {
                    last.1 = us;
                    continue;
                }
                if last.1 == us {
                    continue;
                }
            }
            dedup_tempo.push((tick, us));
        }
        tempo_changes = dedup_tempo.len();
        for (tick, us) in dedup_tempo {
            events.push((
                tick,
                2,
                vec![
                    0xFF,
                    0x51,
                    0x03,
                    ((us >> 16) & 0xFF) as u8,
                    ((us >> 8) & 0xFF) as u8,
                    (us & 0xFF) as u8,
                ],
            ));
        }
        chunks.push(encode_track_chunk(events));
    }

    let mut next_melodic_ch: u8 = 0;
    let mut exported_tracks = 0usize;
    let mut exported_notes = 0usize;
    let mut exported_hits = 0usize;
    let mut exported_controls = 0usize;
    let mut exported_keyswitches = 0usize;

    for track in &req.tracks {
        if track.notes.is_empty() && track.hits.is_empty() {
            continue;
        }
        let is_drum_track = !track.hits.is_empty() && track.notes.is_empty();
        let ch = if let Some(explicit) = track.channel {
            explicit.min(15)
        } else if is_drum_track {
            9u8
        } else {
            let assigned = next_melodic_ch;
            next_melodic_ch = (next_melodic_ch + 1) % 16;
            if next_melodic_ch == 9 {
                next_melodic_ch = 10;
            }
            assigned
        };

        let mut events: Vec<(u64, u8, Vec<u8>)> = Vec::new();
        let name_bytes = track.name.as_bytes();
        let mut name_meta = vec![0xFF, 0x03];
        write_vlq(&mut name_meta, name_bytes.len() as u64);
        name_meta.extend_from_slice(name_bytes);
        events.push((0, 0, name_meta));

        if !is_drum_track {
            let prog = guess_gm_program_from_track_name(&track.name);
            events.push((0, 1, vec![0xC0 | (ch & 0x0F), prog & 0x7F]));
        }

        for ctrl in &track.controls {
            let tick = (ctrl.at_q.max(0.0) * f64::from(SMF_TPQ)).round() as u64;
            let bytes = match ctrl.kind {
                MidiControlKind::Cc { cc, value } => {
                    let v7 = ((value.clamp(0.0, 1.0) * 127.0).round() as u8).min(127);
                    vec![0xB0 | (ch & 0x0F), cc & 0x7F, v7]
                }
                MidiControlKind::PitchBend { value } => {
                    let bend14 = ((value.clamp(0.0, 1.0) * 16_383.0).round() as u16).min(16_383);
                    let lsb = (bend14 & 0x7F) as u8;
                    let msb = ((bend14 >> 7) & 0x7F) as u8;
                    vec![0xE0 | (ch & 0x0F), lsb, msb]
                }
            };
            events.push((tick, 3, bytes));
            exported_controls += 1;
        }

        // Priority order at identical ticks:
        //   0 = Track name meta
        //   1 = Program change
        //   2 = Note Off
        //   3 = Control Change / Pitch Bend (expression & UACC CC32)
        //   4 = Keyswitch Note On (strictly before musical Note On at equal ticks)
        //   5 = Musical Note On / Drum Hit Note On
        for ks in &track.keyswitches {
            let on_q = ks.start_q.max(0.0);
            let off_q = ks.end_q.max(on_q + 0.02);
            let on_tick = (on_q * f64::from(SMF_TPQ)).round() as u64;
            let off_tick = ((off_q * f64::from(SMF_TPQ)).round() as u64).max(on_tick + 1);
            let key = ks.midi_pitch.min(127);
            let vel = ((ks.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            events.push((on_tick, 4, vec![0x90 | (ch & 0x0F), key, vel]));
            events.push((off_tick, 2, vec![0x80 | (ch & 0x0F), key, 0]));
            exported_keyswitches += 1;
        }

        for note in &track.notes {
            let on_q = note.start_q.max(0.0);
            let off_q = note.end_q.max(on_q + 0.02);
            let on_tick = (on_q * f64::from(SMF_TPQ)).round() as u64;
            let off_tick = ((off_q * f64::from(SMF_TPQ)).round() as u64).max(on_tick + 1);
            let key = note.midi_pitch.min(127);
            let vel = ((note.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            events.push((on_tick, 5, vec![0x90 | (ch & 0x0F), key, vel]));
            events.push((off_tick, 2, vec![0x80 | (ch & 0x0F), key, 0]));
            exported_notes += 1;
        }

        for hit in &track.hits {
            let on_q = hit.start_q.max(0.0);
            let on_tick = (on_q * f64::from(SMF_TPQ)).round() as u64;
            let off_tick = on_tick + (u64::from(SMF_TPQ) / 4).max(1);
            let key = studio_drum_key_to_gm_note(&hit.key);
            let vel = ((hit.velocity.clamp(0.01, 1.0) * 127.0).round() as u8).clamp(1, 127);
            let drum_ch = track.channel.unwrap_or(9).min(15);
            events.push((on_tick, 5, vec![0x90 | drum_ch, key, vel]));
            events.push((off_tick, 2, vec![0x80 | drum_ch, key, 0]));
            exported_hits += 1;
        }

        chunks.push(encode_track_chunk(events));
        exported_tracks += 1;
    }

    let ntrks = u16::try_from(chunks.len())
        .map_err(|_| "project has too many tracks for SMF header".to_string())?;
    let mut out = Vec::new();
    out.extend_from_slice(b"MThd");
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&ntrks.to_be_bytes());
    out.extend_from_slice(&SMF_TPQ.to_be_bytes());
    for chunk in chunks {
        out.extend_from_slice(&chunk);
    }

    Ok(SmfEncoded {
        bytes: out,
        track_count: exported_tracks,
        note_count: exported_notes,
        hit_count: exported_hits,
        control_count: exported_controls,
        keyswitch_count: exported_keyswitches,
        tempo_changes,
    })
}

fn encode_track_chunk(mut events: Vec<(u64, u8, Vec<u8>)>) -> Vec<u8> {
    events.sort_by_key(|(tick, prio, _)| (*tick, *prio));
    let mut body = Vec::new();
    let mut last_tick = 0u64;
    for (tick, _, bytes) in events {
        let delta = tick.saturating_sub(last_tick);
        write_vlq(&mut body, delta);
        body.extend_from_slice(&bytes);
        last_tick = tick;
    }
    body.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);
    let mut chunk = Vec::with_capacity(8 + body.len());
    chunk.extend_from_slice(b"MTrk");
    chunk.extend_from_slice(&(body.len() as u32).to_be_bytes());
    chunk.extend_from_slice(&body);
    chunk
}

fn write_vlq(out: &mut Vec<u8>, mut value: u64) {
    let mut buf = [0u8; 10];
    let mut len = 0usize;
    buf[len] = (value & 0x7F) as u8;
    len += 1;
    value >>= 7;
    while value > 0 {
        buf[len] = ((value & 0x7F) as u8) | 0x80;
        len += 1;
        value >>= 7;
    }
    for i in (0..len).rev() {
        out.push(buf[i]);
    }
}

fn guess_gm_program_from_track_name(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("epiano") || lower.contains("rhodes") || lower.contains("electric_piano") {
        4
    } else if lower.contains("nylon") {
        24
    } else if lower.contains("steel") {
        25
    } else if lower.contains("muted") {
        28
    } else if lower.contains("guitar") || lower.contains("gtr") {
        27
    } else if lower.contains("bass") {
        33
    } else if lower.contains("violin") || lower.contains("string") {
        48
    } else if lower.contains("viola") {
        41
    } else if lower.contains("cello") {
        42
    } else if lower.contains("harp") {
        46
    } else if lower.contains("pad") {
        89
    } else {
        0
    }
}

fn studio_drum_key_to_gm_note(key: &str) -> u8 {
    match key {
        "kick" => 36,
        "snare" => 38,
        "clap" => 39,
        "hat" | "closed_hat" => 42,
        "open_hat" => 46,
        "low_tom" => 45,
        "high_tom" => 50,
        "crash" => 49,
        _ => 38,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle_fs::load_bundle;
    use crate::compile_bundle_artifact_with_limits;
    use std::path::Path;

    #[test]
    fn exports_homeward_with_expression_ramps_filter_and_split_tracks() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let entry = root.join("examples/homeward/homeward.maac");
        let proj_root = entry.parent().unwrap();
        let bundle = load_bundle(&entry, proj_root).expect("load homeward bundle");
        let limits = PlanLimits::song();
        let plan = compile_bundle_artifact_with_limits(&bundle, &limits).expect("compile homeward");
        let entry_src = bundle.sources.get(&bundle.entry).unwrap();
        let (meter_num, meter_den) = read_initial_meter_from_source(entry_src).unwrap_or((4, 4));

        let full = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "homeward".into(),
                meter_num,
                meter_den,
                include_expression: true,
                tracks: None,
                channel_overrides: BTreeMap::new(),
                ..Default::default()
            },
        )
        .expect("export homeward midi");

        assert!(full.bytes.starts_with(b"MThd"));
        assert!(full.track_count >= 6);
        assert!(full.note_count > 100);
        assert!(full.control_count > 100);
        assert_eq!(full.keyswitch_count, 0);
        assert!(full.tempo_changes > 1);
        assert!(full
            .bytes
            .windows(2)
            .any(|w| (w[0] & 0xF0) == 0xB0 && w[1] == CC_DYNAMICS));
        assert!(full
            .bytes
            .windows(2)
            .any(|w| (w[0] & 0xF0) == 0xB0 && w[1] == CC_EXPRESSION));
        assert!(full.bytes.iter().any(|&b| (b & 0xF0) == 0xE0));

        let no_expr = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "homeward".into(),
                meter_num,
                meter_den,
                include_expression: false,
                tracks: None,
                channel_overrides: BTreeMap::new(),
                ..Default::default()
            },
        )
        .expect("export without expression");
        assert_eq!(no_expr.control_count, 0);
        assert_eq!(no_expr.note_count, full.note_count);

        let first_track = full.tracks[0].name.clone();
        let filtered = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "homeward".into(),
                meter_num,
                meter_den,
                include_expression: true,
                tracks: Some(vec![first_track.clone()]),
                channel_overrides: BTreeMap::new(),
                ..Default::default()
            },
        )
        .expect("filtered track export");
        assert_eq!(filtered.track_count, 1);
        assert_eq!(filtered.tracks[0].name, first_track);

        let err = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "homeward".into(),
                tracks: Some(vec!["no_such_track".into()]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("no_such_track"));
        assert!(err.contains("available tracks"));

        let splits = export_plan_to_split_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "homeward".into(),
                meter_num,
                meter_den,
                include_expression: true,
                tracks: None,
                channel_overrides: BTreeMap::new(),
                ..Default::default()
            },
        )
        .expect("split track export");
        assert_eq!(splits.len(), full.track_count);
        assert!(splits[0].filename.starts_with("01-"));
        assert!(splits[0].filename.ends_with(".mid"));
        assert!(splits[0].bytes.starts_with(b"MThd"));
    }

    #[test]
    fn exports_keyswitch_and_uacc_articulation_maps_in_smf() {
        let src = r#"
maac 1;
project ks_demo {
  score = [0q, 8q]; rate = 48000Hz; tail = 1s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import orch { builtin = "std/orchestra/1.0.0"; }
node violins { instrument = &orch.violins; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &violins:out; to = &mix:in; }
pattern phrase {
  length = 8q;
  note n1 { at = 0q; dur = 2q; pitch = D5; velocity = 0.8; }
  note n2 { at = 2q; dur = 1/2q; pitch = E5; velocity = 0.75; }
  note n3 { at = 4q; dur = 2q; pitch = F#5; velocity = 0.8; label = "pizz"; }
}
track vln { target = &violins:events; }
place p1 { pattern = &phrase; track = &vln; at = 0q; count = 1; }
"#;
        let limits = PlanLimits::song();
        let plan = crate::compile_bundle_artifact_with_limits(
            &crate::SourceBundle::new("ks_demo.maac", src),
            &limits,
        )
        .expect("compile ks_demo");
        let labels = SourceLabelIndex::from_source(src);

        // 1. BBCSO Strings keyswitches (notes 0, 1, 2)
        let mut bindings = BTreeMap::new();
        bindings.insert(
            "violins".into(),
            TrackArticulationBinding::auto("bbcso_strings"),
        );
        let ks_res = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "ks_demo".into(),
                include_expression: false,
                articulation_bindings: bindings,
                source_labels: labels.clone(),
                ..Default::default()
            },
        )
        .expect("export BBCSO keyswitch MIDI");
        assert_eq!(ks_res.note_count, 3);
        assert_eq!(ks_res.keyswitch_count, 3);
        // Keyswitch NoteOn for MIDI 0 (`0x90, 0x00, 0x40`) must appear BEFORE D5 (`0x90, 74, ...`).
        let ks0_pos = ks_res
            .bytes
            .windows(3)
            .position(|w| w == [0x90, 0, 64])
            .expect("BBCSO Long keyswitch note 0");
        let d5_pos = ks_res
            .bytes
            .windows(2)
            .position(|w| w == [0x90, 74])
            .expect("D5 musical note");
        assert!(
            ks0_pos < d5_pos,
            "keyswitch must precede musical note at tick 0"
        );
        assert!(ks_res.bytes.windows(3).any(|w| w == [0x90, 1, 64])); // Spiccato
        assert!(ks_res.bytes.windows(3).any(|w| w == [0x90, 2, 64])); // Pizzicato

        // 2. UACC Strings CC32 switches (CC32 = 1, 42, 56)
        let mut uacc_bindings = BTreeMap::new();
        uacc_bindings.insert(
            "violins".into(),
            TrackArticulationBinding::auto("uacc_strings"),
        );
        let uacc_res = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "ks_demo".into(),
                include_expression: false,
                articulation_bindings: uacc_bindings,
                source_labels: labels,
                ..Default::default()
            },
        )
        .expect("export UACC MIDI");
        assert_eq!(uacc_res.keyswitch_count, 0);
        assert_eq!(uacc_res.control_count, 3);
        assert!(uacc_res.bytes.windows(3).any(|w| w == [0xB0, 32, 1])); // Long
        assert!(uacc_res.bytes.windows(3).any(|w| w == [0xB0, 32, 42])); // Spiccato
        assert!(uacc_res.bytes.windows(3).any(|w| w == [0xB0, 32, 56])); // Pizzicato
    }

    #[test]
    fn exports_meter_denominator_32_as_smf_exponent_5() {
        assert_eq!(meter_den_to_exp(32), 5);
        let src = r#"
maac 1;
project meter32 {
  score = [0q, 2q]; rate = 48000Hz; tail = 1/2s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 3, 32)]; }
import studio { builtin = "std/studio/1.2.0"; }
node keys { instrument = &studio.piano; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &keys:out; to = &mix:in; }
pattern p { length = 2q; note n1 { at = 0q; dur = 1q; pitch = C4; velocity = 0.8; } }
track t { target = &keys:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
        let (meter_num, meter_den) = read_initial_meter_from_source(src).expect("read meter");
        assert_eq!((meter_num, meter_den), (3, 32));
        let limits = PlanLimits::default();
        let plan = crate::compile_bundle_artifact_with_limits(
            &crate::SourceBundle::new("meter32.maac", src),
            &limits,
        )
        .expect("compile meter32");
        let res = export_plan_to_midi(
            &plan,
            &limits,
            &MidiExportOptions {
                title: "meter32".into(),
                meter_num,
                meter_den,
                include_expression: false,
                ..Default::default()
            },
        )
        .expect("export meter32 midi");
        assert!(
            res.bytes
                .windows(7)
                .any(|w| w == [0xFF, 0x58, 0x04, 3, 5, 24, 8]),
            "expected time signature meta event with denominator exponent 5 (3/32)"
        );
        let reparsed = crate::midi_import::parse_smf(&res.bytes).expect("reparse exported SMF");
        assert_eq!((reparsed.meter_num, reparsed.meter_den), (3, 32));
    }

    #[test]
    fn multi_lane_level_automations_preserve_earlier_lanes_and_per_note_expression() {
        let src = r#"
maac 1;
project cc11_multi {
  score = [0q, 12q]; rate = 48000Hz; tail = 1/2s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node keys { instrument = &studio.piano; params = { level = 0.8; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &keys:out; to = &mix:in; }

curve fade_in { clock = score; points = [(0q, 0.1, linear), (4q, 1.0, step)]; }
curve fade_out { clock = score; points = [(0q, 1.0, linear), (4q, 0.1, step)]; }
curve note_swell { clock = normalized; points = [(0, 0.25, linear), (1, 1.0, step)]; }

automation lane1 { target = &keys.params.level; curve = &fade_in; at = 0q; }
automation lane2 { target = &keys.params.level; curve = &fade_out; at = 8q; }

pattern p {
  length = 12q;
  note n1 { at = 0q; dur = 4q; pitch = C4; velocity = 0.8; }
  note n2 { at = 4q; dur = 4q; pitch = E4; velocity = 0.8; expression swell { kind = gain; curve = &note_swell; } }
  note n3 { at = 8q; dur = 4q; pitch = G4; velocity = 0.8; }
}
track t { target = &keys:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
        let limits = PlanLimits::song();
        let plan = crate::compile_bundle_artifact_with_limits(
            &crate::SourceBundle::new("cc11_multi.maac", src),
            &limits,
        )
        .expect("compile cc11_multi");
        let extracted = extract_plan_midi(&plan, &limits).expect("extract midi");
        let cc11_points: Vec<(f64, f32)> = extracted
            .controls
            .iter()
            .filter_map(|c| match c.kind {
                MidiControlKind::Cc { cc, value } if cc == CC_EXPRESSION => Some((c.at_q, value)),
                _ => None,
            })
            .collect();

        // Lane 1 (0q..=4q) must rise from low (~0.17) to high (~1.0), NOT be clobbered by lane 2!
        let early = cc11_points
            .iter()
            .find(|(q, _)| *q <= 0.1)
            .expect("cc11 near 0q")
            .1;
        let lane1_peak = cc11_points
            .iter()
            .filter(|(q, _)| *q >= 3.5 && *q <= 4.0)
            .map(|(_, v)| *v)
            .fold(0.0_f32, f32::max);
        assert!(
            early < 0.3 && lane1_peak > 0.85,
            "lane 1 fade-in was clobbered: early={early}, lane1_peak={lane1_peak}, pts={cc11_points:?}"
        );

        // Middle note (4q..8q) lies outside both lanes' active interiors; its per-note gain swell
        // must remain preserved (rising from ~0.25 to ~1.0).
        let mid_start = cc11_points
            .iter()
            .find(|(q, _)| *q > 4.05 && *q < 4.5)
            .expect("cc11 early in middle note")
            .1;
        let mid_end = cc11_points
            .iter()
            .filter(|(q, _)| *q >= 7.5 && *q < 7.95)
            .map(|(_, v)| *v)
            .fold(0.0_f32, f32::max);
        assert!(
            mid_start < 0.45 && mid_end > 0.85,
            "per-note gain expression was clobbered: mid_start={mid_start}, mid_end={mid_end}"
        );

        // Lane 2 (8q..=12q) must fall from high (~1.0) down to low (~0.17).
        let lane2_start = cc11_points
            .iter()
            .find(|(q, _)| *q >= 8.0 && *q <= 8.2)
            .expect("cc11 at start of lane 2")
            .1;
        let lane2_end = cc11_points
            .iter()
            .rev()
            .find(|(q, _)| *q >= 11.8)
            .expect("cc11 at end of lane 2")
            .1;
        assert!(
            lane2_start > 0.85 && lane2_end < 0.3,
            "lane 2 fade-out did not take effect: lane2_start={lane2_start}, lane2_end={lane2_end}"
        );

        // Verify overlapping per-note gain expression and score-clock level automation compose
        // instead of overwriting per-note expression to a flat value.
        let overlap_src = r#"
maac 1;
project cc11_compose {
  score = [0q, 4q]; rate = 48000Hz; tail = 1/2s;
  tempo = &clock; meter = &metre; output = &mix:out;
}
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node keys { instrument = &studio.piano; params = { level = 0.8; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &keys:out; to = &mix:in; }
curve flat_level { clock = score; points = [(0q, 0.5, step), (4q, 0.5, step)]; }
curve note_ramp { clock = normalized; points = [(0, 0.2, linear), (1, 1.0, step)]; }
automation lvl { target = &keys.params.level; curve = &flat_level; at = 0q; }
pattern p {
  length = 4q;
  note n1 { at = 0q; dur = 4q; pitch = C4; velocity = 0.8; expression swell { kind = gain; curve = &note_ramp; } }
}
track t { target = &keys:events; }
place pl { pattern = &p; track = &t; at = 0q; }
"#;
        let overlap_plan = crate::compile_bundle_artifact_with_limits(
            &crate::SourceBundle::new("cc11_compose.maac", overlap_src),
            &limits,
        )
        .expect("compile cc11_compose");
        let overlap_extracted = extract_plan_midi(&overlap_plan, &limits).expect("extract overlap");
        let overlap_cc11: Vec<f32> = overlap_extracted
            .controls
            .iter()
            .filter_map(|c| match c.kind {
                MidiControlKind::Cc { cc, value } if cc == CC_EXPRESSION => Some(value),
                _ => None,
            })
            .collect();
        let first_val = *overlap_cc11.first().expect("first composed cc11");
        let last_val = *overlap_cc11.last().expect("last composed cc11");
        assert!(
            first_val < 0.3 && last_val > 0.85,
            "overlapping flat automation must compose with per-note gain ramp, not overwrite it: first={first_val}, last={last_val}"
        );
    }

    #[test]
    fn count_interchange_losses_matches_export_midi1_smf_exactly() {
        use crate::interchange::{export_midi1_smf, AdapterPolicy};

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let entry = root.join("examples/homeward/homeward.maac");
        let bundle = load_bundle(&entry, entry.parent().unwrap()).expect("load homeward");
        let limits = PlanLimits::song();
        let homeward = compile_bundle_artifact_with_limits(&bundle, &limits).expect("compile");
        let expected_homeward = export_midi1_smf(&homeward, &AdapterPolicy::default())
            .map(|ex| ex.loss_report.losses.len())
            .unwrap_or(0);
        assert_eq!(count_interchange_losses(&homeward), expected_homeward);

        let src = r#"
maac 1;
project loss_parity {
  score = [0q, 4q]; rate = 48000Hz; tail = 0.5s;
  tempo = &t; meter = &m; output = &mix:out;
}
tempo t { points = [(0q, 100bpm, linear), (4q, 140bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node lead { type = "core.sine/1"; params = { attack = 0s; release = 0s; level = 0.5; }; }
node mix { type = "core.sum/1"; config = { channels = 1; }; }
connect c1 { from = &lead:out; to = &mix:in; }
pattern p {
  length = 4q;
  note n1 { at = 0q; dur = 2q; pitch = A4; velocity = 0.8; }
  note n2 { at = 1q; dur = 2q; pitch = A4; velocity = 0.7; }
  note n3 { at = 2q; dur = 1q; pitch = C5; velocity = 0.8; }
}
track tr { target = &lead:events; }
place pl { pattern = &p; track = &tr; at = 0q; count = 1; }
"#;
        let small = compile_bundle_artifact_with_limits(
            &crate::SourceBundle::new("loss_parity.maac", src),
            &limits,
        )
        .unwrap();
        let expected_small = export_midi1_smf(&small, &AdapterPolicy::default())
            .map(|ex| ex.loss_report.losses.len())
            .unwrap_or(0);
        assert_eq!(count_interchange_losses(&small), expected_small);
        assert!(expected_small > 0);
    }
}
