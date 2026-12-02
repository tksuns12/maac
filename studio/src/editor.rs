//! Transactional `.maac` note editor powered by `maac::editing::SourceDocument`
//! and `maac::editing::BundleEditContext::checking_compile`.
//!
//! Every edit is validated atomically against the full bundle and compiler
//! before committing; untouched source comments and formatting are preserved
//! byte-for-byte.

use std::collections::BTreeSet;

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

const PITCH_NAMES: [&str; 12] = [
    "C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B",
];

#[derive(Clone, Debug)]
pub struct NoteSourceInfo {
    pub path: Vec<String>,
    pub kind: String,
    pub pitch_symbol: Option<String>,
    pub pitch_midi: Option<i32>,
    pub chord_pitches: Vec<String>,
    pub chord_pitches_midi: Vec<i32>,
    pub strum_dir: Option<String>,
    pub slur: bool,
    pub slide_ms: Option<i64>,
    pub expressions: Vec<(String, String)>,
    pub hit_key: Option<String>,
    pub at_q: (i64, i64),
    pub dur_q: (i64, i64),
    pub velocity: Option<f32>,
    pub pattern_length_q: Option<(i64, i64)>,
}

/// Curated pure-MaaC per-note expression presets (`vibrato` / `curve` + child `expression`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpressionPreset {
    Vibrato,
    PitchScoop,
    PitchFall,
    GainSwell,
    ClearAll,
}

#[derive(Clone, Debug)]
pub enum NoteEdit {
    SetPitchMidi(i32),
    SetChordPitches(Vec<i32>),
    SetChordStrum(Option<String>),
    SetSlur(bool),
    SetSlideMs(Option<i64>),
    ApplyExpressionPreset(ExpressionPreset),
    SetHitKey(String),
    ShiftAtQuarter16ths(i64),
    ShiftDurQuarter16ths(i64),
    QuantizeAt(i64),
    SetVelocity(f32),
    Duplicate,
    Delete,
}

#[derive(Clone, Debug)]
pub enum BatchNoteEdit {
    ShiftPitchSemitones(i32),
    ShiftAtQuarter16ths(i64),
    ShiftDurQuarter16ths(i64),
    QuantizeAt(i64),
    SetVelocity(f32),
    Delete,
}

/// Convert a MIDI note number (`0..=127`, where 60 = `C4`, 69 = `A4`) into a
/// MaaC pitch symbol such as `"C4"` or `"F#5"`.
pub fn midi_to_pitch_symbol(midi: i32) -> String {
    let clamped = midi.clamp(12, 119);
    let pc = clamped.rem_euclid(12) as usize;
    let octave = (clamped / 12) - 1;
    format!("{}{octave}", PITCH_NAMES[pc])
}

/// Parse a MaaC pitch symbol (`C4`, `F#3`, `Bb2`, etc.) into a MIDI note number.
pub fn pitch_symbol_to_midi(symbol: &str) -> Option<i32> {
    let bytes = symbol.as_bytes();
    if bytes.len() < 2 {
        return None;
    }
    let base = match bytes[0] {
        b'C' => 0,
        b'D' => 2,
        b'E' => 4,
        b'F' => 5,
        b'G' => 7,
        b'A' => 9,
        b'B' => 11,
        _ => return None,
    };
    let mut idx = 1usize;
    let mut accidental = 0i32;
    while idx < bytes.len() {
        match bytes[idx] {
            b'#' => {
                accidental += 1;
                idx += 1;
            }
            b'b' => {
                accidental -= 1;
                idx += 1;
            }
            _ => break,
        }
    }
    let octave: i32 = symbol[idx..].parse().ok()?;
    Some((octave + 1) * 12 + base + accidental)
}

/// Inspect an authored note/chord at `source_path` inside the entry document of
/// `bundle`. Returns `None` if the object is not in the entry document (e.g.
/// inside an imported library) or is not a `note`/`chord`.
pub fn inspect_note_in_bundle(
    bundle: &SourceBundle,
    source_path: &[String],
) -> Option<NoteSourceInfo> {
    if source_path.is_empty() {
        return None;
    }
    let entry_src = bundle.sources.get(&bundle.entry)?;
    let doc = SourceDocument::parse(entry_src).ok()?;
    let tree = doc.authored().tree();
    let obj = lookup_object(tree, source_path)?;
    let kind = obj.get("kind")?.as_str()?.to_owned();
    if kind != "note" && kind != "chord" && kind != "hit" {
        return None;
    }
    let fields = obj.get("fields")?.as_object()?;
    let at_q = fields.get("at").and_then(read_quantity_q).unwrap_or((0, 1));
    let dur_q = fields
        .get("dur")
        .and_then(read_quantity_q)
        .unwrap_or((1, 2));
    let pitch_symbol = fields
        .get("pitch")
        .and_then(|v| (v.get("t")?.as_str()? == "symbol").then(|| v.get("v")?.as_str()))
        .flatten()
        .map(str::to_owned);
    let pitch_midi = pitch_symbol.as_deref().and_then(pitch_symbol_to_midi);

    let mut chord_pitches = Vec::new();
    let mut chord_pitches_midi = Vec::new();
    if let Some(items) = fields
        .get("pitches")
        .and_then(|v| (v.get("t")?.as_str()? == "list").then(|| v.get("items")?.as_array()))
        .flatten()
    {
        for item in items {
            if item.get("t").and_then(|v| v.as_str()) == Some("symbol") {
                if let Some(sym) = item.get("v").and_then(|v| v.as_str()) {
                    if let Some(m) = pitch_symbol_to_midi(sym) {
                        chord_pitches.push(sym.to_owned());
                        chord_pitches_midi.push(m);
                    }
                }
            }
        }
    }
    let strum_dir = fields
        .get("strum")
        .and_then(|v| (v.get("t")?.as_str()? == "symbol").then(|| v.get("v")?.as_str()))
        .flatten()
        .map(str::to_owned);
    let slur = fields
        .get("slur")
        .and_then(|v| (v.get("t")?.as_str()? == "bool").then(|| v.get("v")?.as_bool()))
        .flatten()
        .unwrap_or(false);
    let slide_ms = fields.get("slide").and_then(read_quantity_ms);

    let mut expressions = Vec::new();
    if let Some(children) = obj.get("children").and_then(|v| v.as_object()) {
        for (cid, child) in children {
            if child.get("kind").and_then(|v| v.as_str()) != Some("expression") {
                continue;
            }
            let ekind = child
                .pointer("/fields/kind/v")
                .and_then(|v| v.as_str())
                .unwrap_or("expr");
            let mut tags = Vec::new();
            if let Some(c) = child
                .pointer("/fields/curve/path/0")
                .and_then(|v| v.as_str())
            {
                tags.push(format!("curve &{c}"));
            }
            if let Some(v) = child
                .pointer("/fields/vibrato/path/0")
                .and_then(|v| v.as_str())
            {
                tags.push(format!("vib &{v}"));
            }
            let desc = if tags.is_empty() {
                ekind.to_owned()
            } else {
                format!("{ekind}: {}", tags.join(" + "))
            };
            expressions.push((cid.clone(), desc));
        }
    }

    let hit_key = fields
        .get("key")
        .and_then(|v| (v.get("t")?.as_str()? == "string").then(|| v.get("v")?.as_str()))
        .flatten()
        .map(str::to_owned);
    let velocity = fields.get("velocity").and_then(read_number_f32);

    let pattern_length_q = if source_path.len() >= 2 {
        lookup_object(tree, &source_path[..source_path.len() - 1])
            .and_then(|parent| parent.pointer("/fields/length"))
            .and_then(read_quantity_q)
    } else {
        None
    };

    Some(NoteSourceInfo {
        path: source_path.to_vec(),
        kind,
        pitch_symbol,
        pitch_midi,
        chord_pitches,
        chord_pitches_midi,
        strum_dir,
        slur,
        slide_ms,
        expressions,
        hit_key,
        at_q,
        dur_q,
        velocity,
        pattern_length_q,
    })
}

/// Apply one transactional `NoteEdit` to the entry source of `bundle`,
/// validating through `BundleEditContext::new(&bundle)?.checking_compile(limits)`.
/// Returns the updated `SourceBundle` and a short human-readable summary.
pub fn apply_note_edit(
    bundle: &SourceBundle,
    source_path: &[String],
    edit: NoteEdit,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let info = inspect_note_in_bundle(bundle, source_path)
        .ok_or_else(|| "selected note lives outside the editable entry document".to_string())?;

    let (ops, summary) = build_operations(doc.authored().tree(), &info, edit)?;
    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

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

/// Apply one `BatchNoteEdit` across many unique note `source_paths` in a single
/// atomic Protocol 2 transaction (so one Undo reverts the entire batch).
pub fn apply_batch_note_edit(
    bundle: &SourceBundle,
    source_paths: &[Vec<String>],
    edit: BatchNoteEdit,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;

    let mut seen: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut ops: Vec<Operation> = Vec::new();
    let mut touched = 0usize;

    for sp in source_paths {
        if sp.is_empty() || !seen.insert(sp.clone()) {
            continue;
        }
        let Some(info) = inspect_note_in_bundle(bundle, sp) else {
            continue;
        };
        let single_edit = match &edit {
            BatchNoteEdit::ShiftPitchSemitones(delta) => {
                if let Some(midi) = info.pitch_midi {
                    NoteEdit::SetPitchMidi(midi + *delta)
                } else if !info.chord_pitches_midi.is_empty() {
                    NoteEdit::SetChordPitches(
                        info.chord_pitches_midi
                            .iter()
                            .map(|m| (m + *delta).clamp(12, 119))
                            .collect(),
                    )
                } else {
                    continue;
                }
            }
            BatchNoteEdit::ShiftAtQuarter16ths(d) => NoteEdit::ShiftAtQuarter16ths(*d),
            BatchNoteEdit::ShiftDurQuarter16ths(d) => NoteEdit::ShiftDurQuarter16ths(*d),
            BatchNoteEdit::QuantizeAt(subdiv) => NoteEdit::QuantizeAt(*subdiv),
            BatchNoteEdit::SetVelocity(v) => NoteEdit::SetVelocity(*v),
            BatchNoteEdit::Delete => NoteEdit::Delete,
        };
        let (mut note_ops, _) = build_operations(doc.authored().tree(), &info, single_edit)?;
        ops.append(&mut note_ops);
        touched += 1;
    }

    if ops.is_empty() {
        return Err("no editable notes in selection".into());
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let summary = match edit {
        BatchNoteEdit::ShiftPitchSemitones(d) => format!("Transposed {touched} notes ({d:+})"),
        BatchNoteEdit::ShiftAtQuarter16ths(d) => format!("Shifted {touched} notes ({d:+}/4q)"),
        BatchNoteEdit::ShiftDurQuarter16ths(d) => format!("Resized {touched} notes ({d:+}/4q)"),
        BatchNoteEdit::QuantizeAt(subdiv) => {
            format!("Quantized {touched} notes to 1/{}", (subdiv * 4).max(4))
        }
        BatchNoteEdit::SetVelocity(v) => format!("Set velocity {:.2} on {touched} notes", v),
        BatchNoteEdit::Delete => format!("Deleted {touched} notes"),
    };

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

/// Split a shared placement into an independent pattern using Protocol 2's
/// `BundleEditContext::prepare_materialize_instance`, returning the updated
/// bundle and the remapped event address for `event_address`.
pub fn materialize_note_placement(
    bundle: &SourceBundle,
    event_address: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, Option<String>, String), String> {
    let placement_id = event_address
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "cannot determine placement ID from note address".to_string())?;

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
        .ok_or_else(|| "missing objects map".to_string())?;
    if objects
        .get(placement_id)
        .and_then(|o| o.get("kind"))
        .and_then(|k| k.as_str())
        != Some("place")
    {
        return Err(format!(
            "placement `{placement_id}` is not editable in the entry document"
        ));
    }

    let mut suffix = 1usize;
    let new_pat_id = loop {
        let candidate = if suffix == 1 {
            format!("{placement_id}_unique")
        } else {
            format!("{placement_id}_unique_{suffix}")
        };
        if !objects.contains_key(&candidate) {
            break candidate;
        }
        suffix += 1;
    };

    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    let plan = context
        .prepare_materialize_instance(doc.authored(), placement_id, &new_pat_id)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    doc.apply(&plan.transaction, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let remapped_addr = plan
        .mappings
        .iter()
        .find(|m| m.old_event_address == event_address)
        .map(|m| m.new_event_address.clone());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let summary = format!("Made `{placement_id}` unique → `{new_pat_id}`");
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        remapped_addr,
        summary,
    ))
}

/// Insert a new `note` directly into the entry document's leaf `pattern`
/// covering `(track_name, score_q)`, compensating for any `transpose` on
/// enclosing `place`/`use` statements so the inserted note sounds at `midi_pitch`.
pub fn add_note_at_score_pos(
    bundle: &SourceBundle,
    track_name: &str,
    score_q: f64,
    midi_pitch: i32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, Vec<String>, String), String> {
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

    // Find all `track` object IDs targeting `node <track_name>`.
    let track_ids: BTreeSet<String> = objects
        .iter()
        .filter_map(|(id, obj)| {
            if obj.get("kind")?.as_str()? != "track" {
                return None;
            }
            let target_node = obj
                .pointer("/fields/target/path/0")
                .and_then(|v| v.as_str())?;
            (target_node == track_name).then(|| id.clone())
        })
        .collect();

    if track_ids.is_empty() {
        return Err(format!(
            "no editable track targeting `{track_name}` in entry document"
        ));
    }

    // Find a `place` on one of those tracks covering `score_q` (or fallback to nearest place).
    let mut chosen: Option<(String, f64, i32)> = None;
    let mut nearest: Option<(f64, String, f64, i32)> = None;

    for obj in objects.values() {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
            continue;
        }
        let Some(trk_id) = obj.pointer("/fields/track/path/0").and_then(|v| v.as_str()) else {
            continue;
        };
        if !track_ids.contains(trk_id) {
            continue;
        }
        let Some(pat_id) = obj
            .pointer("/fields/pattern/path/0")
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(pat_len) = pattern_length_f64(objects, pat_id) else {
            continue;
        };
        let place_at = obj
            .pointer("/fields/at")
            .and_then(read_quantity_q)
            .map(frac_to_f64)
            .unwrap_or(0.0);
        let count = obj
            .pointer("/fields/count")
            .and_then(read_number_f32)
            .map(|c| c.round().max(1.0) as i64)
            .unwrap_or(1);
        let place_transpose = obj
            .pointer("/fields/transpose")
            .and_then(read_transpose_semitones)
            .unwrap_or(0);
        let total_len = pat_len * (count as f64);
        if score_q >= place_at - 0.01 && score_q < place_at + total_len - 0.01 {
            let local_q = (score_q - place_at).rem_euclid(pat_len);
            chosen = Some((pat_id.to_owned(), local_q, place_transpose));
            break;
        }
        let dist = if score_q < place_at {
            place_at - score_q
        } else {
            score_q - (place_at + total_len)
        };
        if nearest.as_ref().is_none_or(|n| dist < n.0) {
            let clamped_local = (score_q - place_at).clamp(0.0, (pat_len - 0.25).max(0.0));
            nearest = Some((dist, pat_id.to_owned(), clamped_local, place_transpose));
        }
    }

    let (mut pat_id, mut local_q, mut transpose_semis) = chosen
        .or_else(|| nearest.map(|(_, p, q, t)| (p, q, t)))
        .ok_or_else(|| format!("no editable placement found for track `{track_name}`"))?;

    // Descend through nested `use` children to find the concrete leaf `pattern`.
    for _ in 0..8 {
        let Some(pat_obj) = objects.get(&pat_id) else {
            break;
        };
        let Some(children) = pat_obj.get("children").and_then(|v| v.as_object()) else {
            break;
        };
        let matching_use = children.values().find_map(|child| {
            if child.get("kind").and_then(|k| k.as_str()) != Some("use") {
                return None;
            }
            let target_pat = child
                .pointer("/fields/pattern/path/0")
                .and_then(|v| v.as_str())?;
            let child_len = pattern_length_f64(objects, target_pat)?;
            let use_at = child
                .pointer("/fields/at")
                .and_then(read_quantity_q)
                .map(frac_to_f64)
                .unwrap_or(0.0);
            let count = child
                .pointer("/fields/count")
                .and_then(read_number_f32)
                .map(|c| c.round().max(1.0) as i64)
                .unwrap_or(1);
            let total = child_len * (count as f64);
            if local_q >= use_at - 0.01 && local_q < use_at + total - 0.01 {
                let inner_q = (local_q - use_at).rem_euclid(child_len);
                let use_tr = child
                    .pointer("/fields/transpose")
                    .and_then(read_transpose_semitones)
                    .unwrap_or(0);
                Some((target_pat.to_owned(), inner_q, use_tr))
            } else {
                None
            }
        });
        if let Some((next_pat, next_q, next_tr)) = matching_use {
            pat_id = next_pat;
            local_q = next_q;
            transpose_semis += next_tr;
        } else {
            break;
        }
    }

    let leaf_pat = objects
        .get(&pat_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("pattern"))
        .ok_or_else(|| format!("target pattern `{pat_id}` is not editable in entry document"))?;
    let pat_len_q = leaf_pat
        .pointer("/fields/length")
        .and_then(read_quantity_q)
        .unwrap_or((4, 1));
    let pat_len_f = frac_to_f64(pat_len_q);

    // Quantize local onset to nearest 1/4q (16th note), clamped inside pattern length.
    let q16 = (local_q * 4.0)
        .round()
        .clamp(0.0, ((pat_len_f * 4.0) - 1.0).max(0.0)) as i64;
    let dur_16 = if (pat_len_f * 4.0) as i64 - q16 >= 2 {
        2
    } else {
        1
    };

    let authored_midi = (midi_pitch - transpose_semis).clamp(12, 119);
    let pitch_sym = midi_to_pitch_symbol(authored_midi);

    let existing: BTreeSet<String> = leaf_pat
        .get("children")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let mut suffix = 1usize;
    let new_id = loop {
        let candidate = format!("add_{suffix}");
        if !existing.contains(&candidate) {
            break candidate;
        }
        suffix += 1;
    };

    let note_obj = json!({
        "kind": "note",
        "fields": {
            "at": quantity_q_json(q16, 4),
            "dur": quantity_q_json(dur_16, 4),
            "pitch": { "t": "symbol", "v": pitch_sym },
            "velocity": { "t": "number", "n": "7", "d": "10" }
        },
        "children": {}
    });

    let op = Operation::InsertObject {
        parent: vec![pat_id.clone()],
        id: new_id.clone(),
        object_value: note_obj,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let new_path = vec![pat_id.clone(), new_id.clone()];
    let summary = format!("Added {pitch_sym} in {pat_id} @ {}", format_q(q16, 4));
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        new_path,
        summary,
    ))
}

/// One note to insert during an atomic batch recording commit (e.g. live MIDI overdub).
#[derive(Clone, Copy, Debug)]
pub struct BatchInsertNote {
    pub score_q: f64,
    pub dur_q: f64,
    pub midi_pitch: i32,
    pub velocity: f32,
}

/// Insert a batch of recorded notes into `track_name`'s editable leaf patterns
/// in one single atomic `maac::editing::Transaction`.
pub fn add_notes_batch_at_score_pos(
    bundle: &SourceBundle,
    track_name: &str,
    notes: &[BatchInsertNote],
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, Vec<Vec<String>>, String), String> {
    if notes.is_empty() {
        return Err("no recorded notes to insert".into());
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

    let track_ids: BTreeSet<String> = objects
        .iter()
        .filter_map(|(id, obj)| {
            if obj.get("kind")?.as_str()? != "track" {
                return None;
            }
            let target_node = obj
                .pointer("/fields/target/path/0")
                .and_then(|v| v.as_str())?;
            (target_node == track_name).then(|| id.clone())
        })
        .collect();
    if track_ids.is_empty() {
        return Err(format!(
            "no editable track targeting `{track_name}` in entry document"
        ));
    }

    let mut per_pat_used: std::collections::HashMap<String, BTreeSet<String>> =
        std::collections::HashMap::new();
    let mut ops = Vec::with_capacity(notes.len());
    let mut new_paths = Vec::with_capacity(notes.len());

    for note in notes {
        let mut chosen: Option<(String, f64, i32)> = None;
        let mut nearest: Option<(f64, String, f64, i32)> = None;
        for obj in objects.values() {
            if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
                continue;
            }
            let Some(trk_id) = obj.pointer("/fields/track/path/0").and_then(|v| v.as_str()) else {
                continue;
            };
            if !track_ids.contains(trk_id) {
                continue;
            }
            let Some(pat_id) = obj
                .pointer("/fields/pattern/path/0")
                .and_then(|v| v.as_str())
            else {
                continue;
            };
            let Some(pat_len) = pattern_length_f64(objects, pat_id) else {
                continue;
            };
            let place_at = obj
                .pointer("/fields/at")
                .and_then(read_quantity_q)
                .map(frac_to_f64)
                .unwrap_or(0.0);
            let count = obj
                .pointer("/fields/count")
                .and_then(read_number_f32)
                .map(|c| c.round().max(1.0) as i64)
                .unwrap_or(1);
            let place_tr = obj
                .pointer("/fields/transpose")
                .and_then(read_transpose_semitones)
                .unwrap_or(0);
            let total_len = pat_len * (count as f64);
            if note.score_q >= place_at - 0.01 && note.score_q < place_at + total_len - 0.01 {
                let local_q = (note.score_q - place_at).rem_euclid(pat_len);
                chosen = Some((pat_id.to_owned(), local_q, place_tr));
                break;
            }
            let dist = if note.score_q < place_at {
                place_at - note.score_q
            } else {
                note.score_q - (place_at + total_len)
            };
            if nearest.as_ref().is_none_or(|n| dist < n.0) {
                let clamped = (note.score_q - place_at).clamp(0.0, (pat_len - 0.125).max(0.0));
                nearest = Some((dist, pat_id.to_owned(), clamped, place_tr));
            }
        }

        let Some((mut pat_id, mut local_q, mut transpose_semis)) =
            chosen.or_else(|| nearest.map(|(_, p, q, t)| (p, q, t)))
        else {
            continue;
        };

        for _ in 0..8 {
            let Some(pat_obj) = objects.get(&pat_id) else {
                break;
            };
            let Some(children) = pat_obj.get("children").and_then(|v| v.as_object()) else {
                break;
            };
            let matching_use = children.values().find_map(|child| {
                if child.get("kind").and_then(|k| k.as_str()) != Some("use") {
                    return None;
                }
                let target_pat = child
                    .pointer("/fields/pattern/path/0")
                    .and_then(|v| v.as_str())?;
                let child_len = pattern_length_f64(objects, target_pat)?;
                let use_at = child
                    .pointer("/fields/at")
                    .and_then(read_quantity_q)
                    .map(frac_to_f64)
                    .unwrap_or(0.0);
                let count = child
                    .pointer("/fields/count")
                    .and_then(read_number_f32)
                    .map(|c| c.round().max(1.0) as i64)
                    .unwrap_or(1);
                let total = child_len * (count as f64);
                if local_q >= use_at - 0.01 && local_q < use_at + total - 0.01 {
                    let inner_q = (local_q - use_at).rem_euclid(child_len);
                    let use_tr = child
                        .pointer("/fields/transpose")
                        .and_then(read_transpose_semitones)
                        .unwrap_or(0);
                    Some((target_pat.to_owned(), inner_q, use_tr))
                } else {
                    None
                }
            });
            if let Some((next_pat, next_q, next_tr)) = matching_use {
                pat_id = next_pat;
                local_q = next_q;
                transpose_semis += next_tr;
            } else {
                break;
            }
        }

        let Some(leaf_pat) = objects
            .get(&pat_id)
            .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("pattern"))
        else {
            continue;
        };
        let pat_len_q = leaf_pat
            .pointer("/fields/length")
            .and_then(read_quantity_q)
            .unwrap_or((4, 1));
        let pat_len_f = frac_to_f64(pat_len_q);
        // Quantize to 1/8q (32nd-note resolution) so Free, 1/16, 1/8, and 1/4 all remain exact.
        let max_q8 = ((pat_len_f * 8.0) - 1.0).max(0.0);
        let at_q8 = (local_q * 8.0).round().clamp(0.0, max_q8) as i64;
        let max_dur_q8 = ((pat_len_f * 8.0) as i64 - at_q8).max(1);
        let dur_q8 = (note.dur_q * 8.0).round().clamp(1.0, max_dur_q8 as f64) as i64;
        let (at_n, at_d) = reduce_frac(at_q8, 8);
        let (dur_n, dur_d) = reduce_frac(dur_q8, 8);

        let authored_midi = (note.midi_pitch - transpose_semis).clamp(12, 119);
        let pitch_sym = midi_to_pitch_symbol(authored_midi);
        let pct = (note.velocity.clamp(0.05, 1.0) * 100.0).round() as i64;
        let (vn, vd) = reduce_frac(pct, 100);

        let used = per_pat_used.entry(pat_id.clone()).or_insert_with(|| {
            leaf_pat
                .get("children")
                .and_then(|v| v.as_object())
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default()
        });
        let mut suffix = 1usize;
        let new_id = loop {
            let candidate = format!("rec_{suffix}");
            if used.insert(candidate.clone()) {
                break candidate;
            }
            suffix += 1;
        };

        let note_obj = json!({
            "kind": "note",
            "fields": {
                "at": quantity_q_json(at_n, at_d),
                "dur": quantity_q_json(dur_n, dur_d),
                "pitch": { "t": "symbol", "v": pitch_sym },
                "velocity": { "t": "number", "n": vn.to_string(), "d": vd.to_string() }
            },
            "children": {}
        });
        ops.push(Operation::InsertObject {
            parent: vec![pat_id.clone()],
            id: new_id.clone(),
            object_value: note_obj,
        });
        new_paths.push(vec![pat_id, new_id]);
    }

    if ops.is_empty() {
        return Err(format!(
            "no editable placement found for track `{track_name}`"
        ));
    }

    let count = ops.len();
    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let summary = format!("Recorded {count} MIDI note(s) into `{track_name}`");
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        new_paths,
        summary,
    ))
}

/// Generate a clean, ready-to-play 4-bar starter `.maac` project template.
pub fn create_starter_project_source(project_name: &str) -> String {
    let mut id: String = project_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if id.is_empty() || !id.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        id = format!("song_{id}");
    }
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

tempo clock {{ points = [(0q, 110bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}

import studio {{ builtin = "std/studio/1.2.0"; }}

node piano {{ instrument = &studio.piano; config = {{ voices = 16; }}; }}
node drums {{ instrument = &studio.drums; }}
node mix {{ type = "core.sum/1"; config = {{ channels = 2; }}; }}

connect piano_mix {{ from = &piano:out; to = &mix:in; }}
connect drums_mix {{ from = &drums:out; to = &mix:in; }}

region loop_a {{ span = [0q, 16q]; label = "Main Loop"; }}

pattern melody {{ length = 16q;
  note n1 {{ at = 0q; dur = 2q; pitch = C4; velocity = 0.72; }}
  note n2 {{ at = 2q; dur = 2q; pitch = E4; velocity = 0.68; }}
  note n3 {{ at = 4q; dur = 2q; pitch = G4; velocity = 0.74; }}
  note n4 {{ at = 6q; dur = 2q; pitch = B4; velocity = 0.66; }}
  note n5 {{ at = 8q; dur = 2q; pitch = A4; velocity = 0.72; }}
  note n6 {{ at = 10q; dur = 2q; pitch = G4; velocity = 0.68; }}
  note n7 {{ at = 12q; dur = 2q; pitch = E4; velocity = 0.70; }}
  note n8 {{ at = 14q; dur = 2q; pitch = D4; velocity = 0.65; }}
}}

pattern beat {{ length = 4q;
  hit kick1  {{ at = 0q;   key = "kick";  velocity = 0.78; }}
  hit hat1   {{ at = 1/2q; key = "hat";   velocity = 0.40; }}
  hit snare1 {{ at = 1q;   key = "snare"; velocity = 0.66; }}
  hit hat2   {{ at = 3/2q; key = "hat";   velocity = 0.42; }}
  hit kick2  {{ at = 2q;   key = "kick";  velocity = 0.75; }}
  hit hat3   {{ at = 5/2q; key = "hat";   velocity = 0.40; }}
  hit snare2 {{ at = 3q;   key = "snare"; velocity = 0.68; }}
  hit hat4   {{ at = 7/2q; key = "hat";   velocity = 0.44; }}
}}

track keys {{ target = &piano:events; }}
track kit {{ target = &drums:events; }}

place main_keys {{ pattern = &melody; track = &keys; at = 0q; count = 1; }}
place main_kit  {{ pattern = &beat;   track = &kit;  at = 0q; count = 4; }}
"#
    )
}

/// One curated stdlib instrument preset offered in Studio's `+ Track` picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StdlibInstrumentPreset {
    pub category: &'static str,
    pub label: &'static str,
    pub builtin: &'static str,
    pub default_alias: &'static str,
    pub instrument_name: &'static str,
    pub default_node_id: &'static str,
    pub starter_pitch: &'static str,
    pub is_kit: bool,
}

pub const STDLIB_TRACK_PRESETS: &[StdlibInstrumentPreset] = &[
    // Studio (std/studio/1.2.0)
    StdlibInstrumentPreset {
        category: "Studio",
        label: "Piano",
        builtin: "std/studio/1.2.0",
        default_alias: "studio",
        instrument_name: "piano",
        default_node_id: "piano",
        starter_pitch: "C4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Studio",
        label: "Electric Piano",
        builtin: "std/studio/1.2.0",
        default_alias: "studio",
        instrument_name: "electric_piano",
        default_node_id: "epiano",
        starter_pitch: "C4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Studio",
        label: "Bass",
        builtin: "std/studio/1.2.0",
        default_alias: "studio",
        instrument_name: "bass",
        default_node_id: "bass",
        starter_pitch: "C3",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Studio",
        label: "Warm Pad",
        builtin: "std/studio/1.2.0",
        default_alias: "studio",
        instrument_name: "pad",
        default_node_id: "pad",
        starter_pitch: "C4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Studio",
        label: "Electric Guitar",
        builtin: "std/studio/1.2.0",
        default_alias: "studio",
        instrument_name: "electric_guitar",
        default_node_id: "eguitar",
        starter_pitch: "E4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Studio",
        label: "Drum Kit",
        builtin: "std/studio/1.2.0",
        default_alias: "studio",
        instrument_name: "drums",
        default_node_id: "drums",
        starter_pitch: "kick",
        is_kit: true,
    },
    // Orchestra (std/orchestra/1.0.0)
    StdlibInstrumentPreset {
        category: "Orchestra",
        label: "Violins",
        builtin: "std/orchestra/1.0.0",
        default_alias: "orchestra",
        instrument_name: "violins",
        default_node_id: "violins",
        starter_pitch: "G4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Orchestra",
        label: "Violas",
        builtin: "std/orchestra/1.0.0",
        default_alias: "orchestra",
        instrument_name: "violas",
        default_node_id: "violas",
        starter_pitch: "C4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Orchestra",
        label: "Cellos",
        builtin: "std/orchestra/1.0.0",
        default_alias: "orchestra",
        instrument_name: "cellos",
        default_node_id: "cellos",
        starter_pitch: "C3",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Orchestra",
        label: "Double Basses",
        builtin: "std/orchestra/1.0.0",
        default_alias: "orchestra",
        instrument_name: "basses",
        default_node_id: "basses",
        starter_pitch: "C2",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Orchestra",
        label: "Concert Harp",
        builtin: "std/orchestra/1.0.0",
        default_alias: "orchestra",
        instrument_name: "concert_harp",
        default_node_id: "harp",
        starter_pitch: "C4",
        is_kit: false,
    },
    // Acoustic (std/acoustic/1.0.0)
    StdlibInstrumentPreset {
        category: "Acoustic",
        label: "Nylon Guitar",
        builtin: "std/acoustic/1.0.0",
        default_alias: "acoustic",
        instrument_name: "nylon_guitar",
        default_node_id: "nylon",
        starter_pitch: "E4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Acoustic",
        label: "Steel Guitar",
        builtin: "std/acoustic/1.0.0",
        default_alias: "acoustic",
        instrument_name: "steel_guitar",
        default_node_id: "steel",
        starter_pitch: "E4",
        is_kit: false,
    },
    StdlibInstrumentPreset {
        category: "Acoustic",
        label: "Muted Guitar",
        builtin: "std/acoustic/1.0.0",
        default_alias: "acoustic",
        instrument_name: "muted_guitar",
        default_node_id: "muted_gtr",
        starter_pitch: "E3",
        is_kit: false,
    },
];

/// Update the entry document's project tempo (`tempo` object's `points` list)
/// atomically via `maac::editing`. If multiple tempo points exist, scales all
/// points proportionally so tempo ramps keep their relative shape.
pub fn set_project_bpm(
    bundle: &SourceBundle,
    new_bpm: f32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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
        })
        .ok_or_else(|| "no editable `tempo` object found in entry document".to_string())?
        .to_owned();

    let tempo_obj = objects
        .get(&tempo_id)
        .ok_or_else(|| format!("tempo object `{tempo_id}` not found in entry document"))?;
    let mut points = tempo_obj
        .pointer("/fields/points")
        .cloned()
        .ok_or_else(|| format!("tempo `{tempo_id}` has no `points` field"))?;

    let items = points
        .get_mut("items")
        .and_then(|v| v.as_array_mut())
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| format!("tempo `{tempo_id}` has empty `points`"))?;

    let old_bpm_0 = items[0]
        .pointer("/items/1")
        .and_then(read_quantity_bpm)
        .unwrap_or(target_f)
        .max(1.0);
    let scale = target_f / old_bpm_0;

    for (idx, pt) in items.iter_mut().enumerate() {
        let Some(tuple_items) = pt.get_mut("items").and_then(|v| v.as_array_mut()) else {
            continue;
        };
        if tuple_items.len() < 2 {
            continue;
        }
        let (bn, bd) = if idx == 0 {
            (target_n, target_d)
        } else {
            let cur = read_quantity_bpm(&tuple_items[1]).unwrap_or(old_bpm_0);
            let scaled = (cur * scale).clamp(30.0, 280.0);
            let half = (scaled * 2.0).round() as i64;
            reduce_frac(half, 2)
        };
        tuple_items[1] = json!({
            "t": "quantity",
            "n": bn.to_string(),
            "d": bd.to_string(),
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
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let summary = if target_d == 1 {
        format!("Tempo → {target_n} BPM")
    } else {
        format!("Tempo → {target_f:.1} BPM")
    };
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        summary,
    ))
}

/// Insert a new declared `region` into the entry document covering `[start_q, end_q]`.
pub fn add_region_to_project(
    bundle: &SourceBundle,
    start_q: f64,
    end_q: f64,
    label: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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

    let (proj_start_q, proj_end_q) = project_score_bounds_q(objects).unwrap_or((0.0, 16.0));
    let mut s_q = ((start_q * 4.0).round() / 4.0).clamp(proj_start_q, proj_end_q);
    let mut e_q = ((end_q * 4.0).round() / 4.0).clamp(proj_start_q, proj_end_q);
    if e_q <= s_q + 0.24 {
        e_q = (s_q + 4.0).min(proj_end_q);
    }
    if e_q <= s_q {
        s_q = proj_start_q;
        e_q = proj_end_q;
    }
    let (sn, sd) = reduce_frac((s_q * 4.0).round() as i64, 4);
    let (en, ed) = reduce_frac((e_q * 4.0).round() as i64, 4);

    let trimmed = label.trim();
    let clean_label = if trimmed.is_empty() {
        "Section"
    } else {
        trimmed
    };
    let base_id = slugify_ident(clean_label, "region");
    let region_id = unique_object_id(objects, &base_id);

    let region_obj = json!({
        "kind": "region",
        "fields": {
            "span": {
                "t": "list",
                "items": [quantity_q_json(sn, sd), quantity_q_json(en, ed)]
            },
            "label": { "t": "string", "v": clean_label }
        },
        "children": {}
    });

    let op = Operation::InsertObject {
        parent: Vec::new(),
        id: region_id.clone(),
        object_value: region_obj,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let summary = format!(
        "Added region \"{clean_label}\" [{}, {}]",
        format_q(sn, sd),
        format_q(en, ed)
    );
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        summary,
    ))
}

/// Remove a declared `region` by object id from the entry document.
pub fn delete_region_from_project(
    bundle: &SourceBundle,
    region_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;

    let op = Operation::DeleteObject {
        object: vec![region_id.to_owned()],
        expect_object: None,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!("Removed region `{region_id}`"),
    ))
}

/// Atomically add a new stdlib instrument track (`import` if needed, `node`,
/// `connect` to the project's summing bus, starter `pattern`, `track`, `place`)
/// into the entry `.maac` document.
pub fn add_stdlib_track_to_project(
    bundle: &SourceBundle,
    preset: StdlibInstrumentPreset,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String, String), String> {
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

    let (bus_id, bus_port) = find_sum_bus_target(objects).ok_or_else(|| {
        "cannot find a `core.sum/1` mix bus in the entry document to route the new track"
            .to_string()
    })?;

    let mut ops = Vec::new();
    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();

    // 1. Reuse existing import for `preset.builtin`, or insert a new one.
    let existing_alias = objects.iter().find_map(|(id, obj)| {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("import") {
            return None;
        }
        let b = obj.pointer("/fields/builtin/v").and_then(|v| v.as_str())?;
        (b == preset.builtin).then(|| id.clone())
    });
    let alias = match existing_alias {
        Some(a) => a,
        None => {
            let a = reserve_unique_id(&mut reserved, preset.default_alias);
            ops.push(Operation::InsertObject {
                parent: Vec::new(),
                id: a.clone(),
                object_value: json!({
                    "kind": "import",
                    "fields": {
                        "builtin": { "t": "string", "v": preset.builtin }
                    },
                    "children": {}
                }),
            });
            a
        }
    };

    // 2. Create instrument node + mix bus connection.
    let node_id = reserve_unique_id(&mut reserved, preset.default_node_id);
    let mut node_fields = serde_json::Map::new();
    node_fields.insert(
        "instrument".into(),
        json!({ "t": "ref", "path": [alias, preset.instrument_name], "port": null }),
    );
    if !preset.is_kit {
        node_fields.insert(
            "config".into(),
            json!({
                "t": "record",
                "fields": {
                    "voices": { "t": "number", "n": "8", "d": "1" }
                }
            }),
        );
    }
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: node_id.clone(),
        object_value: json!({
            "kind": "node",
            "fields": Value::Object(node_fields),
            "children": {}
        }),
    });

    let conn_id = reserve_unique_id(&mut reserved, &format!("{node_id}_mix"));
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

    // 3. Create editable starter pattern (4q, with 1 starter note or drum hit so the track
    //    immediately appears on the timeline and is ready for piano-roll / MIDI authoring).
    let (proj_start_q, proj_end_q) = project_score_bounds_q(objects).unwrap_or((0.0, 16.0));
    let pat_len_q = (proj_end_q - proj_start_q).clamp(4.0, 16.0).floor() as i64;
    let pat_id = reserve_unique_id(&mut reserved, &format!("{node_id}_part"));
    let starter_child = if preset.is_kit {
        json!({
            "h1": {
                "kind": "hit",
                "fields": {
                    "at": quantity_q_json(0, 1),
                    "key": { "t": "string", "v": preset.starter_pitch },
                    "velocity": { "t": "number", "n": "7", "d": "10" }
                },
                "children": {}
            }
        })
    } else {
        json!({
            "n1": {
                "kind": "note",
                "fields": {
                    "at": quantity_q_json(0, 1),
                    "dur": quantity_q_json(2, 1),
                    "pitch": { "t": "symbol", "v": preset.starter_pitch },
                    "velocity": { "t": "number", "n": "7", "d": "10" }
                },
                "children": {}
            }
        })
    };
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: pat_id.clone(),
        object_value: json!({
            "kind": "pattern",
            "fields": {
                "length": quantity_q_json(pat_len_q.max(4), 1)
            },
            "children": starter_child
        }),
    });

    // 4. Create track & placement.
    let track_id = reserve_unique_id(&mut reserved, &format!("{node_id}_trk"));
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: track_id.clone(),
        object_value: json!({
            "kind": "track",
            "fields": {
                "target": { "t": "ref", "path": [node_id], "port": "events" }
            },
            "children": {}
        }),
    });

    let place_id = reserve_unique_id(&mut reserved, &format!("{node_id}_place"));
    let (start_n, start_d) = reduce_frac((proj_start_q * 4.0).round() as i64, 4);
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: place_id,
        object_value: json!({
            "kind": "place",
            "fields": {
                "pattern": { "t": "ref", "path": [pat_id], "port": null },
                "track": { "t": "ref", "path": [track_id], "port": null },
                "at": quantity_q_json(start_n, start_d),
                "count": { "t": "number", "n": "1", "d": "1" }
            },
            "children": {}
        }),
    });

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let summary = format!("Added {} track `{node_id}`", preset.label);
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        node_id,
        summary,
    ))
}

/// Summary of one `place` object targeting a track's instrument node in the entry document.
#[derive(Clone, Debug)]
pub struct PlacementInfo {
    pub place_id: String,
    pub pattern_id: String,
    pub pattern_editable: bool,
    pub pattern_length_q: (i64, i64),
    pub at_q: (i64, i64),
    pub count: u32,
}

impl PlacementInfo {
    pub fn end_q_f64(&self) -> f64 {
        frac_to_f64(self.at_q) + frac_to_f64(self.pattern_length_q) * (self.count as f64)
    }
}

/// Extract all `place` blocks in the entry document grouped by target instrument `node_id`.
pub fn extract_placements_by_node(
    bundle: &SourceBundle,
) -> std::collections::BTreeMap<String, Vec<PlacementInfo>> {
    let mut grouped: std::collections::BTreeMap<String, Vec<PlacementInfo>> =
        std::collections::BTreeMap::new();
    let Some(entry_src) = bundle.sources.get(&bundle.entry) else {
        return grouped;
    };
    let Ok(doc) = SourceDocument::parse(entry_src) else {
        return grouped;
    };
    let tree = doc.authored().tree();
    let Some(objects) = tree.get("objects").and_then(|v| v.as_object()) else {
        return grouped;
    };

    // Map track_id -> target instrument node_id
    let mut track_to_node: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    for (id, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("track") {
            continue;
        }
        if let Some(target_node) = obj
            .pointer("/fields/target/path/0")
            .and_then(|v| v.as_str())
        {
            track_to_node.insert(id.clone(), target_node.to_owned());
        }
    }

    for (place_id, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
            continue;
        }
        let Some(track_id) = obj.pointer("/fields/track/path/0").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(node_id) = track_to_node.get(track_id) else {
            continue;
        };
        let Some(pat_path) = obj
            .pointer("/fields/pattern/path")
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        let pattern_id = pat_path
            .iter()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(".");
        let pattern_editable = pat_path.len() == 1
            && objects
                .get(&pattern_id)
                .is_some_and(|p| p.get("kind").and_then(|k| k.as_str()) == Some("pattern"));
        let pattern_length_q = if pattern_editable {
            objects
                .get(&pattern_id)
                .and_then(|p| p.pointer("/fields/length"))
                .and_then(read_quantity_q)
                .unwrap_or((4, 1))
        } else {
            (4, 1)
        };
        let at_q = obj
            .pointer("/fields/at")
            .and_then(read_quantity_q)
            .unwrap_or((0, 1));
        let count = obj
            .pointer("/fields/count")
            .and_then(read_number_f32)
            .map(|v| v.round().clamp(1.0, 999.0) as u32)
            .unwrap_or(1);

        grouped
            .entry(node_id.clone())
            .or_default()
            .push(PlacementInfo {
                place_id: place_id.clone(),
                pattern_id,
                pattern_editable,
                pattern_length_q,
                at_q,
                count,
            });
    }

    for list in grouped.values_mut() {
        list.sort_by(|a, b| {
            cmp_frac(a.at_q, b.at_q)
                .cmp(&0)
                .then_with(|| a.place_id.cmp(&b.place_id))
        });
    }
    grouped
}

/// Shift a `place` object's `at` beat position by `delta_q`, auto-extending `project.score`
/// if the placement now reaches past the project's end.
pub fn edit_placement_at_q(
    bundle: &SourceBundle,
    place_id: &str,
    delta_q: (i64, i64),
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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
    let place = objects
        .get(place_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("place"))
        .ok_or_else(|| format!("placement `{place_id}` not found in entry document"))?;

    let cur_at = place
        .pointer("/fields/at")
        .and_then(read_quantity_q)
        .unwrap_or((0, 1));
    let mut next_at = add_frac(cur_at, delta_q);
    if cmp_frac(next_at, (0, 1)) < 0 {
        next_at = (0, 1);
    }
    let pat_len = place
        .pointer("/fields/pattern/path/0")
        .and_then(|v| v.as_str())
        .and_then(|pid| objects.get(pid))
        .and_then(|p| p.pointer("/fields/length"))
        .and_then(read_quantity_q)
        .unwrap_or((4, 1));
    let count = place
        .pointer("/fields/count")
        .and_then(read_number_f32)
        .map(|v| v.round().max(1.0) as i64)
        .unwrap_or(1);
    let end_q = add_frac(next_at, (pat_len.0 * count, pat_len.1));

    let mut ops = vec![Operation::Set {
        object: vec![place_id.to_owned()],
        field: vec!["at".into()],
        value: quantity_q_json(next_at.0, next_at.1),
        expect: None,
        expect_absent: false,
    }];
    if let Some(score_op) = extend_score_end_op_if_needed(objects, end_q) {
        ops.push(score_op);
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!(
            "Moved placement `{place_id}` → {}",
            format_q(next_at.0, next_at.1)
        ),
    ))
}

/// Increment or decrement a `place` object's repeat `count`, auto-extending `project.score`.
pub fn edit_placement_count(
    bundle: &SourceBundle,
    place_id: &str,
    delta: i32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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
    let place = objects
        .get(place_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("place"))
        .ok_or_else(|| format!("placement `{place_id}` not found in entry document"))?;

    let cur_count = place
        .pointer("/fields/count")
        .and_then(read_number_f32)
        .map(|v| v.round().clamp(1.0, 128.0) as i32)
        .unwrap_or(1);
    let next_count = (cur_count + delta).clamp(1, 128);
    if next_count == cur_count {
        return Err("placement repeat count is already at its limit".into());
    }
    let at_q = place
        .pointer("/fields/at")
        .and_then(read_quantity_q)
        .unwrap_or((0, 1));
    let pat_len = place
        .pointer("/fields/pattern/path/0")
        .and_then(|v| v.as_str())
        .and_then(|pid| objects.get(pid))
        .and_then(|p| p.pointer("/fields/length"))
        .and_then(read_quantity_q)
        .unwrap_or((4, 1));
    let end_q = add_frac(at_q, (pat_len.0 * next_count as i64, pat_len.1));

    let mut ops = vec![Operation::Set {
        object: vec![place_id.to_owned()],
        field: vec!["count".into()],
        value: json!({ "t": "number", "n": next_count.to_string(), "d": "1" }),
        expect: None,
        expect_absent: false,
    }];
    if let Some(score_op) = extend_score_end_op_if_needed(objects, end_q) {
        ops.push(score_op);
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!("Placement `{place_id}` repeats → ×{next_count}"),
    ))
}

/// Duplicate a `place` object immediately after its end, auto-extending `project.score`.
pub fn duplicate_placement_after(
    bundle: &SourceBundle,
    place_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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
    let place = objects
        .get(place_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("place"))
        .ok_or_else(|| format!("placement `{place_id}` not found in entry document"))?;

    let at_q = place
        .pointer("/fields/at")
        .and_then(read_quantity_q)
        .unwrap_or((0, 1));
    let count = place
        .pointer("/fields/count")
        .and_then(read_number_f32)
        .map(|v| v.round().clamp(1.0, 128.0) as i64)
        .unwrap_or(1);
    let pat_len = place
        .pointer("/fields/pattern/path/0")
        .and_then(|v| v.as_str())
        .and_then(|pid| objects.get(pid))
        .and_then(|p| p.pointer("/fields/length"))
        .and_then(read_quantity_q)
        .unwrap_or((4, 1));

    let span_q = reduce_frac(pat_len.0 * count, pat_len.1);
    let new_at = add_frac(at_q, span_q);
    let new_end = add_frac(new_at, span_q);
    let new_id = unique_object_id(objects, place_id);

    let mut copy = place.clone();
    if let Some(fields) = copy.get_mut("fields").and_then(|v| v.as_object_mut()) {
        fields.insert("at".into(), quantity_q_json(new_at.0, new_at.1));
    }

    let mut ops = vec![Operation::InsertObject {
        parent: Vec::new(),
        id: new_id.clone(),
        object_value: copy,
    }];
    if let Some(score_op) = extend_score_end_op_if_needed(objects, new_end) {
        ops.push(score_op);
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!(
            "Duplicated `{place_id}` as `{new_id}` @ {}",
            format_q(new_at.0, new_at.1)
        ),
    ))
}

/// Delete a `place` object from the entry document atomically.
pub fn delete_placement(
    bundle: &SourceBundle,
    place_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let op = Operation::DeleteObject {
        object: vec![place_id.to_owned()],
        expect_object: None,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!("Deleted placement `{place_id}`"),
    ))
}

/// Grow or shrink a `pattern` object's `length` (clamped safely above its latest child),
/// auto-extending `project.score` if any placement of this pattern now exceeds score end.
pub fn edit_pattern_length_q(
    bundle: &SourceBundle,
    pattern_id: &str,
    delta_q: (i64, i64),
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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
    let pat = objects
        .get(pattern_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("pattern"))
        .ok_or_else(|| format!("pattern `{pattern_id}` not found in entry document"))?;

    let cur_len = pat
        .pointer("/fields/length")
        .and_then(read_quantity_q)
        .unwrap_or((4, 1));
    let mut min_len = (1, 1);
    if let Some(children) = pat.get("children").and_then(|v| v.as_object()) {
        for child in children.values() {
            let at = child
                .pointer("/fields/at")
                .and_then(read_quantity_q)
                .unwrap_or((0, 1));
            let dur = child
                .pointer("/fields/dur")
                .and_then(read_quantity_q)
                .unwrap_or((1, 4));
            let child_end = add_frac(at, dur);
            if cmp_frac(child_end, min_len) > 0 {
                min_len = child_end;
            }
        }
    }

    let mut next_len = add_frac(cur_len, delta_q);
    if cmp_frac(next_len, min_len) < 0 {
        next_len = min_len;
    }
    if cmp_frac(next_len, cur_len) == 0 {
        return Err(format!(
            "pattern `{pattern_id}` cannot shrink below {}",
            format_q(min_len.0, min_len.1)
        ));
    }

    // Compute furthest placement end across every `place` referencing `pattern_id`
    let mut max_end_q = next_len;
    for obj in objects.values() {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
            continue;
        }
        if obj
            .pointer("/fields/pattern/path/0")
            .and_then(|v| v.as_str())
            != Some(pattern_id)
        {
            continue;
        }
        let at_q = obj
            .pointer("/fields/at")
            .and_then(read_quantity_q)
            .unwrap_or((0, 1));
        let count = obj
            .pointer("/fields/count")
            .and_then(read_number_f32)
            .map(|v| v.round().max(1.0) as i64)
            .unwrap_or(1);
        let end = add_frac(at_q, (next_len.0 * count, next_len.1));
        if cmp_frac(end, max_end_q) > 0 {
            max_end_q = end;
        }
    }

    let mut ops = vec![Operation::Set {
        object: vec![pattern_id.to_owned()],
        field: vec!["length".into()],
        value: quantity_q_json(next_len.0, next_len.1),
        expect: None,
        expect_absent: false,
    }];
    if let Some(score_op) = extend_score_end_op_if_needed(objects, max_end_q) {
        ops.push(score_op);
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!(
            "Pattern `{pattern_id}` length → {}",
            format_q(next_len.0, next_len.1)
        ),
    ))
}

/// Atomically delete an instrument track node along with its tracks, placements,
/// audio/modulation connections, automations, and now-orphaned patterns.
pub fn delete_track_from_project(
    bundle: &SourceBundle,
    node_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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

    let target_node = objects
        .get(node_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("node"))
        .ok_or_else(|| format!("track node `{node_id}` is not editable in entry document"))?;
    let _ = target_node;

    // Count distinct instrument nodes targeted by `track` objects to protect the last track.
    let track_nodes: BTreeSet<&str> = objects
        .values()
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("track"))
        .filter_map(|o| o.pointer("/fields/target/path/0").and_then(|v| v.as_str()))
        .collect();
    if track_nodes.len() <= 1 && track_nodes.contains(node_id) {
        return Err("Cannot delete the last track in the project".into());
    }

    // Refuse if `project.output` directly references this node.
    let proj_output_node = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/output/path/0"))
        .and_then(|v| v.as_str());
    if proj_output_node == Some(node_id) {
        return Err(format!(
            "Cannot delete `{node_id}` because `project.output` points directly to it"
        ));
    }

    let mut to_delete: BTreeSet<String> = BTreeSet::new();
    let mut deleted_tracks: BTreeSet<String> = BTreeSet::new();
    let mut candidate_patterns: BTreeSet<String> = BTreeSet::new();

    for (id, obj) in objects {
        let kind = obj.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        match kind {
            "track" => {
                if obj
                    .pointer("/fields/target/path/0")
                    .and_then(|v| v.as_str())
                    == Some(node_id)
                {
                    deleted_tracks.insert(id.clone());
                    to_delete.insert(id.clone());
                }
            }
            "connect" | "modulate" => {
                let from_hit =
                    obj.pointer("/fields/from/path/0").and_then(|v| v.as_str()) == Some(node_id);
                let to_hit =
                    obj.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(node_id);
                if from_hit || to_hit {
                    to_delete.insert(id.clone());
                }
            }
            "automation"
                if obj
                    .pointer("/fields/target/path/0")
                    .and_then(|v| v.as_str())
                    == Some(node_id) =>
            {
                to_delete.insert(id.clone());
            }
            _ => {}
        }
    }

    for (id, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) == Some("place") {
            let trk = obj
                .pointer("/fields/track/path/0")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if deleted_tracks.contains(trk) {
                to_delete.insert(id.clone());
                if let Some(pat) = obj
                    .pointer("/fields/pattern/path/0")
                    .and_then(|v| v.as_str())
                {
                    if obj
                        .pointer("/fields/pattern/path")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| a.len() == 1)
                    {
                        candidate_patterns.insert(pat.to_owned());
                    }
                }
            }
        }
    }

    // Delete candidate patterns only if no surviving `place` or `pattern.use` references them.
    let mut still_referenced_patterns: BTreeSet<String> = BTreeSet::new();
    for (id, obj) in objects {
        if to_delete.contains(id) {
            continue;
        }
        let kind = obj.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        if kind == "place" {
            if let Some(pat) = obj
                .pointer("/fields/pattern/path/0")
                .and_then(|v| v.as_str())
            {
                still_referenced_patterns.insert(pat.to_owned());
            }
        } else if kind == "pattern" && !candidate_patterns.contains(id) {
            if let Some(children) = obj.get("children").and_then(|v| v.as_object()) {
                for child in children.values() {
                    if child.get("kind").and_then(|k| k.as_str()) == Some("use") {
                        if let Some(pat) = child
                            .pointer("/fields/pattern/path/0")
                            .and_then(|v| v.as_str())
                        {
                            still_referenced_patterns.insert(pat.to_owned());
                        }
                    }
                }
            }
        }
    }
    for pat_id in candidate_patterns {
        if !still_referenced_patterns.contains(&pat_id) && objects.contains_key(&pat_id) {
            to_delete.insert(pat_id);
        }
    }
    to_delete.insert(node_id.to_owned());

    let ops: Vec<Operation> = to_delete
        .into_iter()
        .map(|id| Operation::DeleteObject {
            object: vec![id],
            expect_object: None,
        })
        .collect();

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!("Deleted track `{node_id}`"),
    ))
}

fn extend_score_end_op_if_needed(
    objects: &serde_json::Map<String, Value>,
    required_end_q: (i64, i64),
) -> Option<Operation> {
    let (proj_id, proj) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let items = proj.pointer("/fields/score/items")?.as_array()?;
    let start_q = read_quantity_q(items.first()?)?;
    let cur_end_q = read_quantity_q(items.get(1)?)?;
    if cmp_frac(required_end_q, cur_end_q) <= 0 {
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

fn read_quantity_bpm(value: &Value) -> Option<f64> {
    if value.get("t")?.as_str()? != "quantity" {
        return None;
    }
    if value.get("u")?.as_str()? != "bpm" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn project_score_bounds_q(objects: &serde_json::Map<String, Value>) -> Option<(f64, f64)> {
    let proj = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let items = proj.pointer("/fields/score/items")?.as_array()?;
    let a = read_quantity_q(items.first()?)?;
    let b = read_quantity_q(items.get(1)?)?;
    Some((frac_to_f64(a), frac_to_f64(b)))
}

fn slugify_ident(label: &str, fallback: &str) -> String {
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

fn unique_object_id(objects: &serde_json::Map<String, Value>, base: &str) -> String {
    if !objects.contains_key(base) {
        return base.to_owned();
    }
    for n in 2..1000 {
        let cand = format!("{base}_{n}");
        if !objects.contains_key(&cand) {
            return cand;
        }
    }
    format!("{base}_new")
}

fn reserve_unique_id(reserved: &mut BTreeSet<String>, base: &str) -> String {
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

fn find_sum_bus_target(objects: &serde_json::Map<String, Value>) -> Option<(String, String)> {
    let is_sum = |id: &str| {
        objects.get(id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.sum/1")
        })
    };

    // Walk upstream from `project.output` to find the primary mix sum bus.
    if let Some(out_node) = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .and_then(|p| p.pointer("/fields/output/path/0"))
        .and_then(|v| v.as_str())
    {
        let mut queue = std::collections::VecDeque::from([out_node.to_owned()]);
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

    // Fallback: any `core.sum/1` node declared in the entry document.
    objects
        .keys()
        .find(|id| is_sum(id))
        .map(|id| (id.clone(), "in".to_owned()))
}

/// Insert a new drum `hit` into the entry document's leaf `pattern` covering
/// `(track_name, score_q)`.
pub fn add_hit_at_score_pos(
    bundle: &SourceBundle,
    track_name: &str,
    score_q: f64,
    key: &str,
    velocity: f32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, Vec<String>, String), String> {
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

    let track_ids: BTreeSet<String> = objects
        .iter()
        .filter_map(|(id, obj)| {
            if obj.get("kind")?.as_str()? != "track" {
                return None;
            }
            let target_node = obj
                .pointer("/fields/target/path/0")
                .and_then(|v| v.as_str())?;
            (target_node == track_name).then(|| id.clone())
        })
        .collect();
    if track_ids.is_empty() {
        return Err(format!(
            "no editable track targeting `{track_name}` in entry document"
        ));
    }

    let mut chosen: Option<(String, f64)> = None;
    let mut nearest: Option<(f64, String, f64)> = None;
    for obj in objects.values() {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
            continue;
        }
        let Some(trk_id) = obj.pointer("/fields/track/path/0").and_then(|v| v.as_str()) else {
            continue;
        };
        if !track_ids.contains(trk_id) {
            continue;
        }
        let Some(pat_id) = obj
            .pointer("/fields/pattern/path/0")
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(pat_len) = pattern_length_f64(objects, pat_id) else {
            continue;
        };
        let place_at = obj
            .pointer("/fields/at")
            .and_then(read_quantity_q)
            .map(frac_to_f64)
            .unwrap_or(0.0);
        let count = obj
            .pointer("/fields/count")
            .and_then(read_number_f32)
            .map(|c| c.round().max(1.0) as i64)
            .unwrap_or(1);
        let total_len = pat_len * (count as f64);
        if score_q >= place_at - 0.01 && score_q < place_at + total_len - 0.01 {
            chosen = Some((pat_id.to_owned(), (score_q - place_at).rem_euclid(pat_len)));
            break;
        }
        let dist = if score_q < place_at {
            place_at - score_q
        } else {
            score_q - (place_at + total_len)
        };
        if nearest.as_ref().is_none_or(|n| dist < n.0) {
            let clamped = (score_q - place_at).clamp(0.0, (pat_len - 0.25).max(0.0));
            nearest = Some((dist, pat_id.to_owned(), clamped));
        }
    }

    let (mut pat_id, mut local_q) = chosen
        .or_else(|| nearest.map(|(_, p, q)| (p, q)))
        .ok_or_else(|| format!("no editable placement found for drum track `{track_name}`"))?;

    // Descend through nested `use` children to find a leaf pattern.
    for _ in 0..8 {
        let Some(pat_obj) = objects.get(&pat_id) else {
            break;
        };
        let Some(children) = pat_obj.get("children").and_then(|v| v.as_object()) else {
            break;
        };
        let matching_use = children.values().find_map(|child| {
            if child.get("kind").and_then(|k| k.as_str()) != Some("use") {
                return None;
            }
            let target_pat = child
                .pointer("/fields/pattern/path/0")
                .and_then(|v| v.as_str())?;
            let child_len = pattern_length_f64(objects, target_pat)?;
            let use_at = child
                .pointer("/fields/at")
                .and_then(read_quantity_q)
                .map(frac_to_f64)
                .unwrap_or(0.0);
            let count = child
                .pointer("/fields/count")
                .and_then(read_number_f32)
                .map(|c| c.round().max(1.0) as i64)
                .unwrap_or(1);
            let total = child_len * (count as f64);
            if local_q >= use_at - 0.01 && local_q < use_at + total - 0.01 {
                Some((
                    target_pat.to_owned(),
                    (local_q - use_at).rem_euclid(child_len),
                ))
            } else {
                None
            }
        });
        if let Some((next_pat, next_q)) = matching_use {
            pat_id = next_pat;
            local_q = next_q;
        } else {
            break;
        }
    }

    let leaf_pat = objects
        .get(&pat_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("pattern"))
        .ok_or_else(|| format!("target pattern `{pat_id}` is not editable in entry document"))?;
    let pat_len_q = leaf_pat
        .pointer("/fields/length")
        .and_then(read_quantity_q)
        .unwrap_or((4, 1));
    let pat_len_f = frac_to_f64(pat_len_q);
    let q16 = (local_q * 4.0)
        .round()
        .clamp(0.0, ((pat_len_f * 4.0) - 1.0).max(0.0)) as i64;

    let pct = (velocity.clamp(0.05, 1.0) * 100.0).round() as i64;
    let (vn, vd) = reduce_frac(pct, 100);

    let existing: BTreeSet<String> = leaf_pat
        .get("children")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let mut suffix = 1usize;
    let new_id = loop {
        let candidate = format!("hit_{suffix}");
        if !existing.contains(&candidate) {
            break candidate;
        }
        suffix += 1;
    };

    let hit_obj = json!({
        "kind": "hit",
        "fields": {
            "at": quantity_q_json(q16, 4),
            "key": { "t": "string", "v": key },
            "velocity": { "t": "number", "n": vn.to_string(), "d": vd.to_string() }
        },
        "children": {}
    });

    let op = Operation::InsertObject {
        parent: vec![pat_id.clone()],
        id: new_id.clone(),
        object_value: hit_obj,
    };
    let tx = Transaction::new(doc.revision().to_owned(), vec![op])
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(bundle, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    let new_path = vec![pat_id.clone(), new_id];
    let summary = format!("Added hit `{key}` in {pat_id} @ {}", format_q(q16, 4));
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        new_path,
        summary,
    ))
}

fn pattern_length_f64(objects: &serde_json::Map<String, Value>, pat_id: &str) -> Option<f64> {
    let pat = objects.get(pat_id)?;
    if pat.get("kind")?.as_str()? != "pattern" {
        return None;
    }
    let len = pat.pointer("/fields/length").and_then(read_quantity_q)?;
    let f = frac_to_f64(len);
    (f > 0.0).then_some(f)
}

fn frac_to_f64(q: (i64, i64)) -> f64 {
    q.0 as f64 / q.1.max(1) as f64
}

fn read_transpose_semitones(value: &Value) -> Option<i32> {
    if value.get("t")?.as_str()? != "quantity" {
        return None;
    }
    let unit = value.get("u")?.as_str()?;
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    if d <= 0.0 {
        return None;
    }
    let v = n / d;
    match unit {
        "ct" => Some((v / 100.0).round() as i32),
        "st" => Some(v.round() as i32),
        _ => None,
    }
}

fn build_operations(
    tree: &Value,
    info: &NoteSourceInfo,
    edit: NoteEdit,
) -> Result<(Vec<Operation>, String), String> {
    match edit {
        NoteEdit::SetPitchMidi(midi) => {
            if info.kind != "note" {
                return Err("pitch editing is supported for single `note` objects".into());
            }
            let symbol = midi_to_pitch_symbol(midi);
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["pitch".into()],
                value: json!({ "t": "symbol", "v": symbol }),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("Pitch → {symbol}")))
        }
        NoteEdit::SetChordPitches(midis) => {
            if info.kind != "chord" {
                return Err("chord pitches editing is supported for `chord` objects".into());
            }
            if midis.is_empty() {
                return Err("a chord must have at least one pitch".into());
            }
            let syms: Vec<String> = midis.into_iter().map(midi_to_pitch_symbol).collect();
            let items: Vec<Value> = syms
                .iter()
                .map(|s| json!({ "t": "symbol", "v": s }))
                .collect();
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["pitches".into()],
                value: json!({ "t": "list", "items": items }),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("Chord → [{}]", syms.join(", "))))
        }
        NoteEdit::SetChordStrum(dir) => {
            if info.kind != "chord" {
                return Err("strum is supported on `chord` objects".into());
            }
            match dir {
                Some(d) => {
                    let op = Operation::Set {
                        object: info.path.clone(),
                        field: vec!["strum".into()],
                        value: json!({ "t": "symbol", "v": d }),
                        expect: None,
                        expect_absent: false,
                    };
                    Ok((vec![op], format!("Chord strum → {d}")))
                }
                None => {
                    let op = Operation::Unset {
                        object: info.path.clone(),
                        field: vec!["strum".into()],
                        expect: None,
                    };
                    Ok((vec![op], "Chord strum → Off".into()))
                }
            }
        }
        NoteEdit::SetSlur(enabled) => {
            if info.kind != "note" && info.kind != "chord" {
                return Err("slur is supported on `note` and `chord` objects".into());
            }
            if enabled {
                let op = Operation::Set {
                    object: info.path.clone(),
                    field: vec!["slur".into()],
                    value: json!({ "t": "bool", "v": true }),
                    expect: None,
                    expect_absent: false,
                };
                Ok((vec![op], "Slur → On".into()))
            } else {
                let op = Operation::Unset {
                    object: info.path.clone(),
                    field: vec!["slur".into()],
                    expect: None,
                };
                Ok((vec![op], "Slur → Off".into()))
            }
        }
        NoteEdit::SetSlideMs(ms_opt) => {
            if info.kind != "note" && info.kind != "chord" {
                return Err("slide is supported on `note` and `chord` objects".into());
            }
            match ms_opt {
                Some(ms) => {
                    let clamped = ms.clamp(1, 250);
                    let op = Operation::Set {
                        object: info.path.clone(),
                        field: vec!["slide".into()],
                        value: json!({ "t": "quantity", "n": clamped.to_string(), "d": "1", "u": "ms" }),
                        expect: None,
                        expect_absent: false,
                    };
                    Ok((vec![op], format!("Slide → {clamped}ms")))
                }
                None => {
                    let op = Operation::Unset {
                        object: info.path.clone(),
                        field: vec!["slide".into()],
                        expect: None,
                    };
                    Ok((vec![op], "Slide → Off".into()))
                }
            }
        }
        NoteEdit::ApplyExpressionPreset(preset) => {
            if info.kind != "note" {
                return Err("per-note expressions are supported on `note` objects".into());
            }
            let objects = tree
                .get("objects")
                .and_then(|v| v.as_object())
                .ok_or_else(|| "missing objects map".to_string())?;
            let note_obj = lookup_object(tree, &info.path)
                .ok_or_else(|| "note object no longer exists".to_string())?;
            let existing_exprs: Vec<(String, String)> = note_obj
                .get("children")
                .and_then(|v| v.as_object())
                .map(|m| {
                    m.iter()
                        .filter(|(_, c)| {
                            c.get("kind").and_then(|k| k.as_str()) == Some("expression")
                        })
                        .map(|(cid, c)| {
                            let ek = c
                                .pointer("/fields/kind/v")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            (cid.clone(), ek)
                        })
                        .collect()
                })
                .unwrap_or_default();

            let mut ops = Vec::new();
            if preset == ExpressionPreset::ClearAll {
                if existing_exprs.is_empty() {
                    return Err("note has no authored expressions to clear".into());
                }
                for (cid, _) in existing_exprs {
                    let mut p = info.path.clone();
                    p.push(cid);
                    ops.push(Operation::DeleteObject {
                        object: p,
                        expect_object: None,
                    });
                }
                return Ok((ops, "Cleared note expressions".into()));
            }

            let target_kind = match preset {
                ExpressionPreset::GainSwell => "gain",
                _ => "pitch",
            };
            // Replace any existing expression of the same `kind` on this note.
            for (cid, ek) in &existing_exprs {
                if ek == target_kind {
                    let mut p = info.path.clone();
                    p.push(cid.clone());
                    ops.push(Operation::DeleteObject {
                        object: p,
                        expect_object: None,
                    });
                }
            }

            let (top_id, top_obj, child_id, child_obj, label) = match preset {
                ExpressionPreset::Vibrato => (
                    "studio_vib",
                    json!({
                        "kind": "vibrato",
                        "fields": {
                            "rate": { "t": "quantity", "n": "11", "d": "2", "u": "Hz" },
                            "depth": { "t": "quantity", "n": "22", "d": "1", "u": "ct" },
                            "delay": { "t": "quantity", "n": "180", "d": "1", "u": "ms" },
                            "rise": { "t": "quantity", "n": "200", "d": "1", "u": "ms" }
                        },
                        "children": {}
                    }),
                    "studio_vib_expr",
                    json!({
                        "kind": "expression",
                        "fields": {
                            "kind": { "t": "symbol", "v": "pitch" },
                            "vibrato": { "t": "ref", "path": ["studio_vib"], "port": null }
                        },
                        "children": {}
                    }),
                    "Expression → Vibrato",
                ),
                ExpressionPreset::PitchScoop => (
                    "studio_scoop",
                    json!({
                        "kind": "curve",
                        "fields": {
                            "clock": { "t": "symbol", "v": "normalized" },
                            "points": {
                                "t": "list",
                                "items": [
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "0", "d": "1" },
                                            { "t": "quantity", "n": "-100", "d": "1", "u": "ct" },
                                            { "t": "symbol", "v": "linear" }
                                        ]
                                    },
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "1", "d": "4" },
                                            { "t": "quantity", "n": "0", "d": "1", "u": "ct" },
                                            { "t": "symbol", "v": "step" }
                                        ]
                                    },
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "1", "d": "1" },
                                            { "t": "quantity", "n": "0", "d": "1", "u": "ct" },
                                            { "t": "symbol", "v": "step" }
                                        ]
                                    }
                                ]
                            }
                        },
                        "children": {}
                    }),
                    "studio_pitch_expr",
                    json!({
                        "kind": "expression",
                        "fields": {
                            "kind": { "t": "symbol", "v": "pitch" },
                            "curve": { "t": "ref", "path": ["studio_scoop"], "port": null }
                        },
                        "children": {}
                    }),
                    "Expression → Scoop ↑",
                ),
                ExpressionPreset::PitchFall => (
                    "studio_fall",
                    json!({
                        "kind": "curve",
                        "fields": {
                            "clock": { "t": "symbol", "v": "normalized" },
                            "points": {
                                "t": "list",
                                "items": [
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "0", "d": "1" },
                                            { "t": "quantity", "n": "0", "d": "1", "u": "ct" },
                                            { "t": "symbol", "v": "step" }
                                        ]
                                    },
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "3", "d": "5" },
                                            { "t": "quantity", "n": "0", "d": "1", "u": "ct" },
                                            { "t": "symbol", "v": "linear" }
                                        ]
                                    },
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "1", "d": "1" },
                                            { "t": "quantity", "n": "-300", "d": "1", "u": "ct" },
                                            { "t": "symbol", "v": "step" }
                                        ]
                                    }
                                ]
                            }
                        },
                        "children": {}
                    }),
                    "studio_pitch_expr",
                    json!({
                        "kind": "expression",
                        "fields": {
                            "kind": { "t": "symbol", "v": "pitch" },
                            "curve": { "t": "ref", "path": ["studio_fall"], "port": null }
                        },
                        "children": {}
                    }),
                    "Expression → Fall ↓",
                ),
                ExpressionPreset::GainSwell => (
                    "studio_swell",
                    json!({
                        "kind": "curve",
                        "fields": {
                            "clock": { "t": "symbol", "v": "normalized" },
                            "points": {
                                "t": "list",
                                "items": [
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "0", "d": "1" },
                                            { "t": "number", "n": "1", "d": "3" },
                                            { "t": "symbol", "v": "linear" }
                                        ]
                                    },
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "3", "d": "5" },
                                            { "t": "number", "n": "1", "d": "1" },
                                            { "t": "symbol", "v": "linear" }
                                        ]
                                    },
                                    {
                                        "t": "tuple",
                                        "items": [
                                            { "t": "number", "n": "1", "d": "1" },
                                            { "t": "number", "n": "1", "d": "2" },
                                            { "t": "symbol", "v": "step" }
                                        ]
                                    }
                                ]
                            }
                        },
                        "children": {}
                    }),
                    "studio_gain_expr",
                    json!({
                        "kind": "expression",
                        "fields": {
                            "kind": { "t": "symbol", "v": "gain" },
                            "curve": { "t": "ref", "path": ["studio_swell"], "port": null }
                        },
                        "children": {}
                    }),
                    "Expression → Swell ↗",
                ),
                ExpressionPreset::ClearAll => unreachable!(),
            };

            if !objects.contains_key(top_id) {
                ops.push(Operation::InsertObject {
                    parent: Vec::new(),
                    id: top_id.to_owned(),
                    object_value: top_obj,
                });
            }
            ops.push(Operation::InsertObject {
                parent: info.path.clone(),
                id: child_id.to_owned(),
                object_value: child_obj,
            });
            Ok((ops, label.into()))
        }
        NoteEdit::SetHitKey(key) => {
            if info.kind != "hit" {
                return Err("kit piece key editing is supported for `hit` objects".into());
            }
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["key".into()],
                value: json!({ "t": "string", "v": key }),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("Hit key → {key}")))
        }
        NoteEdit::ShiftAtQuarter16ths(delta_16ths) => {
            let (mut num, mut den) = add_frac(info.at_q, (delta_16ths, 4));
            if num < 0 {
                num = 0;
                den = 1;
            }
            if let Some(len) = info.pattern_length_q {
                // Keep onset strictly before pattern length (at least 1/4q room if possible).
                let max_at = add_frac(len, (-1, 4));
                if max_at.0 >= 0 && cmp_frac((num, den), max_at) > 0 {
                    num = max_at.0;
                    den = max_at.1;
                }
            }
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["at".into()],
                value: quantity_q_json(num, den),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("At → {}", format_q(num, den))))
        }
        NoteEdit::ShiftDurQuarter16ths(delta_16ths) => {
            let (mut num, mut den) = add_frac(info.dur_q, (delta_16ths, 4));
            if cmp_frac((num, den), (1, 4)) < 0 {
                num = 1;
                den = 4;
            }
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["dur".into()],
                value: quantity_q_json(num, den),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("Dur → {}", format_q(num, den))))
        }
        NoteEdit::QuantizeAt(subdiv_per_q) => {
            let subdiv = subdiv_per_q.clamp(1, 16);
            let q_f = frac_to_f64(info.at_q);
            let snapped_ticks = (q_f * subdiv as f64).round().max(0.0) as i64;
            let (mut num, mut den) = reduce_frac(snapped_ticks, subdiv);
            if let Some(len) = info.pattern_length_q {
                let max_at = add_frac(len, (-1, subdiv.max(4)));
                if max_at.0 >= 0 && cmp_frac((num, den), max_at) > 0 {
                    num = max_at.0;
                    den = max_at.1;
                }
            }
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["at".into()],
                value: quantity_q_json(num, den),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("Quantized → {}", format_q(num, den))))
        }
        NoteEdit::SetVelocity(vel) => {
            let pct = (vel.clamp(0.05, 1.0) * 100.0).round() as i64;
            let (n, d) = reduce_frac(pct, 100);
            let op = Operation::Set {
                object: info.path.clone(),
                field: vec!["velocity".into()],
                value: json!({ "t": "number", "n": n.to_string(), "d": d.to_string() }),
                expect: None,
                expect_absent: false,
            };
            Ok((vec![op], format!("Velocity → {:.2}", pct as f32 / 100.0)))
        }
        NoteEdit::Delete => {
            let op = Operation::DeleteObject {
                object: info.path.clone(),
                expect_object: None,
            };
            Ok((vec![op], format!("Deleted {}", info.path.join("/"))))
        }
        NoteEdit::Duplicate => {
            if info.path.len() < 2 {
                return Err("cannot duplicate top-level object".into());
            }
            let parent_path = info.path[..info.path.len() - 1].to_vec();
            let parent = lookup_object(tree, &parent_path)
                .ok_or_else(|| "parent pattern not found".to_string())?;
            let mut copy = lookup_object(tree, &info.path)
                .ok_or_else(|| "selected object not found".to_string())?
                .clone();

            // Place the duplicate right after the note (or +1/2q), clamped inside the pattern.
            let mut new_at = add_frac(info.at_q, info.dur_q);
            if let Some(len) = info.pattern_length_q {
                if cmp_frac(new_at, len) >= 0 {
                    new_at = add_frac(info.at_q, (1, 2));
                }
                if cmp_frac(new_at, len) >= 0 {
                    new_at = info.at_q;
                }
            }
            if let Some(fields) = copy.get_mut("fields").and_then(|v| v.as_object_mut()) {
                fields.insert("at".into(), quantity_q_json(new_at.0, new_at.1));
            }
            let existing: BTreeSet<String> = parent
                .get("children")
                .and_then(|v| v.as_object())
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default();
            let base_id = info.path.last().map(String::as_str).unwrap_or("n");
            let mut suffix = 2usize;
            let new_id = loop {
                let candidate = format!("{base_id}_{suffix}");
                if !existing.contains(&candidate) {
                    break candidate;
                }
                suffix += 1;
            };
            let op = Operation::InsertObject {
                parent: parent_path,
                id: new_id.clone(),
                object_value: copy,
            };
            Ok((vec![op], format!("Duplicated as {new_id}")))
        }
    }
}

fn lookup_object<'a>(tree: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut current = tree.get("objects")?.get(&path[0])?;
    for segment in &path[1..] {
        current = current.get("children")?.get(segment)?;
    }
    Some(current)
}

fn read_quantity_q(value: &Value) -> Option<(i64, i64)> {
    if value.get("t")?.as_str()? != "quantity" || value.get("u")?.as_str()? != "q" {
        return None;
    }
    let n: i64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: i64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0).then(|| reduce_frac(n, d))
}

fn read_quantity_ms(value: &Value) -> Option<i64> {
    if value.get("t")?.as_str()? != "quantity" {
        return None;
    }
    let unit = value.get("u")?.as_str()?;
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    if d <= 0.0 {
        return None;
    }
    match unit {
        "ms" => Some((n / d).round() as i64),
        "s" => Some(((n / d) * 1000.0).round() as i64),
        _ => None,
    }
}

fn read_number_f32(value: &Value) -> Option<f32> {
    if value.get("t")?.as_str()? != "number" {
        return None;
    }
    let n: f64 = value.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = value.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some((n / d) as f32)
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

fn gcd_i64(mut a: i64, mut b: i64) -> i64 {
    a = a.abs();
    b = b.abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn reduce_frac(n: i64, d: i64) -> (i64, i64) {
    let g = gcd_i64(n, d);
    (n / g, d / g)
}

fn add_frac(a: (i64, i64), b: (i64, i64)) -> (i64, i64) {
    let num =
        a.0.saturating_mul(b.1)
            .saturating_add(b.0.saturating_mul(a.1));
    let den = a.1.saturating_mul(b.1).max(1);
    reduce_frac(num, den)
}

fn cmp_frac(a: (i64, i64), b: (i64, i64)) -> i8 {
    let left = (a.0 as i128) * (b.1 as i128);
    let right = (b.0 as i128) * (a.1 as i128);
    match left.cmp(&right) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub fn format_q(num: i64, den: i64) -> String {
    let (n, d) = reduce_frac(num, den);
    if d == 1 {
        format!("{n}q")
    } else {
        format!("{n}/{d}q")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{load_and_compile, load_from_edited};
    use std::path::Path;

    #[test]
    fn pitch_symbol_round_trips() {
        for midi in [36, 48, 60, 61, 69, 72, 83] {
            let sym = midi_to_pitch_symbol(midi);
            assert_eq!(pitch_symbol_to_midi(&sym), Some(midi), "sym={sym}");
        }
    }

    #[test]
    fn edits_note_in_ferry_preserving_comments_and_recompiling() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let first_note = data
            .notes
            .iter()
            .find(|n| {
                inspect_note_in_bundle(&data.bundle, &n.source_path)
                    .is_some_and(|i| i.kind == "note" && i.pitch_midi.is_some())
            })
            .expect("find editable note");
        let info = inspect_note_in_bundle(&data.bundle, &first_note.source_path).unwrap();
        let orig_midi = info.pitch_midi.unwrap();

        // 1. Transpose +2 semitones (single-compile path reusing compiled artifact)
        let started = std::time::Instant::now();
        let (edited, _) = apply_note_edit(
            &data.bundle,
            &first_note.source_path,
            NoteEdit::SetPitchMidi(orig_midi + 2),
            &data.limits,
            Some(&data.plan),
        )
        .expect("transpose note");
        assert!(edited.compiled_plan.is_some());
        let edited_src = &edited.bundle.sources[&edited.bundle.entry];
        assert!(
            edited_src.contains("Morning Ferry"),
            "top comment must be preserved"
        );
        let recompiled = load_from_edited(
            data.entry_path.clone(),
            data.project_root.clone(),
            edited.clone(),
        )
        .expect("load edited ferry");
        eprintln!(
            "[ferry single-compile edit] note transpose total={:.1} ms",
            started.elapsed().as_secs_f64() * 1000.0
        );
        let updated_info =
            inspect_note_in_bundle(&recompiled.bundle, &first_note.source_path).unwrap();
        assert_eq!(updated_info.pitch_midi, Some(orig_midi + 2));

        // 2. Adjust velocity
        let (vel_edited, _) = apply_note_edit(
            &recompiled.bundle,
            &first_note.source_path,
            NoteEdit::SetVelocity(0.95),
            &data.limits,
            Some(&recompiled.plan),
        )
        .expect("set velocity");
        assert!(vel_edited.compiled_plan.is_some());
        let vel_info = inspect_note_in_bundle(&vel_edited.bundle, &first_note.source_path).unwrap();
        assert!((vel_info.velocity.unwrap() - 0.95).abs() < 0.01);

        // 3. Duplicate and delete
        let (dup_edited, _) = apply_note_edit(
            &vel_edited.bundle,
            &first_note.source_path,
            NoteEdit::Duplicate,
            &data.limits,
            vel_edited.compiled_plan.as_ref(),
        )
        .expect("duplicate note");
        assert!(dup_edited.compiled_plan.is_some());
        let dup_data = load_from_edited(
            data.entry_path.clone(),
            data.project_root.clone(),
            dup_edited.clone(),
        )
        .expect("load duplicated ferry");
        assert!(dup_data.notes.len() > data.notes.len());

        let (del_edited, _) = apply_note_edit(
            &dup_edited.bundle,
            &first_note.source_path,
            NoteEdit::Delete,
            &data.limits,
            Some(&dup_data.plan),
        )
        .expect("delete note");
        assert!(del_edited.compiled_plan.is_some());
        assert!(inspect_note_in_bundle(&del_edited.bundle, &first_note.source_path).is_none());
    }

    #[test]
    fn materializes_shared_chorus_placement_keeping_note_identity() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let shared_note = data
            .notes
            .iter()
            .find(|n| {
                n.shared_occurrences > 1
                    && n.source_path.first().map(String::as_str) == Some("melody_chorus")
            })
            .expect("find shared melody_chorus note");
        assert_eq!(shared_note.shared_occurrences, 2);

        let (mat_edited, remapped, _) = materialize_note_placement(
            &data.bundle,
            &shared_note.address,
            &data.limits,
            Some(&data.plan),
        )
        .expect("materialize melody_chorus placement");
        assert!(mat_edited.compiled_plan.is_some());
        let new_addr = remapped.expect("remapped event address");
        let recompiled = load_from_edited(data.entry_path, data.project_root, mat_edited)
            .expect("load materialized ferry");
        let split_note = recompiled
            .notes
            .iter()
            .find(|n| n.address == new_addr)
            .expect("find remapped note in recompiled plan");
        assert_eq!(
            split_note.shared_occurrences, 1,
            "split placement note should now be unique"
        );
    }

    #[test]
    fn batch_transposes_multiple_notes_atomically() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let paths: Vec<Vec<String>> = data
            .notes
            .iter()
            .filter(|n| n.source_path.first().map(String::as_str) == Some("melody_chorus"))
            .take(3)
            .map(|n| n.source_path.clone())
            .collect();
        let orig_midis: Vec<i32> = paths
            .iter()
            .map(|p| {
                inspect_note_in_bundle(&data.bundle, p)
                    .unwrap()
                    .pitch_midi
                    .unwrap()
            })
            .collect();

        let (edited, _) = apply_batch_note_edit(
            &data.bundle,
            &paths,
            BatchNoteEdit::ShiftPitchSemitones(2),
            &data.limits,
            Some(&data.plan),
        )
        .expect("batch transpose 3 notes");
        assert!(edited.compiled_plan.is_some());
        for (p, orig) in paths.iter().zip(orig_midis.iter()) {
            let after = inspect_note_in_bundle(&edited.bundle, p)
                .unwrap()
                .pitch_midi
                .unwrap();
            assert_eq!(after, orig + 2);
        }
    }

    #[test]
    fn adds_note_at_score_position_in_ferry() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let (edited, new_path, _) = add_note_at_score_pos(
            &data.bundle,
            "lead",
            50.0,
            76,
            &data.limits,
            Some(&data.plan),
        )
        .expect("add note to lead in chorus1");
        assert!(edited.compiled_plan.is_some());
        let info =
            inspect_note_in_bundle(&edited.bundle, &new_path).expect("inspect newly added note");
        assert_eq!(info.pitch_midi, Some(76));
        let recompiled = load_from_edited(data.entry_path, data.project_root, edited)
            .expect("load ferry with added note");
        assert!(recompiled.notes.len() > data.notes.len());
    }

    #[test]
    fn edits_and_adds_drum_hits_in_ferry() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let hit = data.hits.first().expect("at least one drum hit in ferry");
        let info = inspect_note_in_bundle(&data.bundle, &hit.source_path)
            .expect("inspect drum hit in ferry");
        assert_eq!(info.kind, "hit");
        assert!(info.hit_key.is_some());

        let (b1, _) = apply_note_edit(
            &data.bundle,
            &hit.source_path,
            NoteEdit::SetVelocity(0.92),
            &data.limits,
            Some(&data.plan),
        )
        .expect("set drum hit velocity");
        assert!(b1.compiled_plan.is_some());
        let info1 = inspect_note_in_bundle(&b1.bundle, &hit.source_path).unwrap();
        assert!((info1.velocity.unwrap() - 0.92).abs() < 0.02);

        let (b2, new_path, _) = add_hit_at_score_pos(
            &b1.bundle,
            "drums",
            18.0,
            "kick",
            0.85,
            &data.limits,
            b1.compiled_plan.as_ref(),
        )
        .expect("add drum hit in ferry");
        assert!(b2.compiled_plan.is_some());
        let added = inspect_note_in_bundle(&b2.bundle, &new_path).expect("inspect added hit");
        assert_eq!(added.kind, "hit");
        assert_eq!(added.hit_key.as_deref(), Some("kick"));
        let recompiled = load_from_edited(data.entry_path, data.project_root, b2)
            .expect("load ferry with added hit");
        assert!(recompiled.hits.len() > data.hits.len());
    }

    #[test]
    fn batch_inserts_recorded_midi_notes_and_starter_template_compiles() {
        let src = create_starter_project_source("My New Idea!");
        let mut bundle = maac::SourceBundle::new("starter.maac", src);
        let tmp_dir = std::env::temp_dir().join("maac_studio_starter_test");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let entry = tmp_dir.join("starter.maac");
        std::fs::write(&entry, bundle.sources.get(&bundle.entry).unwrap()).unwrap();
        bundle.entry = "starter.maac".into();

        let data = crate::project::load_from_bundle(entry.clone(), tmp_dir.clone(), bundle)
            .expect("starter template compiles cleanly");
        assert_eq!(data.notes.len(), 8);
        assert_eq!(data.hits.len(), 32);

        let batch = vec![
            BatchInsertNote {
                score_q: 1.0,
                dur_q: 0.5,
                midi_pitch: 62,
                velocity: 0.82,
            },
            BatchInsertNote {
                score_q: 1.5,
                dur_q: 0.75,
                midi_pitch: 65,
                velocity: 0.76,
            },
        ];
        let (edited, paths, summary) = add_notes_batch_at_score_pos(
            &data.bundle,
            "piano",
            &batch,
            &data.limits,
            Some(&data.plan),
        )
        .expect("batch insert MIDI notes");
        assert_eq!(paths.len(), 2);
        assert!(summary.contains("2 MIDI note(s)"));
        assert!(edited.compiled_plan.is_some());
        let after =
            load_from_edited(entry, tmp_dir.clone(), edited).expect("recompile after batch");
        assert_eq!(after.notes.len(), 10);
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn edits_bpm_adds_and_deletes_regions_and_adds_stdlib_tracks_on_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&path).expect("compile hello");
        assert!((data.tempo_bpm - 84.0).abs() < 0.1);

        // 1. Change BPM atomically from 84 -> 112.
        let (b_bpm, bpm_summary) =
            set_project_bpm(&data.bundle, 112.0, &data.limits, Some(&data.plan))
                .expect("set BPM to 112");
        assert!(bpm_summary.contains("112 BPM"));
        let d1 = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b_bpm)
            .expect("recompile after BPM edit");
        assert!((d1.tempo_bpm - 112.0).abs() < 0.1);

        // 2. Add a declared region and then delete it cleanly.
        let (b_reg, _) =
            add_region_to_project(&d1.bundle, 0.0, 8.0, "Verse A", &d1.limits, Some(&d1.plan))
                .expect("add region");
        let d2 = load_from_edited(d1.entry_path.clone(), d1.project_root.clone(), b_reg)
            .expect("recompile with region");
        assert_eq!(d2.regions.len(), 1);
        assert_eq!(d2.regions[0].label.as_deref(), Some("Verse A"));

        let reg_id = d2.regions[0].id.clone();
        let (b_del, _) =
            delete_region_from_project(&d2.bundle, &reg_id, &d2.limits, Some(&d2.plan))
                .expect("delete region");
        let d3 = load_from_edited(d2.entry_path.clone(), d2.project_root.clone(), b_del)
            .expect("recompile after region delete");
        assert!(d3.regions.is_empty());

        // 3. Add a Studio Bass track (reuses existing `studio` import) AND an Orchestra Violins track (adds `orchestra` import).
        let bass_preset = STDLIB_TRACK_PRESETS
            .iter()
            .copied()
            .find(|p| p.instrument_name == "bass")
            .unwrap();
        let (b_bass, bass_id, _) =
            add_stdlib_track_to_project(&d3.bundle, bass_preset, &d3.limits, Some(&d3.plan))
                .expect("add studio bass track");
        assert_eq!(bass_id, "bass");
        let d4 = load_from_edited(d3.entry_path.clone(), d3.project_root.clone(), b_bass)
            .expect("recompile with bass track");
        assert!(d4.tracks.iter().any(|t| t.name == "bass"));

        let violins_preset = STDLIB_TRACK_PRESETS
            .iter()
            .copied()
            .find(|p| p.instrument_name == "violins")
            .unwrap();
        let (b_vln, vln_id, _) =
            add_stdlib_track_to_project(&d4.bundle, violins_preset, &d4.limits, Some(&d4.plan))
                .expect("add orchestra violins track");
        assert_eq!(vln_id, "violins");
        let d5 = load_from_edited(d4.entry_path.clone(), d4.project_root.clone(), b_vln)
            .expect("recompile with violins track");
        assert!(d5.tracks.iter().any(|t| t.name == "violins"));
        assert_eq!(d5.tracks.len(), data.tracks.len() + 2);

        // 4. Verify every remaining curated preset (including kit `drums` and `std/acoustic/1.0.0`)
        //    inserts and compiles cleanly onto a fresh copy of `hello.maac`.
        for &preset in STDLIB_TRACK_PRESETS {
            let (edited, node_id, _) =
                add_stdlib_track_to_project(&data.bundle, preset, &data.limits, Some(&data.plan))
                    .unwrap_or_else(|e| panic!("preset `{}` failed: {e}", preset.label));
            assert!(edited.compiled_plan.is_some());
            assert!(!node_id.is_empty());
        }
    }

    #[test]
    fn edits_placements_pattern_length_and_deletes_track_on_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let data = load_and_compile(&path).expect("compile hello");

        let by_node = extract_placements_by_node(&data.bundle);
        let piano_places = by_node.get("piano").expect("piano placements");
        assert_eq!(piano_places.len(), 1);
        assert_eq!(piano_places[0].place_id, "progression");
        assert_eq!(piano_places[0].count, 4);

        // 1. Increase repeat count 4 -> 6 (auto-extends score 16q -> 24q)
        let (b1, _) = edit_placement_count(
            &data.bundle,
            "progression",
            2,
            &data.limits,
            Some(&data.plan),
        )
        .expect("increment repeat count");
        let d1 = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b1)
            .expect("recompile extended count");
        assert!(
            d1.total_frames > data.total_frames,
            "score must auto-extend when placement grows past end"
        );
        assert_eq!(extract_placements_by_node(&d1.bundle)["piano"][0].count, 6);

        // 2. Duplicate placement after itself
        let (b2, _) =
            duplicate_placement_after(&d1.bundle, "progression", &d1.limits, Some(&d1.plan))
                .expect("duplicate placement");
        let d2 = load_from_edited(d1.entry_path.clone(), d1.project_root.clone(), b2)
            .expect("recompile duplicated placement");
        let places2 = &extract_placements_by_node(&d2.bundle)["piano"];
        assert_eq!(places2.len(), 2);
        let dup_id = places2[1].place_id.clone();

        // 3. Shift duplicated placement +4q and then delete it
        let (b3, _) = edit_placement_at_q(&d2.bundle, &dup_id, (4, 1), &d2.limits, Some(&d2.plan))
            .expect("shift placement at");
        let d3 = load_from_edited(d2.entry_path.clone(), d2.project_root.clone(), b3)
            .expect("recompile shifted placement");
        let (b4, _) =
            delete_placement(&d3.bundle, &dup_id, &d3.limits, Some(&d3.plan)).expect("delete dup");
        let d4 = load_from_edited(d3.entry_path.clone(), d3.project_root.clone(), b4)
            .expect("recompile after dup delete");
        assert_eq!(extract_placements_by_node(&d4.bundle)["piano"].len(), 1);

        // 4. Grow pattern `chords` length +4q (4q -> 8q)
        let (b5, _) =
            edit_pattern_length_q(&d4.bundle, "chords", (4, 1), &d4.limits, Some(&d4.plan))
                .expect("grow pattern length");
        let d5 = load_from_edited(d4.entry_path.clone(), d4.project_root.clone(), b5)
            .expect("recompile longer pattern");
        assert_eq!(
            extract_placements_by_node(&d5.bundle)["piano"][0].pattern_length_q,
            (8, 1)
        );

        // 5. Delete `drums` track cleanly, then verify deleting the last remaining track is refused
        let (b6, _) = delete_track_from_project(&d5.bundle, "drums", &d5.limits, Some(&d5.plan))
            .expect("delete drums track");
        let d6 = load_from_edited(d5.entry_path.clone(), d5.project_root.clone(), b6)
            .expect("recompile after track delete");
        assert_eq!(d6.tracks.len(), 1);
        assert_eq!(d6.tracks[0].name, "piano");
        assert!(
            delete_track_from_project(&d6.bundle, "piano", &d6.limits, Some(&d6.plan)).is_err(),
            "must refuse to delete last track"
        );
    }

    #[test]
    fn batch_quantizes_off_grid_notes_atomically() {
        let src = create_starter_project_source("QuantizeTest");
        let mut sources = std::collections::BTreeMap::new();
        sources.insert("quant.maac".into(), src);
        let bundle = SourceBundle {
            entry: "quant.maac".into(),
            sources,
            assets: std::collections::BTreeMap::new(),
        };
        let proj = crate::project::load_from_bundle(
            std::path::PathBuf::from("quant.maac"),
            std::path::PathBuf::from("."),
            bundle,
        )
        .expect("compile starter");

        // Nudge first note +1/4q off the beat (0q -> 1/4q), then quantize to 1/4-note grid (subdiv=1) -> back to 0q.
        let n1_path = vec!["melody".to_owned(), "n1".to_owned()];
        let (b_off, _) = apply_note_edit(
            &proj.bundle,
            &n1_path,
            NoteEdit::ShiftAtQuarter16ths(1),
            &proj.limits,
            Some(&proj.plan),
        )
        .expect("nudge note off grid");
        assert_eq!(
            inspect_note_in_bundle(&b_off.bundle, &n1_path)
                .unwrap()
                .at_q,
            (1, 4)
        );
        let (b_q, _) = apply_batch_note_edit(
            &b_off.bundle,
            std::slice::from_ref(&n1_path),
            BatchNoteEdit::QuantizeAt(1),
            &proj.limits,
            b_off.compiled_plan.as_ref(),
        )
        .expect("quantize note back to beat");
        assert_eq!(
            inspect_note_in_bundle(&b_q.bundle, &n1_path).unwrap().at_q,
            (0, 1)
        );
    }

    #[test]
    fn edits_chord_pitches_strum_and_note_expressions_and_slur_slide() {
        // 1. Edit `chord c` in `examples/hello.maac` (add 7th B4, invert, toggle strum down/up/off)
        let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let hello = load_and_compile(&hello_path).expect("compile hello");
        let chord_path = vec!["chords".to_owned(), "c".to_owned()];
        let info = inspect_note_in_bundle(&hello.bundle, &chord_path).expect("inspect chord");
        assert_eq!(info.kind, "chord");
        assert_eq!(info.chord_pitches, vec!["C3", "E4", "G4"]);

        let mut extended = info.chord_pitches_midi.clone();
        extended.push(71); // B4 (Cmaj7)
        let (b_ch, _) = apply_note_edit(
            &hello.bundle,
            &chord_path,
            NoteEdit::SetChordPitches(extended),
            &hello.limits,
            Some(&hello.plan),
        )
        .expect("set chord pitches");
        let info2 = inspect_note_in_bundle(&b_ch.bundle, &chord_path).unwrap();
        assert_eq!(info2.chord_pitches, vec!["C3", "E4", "G4", "B4"]);

        let (b_strum, _) = apply_note_edit(
            &b_ch.bundle,
            &chord_path,
            NoteEdit::SetChordStrum(Some("down".into())),
            &hello.limits,
            b_ch.compiled_plan.as_ref(),
        )
        .expect("set chord strum down");
        assert_eq!(
            inspect_note_in_bundle(&b_strum.bundle, &chord_path)
                .unwrap()
                .strum_dir
                .as_deref(),
            Some("down")
        );
        let (b_unstrum, _) = apply_note_edit(
            &b_strum.bundle,
            &chord_path,
            NoteEdit::SetChordStrum(None),
            &hello.limits,
            b_strum.compiled_plan.as_ref(),
        )
        .expect("clear chord strum");
        assert_eq!(
            inspect_note_in_bundle(&b_unstrum.bundle, &chord_path)
                .unwrap()
                .strum_dir,
            None
        );

        // 2. Apply Vibrato, PitchScoop, PitchFall, GainSwell, and ClearAll on `examples/pitch-expression.maac`
        let expr_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/pitch-expression.maac");
        let expr_proj = load_and_compile(&expr_path).expect("compile pitch-expression");
        let note_path = vec!["duet".to_owned(), "rising".to_owned()];
        let mut cur_bundle = expr_proj.bundle.clone();
        let mut cur_plan = Some(expr_proj.plan.clone());
        for preset in [
            ExpressionPreset::Vibrato,
            ExpressionPreset::PitchScoop,
            ExpressionPreset::PitchFall,
            ExpressionPreset::GainSwell,
        ] {
            let (edited, _) = apply_note_edit(
                &cur_bundle,
                &note_path,
                NoteEdit::ApplyExpressionPreset(preset),
                &expr_proj.limits,
                cur_plan.as_ref(),
            )
            .unwrap_or_else(|e| panic!("preset {preset:?} failed: {e}"));
            cur_bundle = edited.bundle;
            cur_plan = edited.compiled_plan;
        }
        let after_expr = inspect_note_in_bundle(&cur_bundle, &note_path).unwrap();
        assert!(
            after_expr.expressions.len() >= 2,
            "expected pitch + gain expressions, got {:?}",
            after_expr.expressions
        );
        let (b_cleared, _) = apply_note_edit(
            &cur_bundle,
            &note_path,
            NoteEdit::ApplyExpressionPreset(ExpressionPreset::ClearAll),
            &expr_proj.limits,
            cur_plan.as_ref(),
        )
        .expect("clear note expressions");
        assert!(inspect_note_in_bundle(&b_cleared.bundle, &note_path)
            .unwrap()
            .expressions
            .is_empty());

        // 3. Toggle slur & slide on a connected instrument (`examples/rain/rain.maac` tenor sax)
        let rain_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/rain/rain.maac");
        let rain = load_and_compile(&rain_path).expect("compile rain");
        let slurred_note = rain
            .notes
            .iter()
            .find(|n| n.join_slur && inspect_note_in_bundle(&rain.bundle, &n.source_path).is_some())
            .expect("find slurred sax note in rain");
        let (b_slide, _) = apply_note_edit(
            &rain.bundle,
            &slurred_note.source_path,
            NoteEdit::SetSlideMs(Some(60)),
            &rain.limits,
            Some(&rain.plan),
        )
        .expect("set 60ms slide on rain sax note");
        assert_eq!(
            inspect_note_in_bundle(&b_slide.bundle, &slurred_note.source_path)
                .unwrap()
                .slide_ms,
            Some(60)
        );
        let (b_unslur, _) = apply_note_edit(
            &b_slide.bundle,
            &slurred_note.source_path,
            NoteEdit::SetSlur(false),
            &rain.limits,
            b_slide.compiled_plan.as_ref(),
        )
        .expect("clear slur on rain sax note");
        assert!(
            !inspect_note_in_bundle(&b_unslur.bundle, &slurred_note.source_path)
                .unwrap()
                .slur
        );
    }
}
