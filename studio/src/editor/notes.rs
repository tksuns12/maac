//! Note, chord, and drum-hit inspection, editing, insertion, and materialization.

use std::collections::BTreeSet;

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::json;

use crate::project::{build_edit_context, EditedBundle};

use super::note_ops::build_operations;
use super::{
    format_q, frac_to_f64, lookup_object, midi_to_pitch_symbol, pattern_length_f64,
    pitch_symbol_to_midi, quantity_q_json, read_number_f32, read_quantity_ms, read_quantity_q,
    read_transpose_semitones, reduce_frac, BatchNoteEdit, NoteEdit, NoteSourceInfo,
};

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
    inspect_note_in_tree(doc.authored().tree(), source_path)
}

/// Inspect an authored note/chord/hit at `source_path` inside an already-parsed
/// authored document tree without re-parsing the `.maac` source.
pub fn inspect_note_in_tree(
    tree: &serde_json::Value,
    source_path: &[String],
) -> Option<NoteSourceInfo> {
    if source_path.is_empty() {
        return None;
    }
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
    let info = inspect_note_in_tree(doc.authored().tree(), source_path)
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
    let tree = doc.authored().tree();

    for sp in source_paths {
        if sp.is_empty() || !seen.insert(sp.clone()) {
            continue;
        }
        let Some(info) = inspect_note_in_tree(tree, sp) else {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_and_compile;
    use std::path::Path;

    #[test]
    fn batch_note_edit_uses_single_parsed_tree_equivalently() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
        let data = load_and_compile(&path).expect("compile ferry");
        let entry_src = data
            .bundle
            .sources
            .get(&data.bundle.entry)
            .expect("entry src");
        let doc = SourceDocument::parse(entry_src).expect("parse entry");

        let mut paths: Vec<Vec<String>> = Vec::new();
        let mut before_pitches = Vec::new();
        for note in &data.notes {
            if paths.contains(&note.source_path) {
                continue;
            }
            let from_tree = inspect_note_in_tree(doc.authored().tree(), &note.source_path);
            let from_bundle = inspect_note_in_bundle(&data.bundle, &note.source_path);
            assert_eq!(
                from_tree.as_ref().and_then(|i| i.pitch_midi),
                from_bundle.as_ref().and_then(|i| i.pitch_midi)
            );
            if let Some(info) = from_tree {
                if let Some(midi) = info.pitch_midi {
                    paths.push(note.source_path.clone());
                    before_pitches.push(midi);
                    if paths.len() >= 5 {
                        break;
                    }
                }
            }
        }
        assert!(paths.len() >= 3, "expected multiple melodic notes in ferry");

        // Include duplicate & empty paths to ensure single-parse loop deduplicates safely.
        let mut with_dups = paths.clone();
        with_dups.push(paths[0].clone());
        with_dups.push(Vec::new());

        let (edited, summary) = apply_batch_note_edit(
            &data.bundle,
            &with_dups,
            BatchNoteEdit::ShiftPitchSemitones(2),
            &data.limits,
            Some(&data.plan),
        )
        .expect("batch transpose +2");
        assert!(edited.compiled_plan.is_some());
        assert!(summary.contains(&format!("Transposed {} notes", paths.len())));

        let updated_doc =
            SourceDocument::parse(&edited.bundle.sources[&edited.bundle.entry]).expect("reparse");
        for (sp, old_midi) in paths.iter().zip(before_pitches.iter()) {
            let after = inspect_note_in_tree(updated_doc.authored().tree(), sp)
                .expect("note still inspectable");
            assert_eq!(after.pitch_midi, Some(old_midi + 2));
        }
    }
}
