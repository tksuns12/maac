//! Native MaaC `maac.takes/1` take groups and comp region inspection & atomic editing.
//!
//! Reads and mutates `extension { namespace = "maac.takes/1"; ... }` alongside
//! its linked `audio` clips in single atomic Protocol-2 transactions so pure
//! MaaC CLI/CI renders bit-identically.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use maac::bundle::{sha256_digest, SourceBundle};
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::{json, Value};

use crate::project::{build_edit_context, EditedBundle};

const MAX_INLINE_TAKE_PCM_BYTES: usize = 900_000;

/// One alternate audio take inside a `maac.takes/1` take group.
#[derive(Clone, Debug)]
pub struct TakeEntryInfo {
    pub name: String,
    pub source_origin: u64,
    pub asset_frames: u64,
}

/// One comp region referencing a take and its managed `audio` clip.
#[derive(Clone, Debug)]
pub struct CompRegionInfo {
    pub name: String,
    pub active_take: String,
    pub range_start: u64,
    pub range_end: u64,
    pub clip_id: String,
}

/// One `maac.takes/1` take group.
#[derive(Clone, Debug)]
pub struct TakeGroupInfo {
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub takes: Vec<TakeEntryInfo>,
    pub regions: Vec<CompRegionInfo>,
}

/// Extracted `maac.takes/1` state for the Studio sidebar & timeline badges.
#[derive(Clone, Debug, Default)]
pub struct TakesSummary {
    pub extension_id: Option<String>,
    pub groups: Vec<TakeGroupInfo>,
}

impl TakesSummary {
    /// Look up `(group_name, region_name, active_take)` for a managed audio clip ID.
    pub fn clip_badge(&self, clip_id: &str) -> Option<(&str, &str)> {
        for g in &self.groups {
            for r in &g.regions {
                if r.clip_id == clip_id {
                    return Some((g.name.as_str(), r.active_take.as_str()));
                }
            }
        }
        None
    }
}

/// Extract all `maac.takes/1` groups, takes, and comp regions from `bundle`'s entry source.
pub fn extract_takes_summary(bundle: &SourceBundle) -> TakesSummary {
    let Some(entry_src) = bundle.sources.get(&bundle.entry) else {
        return TakesSummary::default();
    };
    let Ok(doc) = SourceDocument::parse(entry_src) else {
        return TakesSummary::default();
    };
    extract_takes_summary_from_tree(doc.authored().tree())
}

/// Extract all `maac.takes/1` groups, takes, and comp regions from an
/// already-parsed authored entry tree.
pub fn extract_takes_summary_from_tree(authored_tree: &Value) -> TakesSummary {
    let mut out = TakesSummary::default();
    let Some(objects) = authored_tree.get("objects").and_then(|v| v.as_object()) else {
        return out;
    };

    let Some((ext_id, ext_obj)) = find_takes_v1_extension(objects) else {
        return out;
    };
    out.extension_id = Some(ext_id);

    let Some(groups_map) = ext_obj
        .pointer("/fields/data/fields/groups/fields")
        .and_then(|v| v.as_object())
    else {
        return out;
    };

    for (group_name, g_val) in groups_map {
        let mut takes = Vec::new();
        let mut group_rate: u32 = 48_000;
        let mut group_channels: u16 = 1;
        if let Some(takes_map) = g_val
            .pointer("/fields/takes/fields")
            .and_then(|v| v.as_object())
        {
            for (t_name, t_val) in takes_map {
                let Some(asset_id) = t_val
                    .pointer("/fields/asset/path/0")
                    .and_then(|v| v.as_str())
                else {
                    continue;
                };
                let source_origin = t_val
                    .pointer("/fields/source_origin")
                    .and_then(read_u64_rat)
                    .unwrap_or(0);
                let (frames, rate, ch) = objects
                    .get(asset_id)
                    .map(|a| {
                        let f = a
                            .pointer("/fields/frames")
                            .and_then(read_u64_rat)
                            .unwrap_or(1);
                        let r = a
                            .pointer("/fields/rate")
                            .and_then(read_u64_rat)
                            .unwrap_or(48_000) as u32;
                        let c = a
                            .pointer("/fields/channels")
                            .and_then(read_u64_rat)
                            .unwrap_or(1) as u16;
                        (f, r, c)
                    })
                    .unwrap_or((1, 48_000, 1));
                if takes.is_empty() {
                    group_rate = rate.max(1);
                    group_channels = ch.max(1);
                }
                takes.push(TakeEntryInfo {
                    name: t_name.clone(),
                    source_origin,
                    asset_frames: frames,
                });
            }
        }

        let mut regions = Vec::new();
        if let Some(reg_map) = g_val
            .pointer("/fields/regions/fields")
            .and_then(|v| v.as_object())
        {
            for (r_name, r_val) in reg_map {
                let active_take = r_val
                    .pointer("/fields/take/v")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let clip_id = r_val
                    .pointer("/fields/clip/path/0")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let items = r_val
                    .pointer("/fields/range/items")
                    .and_then(|v| v.as_array());
                let range_start = items
                    .and_then(|a| a.first())
                    .and_then(read_u64_rat)
                    .unwrap_or(0);
                let range_end = items
                    .and_then(|a| a.get(1))
                    .and_then(read_u64_rat)
                    .unwrap_or(range_start + 1);
                if !active_take.is_empty() && !clip_id.is_empty() {
                    regions.push(CompRegionInfo {
                        name: r_name.clone(),
                        active_take,
                        range_start,
                        range_end,
                        clip_id,
                    });
                }
            }
        }
        regions.sort_by_key(|r| (r.range_start, r.name.clone()));

        out.groups.push(TakeGroupInfo {
            name: group_name.clone(),
            sample_rate: group_rate,
            channels: group_channels,
            takes,
            regions,
        });
    }

    out
}

/// Atomically switch the active take for a comp region, updating both the
/// `maac.takes/1` region's `take` symbol and the managed `audio` clip's
/// `asset` and `source` bounds in one Protocol-2 transaction.
pub fn select_take_for_region(
    bundle: &SourceBundle,
    group_name: &str,
    region_name: &str,
    take_name: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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

    let (ext_id, ext_obj) = find_takes_v1_extension(&objects)
        .ok_or_else(|| "project has no maac.takes/1 extension".to_string())?;
    let g_val = ext_obj
        .pointer(&format!("/fields/data/fields/groups/fields/{group_name}"))
        .ok_or_else(|| format!("take group `{group_name}` not found"))?;
    let t_val = g_val
        .pointer(&format!("/fields/takes/fields/{take_name}"))
        .ok_or_else(|| format!("take `{take_name}` not found in `{group_name}`"))?;
    let r_val = g_val
        .pointer(&format!("/fields/regions/fields/{region_name}"))
        .ok_or_else(|| format!("comp region `{region_name}` not found in `{group_name}`"))?;

    let asset_id = t_val
        .pointer("/fields/asset/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("take `{take_name}` has no asset ref"))?;
    let source_origin = t_val
        .pointer("/fields/source_origin")
        .and_then(read_u64_rat)
        .unwrap_or(0);
    let clip_id = r_val
        .pointer("/fields/clip/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("comp region `{region_name}` has no clip ref"))?;
    let items = r_val
        .pointer("/fields/range/items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("comp region `{region_name}` missing range"))?;
    let range_start = items
        .first()
        .and_then(read_u64_rat)
        .ok_or_else(|| "invalid range start".to_string())?;
    let range_end = items
        .get(1)
        .and_then(read_u64_rat)
        .ok_or_else(|| "invalid range end".to_string())?;

    let src_start = source_origin.saturating_add(range_start);
    let src_end = source_origin.saturating_add(range_end);
    if let Some(asset_frames) = objects
        .get(asset_id)
        .and_then(|a| a.pointer("/fields/frames"))
        .and_then(read_u64_rat)
    {
        if src_end > asset_frames {
            return Err(format!(
                "take `{take_name}` ({asset_frames} frames) is shorter than region `{region_name}` (needs {src_end} frames)"
            ));
        }
    }

    let ops = vec![
        Operation::Set {
            object: vec![ext_id],
            field: vec![
                "data".into(),
                "groups".into(),
                group_name.to_owned(),
                "regions".into(),
                region_name.to_owned(),
                "take".into(),
            ],
            value: json!({ "t": "symbol", "v": take_name }),
            expect: None,
            expect_absent: false,
        },
        Operation::Set {
            object: vec![clip_id.to_owned()],
            field: vec!["asset".into()],
            value: json!({ "t": "ref", "path": [asset_id], "port": null }),
            expect: None,
            expect_absent: false,
        },
        Operation::Set {
            object: vec![clip_id.to_owned()],
            field: vec!["source".into()],
            value: frame_range_json(src_start, src_end),
            expect: None,
            expect_absent: false,
        },
    ];

    apply_ops(
        bundle,
        &mut doc,
        ops,
        limits,
        base_plan,
        format!("Comp `{group_name}.{region_name}` → take `{take_name}`"),
    )
}

/// Split a `maac.takes/1` comp region cleanly into two adjacent touching regions
/// and two linked `audio` clips in a single atomic transaction.
pub fn split_comp_region(
    bundle: &SourceBundle,
    group_name: &str,
    region_name: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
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

    let (ext_id, ext_obj) = find_takes_v1_extension(&objects)
        .ok_or_else(|| "project has no maac.takes/1 extension".to_string())?;
    let g_val = ext_obj
        .pointer(&format!("/fields/data/fields/groups/fields/{group_name}"))
        .ok_or_else(|| format!("take group `{group_name}` not found"))?;
    let r_val = g_val
        .pointer(&format!("/fields/regions/fields/{region_name}"))
        .ok_or_else(|| format!("comp region `{region_name}` not found"))?;
    let active_take = r_val
        .pointer("/fields/take/v")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "comp region missing take".to_string())?;
    let clip_id = r_val
        .pointer("/fields/clip/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "comp region missing clip".to_string())?;
    let clip_obj = objects
        .get(clip_id)
        .ok_or_else(|| format!("managed clip `{clip_id}` not found"))?;
    let t_val = g_val
        .pointer(&format!("/fields/takes/fields/{active_take}"))
        .ok_or_else(|| format!("take `{active_take}` not found"))?;
    let asset_id = t_val
        .pointer("/fields/asset/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "take missing asset".to_string())?;
    let source_origin = t_val
        .pointer("/fields/source_origin")
        .and_then(read_u64_rat)
        .unwrap_or(0);
    let asset_rate = objects
        .get(asset_id)
        .and_then(|a| a.pointer("/fields/rate"))
        .and_then(read_u64_rat)
        .unwrap_or(48_000)
        .max(1);
    let (orig_n, orig_d) = g_val
        .pointer("/fields/origin")
        .and_then(read_time_seconds_rat)
        .unwrap_or((0, 1));

    let items = r_val
        .pointer("/fields/range/items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "comp region missing range".to_string())?;
    let a = items
        .first()
        .and_then(read_u64_rat)
        .ok_or_else(|| "invalid range start".to_string())?;
    let b = items
        .get(1)
        .and_then(read_u64_rat)
        .ok_or_else(|| "invalid range end".to_string())?;
    if b <= a + 2 {
        return Err(format!("region `{region_name}` is too short to split"));
    }
    let mid = a + (b - a) / 2;

    let mut reserved_objs: BTreeSet<String> = objects.keys().cloned().collect();
    let new_clip_id = reserve_unique_id(&mut reserved_objs, &format!("{clip_id}_b"));

    let mut reserved_regs: BTreeSet<String> = g_val
        .pointer("/fields/regions/fields")
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let new_region_name = reserve_unique_id(&mut reserved_regs, &format!("{region_name}_b"));

    // Exact rational physical time: `origin + mid / asset_rate` seconds.
    let (at_n, at_d) = add_rational_seconds(orig_n, orig_d, mid as u128, asset_rate as u128);

    let mut new_clip_fields = serde_json::Map::new();
    new_clip_fields.insert(
        "asset".into(),
        json!({ "t": "ref", "path": [asset_id], "port": null }),
    );
    new_clip_fields.insert(
        "source".into(),
        frame_range_json(source_origin + mid, source_origin + b),
    );
    new_clip_fields.insert(
        "at".into(),
        json!({ "t": "quantity", "n": at_n.to_string(), "d": at_d.to_string(), "u": "s" }),
    );
    new_clip_fields.insert("mode".into(), json!({ "t": "symbol", "v": "rate" }));
    if let Some(gain) = clip_obj.pointer("/fields/gain") {
        new_clip_fields.insert("gain".into(), gain.clone());
    }
    if let Some(fi) = clip_obj.pointer("/fields/fade_in") {
        new_clip_fields.insert("fade_in".into(), fi.clone());
    }
    if let Some(fo) = clip_obj.pointer("/fields/fade_out") {
        new_clip_fields.insert("fade_out".into(), fo.clone());
    }

    let mut ops = vec![
        Operation::Set {
            object: vec![ext_id.clone()],
            field: vec![
                "data".into(),
                "groups".into(),
                group_name.to_owned(),
                "regions".into(),
                region_name.to_owned(),
                "range".into(),
            ],
            value: frame_range_json(a, mid),
            expect: None,
            expect_absent: false,
        },
        Operation::Set {
            object: vec![clip_id.to_owned()],
            field: vec!["source".into()],
            value: frame_range_json(source_origin + a, source_origin + mid),
            expect: None,
            expect_absent: false,
        },
        Operation::InsertObject {
            parent: vec![],
            id: new_clip_id.clone(),
            object_value: json!({
                "kind": "audio",
                "fields": Value::Object(new_clip_fields),
                "children": {}
            }),
        },
        Operation::Set {
            object: vec![ext_id],
            field: vec![
                "data".into(),
                "groups".into(),
                group_name.to_owned(),
                "regions".into(),
                new_region_name.clone(),
            ],
            value: json!({
                "t": "record",
                "fields": {
                    "take": { "t": "symbol", "v": active_take },
                    "range": frame_range_json(mid, b),
                    "clip": { "t": "ref", "path": [new_clip_id], "port": null }
                }
            }),
            expect: None,
            expect_absent: false,
        },
    ];

    // Mirror every outgoing connection from `clip_id:out` for the new split clip.
    for oval in objects.values() {
        if oval.get("kind").and_then(|k| k.as_str()) != Some("connect") {
            continue;
        }
        if oval.pointer("/fields/from/path/0").and_then(|v| v.as_str()) != Some(clip_id) {
            continue;
        }
        let Some(to_val) = oval.pointer("/fields/to") else {
            continue;
        };
        let conn_id = reserve_unique_id(&mut reserved_objs, &format!("{new_clip_id}_route"));
        ops.push(Operation::InsertObject {
            parent: vec![],
            id: conn_id,
            object_value: json!({
                "kind": "connect",
                "fields": {
                    "from": { "t": "ref", "path": [new_clip_id], "port": "out" },
                    "to": to_val
                },
                "children": {}
            }),
        });
    }

    apply_ops(
        bundle,
        &mut doc,
        ops,
        limits,
        base_plan,
        format!("Split `{group_name}.{region_name}` → `{region_name}` + `{new_region_name}`"),
    )
}

/// Promote an existing unmanaged `audio` clip into a `maac.takes/1` take group
/// (adding `"maac.takes/1"` to `project.requires`, built-in descriptor asset,
/// and `extension takes` automatically if absent).
pub fn promote_clip_to_take_group(
    bundle: &SourceBundle,
    clip_id: &str,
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

    let clip_obj = objects
        .get(clip_id)
        .filter(|o| o.get("kind").and_then(|k| k.as_str()) == Some("audio"))
        .ok_or_else(|| format!("audio clip `{clip_id}` not found"))?;
    let asset_id = clip_obj
        .pointer("/fields/asset/path/0")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("clip `{clip_id}` has no asset"))?;
    let asset_frames = objects
        .get(asset_id)
        .and_then(|a| a.pointer("/fields/frames"))
        .and_then(read_u64_rat)
        .unwrap_or(1)
        .max(1);

    let (src_start, src_end) = read_clip_source_frames(clip_obj, asset_frames);
    let range_len = src_end.saturating_sub(src_start).max(1);
    let (at_n, at_d) = clip_obj
        .pointer("/fields/at")
        .and_then(read_time_seconds_rat)
        .unwrap_or((0, 1));

    let mut reserved_objs: BTreeSet<String> = objects.keys().cloned().collect();
    let mut ops = Vec::new();

    // Ensure `"maac.takes/1"` is present in `project.requires`.
    let (proj_id, proj_obj) = objects
        .iter()
        .find(|(_, v)| v.get("kind").and_then(|k| k.as_str()) == Some("project"))
        .ok_or_else(|| "missing project object".to_string())?;
    let mut req_items: Vec<Value> = proj_obj
        .pointer("/fields/requires/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let has_req = req_items
        .iter()
        .any(|it| it.get("v").and_then(|s| s.as_str()) == Some("maac.takes/1"));
    if !has_req {
        req_items.push(json!({ "t": "string", "v": "maac.takes/1" }));
        ops.push(Operation::Set {
            object: vec![proj_id.clone()],
            field: vec!["requires".into()],
            value: json!({ "t": "list", "items": req_items }),
            expect: None,
            expect_absent: false,
        });
    }

    // Ensure the clip satisfies `maac.takes/1` contract: `mode=rate`, no non-1 speed or reverse,
    // explicit `at` in seconds, and explicit `source` frame range.
    ops.push(Operation::Set {
        object: vec![clip_id.to_owned()],
        field: vec!["mode".into()],
        value: json!({ "t": "symbol", "v": "rate" }),
        expect: None,
        expect_absent: false,
    });
    ops.push(Operation::Set {
        object: vec![clip_id.to_owned()],
        field: vec!["at".into()],
        value: json!({ "t": "quantity", "n": at_n.to_string(), "d": at_d.to_string(), "u": "s" }),
        expect: None,
        expect_absent: false,
    });
    ops.push(Operation::Set {
        object: vec![clip_id.to_owned()],
        field: vec!["source".into()],
        value: frame_range_json(src_start, src_end),
        expect: None,
        expect_absent: false,
    });
    if clip_obj.pointer("/fields/speed").is_some() {
        ops.push(Operation::Unset {
            object: vec![clip_id.to_owned()],
            field: vec!["speed".into()],
            expect: None,
        });
    }
    if clip_obj.pointer("/fields/reverse").is_some() {
        ops.push(Operation::Unset {
            object: vec![clip_id.to_owned()],
            field: vec!["reverse".into()],
            expect: None,
        });
    }

    let group_rec = json!({
        "t": "record",
        "fields": {
            "origin": { "t": "quantity", "n": at_n.to_string(), "d": at_d.to_string(), "u": "s" },
            "takes": {
                "t": "record",
                "fields": {
                    "take1": {
                        "t": "record",
                        "fields": {
                            "asset": { "t": "ref", "path": [asset_id], "port": null },
                            "source_origin": { "t": "quantity", "n": src_start.to_string(), "d": "1", "u": "frame" }
                        }
                    }
                }
            },
            "regions": {
                "t": "record",
                "fields": {
                    "main": {
                        "t": "record",
                        "fields": {
                            "take": { "t": "symbol", "v": "take1" },
                            "range": frame_range_json(0, range_len),
                            "clip": { "t": "ref", "path": [clip_id], "port": null }
                        }
                    }
                }
            }
        }
    });

    let group_name = if let Some((ext_id, ext_obj)) = find_takes_v1_extension(&objects) {
        let mut reserved_groups: BTreeSet<String> = ext_obj
            .pointer("/fields/data/fields/groups/fields")
            .and_then(|v| v.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let gname = reserve_unique_id(&mut reserved_groups, &format!("{clip_id}_takes"));
        ops.push(Operation::Set {
            object: vec![ext_id],
            field: vec!["data".into(), "groups".into(), gname.clone()],
            value: group_rec,
            expect: None,
            expect_absent: false,
        });
        gname
    } else {
        let schema_id = reserve_unique_id(&mut reserved_objs, "takes_schema");
        let ext_id = reserve_unique_id(&mut reserved_objs, "takes");
        let gname = format!("{clip_id}_takes");
        ops.push(Operation::InsertObject {
            parent: vec![],
            id: schema_id.clone(),
            object_value: json!({
                "kind": "asset",
                "fields": {
                    "kind": { "t": "symbol", "v": "descriptor" },
                    "builtin": { "t": "string", "v": "maac.takes/1" }
                },
                "children": {}
            }),
        });
        ops.push(Operation::InsertObject {
            parent: vec![],
            id: ext_id,
            object_value: json!({
                "kind": "extension",
                "fields": {
                    "namespace": { "t": "string", "v": "maac.takes/1" },
                    "schema": { "t": "ref", "path": [schema_id], "port": null },
                    "render_affecting": { "t": "boolean", "v": true },
                    "data": {
                        "t": "record",
                        "fields": {
                            "groups": {
                                "t": "record",
                                "fields": {
                                    gname.clone(): group_rec
                                }
                            }
                        }
                    }
                },
                "children": {}
            }),
        });
        gname
    };

    let (edited, summary) = apply_ops(
        bundle,
        &mut doc,
        ops,
        limits,
        base_plan,
        format!("Created take group `{group_name}` from `{clip_id}`"),
    )?;
    Ok((edited, group_name, summary))
}

/// Write recorded or imported interleaved f32 PCM (converted to match the
/// target take group's exact sample rate & channel count) to `audio/*.pcm` and
/// register it as a new alternate take inside `group_name`.
#[allow(clippy::too_many_arguments)]
pub fn add_pcm_take_to_group(
    bundle: &SourceBundle,
    project_root: &Path,
    group_name: &str,
    label_hint: &str,
    src_rate: u32,
    src_channels: u16,
    src_samples: &[f32],
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, PathBuf, String, String), String> {
    let summary_info = extract_takes_summary(bundle);
    let group = summary_info
        .groups
        .iter()
        .find(|g| g.name == group_name)
        .ok_or_else(|| format!("take group `{group_name}` not found"))?;
    let target_rate = group.sample_rate.max(1);
    let target_ch = group.channels.max(1);

    let converted = convert_pcm_rate_and_channels(
        src_samples,
        src_rate.max(1),
        src_channels.max(1),
        target_rate,
        target_ch,
    )?;
    let frames = converted.len() / usize::from(target_ch);
    let mut pcm_bytes = Vec::with_capacity(converted.len() * 4);
    for s in converted {
        pcm_bytes.extend_from_slice(&s.clamp(-1.0, 1.0).to_le_bytes());
    }
    let digest = sha256_digest(&pcm_bytes);
    let short_hash = digest
        .strip_prefix("sha256:")
        .unwrap_or(&digest)
        .chars()
        .take(8)
        .collect::<String>();
    let slug = sanitize_id(label_hint);
    let rel_path = format!("audio/{slug}_{short_hash}.pcm");
    let abs_path = project_root.join(&rel_path);

    let mut next_bundle = bundle.clone();
    next_bundle.assets.insert(rel_path.clone(), pcm_bytes);

    let entry_src = next_bundle
        .sources
        .get(&next_bundle.entry)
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

    let (ext_id, ext_obj) = find_takes_v1_extension(&objects)
        .ok_or_else(|| "project has no maac.takes/1 extension".to_string())?;
    let mut reserved_objs: BTreeSet<String> = objects.keys().cloned().collect();
    let asset_id = reserve_unique_id(&mut reserved_objs, &format!("{slug}_asset"));

    let mut reserved_takes: BTreeSet<String> = ext_obj
        .pointer(&format!(
            "/fields/data/fields/groups/fields/{group_name}/fields/takes/fields"
        ))
        .and_then(|v| v.as_object())
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let take_name = reserve_unique_id(&mut reserved_takes, "take");

    let ops = vec![
        Operation::InsertObject {
            parent: vec![],
            id: asset_id.clone(),
            object_value: json!({
                "kind": "asset",
                "fields": {
                    "kind": { "t": "symbol", "v": "audio" },
                    "path": { "t": "string", "v": rel_path },
                    "hash": { "t": "string", "v": digest },
                    "format": { "t": "string", "v": "pcm_f32le_interleaved/1" },
                    "rate": { "t": "quantity", "n": target_rate.to_string(), "d": "1", "u": "Hz" },
                    "channels": { "t": "number", "n": target_ch.to_string(), "d": "1" },
                    "frames": { "t": "number", "n": frames.to_string(), "d": "1" }
                },
                "children": {}
            }),
        },
        Operation::Set {
            object: vec![ext_id],
            field: vec![
                "data".into(),
                "groups".into(),
                group_name.to_owned(),
                "takes".into(),
                take_name.clone(),
            ],
            value: json!({
                "t": "record",
                "fields": {
                    "asset": { "t": "ref", "path": [asset_id], "port": null },
                    "source_origin": { "t": "quantity", "n": "0", "d": "1", "u": "frame" }
                }
            }),
            expect: None,
            expect_absent: false,
        },
    ];

    let (edited, summary) = apply_ops(
        &next_bundle,
        &mut doc,
        ops,
        limits,
        base_plan,
        format!("Added take `{take_name}` to `{group_name}`"),
    )?;

    // Transaction validated & compiled cleanly: now write `.pcm` to disk so
    // failed transactions never leave orphan `.pcm` files behind.
    if let Some(bytes) = edited.bundle.assets.get(&rel_path) {
        if let Some(parent) = abs_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        }
        let existed = abs_path.exists();
        if let Err(e) = std::fs::write(&abs_path, bytes) {
            if !existed {
                let _ = std::fs::remove_file(&abs_path);
            }
            return Err(format!("failed to write {}: {e}", abs_path.display()));
        }
    }

    Ok((edited, abs_path, take_name, summary))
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

fn find_takes_v1_extension(objects: &serde_json::Map<String, Value>) -> Option<(String, &Value)> {
    for (id, obj) in objects {
        if obj.get("kind").and_then(|k| k.as_str()) == Some("extension")
            && obj.pointer("/fields/namespace/v").and_then(|v| v.as_str()) == Some("maac.takes/1")
        {
            return Some((id.clone(), obj));
        }
    }
    None
}

fn read_u64_rat(v: &Value) -> Option<u64> {
    let n: f64 = v.get("n")?.as_str()?.parse().ok()?;
    let d: f64 = v.get("d")?.as_str()?.parse().ok()?;
    (d > 0.0 && n >= 0.0).then_some((n / d).round() as u64)
}

fn read_time_seconds_rat(v: &Value) -> Option<(u128, u128)> {
    let n: u128 = v.get("n")?.as_str()?.parse().ok()?;
    let d: u128 = v.get("d")?.as_str()?.parse().ok()?;
    if d == 0 {
        return None;
    }
    let unit = v.get("u")?.as_str()?;
    let (rn, rd) = match unit {
        "s" => (n, d),
        "ms" => (n, d.saturating_mul(1000)),
        _ => return None,
    };
    let g = gcd_u128(rn, rd);
    Some((rn / g, rd / g))
}

fn add_rational_seconds(an: u128, ad: u128, bn: u128, bd: u128) -> (u128, u128) {
    let num = an.saturating_mul(bd).saturating_add(bn.saturating_mul(ad));
    let den = ad.saturating_mul(bd).max(1);
    let g = gcd_u128(num, den);
    (num / g, den / g)
}

fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn read_clip_source_frames(clip_obj: &Value, asset_frames: u64) -> (u64, u64) {
    let items = clip_obj
        .pointer("/fields/source/items")
        .and_then(|v| v.as_array());
    let s = items
        .and_then(|a| a.first())
        .and_then(read_u64_rat)
        .unwrap_or(0)
        .min(asset_frames.saturating_sub(1));
    let e = items
        .and_then(|a| a.get(1))
        .and_then(read_u64_rat)
        .unwrap_or(asset_frames)
        .clamp(s + 1, asset_frames);
    (s, e)
}

fn frame_range_json(start: u64, end: u64) -> Value {
    json!({
        "t": "list",
        "items": [
            { "t": "quantity", "n": start.to_string(), "d": "1", "u": "frame" },
            { "t": "quantity", "n": end.to_string(), "d": "1", "u": "frame" }
        ]
    })
}

fn convert_pcm_rate_and_channels(
    samples: &[f32],
    src_rate: u32,
    src_ch: u16,
    dst_rate: u32,
    dst_ch: u16,
) -> Result<Vec<f32>, String> {
    let sc = usize::from(src_ch.max(1));
    let dc = usize::from(dst_ch.max(1));
    let src_frames = samples.len() / sc;
    if src_frames == 0 {
        return Err("empty audio buffer".into());
    }
    let ratio = f64::from(dst_rate) / f64::from(src_rate.max(1));
    let mut dst_frames = ((src_frames as f64) * ratio).round().max(1.0) as usize;
    let max_frames = (MAX_INLINE_TAKE_PCM_BYTES / (4 * dc)).max(1);
    if dst_frames > max_frames {
        dst_frames = max_frames;
    }
    let mut out = Vec::with_capacity(dst_frames * dc);
    for i in 0..dst_frames {
        let pos = (i as f64 / ratio).min((src_frames - 1) as f64);
        let idx = pos.floor() as usize;
        let next = (idx + 1).min(src_frames - 1);
        let frac = (pos - idx as f64) as f32;
        if dc == 1 {
            let mut sum = 0.0f32;
            for c in 0..sc {
                let a = samples[idx * sc + c];
                let b = samples[next * sc + c];
                sum += a + (b - a) * frac;
            }
            out.push(sum / sc as f32);
        } else {
            for c in 0..dc {
                let src_c = c.min(sc - 1);
                let a = samples[idx * sc + src_c];
                let b = samples[next * sc + src_c];
                out.push(a + (b - a) * frac);
            }
        }
    }
    Ok(out)
}

fn sanitize_id(hint: &str) -> String {
    let mut out = String::new();
    for ch in hint.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() || trimmed.as_bytes()[0].is_ascii_digit() {
        format!("take_{trimmed}")
    } else {
        trimmed.chars().take(24).collect()
    }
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
    use crate::audio_clips::import_pcm_as_audio_clip;
    use crate::project::{load_and_compile, load_from_bundle, load_from_edited};

    #[test]
    fn switches_and_splits_comp_regions_on_take_comp_example() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let path = repo_root.join("examples/take-comp.maac");
        let entry_src = std::fs::read_to_string(&path).expect("read take-comp.maac");
        let mut bundle = SourceBundle::new("examples/take-comp.maac", entry_src);
        // Use exact LF `SCHEMA_BYTES` so the test is immune to Windows `core.autocrlf=true`.
        bundle.assets.insert(
            "schemas/takes.schema.json".into(),
            maac::takes::SCHEMA_BYTES.to_vec(),
        );
        bundle.assets.insert(
            "examples/sounds/core-kit/kick.pcm".into(),
            std::fs::read(repo_root.join("examples/sounds/core-kit/kick.pcm"))
                .expect("read kick.pcm"),
        );
        bundle.assets.insert(
            "examples/sounds/core-kit/snare.pcm".into(),
            std::fs::read(repo_root.join("examples/sounds/core-kit/snare.pcm"))
                .expect("read snare.pcm"),
        );
        let proj = load_from_bundle(path, repo_root, bundle).expect("compile take-comp.maac");
        let summary = extract_takes_summary(&proj.bundle);
        assert_eq!(summary.groups.len(), 1);
        let group = &summary.groups[0];
        assert_eq!(group.name, "percussion");
        assert_eq!(group.takes.len(), 2);
        assert_eq!(group.regions.len(), 2);
        assert_eq!(summary.clip_badge("opening"), Some(("percussion", "first")));

        // Switch `opening` from `first` → `second`.
        let (e1, _) = select_take_for_region(
            &proj.bundle,
            "percussion",
            "opening",
            "second",
            &proj.limits,
            Some(&proj.plan),
        )
        .expect("switch take");
        let s1 = extract_takes_summary(&e1.bundle);
        assert_eq!(s1.clip_badge("opening"), Some(("percussion", "second")));

        // Split `ending` into `ending` + `ending_b` in one atomic transaction.
        let (e2, _) = split_comp_region(
            &e1.bundle,
            "percussion",
            "ending",
            &proj.limits,
            e1.compiled_plan.as_ref(),
        )
        .expect("split comp region");
        let s2 = extract_takes_summary(&e2.bundle);
        assert_eq!(s2.groups[0].regions.len(), 3);
    }

    #[test]
    fn promotes_clip_to_take_group_and_adds_second_take_on_hello() {
        let dir =
            std::env::temp_dir().join(format!("maac-studio-takes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&hello_path).expect("compile hello");

        let pcm_a: Vec<f32> = (0..12_000)
            .map(|i| ((i as f32) * 0.05).sin() * 0.4)
            .collect();
        let pcm_b: Vec<f32> = (0..12_000)
            .map(|i| ((i as f32) * 0.09).sin() * 0.5)
            .collect();

        let (e1, _, clip_id, _) = import_pcm_as_audio_clip(
            &proj.bundle,
            &dir,
            "vox_a",
            48_000,
            1,
            &pcm_a,
            0,
            proj.sample_rate_hz,
            &proj.limits,
            Some(&proj.plan),
        )
        .expect("import initial clip");
        let p1 = load_from_edited(proj.entry_path.clone(), dir.clone(), e1).expect("reload");

        let (e2, group_name, _) =
            promote_clip_to_take_group(&p1.bundle, &clip_id, &p1.limits, Some(&p1.plan))
                .expect("promote clip to take group");

        let (e3, pcm_path, take2, _) = add_pcm_take_to_group(
            &e2.bundle,
            &dir,
            &group_name,
            "vox_b",
            48_000,
            1,
            &pcm_b,
            &p1.limits,
            e2.compiled_plan.as_ref(),
        )
        .expect("add second take");
        assert!(pcm_path.is_file());

        let (e4, _) = select_take_for_region(
            &e3.bundle,
            &group_name,
            "main",
            &take2,
            &p1.limits,
            e3.compiled_plan.as_ref(),
        )
        .expect("switch to second take");
        let s4 = extract_takes_summary(&e4.bundle);
        assert_eq!(s4.groups.len(), 1);
        assert_eq!(s4.groups[0].takes.len(), 2);
        assert_eq!(
            s4.clip_badge(&clip_id),
            Some((group_name.as_str(), take2.as_str()))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_add_take_transaction_leaves_zero_orphan_pcm_files() {
        let dir = std::env::temp_dir().join(format!(
            "maac-studio-takes-orphan-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");

        let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
        let proj = load_and_compile(&hello_path).expect("compile hello");

        let pcm_a: Vec<f32> = (0..4_800)
            .map(|i| ((i as f32) * 0.05).sin() * 0.4)
            .collect();
        let pcm_b: Vec<f32> = (0..4_800)
            .map(|i| ((i as f32) * 0.09).sin() * 0.5)
            .collect();

        let (e1, _, clip_id, _) = import_pcm_as_audio_clip(
            &proj.bundle,
            &dir,
            "vox_a",
            48_000,
            1,
            &pcm_a,
            0,
            proj.sample_rate_hz,
            &proj.limits,
            Some(&proj.plan),
        )
        .expect("import initial clip");
        let p1 = load_from_edited(proj.entry_path.clone(), dir.clone(), e1).expect("reload");
        let (e2, group_name, _) =
            promote_clip_to_take_group(&p1.bundle, &clip_id, &p1.limits, Some(&p1.plan))
                .expect("promote clip");

        // Fresh empty directory for the failing second take so we can assert zero writes.
        let fail_dir = dir.join("fail_root");
        std::fs::create_dir_all(&fail_dir).expect("mkdir fail_root");
        let mut broken_bundle = e2.bundle.clone();
        // Drop existing audio assets so compile validation inside `apply_ops` fails.
        broken_bundle.assets.clear();

        let res = add_pcm_take_to_group(
            &broken_bundle,
            &fail_dir,
            &group_name,
            "vox_fail",
            48_000,
            1,
            &pcm_b,
            &p1.limits,
            None,
        );
        assert!(res.is_err(), "broken bundle take addition must fail");
        let audio_dir = fail_dir.join("audio");
        let orphan_count = if audio_dir.exists() {
            std::fs::read_dir(&audio_dir).unwrap().count()
        } else {
            0
        };
        assert_eq!(
            orphan_count, 0,
            "failed take transaction must leave zero orphan .pcm files on disk"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
