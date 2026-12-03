//! Protocol 2 `Operation` builders for single-note, chord, join, and expression edits.

use std::collections::BTreeSet;

use maac::editing::Operation;
use serde_json::{json, Value};

use super::{
    add_frac, cmp_frac, format_q, frac_to_f64, lookup_object, midi_to_pitch_symbol,
    quantity_q_json, reduce_frac, ExpressionPreset, NoteEdit, NoteSourceInfo,
};

pub(super) fn build_operations(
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
