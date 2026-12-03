//! Song-level authoring: starter projects, BPM, regions, and stdlib track lifecycle.

use std::collections::BTreeSet;

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

use super::{
    find_sum_bus_target, format_q, project_score_bounds_q, quantity_q_json, read_quantity_bpm,
    reduce_frac, reserve_unique_id, slugify_ident, unique_object_id,
};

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
