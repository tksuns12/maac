//! Pure-Rust `.maac` score compilation with host BPM / sample-rate overrides,
//! exact quarter-note MIDI timeline extraction, Protocol-2 MIDI capture & BPM
//! sync, single-track/full-song SMF export, and AI melody-preservation guard.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use maac::analyze::{analyze_artifact, meter_of, AnalyzeOptions};
use maac::bundle::SourceBundle;
use maac::bundle_fs::load_bundle;
use maac::compiler::compile_bundle_artifact_with_limits;
use maac::editing::{BundleEditContext, Operation, SourceDocument, Transaction};
use maac::interchange::{export_midi1_smf, AdapterPolicy};
use maac::plan::{EventKind, PlanLimits};
use maac::PlanArtifact;
use num_traits::ToPrimitive;
use serde_json::{json, Value};

use crate::midi::{
    export_smf_format1, midi_to_pitch_symbol, reduce_frac, slugify_ident,
    studio_drum_key_to_gm_note, MidiExportHit, MidiExportNote, MidiExportRequest,
    MidiExportSummary, MidiExportTrack,
};

#[derive(Clone, Debug)]
pub struct ScoreTrackInfo {
    pub name: String,
    pub note_count: usize,
    pub hit_count: usize,
    pub is_drum: bool,
    /// Default 0-based MIDI channel (`9` for drums, `0..15` skipping `9` for melodic).
    pub default_channel: u8,
}

/// One resolved melodic note or drum hit in exact quarter-note beats AND frames.
#[derive(Clone, Debug)]
pub struct ScoreMidiEvent {
    pub track_idx: usize,
    pub track_name: String,
    pub source_pattern: Option<String>,
    pub start_q: f64,
    pub end_q: f64,
    pub on_frame: u64,
    pub off_frame: u64,
    pub midi_note: u8,
    pub velocity: f32,
    pub is_hit: bool,
    pub hit_key: Option<String>,
}

/// Lightweight compiled `.maac` score ready for DAW playback, MIDI Out,
/// drag-and-drop SMF export, and AI collaboration.
#[derive(Clone, Debug)]
pub struct CompiledScore {
    pub entry_path: PathBuf,
    pub project_root: PathBuf,
    pub title: String,
    /// Original disk/authored source bundle (before any transient host BPM/rate override).
    pub authored_bundle: SourceBundle,
    pub plan: PlanArtifact,
    pub limits: PlanLimits,
    pub sample_rate_hz: u32,
    pub channels: usize,
    pub authored_bpm: f64,
    pub effective_bpm: f64,
    pub meter_num: u32,
    pub meter_den: u32,
    pub total_frames: u64,
    pub score_start_q: f64,
    pub score_end_q: f64,
    pub tracks: Vec<ScoreTrackInfo>,
    pub events: Vec<ScoreMidiEvent>,
}

impl CompiledScore {
    pub fn authored_source(&self) -> &str {
        self.authored_bundle
            .sources
            .get(&self.authored_bundle.entry)
            .map(String::as_str)
            .unwrap_or("")
    }

    pub fn total_bars(&self) -> u32 {
        let bar_q = (self.meter_num.max(1) as f64) * (4.0 / self.meter_den.max(1) as f64);
        ((self.score_end_q - self.score_start_q) / bar_q)
            .ceil()
            .max(1.0) as u32
    }
}

/// Generate a clean 4-bar starter `.maac` project template.
pub fn create_starter_project_source(project_name: &str, bpm: f64) -> String {
    let id = slugify_ident(project_name, "song");
    let bpm_i = (bpm.round() as i64).clamp(40, 240);
    format!(
        r#"maac 1;

project {id} {{
  score = [0q, 16q];
  rate = 48000Hz;
  tail = 2s;
  tempo = &clock;
  meter = &metre;
  output = &mix:out;
}}

tempo clock {{ points = [(0q, {bpm_i}bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}

import studio {{ builtin = "std/studio/1.2.0"; }}

node piano {{ instrument = &studio.piano; config = {{ voices = 16; }}; }}
node drums {{ instrument = &studio.drums; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}

connect piano_mix {{ from = &piano:out; to = &mix:in; }}
connect drums_mix {{ from = &drums:out; to = &mix:in; }}

region loop_a {{ span = [0q, 16q]; label = "Main Loop"; }}

pattern keys_part {{ length = 16q;
  note n1 {{ at = 0q; dur = 2q; pitch = C4; velocity = 72/100; }}
  note n2 {{ at = 2q; dur = 2q; pitch = E4; velocity = 68/100; }}
  note n3 {{ at = 4q; dur = 2q; pitch = G4; velocity = 74/100; }}
  note n4 {{ at = 6q; dur = 2q; pitch = B4; velocity = 66/100; }}
  note n5 {{ at = 8q; dur = 2q; pitch = A4; velocity = 72/100; }}
  note n6 {{ at = 10q; dur = 2q; pitch = G4; velocity = 68/100; }}
  note n7 {{ at = 12q; dur = 2q; pitch = E4; velocity = 70/100; }}
  note n8 {{ at = 14q; dur = 2q; pitch = D4; velocity = 65/100; }}
}}

pattern beat {{ length = 4q;
  hit kick1  {{ at = 0q;   key = "kick";  velocity = 78/100; }}
  hit hat1   {{ at = 1/2q; key = "hat";   velocity = 40/100; }}
  hit snare1 {{ at = 1q;   key = "snare"; velocity = 66/100; }}
  hit hat2   {{ at = 3/2q; key = "hat";   velocity = 42/100; }}
  hit kick2  {{ at = 2q;   key = "kick";  velocity = 75/100; }}
  hit hat3   {{ at = 5/2q; key = "hat";   velocity = 40/100; }}
  hit snare2 {{ at = 3q;   key = "snare"; velocity = 68/100; }}
  hit hat4   {{ at = 7/2q; key = "hat";   velocity = 44/100; }}
}}

track keys {{ target = &piano:events; }}
track kit {{ target = &drums:events; }}

place main_keys {{ pattern = &keys_part; track = &keys; at = 0q; count = 1; }}
place main_kit  {{ pattern = &beat;      track = &kit;  at = 0q; count = 4; }}
"#
    )
}

/// Load a `.maac` file from disk and compile it with an optional host DAW BPM
/// override (applied in memory without modifying the file on disk).
///
/// Note: MaaC standalone plans compile at the 48 kHz foundation profile; DAW
/// hosts running at 44.1 kHz / 96 kHz resample the 48 kHz audio preview stream
/// in real time while MIDI Out schedules exact quarter-note beats directly.
pub fn load_and_compile_score(
    entry_path: &Path,
    host_bpm_override: Option<f64>,
) -> Result<CompiledScore, String> {
    let canonical_entry =
        std::fs::canonicalize(entry_path).unwrap_or_else(|_| entry_path.to_path_buf());
    let project_root = canonical_entry
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let bundle = load_bundle(&canonical_entry, &project_root).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    compile_score_from_bundle(canonical_entry, project_root, bundle, host_bpm_override)
}

/// Compile an in-memory `SourceBundle` into a `CompiledScore`, applying an
/// optional in-memory host BPM override.
pub fn compile_score_from_bundle(
    entry_path: PathBuf,
    project_root: PathBuf,
    authored_bundle: SourceBundle,
    host_bpm_override: Option<f64>,
) -> Result<CompiledScore, String> {
    let limits = PlanLimits::song();
    let authored_src = authored_bundle
        .sources
        .get(&authored_bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;

    let authored_bpm = read_initial_bpm_from_source(authored_src).unwrap_or(120.0);
    let (meter_num, meter_den) = read_initial_meter_from_source(authored_src).unwrap_or((4, 4));
    let title = entry_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "untitled".into());

    let compile_bundle = if let Some(bpm) = host_bpm_override {
        override_bundle_bpm(&authored_bundle, bpm).unwrap_or_else(|_| authored_bundle.clone())
    } else {
        authored_bundle.clone()
    };

    let plan = compile_bundle_artifact_with_limits(&compile_bundle, &limits).map_err(|diags| {
        diags
            .iter()
            .map(|d| d.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    })?;

    let output = plan.output();
    let total_frames = output.total_frames;
    let sample_rate_hz = output.sample_rate_hz;
    let channels = usize::from(output.channels);
    let score_start_q = output.score_start_q.to_f64().unwrap_or(0.0);
    let score_end_q = output.score_end_q.to_f64().unwrap_or(16.0);
    let effective_bpm = host_bpm_override
        .filter(|b| b.is_finite() && (20.0..=360.0).contains(b))
        .unwrap_or(authored_bpm);

    let (tracks, events) = extract_score_midi_events(&plan, &limits)?;

    Ok(CompiledScore {
        entry_path,
        project_root,
        title,
        authored_bundle,
        plan,
        limits,
        sample_rate_hz,
        channels,
        authored_bpm,
        effective_bpm,
        meter_num,
        meter_den,
        total_frames,
        score_start_q,
        score_end_q,
        tracks,
        events,
    })
}

/// Apply an in-memory Protocol-2 override of `tempo.points` on a cloned bundle so
/// audio preview renders at the host DAW's exact BPM while the authored `.maac`
/// on disk remains untouched.
pub fn override_bundle_bpm(bundle: &SourceBundle, host_bpm: f64) -> Result<SourceBundle, String> {
    if !host_bpm.is_finite() || !(20.0..=360.0).contains(&host_bpm) {
        return Ok(bundle.clone());
    }
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let tree = doc.authored().tree().clone();
    let objects = tree
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects map".to_string())?;

    let Some((tempo_id, _)) = find_tempo_object(objects) else {
        return Ok(bundle.clone());
    };
    let bpm_tenths = (host_bpm * 10.0).round() as i64;
    let (bn, bd) = reduce_frac(bpm_tenths.max(200), 10);
    let ops = vec![Operation::Set {
        object: vec![tempo_id],
        field: vec!["points".into()],
        value: json!({
            "t": "list",
            "items": [{
                "t": "tuple",
                "items": [
                    { "t": "quantity", "n": "0", "d": "1", "u": "q" },
                    { "t": "quantity", "n": bn.to_string(), "d": bd.to_string(), "u": "bpm" },
                    { "t": "symbol", "v": "step" }
                ]
            }]
        }),
        expect: None,
        expect_absent: false,
    }];

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx =
        BundleEditContext::new(bundle).map_err(|err| format!("{}: {}", err.code, err.message))?;
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok(updated)
}

/// Write a new constant or proportionally scaled BPM directly into the authored
/// `.maac` source via Protocol-2 (used for the explicit `Sync BPM -> .maac` button).
pub fn sync_bpm_to_source(
    bundle: &SourceBundle,
    new_bpm: f64,
    limits: &PlanLimits,
) -> Result<String, String> {
    let clamped = new_bpm.clamp(30.0, 280.0);
    let rounded_half = (clamped * 2.0).round() as i64;
    let (target_n, target_d) = reduce_frac(rounded_half, 2);
    let target_f = target_n as f64 / target_d as f64;

    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let tree = doc.authored().tree().clone();
    let objects = tree
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects map".to_string())?;

    let (tempo_id, tempo_obj) = find_tempo_object(objects)
        .ok_or_else(|| "no editable `tempo` object found in entry document".to_string())?;
    let mut points = tempo_obj
        .pointer("/fields/points")
        .cloned()
        .ok_or_else(|| format!("tempo `{tempo_id}` has no `points` field"))?;

    let items = points
        .get_mut("items")
        .and_then(|v| v.as_array_mut())
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| format!("tempo `{tempo_id}` has empty `points`"))?;

    let base_bpm = items
        .first()
        .and_then(|pt| pt.pointer("/items/1"))
        .and_then(read_quantity_bpm)
        .filter(|b| *b > 1.0)
        .unwrap_or(120.0);
    let scale = target_f / base_bpm;

    for (idx, pt) in items.iter_mut().enumerate() {
        let Some(bpm_slot) = pt.pointer_mut("/items/1") else {
            continue;
        };
        let (n, d) = if idx == 0 {
            (target_n, target_d)
        } else {
            let cur = read_quantity_bpm(bpm_slot).unwrap_or(base_bpm);
            let scaled = (cur * scale).clamp(30.0, 280.0);
            reduce_frac((scaled * 2.0).round() as i64, 2)
        };
        *bpm_slot = json!({
            "t": "quantity",
            "n": n.to_string(),
            "d": d.to_string(),
            "u": "bpm"
        });
    }

    let op = Operation::Set {
        object: vec![tempo_id],
        field: vec!["points".into()],
        value: points,
        expect: None,
        expect_absent: false,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = BundleEditContext::new(bundle)
        .map_err(|err| format!("{}: {}", err.code, err.message))?
        .checking_compile(*limits);
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    Ok(doc.source().to_owned())
}

/// Extract all resolved note and hit events from a `PlanArtifact` with exact
/// rational beat positions (`score_on_q` / `score_off_q`).
pub fn extract_score_midi_events(
    plan: &PlanArtifact,
    limits: &PlanLimits,
) -> Result<(Vec<ScoreTrackInfo>, Vec<ScoreMidiEvent>), String> {
    let output = plan.output();
    let sample_rate_hz = output.sample_rate_hz.max(1);
    let total_frames = output.total_frames;

    let raw_events = plan
        .query_events_score_window_with_limits(&output.score_start_q, &output.score_end_q, limits)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut track_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut tracks: Vec<ScoreTrackInfo> = Vec::new();
    let mut events: Vec<ScoreMidiEvent> = Vec::new();

    for ev in raw_events {
        let name = ev.target.node.clone();
        let track_idx = match track_map.get(&name) {
            Some(&idx) => idx,
            None => {
                let idx = tracks.len();
                track_map.insert(name.clone(), idx);
                tracks.push(ScoreTrackInfo {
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
        let source_pattern = ev.source.path.first().cloned();

        match ev.kind {
            EventKind::Note {
                pitch_hz, velocity, ..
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
                let vel = velocity.to_f32().unwrap_or(0.72).clamp(0.05, 1.0);
                tracks[track_idx].note_count += 1;
                events.push(ScoreMidiEvent {
                    track_idx,
                    track_name: name,
                    source_pattern,
                    start_q,
                    end_q,
                    on_frame: ev.on_frame,
                    off_frame,
                    midi_note: midi,
                    velocity: vel,
                    is_hit: false,
                    hit_key: None,
                });
            }
            EventKind::Hit { key, velocity } => {
                let midi = studio_drum_key_to_gm_note(&key);
                let end_q = start_q + 0.25;
                let off_frame = ev
                    .on_frame
                    .saturating_add(u64::from(sample_rate_hz) / 16)
                    .min(total_frames)
                    .max(ev.on_frame + 1);
                let vel = velocity.to_f32().unwrap_or(0.75).clamp(0.05, 1.0);
                tracks[track_idx].hit_count += 1;
                events.push(ScoreMidiEvent {
                    track_idx,
                    track_name: name,
                    source_pattern,
                    start_q,
                    end_q,
                    on_frame: ev.on_frame,
                    off_frame,
                    midi_note: midi,
                    velocity: vel,
                    is_hit: true,
                    hit_key: Some(key),
                });
            }
            EventKind::Message { .. } => {}
        }
    }

    // Assign default MIDI channels (GM Ch 10 / index 9 for drum kits, sequential 0..15 skipping 9 otherwise).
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

    Ok((tracks, events))
}

/// Export either the full `CompiledScore` (`track_filter == None`) or one single
/// track (`track_filter == Some(track_name)`) as a Format 1 `.mid` file for OS
/// drag-and-drop into a host DAW.
pub fn export_score_to_midi(
    score: &CompiledScore,
    track_filter: Option<&str>,
    channel_overrides: Option<&BTreeMap<String, u8>>,
) -> Result<MidiExportSummary, String> {
    let interchange_losses = if track_filter.is_none() {
        export_midi1_smf(&score.plan, &AdapterPolicy::default())
            .map(|ex| ex.loss_report.losses.len())
            .unwrap_or(0)
    } else {
        0
    };

    let mut tracks = Vec::new();
    for (idx, tr) in score.tracks.iter().enumerate() {
        if let Some(wanted) = track_filter {
            if tr.name != wanted {
                continue;
            }
        }
        let mut notes = Vec::new();
        let mut hits = Vec::new();
        for ev in score.events.iter().filter(|e| e.track_idx == idx) {
            if ev.is_hit {
                hits.push(MidiExportHit {
                    start_q: ev.start_q,
                    key: ev.hit_key.clone().unwrap_or_else(|| "snare".into()),
                    velocity: ev.velocity,
                });
            } else {
                notes.push(MidiExportNote {
                    start_q: ev.start_q,
                    end_q: ev.end_q,
                    midi_pitch: ev.midi_note,
                    velocity: ev.velocity,
                });
            }
        }
        if notes.is_empty() && hits.is_empty() {
            continue;
        }
        let ch = channel_overrides
            .and_then(|m| m.get(&tr.name).copied())
            .or(Some(tr.default_channel));
        tracks.push(MidiExportTrack {
            name: tr.name.clone(),
            channel: ch,
            notes,
            hits,
        });
    }

    if tracks.is_empty() {
        return Err("no MIDI notes or drum hits found for export".into());
    }

    let meter_den_exp = match score.meter_den {
        1 => 0,
        2 => 1,
        4 => 2,
        8 => 3,
        16 => 4,
        _ => 2,
    };

    let title = match track_filter {
        Some(t) => format!("{} - {t}", score.title),
        None => score.title.clone(),
    };

    export_smf_format1(&MidiExportRequest {
        title,
        initial_bpm: score.effective_bpm,
        tempo_points: vec![(0.0, score.effective_bpm)],
        meter_num: score.meter_num.clamp(1, 16) as u8,
        meter_den_exp,
        tracks,
        interchange_losses,
    })
}

/// One MIDI note captured live from the host DAW's incoming MIDI stream.
#[derive(Clone, Copy, Debug)]
pub struct CapturedMidiNote {
    pub start_q: f64,
    pub dur_q: f64,
    pub midi: u8,
    pub velocity: f32,
}

/// Atomically write captured DAW MIDI notes into `bundle` via Protocol-2
/// `Transaction`, inserting a new `melody` instrument + `melody_part` pattern
/// (or replacing an existing `melody_part` if already present), extending
/// `project.score` if needed.
///
/// Returns `(updated_source, melody_node_id, melody_pattern_id, note_count)`.
pub fn insert_captured_melody_into_source(
    bundle: &SourceBundle,
    captured: &[CapturedMidiNote],
    quantize_subdiv_per_q: i64,
    meter_num: u32,
    meter_den: u32,
    limits: &PlanLimits,
) -> Result<(String, String, String, usize), String> {
    if captured.is_empty() {
        return Err("no captured MIDI notes to write".into());
    }

    let subdiv = quantize_subdiv_per_q.clamp(1, 48);
    // Align earliest captured note to the start of its bar if the user started
    // recording mid-song (bar > 1) so patterns stay clean, OR keep relative to 0q
    // when starting within the first bar.
    let bar_q = (meter_num.max(1) as f64) * (4.0 / meter_den.max(1) as f64);
    let min_q = captured
        .iter()
        .map(|n| n.start_q)
        .fold(f64::INFINITY, f64::min)
        .max(0.0);
    let bar_offset_q = (min_q / bar_q).floor() * bar_q;

    let mut normalized: Vec<(i64, i64, u8, i64)> = Vec::with_capacity(captured.len());
    let mut max_end_ticks: i64 = (bar_q * subdiv as f64).round() as i64;
    for n in captured {
        let rel_start = (n.start_q - bar_offset_q).max(0.0);
        let start_ticks = (rel_start * subdiv as f64).round().max(0.0) as i64;
        let dur_ticks = (n.dur_q * subdiv as f64).round().max(1.0) as i64;
        let vel_pct = ((n.velocity.clamp(0.05, 1.0) * 100.0).round() as i64).clamp(10, 100);
        max_end_ticks = max_end_ticks.max(start_ticks + dur_ticks);
        normalized.push((start_ticks, dur_ticks, n.midi.min(127), vel_pct));
    }
    normalized.sort_by_key(|&(st, _, midi, _)| (st, midi));

    let bar_ticks = (bar_q * subdiv as f64).round().max(1.0) as i64;
    let total_bars = ((max_end_ticks + bar_ticks - 1) / bar_ticks).max(1);
    let pat_len_ticks = total_bars * bar_ticks;
    let (pat_len_n, pat_len_d) = reduce_frac(pat_len_ticks, subdiv);

    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let tree = doc.authored().tree().clone();
    let objects = tree
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects map in entry document".to_string())?;

    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let mut ops: Vec<Operation> = Vec::new();

    let mut note_children = serde_json::Map::new();
    for (idx, &(st, dur, midi, vel_pct)) in normalized.iter().enumerate() {
        let (sn, sd) = reduce_frac(st, subdiv);
        let (dn, dd) = reduce_frac(dur, subdiv);
        let (vn, vd) = reduce_frac(vel_pct, 100);
        note_children.insert(
            format!("n{}", idx + 1),
            json!({
                "kind": "note",
                "fields": {
                    "at": quantity_q_json(sn, sd),
                    "dur": quantity_q_json(dn, dd),
                    "pitch": { "t": "symbol", "v": midi_to_pitch_symbol(i32::from(midi)) },
                    "velocity": { "t": "number", "n": vn.to_string(), "d": vd.to_string() }
                },
                "children": {}
            }),
        );
    }

    // Check if an existing `melody_part` pattern and `melody` node are already present.
    let has_existing_melody_pat = objects
        .get("melody_part")
        .is_some_and(|o| o.get("kind").and_then(|k| k.as_str()) == Some("pattern"));
    let existing_melody_node = objects
        .get("melody")
        .is_some_and(|o| o.get("kind").and_then(|k| k.as_str()) == Some("node"));

    let (node_id, pat_id) = if has_existing_melody_pat && existing_melody_node {
        // Atomically replace `melody_part` contents cleanly while preserving wiring.
        ops.push(Operation::DeleteObject {
            object: vec!["melody_part".into()],
            expect_object: None,
        });
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: "melody_part".into(),
            object_value: json!({
                "kind": "pattern",
                "fields": {
                    "length": quantity_q_json(pat_len_n, pat_len_d)
                },
                "children": Value::Object(note_children)
            }),
        });
        ("melody".to_owned(), "melody_part".to_owned())
    } else {
        let (bus_id, bus_port) = find_sum_bus_target(objects).ok_or_else(|| {
            "project has no `core.sum/1` mix bus to connect captured melody into".to_string()
        })?;
        let studio_alias = objects
            .iter()
            .find_map(|(id, o)| {
                (o.get("kind").and_then(|k| k.as_str()) == Some("import")
                    && o.pointer("/fields/builtin/v").and_then(|v| v.as_str())
                        == Some("std/studio/1.2.0"))
                .then(|| id.clone())
            })
            .unwrap_or_else(|| {
                let a = reserve_unique(&mut reserved, "studio");
                ops.push(Operation::InsertObject {
                    parent: Vec::new(),
                    id: a.clone(),
                    object_value: json!({
                        "kind": "import",
                        "fields": {
                            "builtin": { "t": "string", "v": "std/studio/1.2.0" }
                        },
                        "children": {}
                    }),
                });
                a
            });

        let node_id = reserve_unique(&mut reserved, "melody");
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: node_id.clone(),
            object_value: json!({
                "kind": "node",
                "fields": {
                    "instrument": { "t": "ref", "path": [studio_alias, "piano"], "port": null },
                    "config": {
                        "t": "record",
                        "fields": {
                            "voices": { "t": "number", "n": "12", "d": "1" }
                        }
                    }
                },
                "children": {}
            }),
        });

        let conn_id = reserve_unique(&mut reserved, &format!("{node_id}_mix"));
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: conn_id,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [node_id], "port": "out" },
                    "to": { "t": "ref", "path": [bus_id], "port": bus_port }
                },
                "children": {}
            }),
        });

        let pat_id = reserve_unique(&mut reserved, &format!("{node_id}_part"));
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: pat_id.clone(),
            object_value: json!({
                "kind": "pattern",
                "fields": {
                    "length": quantity_q_json(pat_len_n, pat_len_d)
                },
                "children": Value::Object(note_children)
            }),
        });

        let trk_id = reserve_unique(&mut reserved, &format!("{node_id}_trk"));
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: trk_id.clone(),
            object_value: json!({
                "kind": "track",
                "fields": {
                    "target": { "t": "ref", "path": [node_id], "port": "events" }
                },
                "children": {}
            }),
        });

        let place_id = reserve_unique(&mut reserved, &format!("{node_id}_place"));
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: place_id,
            object_value: json!({
                "kind": "place",
                "fields": {
                    "pattern": { "t": "ref", "path": [pat_id], "port": null },
                    "track": { "t": "ref", "path": [trk_id], "port": null },
                    "at": quantity_q_json(0, 1),
                    "count": { "t": "number", "n": "1", "d": "1" }
                },
                "children": {}
            }),
        });
        (node_id, pat_id)
    };

    // Extend `project.score` end if captured melody exceeds current score end.
    if let Some(op) = extend_score_end_if_needed(objects, (pat_len_n, pat_len_d)) {
        ops.push(op);
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = BundleEditContext::new(bundle)
        .map_err(|err| format!("{}: {}", err.code, err.message))?
        .checking_compile(*limits);
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;

    Ok((doc.source().to_owned(), node_id, pat_id, normalized.len()))
}

/// Result of verifying whether an AI edit respected a protected user melody.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MelodyGuardStatus {
    Intact,
    Modified {
        track_name: String,
        added: usize,
        removed: usize,
        changed: usize,
    },
}

impl MelodyGuardStatus {
    pub fn warning_badge(&self) -> Option<String> {
        match self {
            Self::Intact => None,
            Self::Modified {
                track_name,
                added,
                removed,
                changed,
            } => {
                let mut parts = Vec::new();
                if *changed > 0 {
                    parts.push(format!("{changed} changed"));
                }
                if *added > 0 {
                    parts.push(format!("+{added}"));
                }
                if *removed > 0 {
                    parts.push(format!("-{removed}"));
                }
                if parts.is_empty() {
                    Some(format!("⚠ Melody `{track_name}` modified"))
                } else {
                    Some(format!(
                        "⚠ Melody `{track_name}` modified ({})",
                        parts.join(" / ")
                    ))
                }
            }
        }
    }
}

/// Compare protected melody notes between `before` and `after` compiled scores
/// using tempo-independent rational quarter-note positions (`1/48q` precision).
pub fn check_melody_guard(
    before: &CompiledScore,
    after: &CompiledScore,
    protected_node: &str,
    protected_pattern: &str,
) -> MelodyGuardStatus {
    let before_sig = collect_melody_signature(before, protected_node, protected_pattern);
    if before_sig.is_empty() {
        return MelodyGuardStatus::Intact;
    }
    let after_sig = collect_melody_signature(after, protected_node, protected_pattern);
    if before_sig == after_sig {
        return MelodyGuardStatus::Intact;
    }

    let mut b_counts: BTreeMap<(i64, i64, u8), usize> = BTreeMap::new();
    for s in &before_sig {
        *b_counts.entry(*s).or_default() += 1;
    }
    let mut a_counts: BTreeMap<(i64, i64, u8), usize> = BTreeMap::new();
    for s in &after_sig {
        *a_counts.entry(*s).or_default() += 1;
    }

    let mut only_before = 0usize;
    let mut only_after = 0usize;
    for (k, &bc) in &b_counts {
        let ac = a_counts.get(k).copied().unwrap_or(0);
        if bc > ac {
            only_before += bc - ac;
        }
    }
    for (k, &ac) in &a_counts {
        let bc = b_counts.get(k).copied().unwrap_or(0);
        if ac > bc {
            only_after += ac - bc;
        }
    }
    let changed = only_before.min(only_after);
    let added = only_after.saturating_sub(changed);
    let removed = only_before.saturating_sub(changed);

    MelodyGuardStatus::Modified {
        track_name: protected_node.to_owned(),
        added,
        removed,
        changed,
    }
}

fn collect_melody_signature(
    score: &CompiledScore,
    protected_node: &str,
    protected_pattern: &str,
) -> Vec<(i64, i64, u8)> {
    let mut sigs: Vec<(i64, i64, u8)> = score
        .events
        .iter()
        .filter(|e| {
            !e.is_hit
                && (e.track_name == protected_node
                    || (!protected_pattern.is_empty()
                        && e.source_pattern.as_deref() == Some(protected_pattern)))
        })
        .map(|e| {
            let s48 = (e.start_q * 48.0).round() as i64;
            let d48 = ((e.end_q - e.start_q) * 48.0).round().max(1.0) as i64;
            (s48, d48, e.midi_note)
        })
        .collect();
    sigs.sort_unstable();
    sigs
}

/// Produce a short `maac analyze` telemetry block for an AI arrangement prompt.
pub fn summarize_analysis_for_prompt(score: &CompiledScore) -> Option<String> {
    let opts = AnalyzeOptions::default();
    let meter = maac::parse(score.authored_source())
        .ok()
        .and_then(|d| meter_of(&d));
    let report = analyze_artifact(&score.plan, meter.as_ref(), &opts, &score.limits).ok()?;
    let mut out = String::new();
    if let Some(output_src) = report.sources.iter().find(|s| s.role == "output") {
        if let Some(lufs) = output_src.whole.integrated_lufs {
            out.push_str(&format!("- Integrated Loudness: {lufs:.1} LUFS"));
            if let Some(tp) = output_src.whole.true_peak_dbtp {
                out.push_str(&format!(" | True Peak: {tp:.1} dBTP"));
            }
            if let Some(crest) = output_src.whole.crest_db {
                out.push_str(&format!(" | Crest: {crest:.1} dB"));
            }
            out.push('\n');
        }
    }
    if !report.findings.is_empty() {
        out.push_str("- Mix Findings:\n");
        for f in report.findings.iter().take(5) {
            out.push_str(&format!(
                "  - [{}] {}: {}\n",
                f.severity, f.source, f.message
            ));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Build a focused AI co-producer prompt for the `MaaC Arranger` DAW plugin.
pub fn build_plugin_agent_prompt(
    score: &CompiledScore,
    user_instruction: &str,
    protected_melody: Option<(&str, &str)>,
    host_bpm: f64,
    analysis_summary: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(
        "You are co-producing a MaaC (Music as a Code) score live inside the user's DAW via the MaaC Arranger plugin.\n",
    );
    out.push_str(&format!(
        "Project file: {}\nProject dir: {}\nTitle: {} | Host DAW BPM: {:.1} | Meter: {}/{} | Length: {} bars\n",
        score.entry_path.display(),
        score.project_root.display(),
        score.title,
        host_bpm,
        score.meter_num,
        score.meter_den,
        score.total_bars(),
    ));

    if !score.tracks.is_empty() {
        let track_desc: Vec<String> = score
            .tracks
            .iter()
            .map(|t| {
                if t.is_drum {
                    format!("{} ({} hits, Ch 10)", t.name, t.hit_count)
                } else {
                    format!(
                        "{} ({} notes, Ch {})",
                        t.name,
                        t.note_count,
                        t.default_channel + 1
                    )
                }
            })
            .collect();
        out.push_str(&format!("- Current Tracks: {}\n", track_desc.join(", ")));
    }

    if let Some(summary) = analysis_summary {
        out.push_str("\n## Current `maac analyze` Telemetry\n");
        out.push_str(summary);
    }

    if let Some((node_id, pat_id)) = protected_melody {
        out.push_str(&format!(
            "\n## MELODY PRESERVATION RULE (MANDATORY)\n\
             - Track `{node_id}` (pattern `{pat_id}`) contains the user's locked melody.\n\
             - Do NOT add, delete, transpose, re-time, or alter ANY notes in `{pat_id}` / `{node_id}`.\n\
             - Arrange drums, bass, harmony/chords, counter-melodies, and mix balance around it.\n"
        ));
    }

    out.push_str(&format!(
        "\n## Editing Guidelines\n\
         - Edit `{}` directly on disk using valid MaaC v1 syntax (`std/studio/1.2.0`, `std/orchestra/1.0.0`, `std/acoustic/1.0.0`).\n\
         - Keep tracks cleanly separated (e.g., `drums`, `bass`, `chords`/`piano`, `pad`) so each track maps cleanly to its own MIDI Out channel and Drag-to-DAW clip.\n\
         - Reply concisely (2–4 bullet points) describing what changed.\n\n\
         ## User Request\n{}\n",
        score.entry_path.display(),
        user_instruction.trim()
    ));
    out
}

fn find_tempo_object(objects: &serde_json::Map<String, Value>) -> Option<(String, &Value)> {
    let tempo_id = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/tempo/path/0"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            objects
                .iter()
                .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("tempo"))
                .map(|(id, _)| id.as_str())
        })?;
    objects.get(tempo_id).map(|o| (tempo_id.to_owned(), o))
}

fn read_initial_bpm_from_source(src: &str) -> Option<f64> {
    let doc = SourceDocument::parse(src).ok()?;
    let objects = doc.authored().tree().get("objects")?.as_object()?;
    let (_, tempo_obj) = find_tempo_object(objects)?;
    let first = tempo_obj
        .pointer("/fields/points/items/0/items/1")
        .and_then(read_quantity_bpm)?;
    (first > 1.0).then_some(first)
}

fn read_initial_meter_from_source(src: &str) -> Option<(u32, u32)> {
    let doc = SourceDocument::parse(src).ok()?;
    let objects = doc.authored().tree().get("objects")?.as_object()?;
    let meter_id = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/meter/path/0"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            objects
                .iter()
                .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("meter"))
                .map(|(id, _)| id.as_str())
        })?;
    let meter_obj = objects.get(meter_id)?;
    let num = read_number_f64(meter_obj.pointer("/fields/points/items/0/items/1")?)?.round() as u32;
    let den = read_number_f64(meter_obj.pointer("/fields/points/items/0/items/2")?)?.round() as u32;
    (num >= 1 && den >= 1).then_some((num, den))
}

fn read_quantity_bpm(value: &Value) -> Option<f64> {
    if value.get("t")?.as_str()? != "quantity" || value.get("u")?.as_str()? != "bpm" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn read_number_f64(value: &Value) -> Option<f64> {
    if value.get("t")?.as_str()? != "number" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn read_quantity_q(value: &Value) -> Option<(i64, i64)> {
    if value.get("t")?.as_str()? != "quantity" || value.get("u")?.as_str()? != "q" {
        return None;
    }
    let n: i64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: i64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0).then(|| reduce_frac(n, d))
}

fn quantity_q_json(num: i64, den: i64) -> Value {
    let (n, d) = reduce_frac(num, den);
    json!({
        "t": "quantity",
        "n": n.to_string(),
        "d": d.to_string(),
        "u": "q",
    })
}

fn extend_score_end_if_needed(
    objects: &serde_json::Map<String, Value>,
    required_end_q: (i64, i64),
) -> Option<Operation> {
    let (proj_id, proj) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let items = proj.pointer("/fields/score/items")?.as_array()?;
    let start_q = read_quantity_q(items.first()?)?;
    let cur_end_q = read_quantity_q(items.get(1)?)?;
    let lhs = (required_end_q.0 as i128) * (cur_end_q.1 as i128);
    let rhs = (cur_end_q.0 as i128) * (required_end_q.1 as i128);
    if lhs <= rhs {
        return None;
    }
    Some(Operation::Set {
        object: vec![proj_id.clone()],
        field: vec!["score".into()],
        value: json!({
            "t": "list",
            "items": [
                quantity_q_json(start_q.0, start_q.1),
                quantity_q_json(required_end_q.0, required_end_q.1),
            ]
        }),
        expect: None,
        expect_absent: false,
    })
}

fn find_sum_bus_target(objects: &serde_json::Map<String, Value>) -> Option<(String, String)> {
    let is_sum = |id: &str| {
        objects.get(id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.sum/1")
        })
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
                return Some((cur, "in".to_owned()));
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
        .map(|id| (id.clone(), "in".to_owned()))
}

fn reserve_unique(reserved: &mut BTreeSet<String>, base: &str) -> String {
    if reserved.insert(base.to_owned()) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if reserved.insert(cand.clone()) {
            return cand;
        }
    }
    let cand = format!("{base}_new");
    reserved.insert(cand.clone());
    cand
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_with_host_bpm_override_without_mutating_authored_source() {
        let src = create_starter_project_source("plugin_demo", 110.0);
        let bundle = SourceBundle::new("plugin_demo.maac", src.clone());
        let score = compile_score_from_bundle(
            PathBuf::from("plugin_demo.maac"),
            PathBuf::from("."),
            bundle,
            Some(128.0),
        )
        .expect("compile with host overrides");

        assert_eq!(score.sample_rate_hz, 48_000);
        assert!((score.authored_bpm - 110.0).abs() < 0.01);
        assert!((score.effective_bpm - 128.0).abs() < 0.01);
        // 16q at 128 BPM + 2s tail = 7.5s + 2s = 9.5s = 456_000 frames (faster than 110 BPM's ~514k frames).
        assert!(score.total_frames < 470_000);
        // Authored source stays completely untouched at 110bpm.
        assert_eq!(score.authored_source(), src);
        assert!(score.tracks.len() >= 2);
        assert!(!score.events.is_empty());

        // Single-track and full-song MIDI export both produce valid Format 1 SMF.
        let all_mid = export_score_to_midi(&score, None, None).expect("export all");
        assert!(all_mid.bytes.starts_with(b"MThd"));
        assert_eq!(all_mid.track_count, 2);
        let piano_mid = export_score_to_midi(&score, Some("piano"), None).expect("export piano");
        assert_eq!(piano_mid.track_count, 1);
        assert_eq!(piano_mid.note_count, 8);
    }

    #[test]
    fn captures_midi_notes_into_melody_track_and_guard_detects_modifications() {
        let src = create_starter_project_source("capture_test", 120.0);
        let bundle = SourceBundle::new("capture_test.maac", src);
        let captured = vec![
            CapturedMidiNote {
                start_q: 0.0,
                dur_q: 1.0,
                midi: 60,
                velocity: 0.85,
            },
            CapturedMidiNote {
                start_q: 1.0,
                dur_q: 1.0,
                midi: 64,
                velocity: 0.80,
            },
            CapturedMidiNote {
                start_q: 2.0,
                dur_q: 2.0,
                midi: 67,
                velocity: 0.90,
            },
        ];

        let (updated_src, node_id, pat_id, count) =
            insert_captured_melody_into_source(&bundle, &captured, 4, 4, 4, &PlanLimits::song())
                .expect("insert captured melody");
        assert_eq!(count, 3);
        assert_eq!(node_id, "melody");

        let before_score = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", updated_src.clone()),
            None,
        )
        .expect("compile with captured melody");

        // Syncing BPM doesn't touch melody notes -> guard stays Intact!
        let synced_src =
            sync_bpm_to_source(&before_score.authored_bundle, 132.0, &PlanLimits::song())
                .expect("sync bpm");
        let after_bpm = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", synced_src.clone()),
            None,
        )
        .expect("compile after bpm sync");
        assert!((after_bpm.authored_bpm - 132.0).abs() < 0.01);
        assert_eq!(
            check_melody_guard(&before_score, &after_bpm, &node_id, &pat_id),
            MelodyGuardStatus::Intact
        );

        // Altering a note on an unrelated track (`piano` / `keys_part`) stays Intact!
        let other_track_src = updated_src.replacen("pitch = E4;", "pitch = F4;", 1);
        let after_other = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", other_track_src),
            None,
        )
        .expect("compile unrelated track edit");
        assert_eq!(
            check_melody_guard(&before_score, &after_other, &node_id, &pat_id),
            MelodyGuardStatus::Intact
        );

        // Altering a note inside `melody_part` triggers the MelodyGuard!
        let idx = updated_src
            .rfind("pitch = E4;")
            .expect("captured E4 inside melody_part");
        let mut mutated_src = updated_src.clone();
        mutated_src.replace_range(idx..idx + "pitch = E4;".len(), "pitch = F4;");
        let after_mut = compile_score_from_bundle(
            PathBuf::from("capture_test.maac"),
            PathBuf::from("."),
            SourceBundle::new("capture_test.maac", mutated_src),
            None,
        )
        .expect("compile mutated melody");
        let status = check_melody_guard(&before_score, &after_mut, &node_id, &pat_id);
        assert!(
            matches!(status, MelodyGuardStatus::Modified { changed: 1, .. }),
            "expected Modified(changed: 1), got {status:?}"
        );
        assert!(status.warning_badge().is_some());
    }
}
