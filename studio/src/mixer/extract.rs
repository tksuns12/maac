//! Mixer node & parameter discovery from compiled MaaC plans and entry sources.

use std::collections::{BTreeMap, HashSet};

use maac::bundle::SourceBundle;
use maac::editing::SourceDocument;
use maac::graph::{GraphUnit, ParameterSpec};
use maac::instrument_plan::InstrumentResources;
use num_traits::ToPrimitive;
use serde_json::Value;

use crate::project::TrackInfo;

use super::{
    param_priority, parse_resolved_params, short_program_label, MixerNodeInfo, NodeCategory,
    NodeParamInfo, ParamUnit,
};

/// Extract all parameter-bearing nodes from a compiled plan JSON + entry source.
#[cfg_attr(not(test), allow(dead_code))]
pub fn extract_mixer_nodes(
    bundle: &SourceBundle,
    plan_json: &Value,
    tracks: &[TrackInfo],
    sample_rate_hz: u32,
) -> Vec<MixerNodeInfo> {
    let parsed_doc = bundle
        .sources
        .get(&bundle.entry)
        .and_then(|src| SourceDocument::parse(src).ok());
    extract_mixer_nodes_with_tree(
        parsed_doc.as_ref().map(|doc| doc.authored().tree()),
        plan_json,
        tracks,
        sample_rate_hz,
    )
}

/// Extract all parameter-bearing nodes from a compiled plan JSON using an
/// already-parsed entry authored tree (avoiding redundant `.maac` parsing).
pub fn extract_mixer_nodes_with_tree(
    authored_tree: Option<&Value>,
    plan_json: &Value,
    tracks: &[TrackInfo],
    sample_rate_hz: u32,
) -> Vec<MixerNodeInfo> {
    let resources: Option<InstrumentResources> = plan_json
        .get("instruments")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok());

    let mut automated: HashSet<(String, String)> = HashSet::new();
    if let Some(autos) = plan_json.get("automation").and_then(|v| v.as_array()) {
        for a in autos {
            let node = a
                .pointer("/target/node")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let param = a
                .pointer("/target/port")
                .or_else(|| a.pointer("/target/parameter"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !node.is_empty() && !param.is_empty() {
                automated.insert((node.to_owned(), param.to_owned()));
            }
        }
    }

    let Some(nodes) = plan_json.get("nodes").and_then(|v| v.as_array()) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for node in nodes {
        let Some(id) = node.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(outer_proc) = node.get("processor").and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(proc_obj) = (if outer_proc.get("kind").and_then(|v| v.as_str()) == Some("core") {
            outer_proc.get("processor").and_then(|v| v.as_object())
        } else {
            Some(outer_proc)
        }) else {
            continue;
        };
        let Some(kind) = proc_obj.get("kind").and_then(|v| v.as_str()) else {
            continue;
        };

        let resolved_params = parse_resolved_params(node.get("params"));
        let authored_node = authored_tree
            .as_ref()
            .and_then(|t| t.get("objects"))
            .and_then(|o| o.get(id))
            .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("node"));
        let editable_in_entry = authored_node.is_some();
        let authored_param_keys: HashSet<String> = authored_node
            .and_then(|n| n.pointer("/fields/params/fields"))
            .and_then(|v| v.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();

        let track_idx = tracks.iter().position(|t| t.name == id);
        let (category, processor_label, mut params) = build_node_params(
            id,
            kind,
            proc_obj,
            &resolved_params,
            &authored_param_keys,
            &automated,
            resources.as_ref(),
            sample_rate_hz,
        );

        if params.is_empty() {
            continue;
        }
        params.sort_by_key(|p| (param_priority(&p.name), p.name.clone()));

        out.push(MixerNodeInfo {
            id: id.to_owned(),
            processor_label,
            category,
            track_idx,
            editable_in_entry,
            params,
        });
    }

    // Order mixer strips logically: Instruments first, then MixBus / Effects.
    out.sort_by_key(|n| match n.category {
        NodeCategory::Instrument => (0u8, n.track_idx.unwrap_or(usize::MAX)),
        NodeCategory::MixBus => (1u8, 0),
        NodeCategory::Effect => (2u8, 0),
    });
    out
}

#[allow(clippy::too_many_arguments)]
fn build_node_params(
    node_id: &str,
    kind: &str,
    proc_obj: &serde_json::Map<String, Value>,
    resolved: &BTreeMap<String, f32>,
    authored_keys: &HashSet<String>,
    automated: &HashSet<(String, String)>,
    resources: Option<&InstrumentResources>,
    sample_rate_hz: u32,
) -> (NodeCategory, String, Vec<NodeParamInfo>) {
    let mut params = Vec::new();
    let nyquist = (sample_rate_hz as f32 * 0.5 - 10.0).max(1000.0);

    match kind {
        "instrument" => {
            let prog_id = proc_obj
                .get("program")
                .and_then(|v| v.as_str())
                .unwrap_or("instrument");
            let mut label = short_program_label(prog_id);
            if let Some(program) =
                resources.and_then(|r| r.programs.iter().find(|p| p.id == prog_id))
            {
                if !program.source.object.is_empty() {
                    label = program.source.object.clone();
                }
                for (name, control) in &program.controls {
                    let Some(spec) = program.control_spec(name) else {
                        continue;
                    };
                    let default = control.default.to_f32().unwrap_or(0.0);
                    let value = resolved.get(name).copied().unwrap_or(default);
                    params.push(param_from_spec(
                        name,
                        &spec,
                        value,
                        default,
                        authored_keys.contains(name),
                        automated.contains(&(node_id.to_owned(), name.clone())),
                        nyquist,
                    ));
                }
            }
            (NodeCategory::Instrument, label, params)
        }
        "kit_instrument" => {
            let kit_id = proc_obj
                .get("kit")
                .and_then(|v| v.as_str())
                .unwrap_or("kit");
            let mut label = short_program_label(kit_id);
            if let Some(res) = resources {
                if let Some(kit) = res.kits.iter().find(|k| k.id == kit_id) {
                    if !kit.source.object.is_empty() {
                        label = kit.source.object.clone();
                    }
                    for (name, control) in &kit.controls {
                        let Some(spec) = kit.control_spec(&res.programs, name) else {
                            continue;
                        };
                        let default = control.default.to_f32().unwrap_or(0.0);
                        let value = resolved.get(name).copied().unwrap_or(default);
                        params.push(param_from_spec(
                            name,
                            &spec,
                            value,
                            default,
                            authored_keys.contains(name),
                            automated.contains(&(node_id.to_owned(), name.clone())),
                            nyquist,
                        ));
                    }
                }
            }
            (NodeCategory::Instrument, label, params)
        }
        "effect" => {
            let eff_id = proc_obj
                .get("effect")
                .and_then(|v| v.as_str())
                .unwrap_or("effect");
            let mut label = short_program_label(eff_id);
            if let Some(effect) = resources.and_then(|r| r.effects.iter().find(|e| e.id == eff_id))
            {
                if !effect.source.object.is_empty() {
                    label = effect.source.object.clone();
                }
                for (name, control) in &effect.controls {
                    let Some(spec) = effect.control_spec(name) else {
                        continue;
                    };
                    let default = control.default.to_f32().unwrap_or(0.0);
                    let value = resolved.get(name).copied().unwrap_or(default);
                    params.push(param_from_spec(
                        name,
                        &spec,
                        value,
                        default,
                        authored_keys.contains(name),
                        automated.contains(&(node_id.to_owned(), name.clone())),
                        nyquist,
                    ));
                }
            }
            (NodeCategory::Effect, label, params)
        }
        "fx.reverb/1" => {
            push_builtin(
                &mut params,
                node_id,
                "mix",
                ParamUnit::Number,
                resolved,
                0.2,
                0.0,
                1.0,
                0.02,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "decay",
                ParamUnit::Seconds,
                resolved,
                1.5,
                0.1,
                12.0,
                0.05,
                true,
                authored_keys,
                automated,
            );
            (NodeCategory::Effect, "fx.reverb/1".into(), params)
        }
        "fx.compressor/1" => {
            push_builtin(
                &mut params,
                node_id,
                "threshold",
                ParamUnit::Decibels,
                resolved,
                -18.0,
                -48.0,
                0.0,
                0.5,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "ratio",
                ParamUnit::Number,
                resolved,
                4.0,
                1.0,
                20.0,
                0.1,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "knee",
                ParamUnit::Decibels,
                resolved,
                6.0,
                0.0,
                24.0,
                0.5,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "attack",
                ParamUnit::Seconds,
                resolved,
                0.01,
                0.001,
                0.25,
                0.001,
                true,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "release",
                ParamUnit::Seconds,
                resolved,
                0.1,
                0.01,
                1.5,
                0.005,
                true,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "makeup",
                ParamUnit::Decibels,
                resolved,
                0.0,
                -12.0,
                24.0,
                0.5,
                false,
                authored_keys,
                automated,
            );
            (NodeCategory::Effect, "fx.compressor/1".into(), params)
        }
        "fx.limiter/1" => {
            push_builtin(
                &mut params,
                node_id,
                "gain",
                ParamUnit::Decibels,
                resolved,
                0.0,
                -24.0,
                24.0,
                0.2,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "ceiling",
                ParamUnit::Decibels,
                resolved,
                -1.0,
                -12.0,
                0.0,
                0.1,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "release",
                ParamUnit::Seconds,
                resolved,
                0.1,
                0.005,
                1.0,
                0.005,
                true,
                authored_keys,
                automated,
            );
            (NodeCategory::Effect, "fx.limiter/1".into(), params)
        }
        "fx.eq/1" => {
            let mode = proc_obj
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("peak");
            push_builtin(
                &mut params,
                node_id,
                "frequency",
                ParamUnit::Hertz,
                resolved,
                1000.0,
                20.0,
                nyquist.min(20_000.0),
                1.0,
                true,
                authored_keys,
                automated,
            );
            if resolved.contains_key("gain") || matches!(mode, "peak" | "low_shelf" | "high_shelf")
            {
                push_builtin(
                    &mut params,
                    node_id,
                    "gain",
                    ParamUnit::Decibels,
                    resolved,
                    0.0,
                    -24.0,
                    24.0,
                    0.5,
                    false,
                    authored_keys,
                    automated,
                );
            }
            push_builtin(
                &mut params,
                node_id,
                "q",
                ParamUnit::Number,
                resolved,
                1.0,
                0.1,
                18.0,
                0.1,
                true,
                authored_keys,
                automated,
            );
            (NodeCategory::Effect, format!("fx.eq ({mode})"), params)
        }
        "gain" => {
            let cur = resolved.get("gain").copied().unwrap_or(1.0);
            let hi = (cur * 1.6).ceil().max(2.0);
            push_builtin(
                &mut params,
                node_id,
                "gain",
                ParamUnit::Number,
                resolved,
                1.0,
                0.0,
                hi,
                0.02,
                false,
                authored_keys,
                automated,
            );
            (NodeCategory::MixBus, "core.gain/1".into(), params)
        }
        "fader" => {
            push_builtin(
                &mut params,
                node_id,
                "level",
                ParamUnit::Decibels,
                resolved,
                0.0,
                -48.0,
                12.0,
                0.5,
                false,
                authored_keys,
                automated,
            );
            (NodeCategory::MixBus, "core.fader/1".into(), params)
        }
        "pan" => {
            push_builtin(
                &mut params,
                node_id,
                "pan",
                ParamUnit::Number,
                resolved,
                0.0,
                -1.0,
                1.0,
                0.05,
                false,
                authored_keys,
                automated,
            );
            (NodeCategory::MixBus, "core.pan/1".into(), params)
        }
        "one_pole" | "onepole" => {
            push_builtin(
                &mut params,
                node_id,
                "cutoff",
                ParamUnit::Hertz,
                resolved,
                1000.0,
                20.0,
                nyquist.min(20_000.0),
                1.0,
                true,
                authored_keys,
                automated,
            );
            (NodeCategory::Effect, "core.onepole/1".into(), params)
        }
        "sine" => {
            push_builtin(
                &mut params,
                node_id,
                "level",
                ParamUnit::Number,
                resolved,
                0.2,
                0.0,
                2.0,
                0.02,
                false,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "attack",
                ParamUnit::Seconds,
                resolved,
                0.005,
                0.001,
                2.0,
                0.005,
                true,
                authored_keys,
                automated,
            );
            push_builtin(
                &mut params,
                node_id,
                "release",
                ParamUnit::Seconds,
                resolved,
                0.08,
                0.005,
                4.0,
                0.01,
                true,
                authored_keys,
                automated,
            );
            (NodeCategory::Instrument, "core.sine/1".into(), params)
        }
        _ => (NodeCategory::MixBus, kind.to_owned(), params),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_builtin(
    out: &mut Vec<NodeParamInfo>,
    node_id: &str,
    name: &str,
    unit: ParamUnit,
    resolved: &BTreeMap<String, f32>,
    default: f32,
    min: f32,
    max: f32,
    step: f32,
    logarithmic: bool,
    authored_keys: &HashSet<String>,
    automated: &HashSet<(String, String)>,
) {
    let value = resolved.get(name).copied().unwrap_or(default);
    let eff_min = min.min(value);
    let eff_max = max.max(value);
    out.push(NodeParamInfo {
        name: name.to_owned(),
        unit,
        value,
        default,
        min: eff_min,
        max: eff_max,
        step,
        is_authored: authored_keys.contains(name),
        is_automated: automated.contains(&(node_id.to_owned(), name.to_owned())),
        logarithmic,
    });
}

fn param_from_spec(
    name: &str,
    spec: &ParameterSpec,
    value: f32,
    default: f32,
    is_authored: bool,
    is_automated: bool,
    nyquist: f32,
) -> NodeParamInfo {
    let unit = match spec.unit {
        GraphUnit::Dimensionless => ParamUnit::Number,
        GraphUnit::Seconds => ParamUnit::Seconds,
        GraphUnit::Hertz => ParamUnit::Hertz,
        GraphUnit::Quarter => ParamUnit::Quarter,
    };
    let raw_min = spec.min.to_f32().unwrap_or(0.0);
    let raw_max = spec.max.to_f32().unwrap_or(1.0);
    let legal_min = if spec.min_open {
        (raw_min + 1e-3).max(if raw_min >= 0.0 { 1e-3 } else { raw_min + 1e-3 })
    } else {
        raw_min
    };
    let legal_max = if spec.max_open {
        (raw_max - 1e-3).min(nyquist)
    } else {
        raw_max
    };

    let (min, max, step, logarithmic) = match unit {
        ParamUnit::Hertz => {
            let lo = legal_min.max(20.0).min(value.max(20.0));
            let hi = legal_max
                .min(nyquist)
                .min(20_000.0)
                .max(value)
                .max(lo + 10.0);
            (lo, hi, 1.0, true)
        }
        ParamUnit::Seconds => {
            let lo = legal_min.max(0.001).min(value.max(0.001));
            let hi = legal_max
                .min(6.0_f32.max(value * 1.5).max(default * 1.5))
                .max(lo + 0.01);
            (lo, hi, 0.005, true)
        }
        ParamUnit::Quarter => {
            let hi = legal_max
                .min(8.0_f32.max(value * 1.5))
                .max(legal_min + 0.25);
            (legal_min, hi, 0.25, false)
        }
        ParamUnit::Decibels => {
            let lo = legal_min.max(-48.0).min(value);
            let hi = legal_max.min(24.0).max(value).max(lo + 1.0);
            (lo, hi, 0.5, false)
        }
        ParamUnit::Number => {
            if name.contains("pan") || name == "balance" {
                let lo = legal_min.max(-1.0).min(value);
                let hi = legal_max.min(1.0).max(value);
                (lo, hi, 0.05, false)
            } else if legal_max <= 1.01 && legal_min >= -1.01 {
                (legal_min, legal_max.max(legal_min + 0.01), 0.02, false)
            } else if name.contains("drive") {
                let hi = legal_max
                    .min(16.0_f32.max((value * 1.5).ceil()))
                    .max(legal_min + 1.0);
                (legal_min, hi, 0.25, false)
            } else {
                let cap = if name.contains("level") || name.contains("gain") {
                    6.0_f32
                        .max((value * 1.5).ceil())
                        .max((default * 2.0).ceil())
                } else {
                    10.0_f32
                        .max((value * 1.5).ceil())
                        .max((default * 2.0).ceil())
                };
                let hi = legal_max.min(cap).max(value).max(legal_min + 0.1);
                (legal_min, hi, 0.05, false)
            }
        }
    };

    NodeParamInfo {
        name: name.to_owned(),
        unit,
        value,
        default,
        min,
        max,
        step,
        is_authored,
        is_automated,
        logarithmic,
    }
}
