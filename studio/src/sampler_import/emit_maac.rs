//! Studio live-bundle wiring on top of `maac::sampler_import::emit_maac`.

use std::collections::BTreeMap;

use maac::bundle::{sha256_digest, SourceBundle};
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::{json, Value};

pub use maac::sampler_import::emit_maac::emit_maac_library;

use super::ImportSummary;
use crate::project::{build_edit_context, EditedBundle};

/// Atomically import an emitted MaaC library into an existing project bundle
/// and optionally reassign `target_track_node`'s `instrument` field to it.
pub fn wire_imported_library_into_bundle(
    bundle: &SourceBundle,
    summary: &ImportSummary,
    lib_source: String,
    lib_assets: BTreeMap<String, Vec<u8>>,
    target_track_node: Option<&str>,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let mut staged = bundle.clone();
    let lib_hash = sha256_digest(lib_source.as_bytes());
    staged
        .sources
        .insert(summary.library_rel_path.clone(), lib_source);
    for (k, v) in lib_assets {
        staged.assets.insert(k, v);
    }

    let entry_src = staged
        .sources
        .get(&staged.entry)
        .ok_or_else(|| "missing entry source".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;
    let objects = doc
        .authored()
        .tree()
        .get("objects")
        .and_then(|v| v.as_object())
        .ok_or_else(|| "missing objects".to_string())?;

    let mut alias = summary.alias.clone();
    if objects.contains_key(&alias) {
        for n in 2..100 {
            let cand = format!("{}_{n}", summary.alias);
            if !objects.contains_key(&cand) {
                alias = cand;
                break;
            }
        }
    }

    let import_obj = json!({
        "kind": "import",
        "fields": {
            "path": { "t": "string", "v": summary.library_rel_path },
            "hash": { "t": "string", "v": lib_hash }
        },
        "children": {}
    });

    let mut ops = vec![Operation::InsertObject {
        parent: Vec::new(),
        id: alias.clone(),
        object_value: import_obj,
    }];

    let mut action_desc = format!("Imported {}", summary.library_rel_path);
    if let Some(node_id) = target_track_node {
        if objects
            .get(node_id)
            .and_then(|o| o.get("kind"))
            .and_then(Value::as_str)
            == Some("node")
        {
            ops.push(Operation::Set {
                object: vec![node_id.to_owned()],
                field: vec!["instrument".into()],
                value: json!({ "t": "ref", "path": [alias, summary.instrument_name], "port": null }),
                expect: None,
                expect_absent: false,
            });
            // Clear incompatible custom params that the imported sample instrument does not declare.
            if objects
                .get(node_id)
                .and_then(|o| o.pointer("/fields/params"))
                .is_some()
            {
                ops.push(Operation::Unset {
                    object: vec![node_id.to_owned()],
                    field: vec!["params".into()],
                    expect: None,
                });
            }
            action_desc = format!(
                "Assigned imported `{}` to `{node_id}`",
                summary.instrument_name
            );
        }
    }

    let tx = Transaction::new(doc.revision().to_owned(), ops)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let context = build_edit_context(&staged, &doc, limits, base_plan)?;
    doc.apply(&tx, &context)
        .map_err(|err| format!("{}: {}", err.code, err.message))?;
    let compiled_plan = context.take_compiled_artifact(doc.authored());

    staged
        .sources
        .insert(staged.entry.clone(), doc.source().to_owned());

    Ok((
        EditedBundle {
            bundle: staged,
            compiled_plan,
        },
        action_desc,
    ))
}
