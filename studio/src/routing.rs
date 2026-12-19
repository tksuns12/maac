//! Advanced MaaC timeline and graph-routing editors:
//! - Time signature (`meter.points`) inspection & editing (`4/4`, `3/4`, `6/8`, `5/4`, `7/8`)
//! - Multi-point `tempo` ramps (`step` / `linear` acceleration & ritardando)
//! - Parallel Send FX buses (`fx.reverb/1` & `core.delay/1`) + per-track send routing
//! - External sidechain compression (`fx.compressor/1` `detector = external` + `:sidechain`)
//! - Control-rate LFO modulation (`core.lfo/1` + `modulate`)

use std::collections::{BTreeSet, VecDeque};

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

#[derive(Clone, Debug, PartialEq)]
pub struct MeterPointInfo {
    pub at_q: (i64, i64),
    pub num: u32,
    pub den: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TempoPointInfo {
    pub at_q: (i64, i64),
    pub bpm: f32,
    pub shape: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SendBusInfo {
    pub bus_id: String,
    pub fx_id: String,
    pub fx_type: String,
    pub return_id: Option<String>,
    /// Instrument/track source node IDs routed into this send bus.
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SidechainInfo {
    pub comp_id: String,
    pub key_source: String,
    pub target_input: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModulationInfo {
    pub id: String,
    pub from_node: String,
    pub target_node: String,
    pub target_param: String,
    pub amount_label: String,
}

#[derive(Clone, Debug, Default)]
pub struct RoutingSummary {
    pub meter_points: Vec<MeterPointInfo>,
    pub tempo_points: Vec<TempoPointInfo>,
    pub send_buses: Vec<SendBusInfo>,
    pub sidechains: Vec<SidechainInfo>,
    pub modulations: Vec<ModulationInfo>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendBusKind {
    Reverb,
    Delay,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LfoWave {
    Sine,
    Triangle,
    Saw,
    Square,
}

impl LfoWave {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Triangle => "triangle",
            Self::Saw => "saw",
            Self::Square => "square",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Sine => Self::Triangle,
            Self::Triangle => Self::Saw,
            Self::Saw => Self::Square,
            Self::Square => Self::Sine,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Sine => "Sin",
            Self::Triangle => "Tri",
            Self::Saw => "Saw",
            Self::Square => "Sq",
        }
    }
}

/// Inspect the entry `.maac` document to extract meter, tempo ramp, send-bus,
/// sidechain, and LFO modulation metadata for Studio's sidebar UI.
#[cfg_attr(not(test), allow(dead_code))]
pub fn extract_routing_summary(bundle: &SourceBundle) -> RoutingSummary {
    let Some(entry_src) = bundle.sources.get(&bundle.entry) else {
        return RoutingSummary::default();
    };
    let Ok(doc) = SourceDocument::parse(entry_src) else {
        return RoutingSummary::default();
    };
    extract_routing_summary_from_tree(doc.authored().tree())
}

/// Extract routing summary from an already-parsed authored entry tree.
pub fn extract_routing_summary_from_tree(authored_tree: &Value) -> RoutingSummary {
    let mut summary = RoutingSummary::default();
    let Some(objects) = authored_tree.get("objects").and_then(|v| v.as_object()) else {
        return summary;
    };

    // 1. Meter points
    if let Some((_, meter_obj)) = find_project_ref_object(objects, "meter", "meter") {
        if let Some(items) = meter_obj
            .pointer("/fields/points/items")
            .and_then(|v| v.as_array())
        {
            for item in items {
                let Some(tuple) = item.get("items").and_then(|v| v.as_array()) else {
                    continue;
                };
                if tuple.len() < 3 {
                    continue;
                }
                let at_q = read_q(&tuple[0]).unwrap_or((0, 1));
                let num = read_rat_f64(&tuple[1])
                    .map(|v| v.round().clamp(1.0, 32.0) as u32)
                    .unwrap_or(4);
                let den = read_rat_f64(&tuple[2])
                    .map(|v| v.round().clamp(1.0, 32.0) as u32)
                    .unwrap_or(4);
                summary.meter_points.push(MeterPointInfo { at_q, num, den });
            }
        }
    }

    // 2. Tempo points
    if let Some((_, tempo_obj)) = find_project_ref_object(objects, "tempo", "tempo") {
        if let Some(items) = tempo_obj
            .pointer("/fields/points/items")
            .and_then(|v| v.as_array())
        {
            for item in items {
                let Some(tuple) = item.get("items").and_then(|v| v.as_array()) else {
                    continue;
                };
                if tuple.len() < 3 {
                    continue;
                }
                let at_q = read_q(&tuple[0]).unwrap_or((0, 1));
                let bpm = read_rat_f64(&tuple[1]).unwrap_or(120.0) as f32;
                let shape = tuple[2]
                    .get("v")
                    .and_then(|v| v.as_str())
                    .unwrap_or("step")
                    .to_owned();
                summary
                    .tempo_points
                    .push(TempoPointInfo { at_q, bpm, shape });
            }
        }
    }

    // Build connection graph helpers.
    let mut conns: Vec<(&str, &str, &str, &str)> = Vec::new();
    for obj in objects.values() {
        if obj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
            continue;
        }
        if let (Some(fn_), Some(fp), Some(tn), Some(tp)) = (
            obj.pointer("/fields/from/path/0").and_then(|v| v.as_str()),
            obj.pointer("/fields/from/port").and_then(|v| v.as_str()),
            obj.pointer("/fields/to/path/0").and_then(|v| v.as_str()),
            obj.pointer("/fields/to/port").and_then(|v| v.as_str()),
        ) {
            conns.push((fn_, fp, tn, tp));
        }
    }

    // 3. Parallel send FX buses: `core.sum/1` feeding `fx.reverb/1` or `core.delay/1`
    let primary_sum = find_primary_sum_bus(objects).map(|(id, _)| id);
    for (nid, nobj) in objects {
        if nobj.get("kind").and_then(|k| k.as_str()) != Some("node") {
            continue;
        }
        if nobj.pointer("/fields/type/v").and_then(|v| v.as_str()) != Some("core.sum/1") {
            continue;
        }
        if primary_sum.as_deref() == Some(nid.as_str()) {
            continue;
        }
        // Check if this sum bus drives a reverb or delay node.
        let fx_target = conns
            .iter()
            .filter(|(f, _, _, _)| *f == nid.as_str())
            .find_map(|(_, _, to_n, _)| {
                let ty = objects
                    .get(*to_n)
                    .and_then(|o| o.pointer("/fields/type/v"))
                    .and_then(|v| v.as_str())?;
                if matches!(ty, "fx.reverb/1" | "core.delay/1") {
                    Some(((*to_n).to_owned(), ty.to_owned()))
                } else {
                    None
                }
            });
        let Some((fx_id, fx_type)) = fx_target else {
            continue;
        };
        let return_id = conns
            .iter()
            .find(|(f, _, _, _)| *f == fx_id.as_str())
            .map(|(_, _, t, _)| (*t).to_owned());

        // Resolve direct sources OR `source -> send_gain(core.gain/1) -> send_bus`.
        let mut sources = Vec::new();
        for (f, _, t, _) in &conns {
            if *t != nid.as_str() {
                continue;
            }
            let is_send_gain = objects.get(*f).is_some_and(|o| {
                o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.gain/1")
            });
            if is_send_gain {
                for (uf, _, ut, _) in &conns {
                    if *ut == *f && !sources.iter().any(|s: &String| s == uf) {
                        sources.push((*uf).to_owned());
                    }
                }
            } else if !sources.iter().any(|s: &String| s == f) {
                sources.push((*f).to_owned());
            }
        }
        sources.sort();
        summary.send_buses.push(SendBusInfo {
            bus_id: nid.clone(),
            fx_id,
            fx_type,
            return_id,
            sources,
        });
    }
    summary.send_buses.sort_by(|a, b| a.bus_id.cmp(&b.bus_id));

    // 4. Sidechain connections (`to = &<comp>:sidechain`)
    for (fn_, _, tn, tp) in &conns {
        if *tp != "sidechain" {
            continue;
        }
        let target_input = conns
            .iter()
            .find(|(_, _, t2, p2)| *t2 == *tn && *p2 == "in")
            .map(|(f2, _, _, _)| (*f2).to_owned());
        summary.sidechains.push(SidechainInfo {
            comp_id: (*tn).to_owned(),
            key_source: (*fn_).to_owned(),
            target_input,
        });
    }
    summary.sidechains.sort_by(|a, b| a.comp_id.cmp(&b.comp_id));

    // 5. Top-level `modulate` declarations
    for (mid, mobj) in objects {
        if mobj.get("kind").and_then(|k| k.as_str()) != Some("modulate") {
            continue;
        }
        let from_node = mobj
            .pointer("/fields/from/path/0")
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_owned();
        let target_path = mobj
            .pointer("/fields/target/path")
            .and_then(|v| v.as_array());
        let target_node = target_path
            .and_then(|p| p.first())
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_owned();
        let target_param = target_path
            .and_then(|p| p.last())
            .and_then(|v| v.as_str())
            .unwrap_or("?")
            .to_owned();
        let amount_label = mobj
            .pointer("/fields/amount")
            .map(format_amount_value)
            .unwrap_or_else(|| "?".into());
        summary.modulations.push(ModulationInfo {
            id: mid.clone(),
            from_node,
            target_node,
            target_param,
            amount_label,
        });
    }
    summary.modulations.sort_by(|a, b| a.id.cmp(&b.id));

    summary
}

/// Set or insert a meter time signature `(at_q, num, den)` in `meter.points`.
pub fn set_project_meter(
    bundle: &SourceBundle,
    at_q: (i64, i64),
    num: u32,
    den: u32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let num = num.clamp(1, 32);
    let den = if matches!(den, 1 | 2 | 4 | 8 | 16) {
        den
    } else {
        4
    };
    let (mut doc, objects) = parse_entry(bundle)?;
    let (meter_id, meter_obj) = find_project_ref_object(&objects, "meter", "meter")
        .ok_or_else(|| "meter declaration not found in entry document".to_string())?;

    let mut pts: Vec<((i64, i64), u32, u32)> = meter_obj
        .pointer("/fields/points/items")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|it| {
                    let t = it.get("items")?.as_array()?;
                    if t.len() < 3 {
                        return None;
                    }
                    let q = read_q(&t[0])?;
                    let n = read_rat_f64(&t[1])?.round().max(1.0) as u32;
                    let d = read_rat_f64(&t[2])?.round().max(1.0) as u32;
                    Some((q, n, d))
                })
                .collect()
        })
        .unwrap_or_default();

    let norm_at = reduce_frac(at_q.0.max(0), at_q.1.max(1));
    if let Some(existing) = pts.iter_mut().find(|(q, _, _)| cmp_frac(*q, norm_at) == 0) {
        existing.1 = num;
        existing.2 = den;
    } else {
        pts.push((norm_at, num, den));
    }
    pts.sort_by(|a, b| cmp_frac(a.0, b.0).cmp(&0));

    let items: Vec<Value> = pts
        .iter()
        .map(|&(q, n, d)| {
            json!({
                "t": "tuple",
                "items": [
                    q_json(q.0, q.1),
                    { "t": "number", "n": n.to_string(), "d": "1" },
                    { "t": "number", "n": d.to_string(), "d": "1" }
                ]
            })
        })
        .collect();

    let op = Operation::Set {
        object: vec![meter_id.clone()],
        field: vec!["points".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    let edited = apply_ops(bundle, &mut doc, vec![op], limits, base_plan)?;
    Ok((
        edited,
        format!("Meter @ {} → {num}/{den}", format_q_short(norm_at)),
    ))
}

/// Delete a meter change at index `idx` (preserving point 0).
pub fn delete_meter_point(
    bundle: &SourceBundle,
    idx: usize,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    if idx == 0 {
        return Err("cannot delete initial meter point".into());
    }
    let (mut doc, objects) = parse_entry(bundle)?;
    let (meter_id, meter_obj) = find_project_ref_object(&objects, "meter", "meter")
        .ok_or_else(|| "meter declaration not found in entry document".to_string())?;
    let mut items = meter_obj
        .pointer("/fields/points/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if idx >= items.len() {
        return Err("meter point index out of range".into());
    }
    items.remove(idx);
    let op = Operation::Set {
        object: vec![meter_id.clone()],
        field: vec!["points".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    let edited = apply_ops(bundle, &mut doc, vec![op], limits, base_plan)?;
    Ok((edited, format!("Removed meter change #{idx}")))
}

/// Insert or update a `tempo.points` entry `(at_q, bpm, step|linear)`.
/// Always enforces MaaC's requirement that the final tempo point has shape `step`.
pub fn upsert_tempo_point(
    bundle: &SourceBundle,
    at_q: (i64, i64),
    bpm: f32,
    shape: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let clamped_bpm = bpm.clamp(30.0, 280.0);
    let shape_sym = if shape == "linear" { "linear" } else { "step" };
    let (mut doc, objects) = parse_entry(bundle)?;
    let (tempo_id, tempo_obj) = find_project_ref_object(&objects, "tempo", "tempo")
        .ok_or_else(|| "tempo declaration not found in entry document".to_string())?;

    let mut pts: Vec<((i64, i64), f32, String)> = tempo_obj
        .pointer("/fields/points/items")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|it| {
                    let t = it.get("items")?.as_array()?;
                    if t.len() < 3 {
                        return None;
                    }
                    let q = read_q(&t[0])?;
                    let b = read_rat_f64(&t[1])? as f32;
                    let s = t[2].get("v")?.as_str()?.to_owned();
                    Some((q, b, s))
                })
                .collect()
        })
        .unwrap_or_default();

    let norm_at = reduce_frac(at_q.0.max(0), at_q.1.max(1));
    if let Some(existing) = pts.iter_mut().find(|(q, _, _)| cmp_frac(*q, norm_at) == 0) {
        existing.1 = clamped_bpm;
        existing.2 = shape_sym.to_owned();
    } else {
        pts.push((norm_at, clamped_bpm, shape_sym.to_owned()));
    }
    pts.sort_by(|a, b| cmp_frac(a.0, b.0).cmp(&0));
    if let Some(last) = pts.last_mut() {
        last.2 = "step".to_owned();
    }

    let items: Vec<Value> = pts
        .iter()
        .map(|(q, b, s)| {
            let bpm_tenths = (*b * 10.0).round().max(300.0) as i64;
            let (bn, bd) = reduce_frac(bpm_tenths, 10);
            json!({
                "t": "tuple",
                "items": [
                    q_json(q.0, q.1),
                    { "t": "quantity", "n": bn.to_string(), "d": bd.to_string(), "u": "bpm" },
                    { "t": "symbol", "v": s }
                ]
            })
        })
        .collect();

    let op = Operation::Set {
        object: vec![tempo_id.clone()],
        field: vec!["points".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    let edited = apply_ops(bundle, &mut doc, vec![op], limits, base_plan)?;
    Ok((
        edited,
        format!(
            "Tempo @ {} → {:.0} BPM ({shape_sym})",
            format_q_short(norm_at),
            clamped_bpm
        ),
    ))
}

/// Toggle a non-final tempo point between `step` and `linear` ramp.
pub fn toggle_tempo_point_shape(
    bundle: &SourceBundle,
    idx: usize,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let (mut doc, objects) = parse_entry(bundle)?;
    let (tempo_id, tempo_obj) = find_project_ref_object(&objects, "tempo", "tempo")
        .ok_or_else(|| "tempo declaration not found in entry document".to_string())?;
    let mut items = tempo_obj
        .pointer("/fields/points/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if idx + 1 >= items.len() {
        return Err("the last tempo point must remain `step` (add a later point to ramp)".into());
    }
    let cur = items[idx]
        .pointer("/items/2/v")
        .and_then(|v| v.as_str())
        .unwrap_or("step");
    let next = if cur == "linear" { "step" } else { "linear" };
    if let Some(arr) = items[idx].get_mut("items").and_then(|v| v.as_array_mut()) {
        if arr.len() >= 3 {
            arr[2] = json!({ "t": "symbol", "v": next });
        }
    }
    let op = Operation::Set {
        object: vec![tempo_id.clone()],
        field: vec!["points".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    let edited = apply_ops(bundle, &mut doc, vec![op], limits, base_plan)?;
    Ok((edited, format!("Tempo point #{idx} shape → {next}")))
}

/// Remove a tempo point at index `idx` (preserving at least 1 point and final `step`).
pub fn delete_tempo_point(
    bundle: &SourceBundle,
    idx: usize,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let (mut doc, objects) = parse_entry(bundle)?;
    let (tempo_id, tempo_obj) = find_project_ref_object(&objects, "tempo", "tempo")
        .ok_or_else(|| "tempo declaration not found in entry document".to_string())?;
    let mut items = tempo_obj
        .pointer("/fields/points/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if items.len() <= 1 {
        return Err("cannot delete the only tempo point".into());
    }
    if idx >= items.len() {
        return Err("tempo point index out of range".into());
    }
    items.remove(idx);
    if let Some(last) = items.last_mut() {
        if let Some(arr) = last.get_mut("items").and_then(|v| v.as_array_mut()) {
            if arr.len() >= 3 {
                arr[2] = json!({ "t": "symbol", "v": "step" });
            }
        }
    }
    let op = Operation::Set {
        object: vec![tempo_id.clone()],
        field: vec!["points".into()],
        value: json!({ "t": "list", "items": items }),
        expect: None,
        expect_absent: false,
    };
    let edited = apply_ops(bundle, &mut doc, vec![op], limits, base_plan)?;
    Ok((edited, format!("Removed tempo point #{idx}")))
}

/// Create a parallel FX Send Bus (`core.sum/1` → `fx.reverb/1` or `core.delay/1`
/// → `core.gain/1` return → primary mix sum bus).
pub fn create_send_fx_bus(
    bundle: &SourceBundle,
    kind: SendBusKind,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String, String), String> {
    let (mut doc, objects) = parse_entry(bundle)?;
    let (primary_sum, channels) = find_primary_sum_bus(&objects)
        .ok_or_else(|| "project has no `core.sum/1` mix bus for FX send return".to_string())?;
    let ch_str = channels.to_string();

    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let (base_bus, base_fx, base_ret) = match kind {
        SendBusKind::Reverb => ("verb_send", "verb_hall", "verb_return"),
        SendBusKind::Delay => ("delay_send", "delay_echo", "delay_return"),
    };
    let bus_id = reserve_id(&mut reserved, base_bus);
    let fx_id = reserve_id(&mut reserved, base_fx);
    let ret_id = reserve_id(&mut reserved, base_ret);
    let c1 = reserve_id(&mut reserved, &format!("{bus_id}_to_{fx_id}"));
    let c2 = reserve_id(&mut reserved, &format!("{fx_id}_to_{ret_id}"));
    let c3 = reserve_id(&mut reserved, &format!("{ret_id}_to_{primary_sum}"));

    let mut ops = Vec::new();
    if kind == SendBusKind::Reverb {
        if let Some(req_op) = ensure_production_requires_op(&objects) {
            ops.push(req_op);
        }
    }

    let bus_obj = json!({
        "kind": "node",
        "fields": {
            "type": { "t": "string", "v": "core.sum/1" },
            "config": {
                "t": "record",
                "fields": { "channels": { "t": "number", "n": ch_str, "d": "1" } }
            }
        },
        "children": {}
    });

    let fx_obj = match kind {
        SendBusKind::Reverb => json!({
            "kind": "node",
            "fields": {
                "type": { "t": "string", "v": "fx.reverb/1" },
                "config": {
                    "t": "record",
                    "fields": {
                        "channels": { "t": "number", "n": ch_str, "d": "1" },
                        "predelay": { "t": "quantity", "n": "20", "d": "1", "u": "ms" },
                        "damping": { "t": "number", "n": "2", "d": "5" }
                    }
                },
                "params": {
                    "t": "record",
                    "fields": {
                        "mix": { "t": "number", "n": "1", "d": "1" },
                        "decay": { "t": "quantity", "n": "12", "d": "5", "u": "s" }
                    }
                }
            },
            "children": {}
        }),
        SendBusKind::Delay => json!({
            "kind": "node",
            "fields": {
                "type": { "t": "string", "v": "core.delay/1" },
                "config": {
                    "t": "record",
                    "fields": {
                        "channels": { "t": "number", "n": ch_str, "d": "1" },
                        "frames": { "t": "number", "n": "14400", "d": "1" }
                    }
                }
            },
            "children": {}
        }),
    };

    let ret_obj = json!({
        "kind": "node",
        "fields": {
            "type": { "t": "string", "v": "core.gain/1" },
            "config": {
                "t": "record",
                "fields": { "channels": { "t": "number", "n": ch_str, "d": "1" } }
            },
            "params": {
                "t": "record",
                "fields": { "gain": { "t": "number", "n": "3", "d": "10" } }
            }
        },
        "children": {}
    });

    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: bus_id.clone(),
        object_value: bus_obj,
    });
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: fx_id.clone(),
        object_value: fx_obj,
    });
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: ret_id.clone(),
        object_value: ret_obj,
    });
    for (cid, from_id, to_id) in [
        (c1, bus_id.as_str(), fx_id.as_str()),
        (c2, fx_id.as_str(), ret_id.as_str()),
        (c3, ret_id.as_str(), primary_sum.as_str()),
    ] {
        ops.push(Operation::InsertObject {
            parent: Vec::new(),
            id: cid,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [from_id], "port": "out" },
                    "to": { "t": "ref", "path": [to_id], "port": "in" }
                },
                "children": {}
            }),
        });
    }

    let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
    let kind_name = match kind {
        SendBusKind::Reverb => "Reverb",
        SendBusKind::Delay => "Delay",
    };
    Ok((
        edited,
        bus_id.clone(),
        format!("Created {kind_name} send bus `{bus_id}` → `{fx_id}` → `{ret_id}`"),
    ))
}

/// Toggle routing a source node into `send_bus_id` via an adjustable `core.gain/1`
/// send-level node (`source -> send_gain -> send_bus`).
pub fn toggle_track_send_connection(
    bundle: &SourceBundle,
    source_node_id: &str,
    send_bus_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let (mut doc, objects) = parse_entry(bundle)?;
    if !objects.contains_key(source_node_id) {
        return Err(format!("source node `{source_node_id}` not found"));
    }
    let send_bus = objects
        .get(send_bus_id)
        .ok_or_else(|| format!("send bus `{send_bus_id}` not found"))?;
    let channels = send_bus
        .pointer("/fields/config/fields/channels")
        .and_then(read_rat_f64)
        .map(|c| c.round().clamp(1.0, 2.0) as u32)
        .unwrap_or(2);

    // Check if an existing `source -> send_gain -> send_bus` or direct `source -> send_bus` exists.
    let mut direct_conn_id: Option<String> = None;
    let mut via_gain_ids: Option<(String, String, String)> = None; // (gain_node, c_in, c_out)

    for (cid, cobj) in &objects {
        if cobj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
            continue;
        }
        let from_id = cobj.pointer("/fields/from/path/0").and_then(|v| v.as_str());
        let to_id = cobj.pointer("/fields/to/path/0").and_then(|v| v.as_str());
        if from_id == Some(source_node_id) && to_id == Some(send_bus_id) {
            direct_conn_id = Some(cid.clone());
            break;
        }
        if to_id == Some(send_bus_id) {
            if let Some(mid) = from_id {
                let is_gain = objects.get(mid).is_some_and(|o| {
                    o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.gain/1")
                });
                if is_gain {
                    if let Some((c_in, _)) = objects.iter().find(|(_, o)| {
                        o.get("kind").and_then(|k| k.as_str()) == Some("connect")
                            && o.pointer("/fields/from/path/0").and_then(|v| v.as_str())
                                == Some(source_node_id)
                            && o.pointer("/fields/to/path/0").and_then(|v| v.as_str()) == Some(mid)
                    }) {
                        via_gain_ids = Some((mid.to_owned(), c_in.clone(), cid.clone()));
                        break;
                    }
                }
            }
        }
    }

    if let Some((gain_id, c_in, c_out)) = via_gain_ids {
        let ops = vec![
            Operation::DeleteObject {
                object: vec![c_in],
                expect_object: None,
            },
            Operation::DeleteObject {
                object: vec![c_out],
                expect_object: None,
            },
            Operation::DeleteObject {
                object: vec![gain_id],
                expect_object: None,
            },
        ];
        let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
        return Ok((
            edited,
            format!("Disconnected `{source_node_id}` from `{send_bus_id}`"),
        ));
    }
    if let Some(cid) = direct_conn_id {
        let ops = vec![Operation::DeleteObject {
            object: vec![cid],
            expect_object: None,
        }];
        let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
        return Ok((
            edited,
            format!("Disconnected `{source_node_id}` from `{send_bus_id}`"),
        ));
    }

    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let gain_id = reserve_id(
        &mut reserved,
        &format!("{source_node_id}_to_{send_bus_id}_lvl"),
    );
    let c_in = reserve_id(&mut reserved, &format!("{source_node_id}_send_in"));
    let c_out = reserve_id(&mut reserved, &format!("{gain_id}_out"));

    let ops = vec![
        Operation::InsertObject {
            parent: Vec::new(),
            id: gain_id.clone(),
            object_value: json!({
                "kind": "node",
                "fields": {
                    "type": { "t": "string", "v": "core.gain/1" },
                    "config": {
                        "t": "record",
                        "fields": { "channels": { "t": "number", "n": channels.to_string(), "d": "1" } }
                    },
                    "params": {
                        "t": "record",
                        "fields": { "gain": { "t": "number", "n": "7", "d": "20" } }
                    }
                },
                "children": {}
            }),
        },
        Operation::InsertObject {
            parent: Vec::new(),
            id: c_in,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [source_node_id], "port": "out" },
                    "to": { "t": "ref", "path": [gain_id], "port": "in" }
                },
                "children": {}
            }),
        },
        Operation::InsertObject {
            parent: Vec::new(),
            id: c_out,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [gain_id], "port": "out" },
                    "to": { "t": "ref", "path": [send_bus_id], "port": "in" }
                },
                "children": {}
            }),
        },
    ];

    let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
    Ok((
        edited,
        format!("Sent `{source_node_id}` → `{send_bus_id}` (adjust `{gain_id}` in Mixer)"),
    ))
}

/// Splice an external-sidechain `fx.compressor/1` (`detector = external`) right
/// after `target_node_id`, keyed by `key_node_id:out` → `comp:sidechain`.
pub fn create_sidechain_duck(
    bundle: &SourceBundle,
    key_node_id: &str,
    target_node_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String, String), String> {
    if key_node_id == target_node_id {
        return Err("sidechain key and target node must be different".into());
    }
    let (mut doc, objects) = parse_entry(bundle)?;
    if !objects.contains_key(key_node_id) {
        return Err(format!("key node `{key_node_id}` not found"));
    }
    if !objects.contains_key(target_node_id) {
        return Err(format!("target node `{target_node_id}` not found"));
    }

    let channels = find_primary_sum_bus(&objects).map_or(2, |(_, ch)| ch);
    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let comp_id = reserve_id(&mut reserved, &format!("{target_node_id}_duck"));
    let conn_in = reserve_id(&mut reserved, &format!("{target_node_id}_to_{comp_id}"));
    let conn_key = reserve_id(&mut reserved, &format!("{key_node_id}_key_{comp_id}"));

    let mut ops = Vec::new();
    if let Some(req_op) = ensure_production_requires_op(&objects) {
        ops.push(req_op);
    }

    let comp_obj = json!({
        "kind": "node",
        "fields": {
            "type": { "t": "string", "v": "fx.compressor/1" },
            "config": {
                "t": "record",
                "fields": {
                    "channels": { "t": "number", "n": channels.to_string(), "d": "1" },
                    "detector": { "t": "symbol", "v": "external" },
                    "sidechain_channels": { "t": "number", "n": channels.to_string(), "d": "1" }
                }
            },
            "params": {
                "t": "record",
                "fields": {
                    "threshold": { "t": "quantity", "n": "-24", "d": "1", "u": "dB" },
                    "ratio": { "t": "number", "n": "6", "d": "1" },
                    "knee": { "t": "quantity", "n": "4", "d": "1", "u": "dB" },
                    "attack": { "t": "quantity", "n": "5", "d": "1", "u": "ms" },
                    "release": { "t": "quantity", "n": "140", "d": "1", "u": "ms" },
                    "makeup": { "t": "quantity", "n": "0", "d": "1", "u": "dB" }
                }
            }
        },
        "children": {}
    });

    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: comp_id.clone(),
        object_value: comp_obj,
    });

    let mut rewired_any = false;
    for (cid, cobj) in &objects {
        if cobj.get("kind").and_then(|k| k.as_str()) != Some("connect") {
            continue;
        }
        if cobj.pointer("/fields/from/path/0").and_then(|v| v.as_str()) == Some(target_node_id)
            && cobj.pointer("/fields/to/port").and_then(|v| v.as_str()) != Some("sidechain")
        {
            ops.push(Operation::Set {
                object: vec![cid.clone()],
                field: vec!["from".into()],
                value: json!({ "t": "ref", "path": [comp_id], "port": "out" }),
                expect: None,
                expect_absent: false,
            });
            rewired_any = true;
        }
    }
    if !rewired_any {
        return Err(format!(
            "target node `{target_node_id}` has no outgoing audio connection to duck"
        ));
    }

    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: conn_in,
        object_value: json!({
            "kind": "connect",
            "fields": {
                "from": { "t": "ref", "path": [target_node_id], "port": "out" },
                "to": { "t": "ref", "path": [comp_id], "port": "in" }
            },
            "children": {}
        }),
    });
    ops.push(Operation::InsertObject {
        parent: Vec::new(),
        id: conn_key,
        object_value: json!({
            "kind": "connect",
            "fields": {
                "from": { "t": "ref", "path": [key_node_id], "port": "out" },
                "to": { "t": "ref", "path": [comp_id], "port": "sidechain" }
            },
            "children": {}
        }),
    });

    let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
    Ok((
        edited,
        comp_id.clone(),
        format!("Sidechain `{key_node_id}` → duck `{target_node_id}` via `{comp_id}`"),
    ))
}

/// Add a `core.lfo/1` node and `modulate` object targeting `&<node>.params.<param>`.
#[allow(clippy::too_many_arguments)]
pub fn add_lfo_modulation(
    bundle: &SourceBundle,
    target_node_id: &str,
    target_param: &str,
    amount_num: i64,
    amount_den: i64,
    amount_unit: Option<&str>,
    period_q: (i64, i64),
    wave: LfoWave,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String, String), String> {
    let (mut doc, objects) = parse_entry(bundle)?;
    if !objects.contains_key(target_node_id) {
        return Err(format!("target node `{target_node_id}` not found"));
    }
    let mut reserved: BTreeSet<String> = objects.keys().cloned().collect();
    let lfo_id = reserve_id(
        &mut reserved,
        &format!("lfo_{target_node_id}_{target_param}"),
    );
    let mod_id = reserve_id(
        &mut reserved,
        &format!("mod_{target_node_id}_{target_param}"),
    );

    let (pn, pd) = reduce_frac(period_q.0.max(1), period_q.1.max(1));
    let (an, ad) = reduce_frac(amount_num, amount_den.max(1));
    let amount_val = match amount_unit {
        Some(u) if !u.is_empty() => json!({
            "t": "quantity",
            "n": an.to_string(),
            "d": ad.to_string(),
            "u": u
        }),
        _ => json!({
            "t": "number",
            "n": an.to_string(),
            "d": ad.to_string()
        }),
    };

    let lfo_obj = json!({
        "kind": "node",
        "fields": {
            "type": { "t": "string", "v": "core.lfo/1" },
            "config": {
                "t": "record",
                "fields": {
                    "period": { "t": "quantity", "n": pn.to_string(), "d": pd.to_string(), "u": "q" },
                    "wave": { "t": "symbol", "v": wave.symbol() },
                    "phase": { "t": "number", "n": "0", "d": "1" }
                }
            }
        },
        "children": {}
    });

    let mod_obj = json!({
        "kind": "modulate",
        "fields": {
            "from": { "t": "ref", "path": [lfo_id], "port": "out" },
            "target": { "t": "ref", "path": [target_node_id, "params", target_param], "port": null },
            "amount": amount_val
        },
        "children": {}
    });

    let ops = vec![
        Operation::InsertObject {
            parent: Vec::new(),
            id: lfo_id.clone(),
            object_value: lfo_obj,
        },
        Operation::InsertObject {
            parent: Vec::new(),
            id: mod_id.clone(),
            object_value: mod_obj,
        },
    ];
    let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
    Ok((
        edited,
        mod_id.clone(),
        format!(
            "Added LFO `{lfo_id}` ({}, {}) → `{target_node_id}.{target_param}`",
            wave.symbol(),
            format_q_short((pn, pd))
        ),
    ))
}

/// Remove a top-level `modulate` object (and its `core.lfo/1` source if unreferenced).
pub fn delete_modulation(
    bundle: &SourceBundle,
    mod_id: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let (mut doc, objects) = parse_entry(bundle)?;
    let mobj = objects
        .get(mod_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("modulate"))
        .ok_or_else(|| format!("modulation `{mod_id}` not found"))?;
    let from_node = mobj
        .pointer("/fields/from/path/0")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned);

    let mut ops = vec![Operation::DeleteObject {
        object: vec![mod_id.to_owned()],
        expect_object: None,
    }];

    if let Some(src_id) = from_node {
        let is_lfo = objects.get(&src_id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.lfo/1")
        });
        let still_used = objects.iter().any(|(oid, o)| {
            oid != mod_id
                && o.get("kind").and_then(|k| k.as_str()) == Some("modulate")
                && o.pointer("/fields/from/path/0").and_then(|v| v.as_str())
                    == Some(src_id.as_str())
        });
        if is_lfo && !still_used {
            ops.push(Operation::DeleteObject {
                object: vec![src_id],
                expect_object: None,
            });
        }
    }

    let edited = apply_ops(bundle, &mut doc, ops, limits, base_plan)?;
    Ok((edited, format!("Removed modulation `{mod_id}`")))
}

fn parse_entry(
    bundle: &SourceBundle,
) -> Result<(SourceDocument, serde_json::Map<String, Value>), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let objects = doc
        .authored()
        .tree()
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "entry document has no objects".to_string())?
        .clone();
    Ok((doc, objects))
}

fn apply_ops(
    bundle: &SourceBundle,
    doc: &mut SourceDocument,
    ops: Vec<Operation>,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<EditedBundle, String> {
    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let ctx = build_edit_context(bundle, doc, limits, base_plan)?;
    doc.apply(&tx, &ctx)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = ctx.take_compiled_artifact(doc.authored());
    let mut updated = bundle.clone();
    updated
        .sources
        .insert(updated.entry.clone(), doc.source().to_owned());
    Ok(EditedBundle {
        bundle: updated,
        compiled_plan,
    })
}

fn find_project_ref_object<'a>(
    objects: &'a serde_json::Map<String, Value>,
    field_name: &str,
    kind_name: &str,
) -> Option<(&'a String, &'a Value)> {
    let proj = objects
        .values()
        .find(|o| o.get("kind").and_then(|k| k.as_str()) == Some("project"));
    if let Some(ref_id) = proj
        .and_then(|p| p.pointer(&format!("/fields/{field_name}/path/0")))
        .and_then(|v| v.as_str())
    {
        if let Some((k, v)) = objects.get_key_value(ref_id) {
            return Some((k, v));
        }
    }
    objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some(kind_name))
}

fn ensure_production_requires_op(objects: &serde_json::Map<String, Value>) -> Option<Operation> {
    let (proj_id, proj_obj) = objects
        .iter()
        .find(|(_, o)| o.get("kind").and_then(|k| k.as_str()) == Some("project"))?;
    let mut reqs = proj_obj
        .pointer("/fields/requires/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if reqs
        .iter()
        .any(|v| v.get("v").and_then(|s| s.as_str()) == Some("maac.production/1"))
    {
        return None;
    }
    reqs.push(json!({ "t": "string", "v": "maac.production/1" }));
    Some(Operation::Set {
        object: vec![proj_id.clone()],
        field: vec!["requires".into()],
        value: json!({ "t": "list", "items": reqs }),
        expect: None,
        expect_absent: false,
    })
}

fn find_primary_sum_bus(objects: &serde_json::Map<String, Value>) -> Option<(String, u16)> {
    let is_sum = |id: &str| {
        objects.get(id).is_some_and(|o| {
            o.get("kind").and_then(|k| k.as_str()) == Some("node")
                && o.pointer("/fields/type/v").and_then(|v| v.as_str()) == Some("core.sum/1")
        })
    };
    let bus_ch = |id: &str| -> u16 {
        objects
            .get(id)
            .and_then(|o| o.pointer("/fields/config/fields/channels"))
            .and_then(read_rat_f64)
            .map(|c| c.round().clamp(1.0, 2.0) as u16)
            .unwrap_or(2)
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
                return Some((cur.clone(), bus_ch(&cur)));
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
        .map(|id| (id.clone(), bus_ch(id)))
}

fn read_rat_f64(v: &Value) -> Option<f64> {
    let n: f64 = v.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = v.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0).then_some(n / d)
}

fn read_q(v: &Value) -> Option<(i64, i64)> {
    if v.get("t")?.as_str()? != "quantity" || v.get("u")?.as_str()? != "q" {
        return None;
    }
    let n: i64 = v.get("n")?.as_str()?.parse().ok()?;
    let d: i64 = v.get("d")?.as_str()?.parse().ok()?;
    (d > 0).then(|| reduce_frac(n, d))
}

fn q_json(n: i64, d: i64) -> Value {
    let (rn, rd) = reduce_frac(n, d);
    json!({ "t": "quantity", "n": rn.to_string(), "d": rd.to_string(), "u": "q" })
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

fn cmp_frac(a: (i64, i64), b: (i64, i64)) -> i8 {
    let l = (a.0 as i128) * (b.1 as i128);
    let r = (b.0 as i128) * (a.1 as i128);
    match l.cmp(&r) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub fn format_q_short(q: (i64, i64)) -> String {
    let (n, d) = reduce_frac(q.0, q.1);
    if d == 1 {
        format!("{n}q")
    } else {
        format!("{n}/{d}q")
    }
}

fn format_amount_value(v: &Value) -> String {
    let Some(val) = read_rat_f64(v) else {
        return "?".into();
    };
    match v.get("u").and_then(|u| u.as_str()) {
        Some(u) => format!("{val:.2}{u}"),
        None => format!("{val:.2}"),
    }
}

fn reserve_id(reserved: &mut BTreeSet<String>, base: &str) -> String {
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
    use crate::project::{load_and_compile, load_from_edited};
    use std::path::Path;

    #[test]
    fn edits_meter_tempo_ramps_send_buses_sidechain_and_lfo_on_hello() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&path).expect("compile hello");

        // 1. Meter change to 3/4 at 0q + 4/4 at 12q, then delete point 1
        let (e1, _) = set_project_meter(&proj.bundle, (0, 1), 3, 4, &proj.limits, Some(&proj.plan))
            .expect("set meter 3/4");
        let (e2, _) = set_project_meter(
            &e1.bundle,
            (12, 1),
            4,
            4,
            &proj.limits,
            e1.compiled_plan.as_ref(),
        )
        .expect("add meter 4/4");
        let s_meter = extract_routing_summary(&e2.bundle);
        assert_eq!(s_meter.meter_points.len(), 2);
        assert_eq!(
            (s_meter.meter_points[0].num, s_meter.meter_points[0].den),
            (3, 4)
        );
        let (e3, _) = delete_meter_point(&e2.bundle, 1, &proj.limits, e2.compiled_plan.as_ref())
            .expect("delete meter point 1");
        assert_eq!(extract_routing_summary(&e3.bundle).meter_points.len(), 1);

        // 2. Tempo ramp: add 112 BPM @ 8q, toggle point 0 to linear ramp, then delete point 1
        let (t1, _) = upsert_tempo_point(
            &e3.bundle,
            (8, 1),
            112.0,
            "step",
            &proj.limits,
            e3.compiled_plan.as_ref(),
        )
        .expect("add tempo point");
        let (t2, _) =
            toggle_tempo_point_shape(&t1.bundle, 0, &proj.limits, t1.compiled_plan.as_ref())
                .expect("toggle tempo ramp linear");
        let s_tempo = extract_routing_summary(&t2.bundle);
        assert_eq!(s_tempo.tempo_points.len(), 2);
        assert_eq!(s_tempo.tempo_points[0].shape, "linear");
        assert_eq!(s_tempo.tempo_points[1].shape, "step");
        let (t3, _) = delete_tempo_point(&t2.bundle, 1, &proj.limits, t2.compiled_plan.as_ref())
            .expect("delete tempo point");
        assert_eq!(extract_routing_summary(&t3.bundle).tempo_points.len(), 1);

        // 3. Create parallel Reverb send bus and route `piano` into it, then disconnect
        let (s1, bus_id, _) = create_send_fx_bus(
            &t3.bundle,
            SendBusKind::Reverb,
            &proj.limits,
            t3.compiled_plan.as_ref(),
        )
        .expect("create reverb send bus");
        let (s2, _) = toggle_track_send_connection(
            &s1.bundle,
            "piano",
            &bus_id,
            &proj.limits,
            s1.compiled_plan.as_ref(),
        )
        .expect("connect piano to reverb send");
        let rs = extract_routing_summary(&s2.bundle);
        assert_eq!(rs.send_buses.len(), 1);
        assert!(rs.send_buses[0].sources.contains(&"piano".to_string()));

        // 4. Sidechain ducking: `drums` keys external compressor ducking `piano`
        let (sc1, comp_id, _) = create_sidechain_duck(
            &s2.bundle,
            "drums",
            "piano",
            &proj.limits,
            s2.compiled_plan.as_ref(),
        )
        .expect("create sidechain duck");
        let rs_sc = extract_routing_summary(&sc1.bundle);
        assert!(rs_sc
            .sidechains
            .iter()
            .any(|sc| sc.comp_id == comp_id && sc.key_source == "drums"));

        // 5. LFO modulation (`core.lfo/1` + `modulate`) on `verb_return.params.gain`, then delete
        let return_node = rs.send_buses[0]
            .return_id
            .clone()
            .expect("reverb return gain node");
        let (m1, mod_id, _) = add_lfo_modulation(
            &sc1.bundle,
            &return_node,
            "gain",
            1,
            10,
            None,
            (4, 1),
            LfoWave::Sine,
            &proj.limits,
            sc1.compiled_plan.as_ref(),
        )
        .expect("add LFO modulation");
        let reloaded = load_from_edited(proj.entry_path.clone(), proj.project_root.clone(), m1)
            .expect("reload full routed project");
        let rs_mod = extract_routing_summary(&reloaded.bundle);
        assert!(rs_mod.modulations.iter().any(|m| m.id == mod_id));

        let (m2, _) = delete_modulation(
            &reloaded.bundle,
            &mod_id,
            &proj.limits,
            Some(&reloaded.plan),
        )
        .expect("delete modulation");
        assert!(extract_routing_summary(&m2.bundle).modulations.is_empty());
    }
}
