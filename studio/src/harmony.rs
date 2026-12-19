//! Native MaaC `harmony` & `voicings` chord-track extraction and atomic editing.
//!
//! Reads top-level `harmony`, `voicings`, and `place` objects referencing them,
//! projects the active chord progression onto the song timeline via `TempoMap`,
//! and provides single-transaction chord edits that re-harmonize every linked
//! part (piano, guitar, bass, pad) simultaneously.

use std::collections::{BTreeMap, BTreeSet};

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::parse_rational;
use maac::plan::{PlanLimits, TempoMap};
use maac::PlanArtifact;
use num_traits::ToPrimitive;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

/// One `(position, name)` chord change inside a top-level `harmony` declaration.
#[derive(Clone, Debug)]
pub struct HarmonyChordEntry {
    pub at_q: f64,
    pub at_num: i64,
    pub at_den: i64,
    pub name: String,
}

/// Summary of a top-level `harmony` declaration and the valid chord names
/// supported by every `voicings` map paired with it.
#[derive(Clone, Debug)]
pub struct HarmonyDeclInfo {
    pub id: String,
    pub length_q: f64,
    pub length_num: i64,
    pub length_den: i64,
    pub chords: Vec<HarmonyChordEntry>,
    pub valid_chords: Vec<String>,
}

/// One projected chord span on the song timeline (for the top Chord Track strip).
#[derive(Clone, Debug)]
pub struct ChordTimelineSpan {
    pub harmony_id: String,
    pub entry_index: usize,
    pub chord_name: String,
    pub transpose_semitones: i32,
    pub start_frame: u64,
    pub end_frame: u64,
}

/// Extracted `harmony` declarations and deduplicated timeline chord spans.
#[derive(Clone, Debug, Default)]
pub struct HarmonySummary {
    pub harmonies: Vec<HarmonyDeclInfo>,
    pub spans: Vec<ChordTimelineSpan>,
}

/// Extract all top-level `harmony` declarations and project their placements
/// onto audio frames using `plan_json`'s `TempoMap`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn extract_harmony_summary(
    bundle: &SourceBundle,
    plan_json: Option<&Value>,
    sample_rate_hz: u32,
    total_frames: u64,
) -> HarmonySummary {
    let Some(entry_src) = bundle.sources.get(&bundle.entry) else {
        return HarmonySummary::default();
    };
    let Ok(doc) = SourceDocument::parse(entry_src) else {
        return HarmonySummary::default();
    };
    extract_harmony_summary_with_tree(
        doc.authored().tree(),
        plan_json,
        None,
        None,
        sample_rate_hz,
        total_frames,
    )
}

/// Extract all top-level `harmony` declarations using an already-parsed
/// authored entry tree and pre-checked tempo map when available.
pub fn extract_harmony_summary_with_tree(
    authored_tree: &Value,
    plan_json: Option<&Value>,
    prechecked_tempo: Option<&maac::music::TempoMap>,
    score_start_q_override: Option<&maac::Rational>,
    sample_rate_hz: u32,
    total_frames: u64,
) -> HarmonySummary {
    let mut out = HarmonySummary::default();
    let Some(objects) = authored_tree.get("objects").and_then(|v| v.as_object()) else {
        return out;
    };

    let owned_tempo = if prechecked_tempo.is_none() {
        plan_json
            .and_then(|j| j.get("tempo"))
            .cloned()
            .and_then(|v| serde_json::from_value::<TempoMap>(v).ok())
            .and_then(|tm| tm.checked().ok())
    } else {
        None
    };
    let checked_tempo = prechecked_tempo.or(owned_tempo.as_ref());
    let origin_s = if let Some(q) = score_start_q_override {
        checked_tempo
            .and_then(|t| t.seconds_at(q).ok())
            .and_then(|s| s.to_f64())
            .unwrap_or(0.0)
    } else {
        plan_json
            .and_then(|j| j.pointer("/output/score_start_q"))
            .and_then(|v| v.as_str())
            .and_then(|s| parse_rational(s).ok())
            .and_then(|q| checked_tempo?.seconds_at(&q).ok())
            .and_then(|s| s.to_f64())
            .unwrap_or(0.0)
    };
    let sr = f64::from(sample_rate_hz.max(1));
    let q_to_frame = |q: f64| -> u64 {
        if let Some(tempo) = checked_tempo {
            let scaled = (q.max(0.0) * 64.0).round() as i64;
            if let Ok(q_rat) = parse_rational(&format!("{scaled}/64")) {
                if let Some(secs) = tempo.seconds_at(&q_rat).ok().and_then(|s| s.to_f64()) {
                    return (((secs - origin_s).max(0.0) * sr).round() as u64).min(total_frames);
                }
            }
        }
        ((q.max(0.0) * 0.5 * sr).round() as u64).min(total_frames)
    };

    // 1. Collect all `voicings` chord-name sets.
    let mut voicings_keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (oid, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("voicings") {
            continue;
        }
        let mut names = Vec::new();
        if let Some(items) = obj
            .pointer("/fields/chords/items")
            .and_then(|v| v.as_array())
        {
            for item in items {
                if let Some(name) = item
                    .pointer("/items/0/v")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    names.push(name.to_owned());
                }
            }
        }
        if !names.is_empty() {
            voicings_keys.insert(oid.clone(), names);
        }
    }

    // 2. Collect pattern lengths (in quarters) so we know placement spans.
    let mut pattern_lengths: BTreeMap<String, f64> = BTreeMap::new();
    for (oid, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) == Some("pattern") {
            if let Some((n, d)) = obj.pointer("/fields/length").and_then(read_rat_i64) {
                pattern_lengths.insert(oid.clone(), n as f64 / d as f64);
            }
        }
    }

    // 3. Collect every `harmony` declaration.
    let mut harmony_map: BTreeMap<String, HarmonyDeclInfo> = BTreeMap::new();
    for (oid, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("harmony") {
            continue;
        }
        let Some((len_n, len_d)) = obj.pointer("/fields/length").and_then(read_rat_i64) else {
            continue;
        };
        let len_q = len_n as f64 / len_d as f64;
        if len_q <= 0.0 {
            continue;
        }
        let mut chords = Vec::new();
        if let Some(items) = obj
            .pointer("/fields/chords/items")
            .and_then(|v| v.as_array())
        {
            for item in items {
                let Some(pair) = item.get("items").and_then(|v| v.as_array()) else {
                    continue;
                };
                let (Some((an, ad)), Some(name)) = (
                    pair.first().and_then(read_rat_i64),
                    pair.get(1)
                        .and_then(|v| v.get("v"))
                        .and_then(|v| v.as_str()),
                ) else {
                    continue;
                };
                chords.push(HarmonyChordEntry {
                    at_q: an as f64 / ad as f64,
                    at_num: an,
                    at_den: ad,
                    name: name.to_owned(),
                });
            }
        }
        if chords.is_empty() {
            continue;
        }
        harmony_map.insert(
            oid.clone(),
            HarmonyDeclInfo {
                id: oid.clone(),
                length_q: len_q,
                length_num: len_n,
                length_den: len_d,
                chords,
                valid_chords: Vec::new(),
            },
        );
    }

    if harmony_map.is_empty() {
        return out;
    }

    // 4. Scan `place` objects referencing a `harmony` + `voicings`, computing
    //    valid chord intersections and projected timeline chord spans.
    let mut paired_voicings: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut dedup_spans: BTreeMap<(i64, i64), ChordTimelineSpan> = BTreeMap::new();

    for obj in objects.values() {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("place") {
            continue;
        }
        let Some(harm_id) = obj
            .pointer("/fields/harmony/path/0")
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(harm) = harmony_map.get(harm_id) else {
            continue;
        };
        if let Some(v_id) = obj
            .pointer("/fields/voicings/path/0")
            .and_then(|v| v.as_str())
        {
            paired_voicings
                .entry(harm_id.to_owned())
                .or_default()
                .push(v_id.to_owned());
        }

        let pat_id = obj
            .pointer("/fields/pattern/path/0")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let pat_len = pattern_lengths
            .get(pat_id)
            .copied()
            .unwrap_or(harm.length_q);
        let at_q = obj
            .pointer("/fields/at")
            .and_then(read_rat_i64)
            .map(|(n, d)| n as f64 / d as f64)
            .unwrap_or(0.0);
        let count = obj
            .pointer("/fields/count")
            .and_then(read_rat_i64)
            .map(|(n, d)| (n as f64 / d as f64).round().max(1.0) as u64)
            .unwrap_or(1);
        let stretch = obj
            .pointer("/fields/stretch")
            .and_then(read_rat_i64)
            .map(|(n, d)| (n as f64 / d as f64).max(0.01))
            .unwrap_or(1.0);
        let transpose_semitones = obj
            .pointer("/fields/transpose")
            .and_then(read_transpose_semitones)
            .unwrap_or(0);

        let local_total_q = pat_len * count as f64;
        if local_total_q <= 0.0 || harm.length_q <= 0.0 {
            continue;
        }

        let mut cycle_start = 0.0;
        let mut guard = 0usize;
        while cycle_start < local_total_q - 1e-6 && guard < 256 {
            guard += 1;
            for (ei, entry) in harm.chords.iter().enumerate() {
                let local_s = cycle_start + entry.at_q;
                if local_s >= local_total_q - 1e-6 {
                    break;
                }
                let next_in_cycle = harm
                    .chords
                    .get(ei + 1)
                    .map(|c| c.at_q)
                    .unwrap_or(harm.length_q);
                let local_e = (cycle_start + next_in_cycle).min(local_total_q);
                if local_e <= local_s + 1e-6 {
                    continue;
                }
                let song_s = at_q + local_s * stretch;
                let song_e = at_q + local_e * stretch;
                let key = (
                    (song_s * 64.0).round() as i64,
                    (song_e * 64.0).round() as i64,
                );
                let start_frame = q_to_frame(song_s);
                let end_frame = q_to_frame(song_e).max(start_frame + 1);

                dedup_spans.entry(key).or_insert_with(|| ChordTimelineSpan {
                    harmony_id: harm.id.clone(),
                    entry_index: ei,
                    chord_name: entry.name.clone(),
                    transpose_semitones,
                    start_frame,
                    end_frame,
                });
            }
            cycle_start += harm.length_q;
        }
    }

    // Compute valid chord choices per harmony (intersection of all paired `voicings`).
    for (hid, info) in &mut harmony_map {
        let mut valid: Option<Vec<String>> = None;
        if let Some(v_ids) = paired_voicings.get(hid) {
            for vid in v_ids {
                if let Some(names) = voicings_keys.get(vid) {
                    valid = Some(match valid {
                        None => names.clone(),
                        Some(prev) => prev
                            .into_iter()
                            .filter(|n| names.iter().any(|x| x == n))
                            .collect(),
                    });
                }
            }
        }
        let mut choices = valid.unwrap_or_else(|| {
            let mut all = Vec::new();
            for names in voicings_keys.values() {
                for n in names {
                    if !all.contains(n) {
                        all.push(n.clone());
                    }
                }
            }
            all
        });
        for c in &info.chords {
            if !choices.contains(&c.name) {
                choices.push(c.name.clone());
            }
        }
        info.valid_chords = choices;
    }

    out.harmonies = harmony_map.into_values().collect();
    out.spans = dedup_spans.into_values().collect();
    out.spans.sort_by_key(|s| (s.start_frame, s.end_frame));
    out
}

/// Replace the chord name at `entry_index` inside `harmony.<harmony_id>.chords`
/// in one atomic transaction (re-harmonizing every part referencing it).
pub fn set_harmony_chord_name(
    bundle: &SourceBundle,
    harmony_id: &str,
    entry_index: usize,
    new_chord_name: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|e| format!("{}: {}", e.code, e.message))?;
    let mut items = read_harmony_chords_items(&doc, harmony_id)?;
    let entry = items
        .get_mut(entry_index)
        .ok_or_else(|| format!("chord index {entry_index} out of bounds in `{harmony_id}`"))?;
    let pair = entry
        .get_mut("items")
        .and_then(|v| v.as_array_mut())
        .ok_or_else(|| "invalid chord tuple".to_string())?;
    if pair.len() < 2 {
        return Err("malformed harmony chord entry".into());
    }
    pair[1] = json!({ "t": "string", "v": new_chord_name });

    let op = Operation::Set {
        object: vec![harmony_id.to_owned()],
        field: vec!["chords".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    apply_ops(
        bundle,
        &mut doc,
        vec![op],
        limits,
        base_plan,
        format!("`{harmony_id}`[{}] → {new_chord_name}", entry_index + 1),
    )
}

/// Split the chord slot at `entry_index` in half inside `harmony.<harmony_id>.chords`
/// by inserting a new chord change halfway to the next slot (or harmony length).
pub fn split_harmony_chord_slot(
    bundle: &SourceBundle,
    harmony_id: &str,
    entry_index: usize,
    new_chord_name: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|e| format!("{}: {}", e.code, e.message))?;
    let h_obj = doc
        .authored()
        .tree()
        .pointer(&format!("/objects/{harmony_id}"))
        .ok_or_else(|| format!("harmony `{harmony_id}` not found"))?;
    let (len_n, len_d) = h_obj
        .pointer("/fields/length")
        .and_then(read_rat_i64)
        .ok_or_else(|| format!("harmony `{harmony_id}` missing length"))?;
    let mut items = read_harmony_chords_items(&doc, harmony_id)?;
    let (start_n, start_d) = items
        .get(entry_index)
        .and_then(|it| it.pointer("/items/0"))
        .and_then(read_rat_i64)
        .ok_or_else(|| format!("chord index {entry_index} missing"))?;
    let (end_n, end_d) = items
        .get(entry_index + 1)
        .and_then(|it| it.pointer("/items/0"))
        .and_then(read_rat_i64)
        .unwrap_or((len_n, len_d));

    // Exact midpoint `(start + end) / 2` in quarters.
    let num = start_n.saturating_mul(end_d) + end_n.saturating_mul(start_d);
    let den = start_d.saturating_mul(end_d).saturating_mul(2);
    let (mid_n, mid_d) = reduce_i64(num, den);
    if (mid_n as f64 / mid_d as f64) <= (start_n as f64 / start_d as f64) + 1e-6 {
        return Err("chord slot is too narrow to split".into());
    }

    let tuple = json!({
        "t": "tuple",
        "items": [
            { "t": "quantity", "n": mid_n.to_string(), "d": mid_d.to_string(), "u": "q" },
            { "t": "string", "v": new_chord_name }
        ]
    });
    items.insert(entry_index + 1, tuple);

    let op = Operation::Set {
        object: vec![harmony_id.to_owned()],
        field: vec!["chords".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    apply_ops(
        bundle,
        &mut doc,
        vec![op],
        limits,
        base_plan,
        format!("Inserted {new_chord_name} into `{harmony_id}`"),
    )
}

/// Delete a non-initial (`entry_index > 0`) chord entry from `harmony.<harmony_id>.chords`.
pub fn delete_harmony_chord(
    bundle: &SourceBundle,
    harmony_id: &str,
    entry_index: usize,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    if entry_index == 0 {
        return Err("cannot delete the initial 0q chord of a harmony".into());
    }
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|e| format!("{}: {}", e.code, e.message))?;
    let mut items = read_harmony_chords_items(&doc, harmony_id)?;
    if entry_index >= items.len() {
        return Err(format!("chord index {entry_index} out of bounds"));
    }
    items.remove(entry_index);

    let op = Operation::Set {
        object: vec![harmony_id.to_owned()],
        field: vec!["chords".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    apply_ops(
        bundle,
        &mut doc,
        vec![op],
        limits,
        base_plan,
        format!("Deleted chord #{} from `{harmony_id}`", entry_index + 1),
    )
}

/// Scaffold a ready-to-use `harmony` + 4 standard `voicing`s (`C`, `G`, `Am`, `F`)
/// + `voicings` map in a project that doesn't have one yet.
pub fn create_starter_harmony(
    bundle: &SourceBundle,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|e| format!("{}: {}", e.code, e.message))?;
    let objects = doc
        .authored()
        .tree()
        .get("objects")
        .and_then(|v| v.as_object())
        .cloned()
        .ok_or_else(|| "missing objects map".to_string())?;

    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let vc = reserve_unique_id(&mut reserved, "v_c");
    let vg = reserve_unique_id(&mut reserved, "v_g");
    let vam = reserve_unique_id(&mut reserved, "v_am");
    let vf = reserve_unique_id(&mut reserved, "v_f");
    let vmap = reserve_unique_id(&mut reserved, "main_voicings");
    let harm_id = reserve_unique_id(&mut reserved, "main_chords");

    let mk_voicing = |id: &str, pitches: &[&str]| Operation::InsertObject {
        parent: vec![],
        id: id.to_owned(),
        object_value: json!({
            "kind": "voicing",
            "fields": {
                "pitches": {
                    "t": "list",
                    "items": pitches.iter().map(|p| json!({ "t": "symbol", "v": p })).collect::<Vec<_>>()
                }
            },
            "children": {}
        }),
    };

    let ops = vec![
        mk_voicing(&vc, &["C3", "G3", "C4", "E4"]),
        mk_voicing(&vg, &["G2", "B3", "D4", "G4"]),
        mk_voicing(&vam, &["A2", "A3", "C4", "E4"]),
        mk_voicing(&vf, &["F2", "A3", "C4", "F4"]),
        Operation::InsertObject {
            parent: vec![],
            id: vmap,
            object_value: json!({
                "kind": "voicings",
                "fields": {
                    "chords": {
                        "t": "list",
                        "items": [
                            { "t": "tuple", "items": [{ "t": "string", "v": "C" }, { "t": "ref", "path": [vc], "port": null }] },
                            { "t": "tuple", "items": [{ "t": "string", "v": "G" }, { "t": "ref", "path": [vg], "port": null }] },
                            { "t": "tuple", "items": [{ "t": "string", "v": "Am" }, { "t": "ref", "path": [vam], "port": null }] },
                            { "t": "tuple", "items": [{ "t": "string", "v": "F" }, { "t": "ref", "path": [vf], "port": null }] }
                        ]
                    }
                },
                "children": {}
            }),
        },
        Operation::InsertObject {
            parent: vec![],
            id: harm_id.clone(),
            object_value: json!({
                "kind": "harmony",
                "fields": {
                    "length": { "t": "quantity", "n": "16", "d": "1", "u": "q" },
                    "chords": {
                        "t": "list",
                        "items": [
                            { "t": "tuple", "items": [{ "t": "quantity", "n": "0", "d": "1", "u": "q" }, { "t": "string", "v": "C" }] },
                            { "t": "tuple", "items": [{ "t": "quantity", "n": "4", "d": "1", "u": "q" }, { "t": "string", "v": "G" }] },
                            { "t": "tuple", "items": [{ "t": "quantity", "n": "8", "d": "1", "u": "q" }, { "t": "string", "v": "Am" }] },
                            { "t": "tuple", "items": [{ "t": "quantity", "n": "12", "d": "1", "u": "q" }, { "t": "string", "v": "F" }] }
                        ]
                    }
                },
                "children": {}
            }),
        },
    ];

    let (edited, summary) = apply_ops(
        bundle,
        &mut doc,
        ops,
        limits,
        base_plan,
        format!("Added starter harmony `{harm_id}` (C–G–Am–F)"),
    )?;
    Ok((edited, harm_id, summary))
}

fn read_harmony_chords_items(doc: &SourceDocument, harmony_id: &str) -> Result<Vec<Value>, String> {
    doc.authored()
        .tree()
        .pointer(&format!("/objects/{harmony_id}/fields/chords/items"))
        .and_then(|v| v.as_array())
        .cloned()
        .ok_or_else(|| format!("harmony `{harmony_id}` has no chords list"))
}

fn apply_ops(
    bundle: &SourceBundle,
    doc: &mut SourceDocument,
    ops: Vec<Operation>,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
    summary: String,
) -> Result<(EditedBundle, String), String> {
    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|e| format!("{}: {}", e.code, e.message))?;
    let ctx = build_edit_context(bundle, doc, limits, base_plan)?;
    doc.apply(&tx, &ctx)
        .map_err(|e| format!("{}: {}", e.code, e.message))?;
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

fn read_rat_i64(v: &Value) -> Option<(i64, i64)> {
    let n: i64 = v.get("n")?.as_str()?.parse().ok()?;
    let d: i64 = v.get("d")?.as_str()?.parse().ok()?;
    (d > 0).then_some(reduce_i64(n, d))
}

fn read_transpose_semitones(v: &Value) -> Option<i32> {
    let (n, d) = read_rat_i64(v)?;
    let val = n as f64 / d as f64;
    match v.get("u").and_then(|u| u.as_str()) {
        Some("ct") => Some((val / 100.0).round() as i32),
        Some("st") => Some(val.round() as i32),
        _ => None,
    }
}

fn reduce_i64(n: i64, d: i64) -> (i64, i64) {
    let mut a = n.abs();
    let mut b = d.abs();
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    let g = a.max(1);
    (n / g, d / g)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_and_compile;
    use std::path::Path;

    #[test]
    fn extracts_and_edits_harmonies_on_lantern_example() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/lantern/lantern.maac");
        let proj = load_and_compile(&path).expect("compile lantern.maac");
        let summary = extract_harmony_summary(
            &proj.bundle,
            proj.plan_json.as_deref(),
            proj.sample_rate_hz,
            proj.total_frames,
        );
        assert_eq!(
            summary.harmonies.len(),
            4,
            "expected 4 harmonies in lantern"
        );
        assert!(
            summary.spans.len() >= 30,
            "expected chord timeline spans across lantern, got {}",
            summary.spans.len()
        );
        let verse = summary
            .harmonies
            .iter()
            .find(|h| h.id == "verse_chords")
            .expect("verse_chords");
        assert_eq!(verse.chords.len(), 8);
        assert!(verse.valid_chords.contains(&"Em".to_string()));
        assert!(
            summary.spans.iter().any(|s| s.transpose_semitones == 2),
            "expected final modulated chorus (+2st) in lantern"
        );

        // Swap bar 7 of verse_chords from G → Em across piano, guitar, and bass in 1 edit!
        let (e1, _) = set_harmony_chord_name(
            &proj.bundle,
            "verse_chords",
            6,
            "Em",
            &proj.limits,
            Some(&proj.plan),
        )
        .expect("change verse bar 7 to Em");
        let s1 = extract_harmony_summary(
            &e1.bundle,
            proj.plan_json.as_deref(),
            proj.sample_rate_hz,
            proj.total_frames,
        );
        let v1 = s1
            .harmonies
            .iter()
            .find(|h| h.id == "verse_chords")
            .unwrap();
        assert_eq!(v1.chords[6].name, "Em");

        // Split slot 0 (0q..4q) into 0q..2q + 2q..4q, then delete the inserted slot.
        let (e2, _) = split_harmony_chord_slot(
            &e1.bundle,
            "verse_chords",
            0,
            "A",
            &proj.limits,
            e1.compiled_plan.as_ref(),
        )
        .expect("split chord slot");
        let s2 = extract_harmony_summary(
            &e2.bundle,
            proj.plan_json.as_deref(),
            proj.sample_rate_hz,
            proj.total_frames,
        );
        assert_eq!(
            s2.harmonies
                .iter()
                .find(|h| h.id == "verse_chords")
                .unwrap()
                .chords
                .len(),
            9
        );

        let (e3, _) = delete_harmony_chord(
            &e2.bundle,
            "verse_chords",
            1,
            &proj.limits,
            e2.compiled_plan.as_ref(),
        )
        .expect("delete split chord slot");
        let s3 = extract_harmony_summary(
            &e3.bundle,
            proj.plan_json.as_deref(),
            proj.sample_rate_hz,
            proj.total_frames,
        );
        assert_eq!(
            s3.harmonies
                .iter()
                .find(|h| h.id == "verse_chords")
                .unwrap()
                .chords
                .len(),
            8
        );
    }

    #[test]
    fn creates_starter_harmony_on_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("compile hello");
        let (edited, harm_id, _) =
            create_starter_harmony(&proj.bundle, &proj.limits, Some(&proj.plan))
                .expect("create starter harmony");
        let summary = extract_harmony_summary(
            &edited.bundle,
            proj.plan_json.as_deref(),
            proj.sample_rate_hz,
            proj.total_frames,
        );
        assert_eq!(summary.harmonies.len(), 1);
        assert_eq!(summary.harmonies[0].id, harm_id);
        assert_eq!(summary.harmonies[0].chords.len(), 4);
    }
}
