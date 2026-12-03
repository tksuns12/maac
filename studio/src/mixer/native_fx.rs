//! Curated pure-MaaC production FX preset insertion and removal.

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

/// Curated pure-MaaC production FX presets for 100% bit-identical native mixing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeFxPreset {
    EqHighPass,
    EqPeak,
    EqHighShelf,
    Compressor,
    Reverb,
    Limiter,
}

impl NativeFxPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::EqHighPass => "EQ Low Cut (HPF)",
            Self::EqPeak => "EQ Bell / Peak",
            Self::EqHighShelf => "EQ High Shelf",
            Self::Compressor => "Compressor",
            Self::Reverb => "Reverb",
            Self::Limiter => "Master Limiter",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::EqHighPass => "HPF EQ",
            Self::EqPeak => "Peak EQ",
            Self::EqHighShelf => "Shelf EQ",
            Self::Compressor => "Comp",
            Self::Reverb => "Reverb",
            Self::Limiter => "Limiter",
        }
    }

    pub fn default_node_id(self) -> &'static str {
        match self {
            Self::EqHighPass => "hpf",
            Self::EqPeak => "eq_bell",
            Self::EqHighShelf => "eq_shelf",
            Self::Compressor => "comp",
            Self::Reverb => "reverb",
            Self::Limiter => "limiter",
        }
    }

    fn build_node_object(self, channels: u8) -> Value {
        let ch = channels.clamp(1, 2).to_string();
        match self {
            Self::EqHighPass => json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "fx.eq/1" },
                    "config": {
                        "t": "record",
                        "fields": {
                            "channels": { "t": "number", "n": ch, "d": "1" },
                            "mode": { "t": "symbol", "v": "high_pass" }
                        }
                    },
                    "params": {
                        "t": "record",
                        "fields": {
                            "frequency": { "t": "quantity", "n": "80", "d": "1", "u": "Hz" },
                            "q": { "t": "number", "n": "707", "d": "1000" }
                        }
                    }
                },
                "children": {}
            }),
            Self::EqPeak => json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "fx.eq/1" },
                    "config": {
                        "t": "record",
                        "fields": {
                            "channels": { "t": "number", "n": ch, "d": "1" },
                            "mode": { "t": "symbol", "v": "peak" }
                        }
                    },
                    "params": {
                        "t": "record",
                        "fields": {
                            "frequency": { "t": "quantity", "n": "1200", "d": "1", "u": "Hz" },
                            "q": { "t": "number", "n": "6", "d": "5" },
                            "gain": { "t": "quantity", "n": "2", "d": "1", "u": "dB" }
                        }
                    }
                },
                "children": {}
            }),
            Self::EqHighShelf => json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "fx.eq/1" },
                    "config": {
                        "t": "record",
                        "fields": {
                            "channels": { "t": "number", "n": ch, "d": "1" },
                            "mode": { "t": "symbol", "v": "high_shelf" }
                        }
                    },
                    "params": {
                        "t": "record",
                        "fields": {
                            "frequency": { "t": "quantity", "n": "4500", "d": "1", "u": "Hz" },
                            "gain": { "t": "quantity", "n": "-2", "d": "1", "u": "dB" }
                        }
                    }
                },
                "children": {}
            }),
            Self::Compressor => json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "fx.compressor/1" },
                    "config": {
                        "t": "record",
                        "fields": {
                            "channels": { "t": "number", "n": ch, "d": "1" }
                        }
                    },
                    "params": {
                        "t": "record",
                        "fields": {
                            "threshold": { "t": "quantity", "n": "-16", "d": "1", "u": "dB" },
                            "ratio": { "t": "number", "n": "2", "d": "1" },
                            "knee": { "t": "quantity", "n": "6", "d": "1", "u": "dB" },
                            "attack": { "t": "quantity", "n": "20", "d": "1", "u": "ms" },
                            "release": { "t": "quantity", "n": "200", "d": "1", "u": "ms" },
                            "makeup": { "t": "quantity", "n": "0", "d": "1", "u": "dB" }
                        }
                    }
                },
                "children": {}
            }),
            Self::Reverb => json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "fx.reverb/1" },
                    "config": {
                        "t": "record",
                        "fields": {
                            "channels": { "t": "number", "n": ch, "d": "1" },
                            "predelay": { "t": "quantity", "n": "18", "d": "1", "u": "ms" },
                            "damping": { "t": "number", "n": "9", "d": "20" }
                        }
                    },
                    "params": {
                        "t": "record",
                        "fields": {
                            "mix": { "t": "number", "n": "1", "d": "4" },
                            "decay": { "t": "quantity", "n": "9", "d": "5", "u": "s" }
                        }
                    }
                },
                "children": {}
            }),
            Self::Limiter => json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "fx.limiter/1" },
                    "config": {
                        "t": "record",
                        "fields": {
                            "channels": { "t": "number", "n": ch, "d": "1" }
                        }
                    },
                    "params": {
                        "t": "record",
                        "fields": {
                            "gain": { "t": "quantity", "n": "0", "d": "1", "u": "dB" },
                            "ceiling": { "t": "quantity", "n": "-1", "d": "1", "u": "dB" },
                            "release": { "t": "quantity", "n": "150", "d": "1", "u": "ms" }
                        }
                    }
                },
                "children": {}
            }),
        }
    }
}

pub const NATIVE_FX_PRESETS: &[NativeFxPreset] = &[
    NativeFxPreset::EqHighPass,
    NativeFxPreset::EqPeak,
    NativeFxPreset::EqHighShelf,
    NativeFxPreset::Compressor,
    NativeFxPreset::Reverb,
    NativeFxPreset::Limiter,
];

/// Insert a pure-MaaC native FX node serially right after `after_node_id` (or
/// after `project.output` when `after_node_id` is `None`), splicing existing
/// connections or `project.output` atomically.
pub fn insert_native_fx_after_node(
    bundle: &SourceBundle,
    after_node_id: Option<&str>,
    preset: NativeFxPreset,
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

    let (proj_id, proj_obj) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .ok_or_else(|| "project declaration not found in entry document".to_string())?;
    let output_node_id = proj_obj
        .pointer("/fields/output/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "project.output node reference not found".to_string())?
        .to_owned();
    let output_port = proj_obj
        .pointer("/fields/output/port")
        .and_then(|v| v.as_str())
        .unwrap_or("out")
        .to_owned();

    let target_id = after_node_id.unwrap_or(&output_node_id).to_owned();
    let target_obj = objects
        .get(&target_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("node"))
        .ok_or_else(|| format!("target node `{target_id}` is not editable in entry document"))?;

    // Infer channel width from target node config if present, else stereo (2).
    let channels = target_obj
        .pointer("/fields/config/fields/channels/n")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(2)
        .clamp(1, 2);

    let mut reserved: std::collections::BTreeSet<String> = objects.keys().cloned().collect();
    let base_fx_id = if after_node_id.is_some() {
        format!("{target_id}_{}", preset.default_node_id())
    } else {
        preset.default_node_id().to_owned()
    };
    let fx_id = reserve_unique_fx_id(&mut reserved, &base_fx_id);
    let conn_id = reserve_unique_fx_id(&mut reserved, &format!("{target_id}_to_{fx_id}"));

    let mut ops = vec![Operation::InsertObject {
        parent: Vec::new(),
        id: fx_id.clone(),
        object_value: preset.build_node_object(channels),
    }];

    // Native production FX (`fx.*`) require the `maac.production/1` capability on `project`.
    let existing_requires = proj_obj
        .pointer("/fields/requires/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let has_production_cap = existing_requires
        .iter()
        .any(|item| item.get("v").and_then(|v| v.as_str()) == Some("maac.production/1"));
    if !has_production_cap {
        let mut next_requires = existing_requires;
        next_requires.push(json!({ "t": "string", "v": "maac.production/1" }));
        ops.push(Operation::Set {
            object: vec![proj_id.clone()],
            field: vec!["requires".into()],
            value: json!({ "t": "list", "items": next_requires }),
            expect: None,
            expect_absent: false,
        });
    }

    if target_id == output_node_id {
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: conn_id,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [target_id], "port": output_port },
                    "to": { "t": "ref", "path": [fx_id], "port": "in" }
                },
                "children": {}
            }),
        });
        ops.push(Operation::Set {
            object: vec![proj_id.clone()],
            field: vec!["output".into()],
            value: json!({ "t": "ref", "path": [fx_id], "port": "out" }),
            expect: None,
            expect_absent: false,
        });
    } else {
        // Splice into every outgoing `connect` from `target_id:out`
        let mut rewired_any = false;
        let mut src_port = "out".to_owned();
        for (cid, obj) in objects {
            if obj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
                continue;
            }
            if obj.pointer("/fields/from/path/0").and_then(|v| v.as_str())
                == Some(target_id.as_str())
            {
                if let Some(p) = obj.pointer("/fields/from/port").and_then(|v| v.as_str()) {
                    src_port = p.to_owned();
                }
                ops.push(Operation::Set {
                    object: vec![cid.clone()],
                    field: vec!["from".into()],
                    value: json!({ "t": "ref", "path": [fx_id], "port": "out" }),
                    expect: None,
                    expect_absent: false,
                });
                rewired_any = true;
            }
        }
        if !rewired_any {
            return Err(format!(
                "node `{target_id}` has no outgoing audio connection to insert FX into"
            ));
        }
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: conn_id,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [target_id], "port": src_port },
                    "to": { "t": "ref", "path": [fx_id], "port": "in" }
                },
                "children": {}
            }),
        });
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
    let place_desc = if after_node_id.is_some() {
        format!("after `{target_id}`")
    } else {
        "on Master chain".into()
    };
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        fx_id.clone(),
        format!("Inserted {} (`{fx_id}`) {place_desc}", preset.label()),
    ))
}

/// Remove a serial native FX node (`fx.*`) cleanly by bridging its single upstream
/// input directly back to its downstream outputs (or `project.output`).
pub fn remove_native_fx_node(
    bundle: &SourceBundle,
    fx_node_id: &str,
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

    let node = objects
        .get(fx_node_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("node"))
        .ok_or_else(|| format!("FX node `{fx_node_id}` not found in entry document"))?;
    let ty = node
        .pointer("/fields/type/v")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !ty.starts_with("fx.") && !ty.starts_with("core.gain") && !ty.starts_with("core.fader") {
        return Err(format!(
            "only serial FX/gain nodes can be spliced out (`{fx_node_id}` is `{ty}`)"
        ));
    }

    let incoming: Vec<(&String, &Value)> = objects
        .iter()
        .filter(|(_, o)| {
            o.get("kind").and_then(|k| k.as_str()) == Some("connect")
                && o.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(fx_node_id)
        })
        .collect();
    if incoming.len() != 1 {
        return Err(format!(
            "cannot auto-bypass `{fx_node_id}`: expected 1 incoming connection, found {}",
            incoming.len()
        ));
    }
    let (in_conn_id, in_conn_obj) = incoming[0];
    let upstream_from = in_conn_obj
        .pointer("/fields/from")
        .cloned()
        .ok_or_else(|| "missing `from` ref on incoming connection".to_string())?;

    let mut ops: Vec<Operation> = Vec::new();
    // Redirect project.output if it pointed to fx_node_id
    if let Some((proj_id, proj_obj)) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))
    {
        if proj_obj
            .pointer("/fields/output/path/0")
            .and_then(|v| v.as_str())
            == Some(fx_node_id)
        {
            ops.push(Operation::Set {
                object: vec![proj_id.clone()],
                field: vec!["output".into()],
                value: upstream_from.clone(),
                expect: None,
                expect_absent: false,
            });
        }
    }

    // Redirect outgoing connections from fx_node_id back to upstream_from
    for (cid, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) == Some("connect")
            && obj.pointer("/fields/from/path/0").and_then(|v| v.as_str()) == Some(fx_node_id)
        {
            ops.push(Operation::Set {
                object: vec![cid.clone()],
                field: vec!["from".into()],
                value: upstream_from.clone(),
                expect: None,
                expect_absent: false,
            });
        }
    }

    // Remove automations / modulations targeting fx_node_id, incoming connection, and node
    for (id, obj) in objects {
        let kind = obj.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        let matches_auto = kind == "automation"
            && obj
                .pointer("/fields/target/path/0")
                .and_then(|v| v.as_str())
                == Some(fx_node_id);
        let matches_mod = kind == "modulate"
            && (obj.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(fx_node_id)
                || obj.pointer("/fields/from/path/0").and_then(|v| v.as_str()) == Some(fx_node_id));
        if matches_auto || matches_mod {
            ops.push(Operation::DeleteObject {
                object: vec![id.clone()],
                expect_object: None,
            });
        }
    }
    ops.push(Operation::DeleteObject {
        object: vec![in_conn_id.clone()],
        expect_object: None,
    });
    ops.push(Operation::DeleteObject {
        object: vec![fx_node_id.to_owned()],
        expect_object: None,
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
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        format!("Removed FX `{fx_node_id}`"),
    ))
}

fn reserve_unique_fx_id(reserved: &mut std::collections::BTreeSet<String>, base: &str) -> String {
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
