//! Pattern and placement (`place`) arrangement inspection and editing.

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::json;

use crate::project::{build_edit_context, EditedBundle};

use super::{
    add_frac, cmp_frac, extend_score_end_op_if_needed, format_q, frac_to_f64, quantity_q_json,
    read_number_f32, read_quantity_q, reduce_frac, unique_object_id,
};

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
#[allow(dead_code)]
pub fn extract_placements_by_node(
    bundle: &SourceBundle,
) -> std::collections::BTreeMap<String, Vec<PlacementInfo>> {
    let Some(entry_src) = bundle.sources.get(&bundle.entry) else {
        return std::collections::BTreeMap::new();
    };
    let Ok(doc) = SourceDocument::parse(entry_src) else {
        return std::collections::BTreeMap::new();
    };
    extract_placements_by_node_from_tree(doc.authored().tree())
}

/// Extract all `place` blocks from an already-parsed authored entry tree grouped
/// by target instrument `node_id`.
pub fn extract_placements_by_node_from_tree(
    tree: &serde_json::Value,
) -> std::collections::BTreeMap<String, Vec<PlacementInfo>> {
    let mut grouped: std::collections::BTreeMap<String, Vec<PlacementInfo>> =
        std::collections::BTreeMap::new();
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
