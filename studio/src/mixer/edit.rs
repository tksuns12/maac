//! Transactional mixer parameter edits and resets.

use maac::bundle::SourceBundle;
use maac::editing::{Operation, SourceDocument, Transaction};
use maac::plan::PlanLimits;
use maac::PlanArtifact;
use serde_json::json;

use crate::project::{build_edit_context, EditedBundle};

use super::{format_param_value, param_value_json, ParamUnit};

/// Apply a transactional parameter edit on `node <node_id>` in the entry source
/// of `bundle`, validated atomically via `BundleEditContext::checking_compile`.
pub fn apply_node_param_edit(
    bundle: &SourceBundle,
    node_id: &str,
    param_name: &str,
    unit: ParamUnit,
    value: f32,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;

    let node_obj = doc
        .authored()
        .tree()
        .get("objects")
        .and_then(|o| o.get(node_id))
        .ok_or_else(|| format!("node `{node_id}` is not editable in entry document"))?;
    let has_params_record = node_obj
        .pointer("/fields/params")
        .and_then(|v| v.get("t"))
        .and_then(|t| t.as_str())
        == Some("record");

    let wire_val = param_value_json(unit, value);
    let op = if has_params_record {
        Operation::Set {
            object: vec![node_id.to_owned()],
            field: vec!["params".into(), param_name.to_owned()],
            value: wire_val,
            expect: None,
            expect_absent: false,
        }
    } else {
        Operation::Set {
            object: vec![node_id.to_owned()],
            field: vec!["params".into()],
            value: json!({
                "t": "record",
                "fields": {
                    param_name: wire_val
                }
            }),
            expect: None,
            expect_absent: false,
        }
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
        "{node_id}.{param_name} → {}",
        format_param_value(unit, value)
    );
    Ok((
        EditedBundle {
            bundle: updated,
            compiled_plan,
        },
        summary,
    ))
}

/// Remove an authored override from `node.<node_id>.params.<param_name>` so it
/// returns cleanly to its declared default.
pub fn apply_node_param_reset(
    bundle: &SourceBundle,
    node_id: &str,
    param_name: &str,
    limits: &PlanLimits,
    base_plan: Option<&PlanArtifact>,
) -> Result<(EditedBundle, String), String> {
    let entry_src = bundle
        .sources
        .get(&bundle.entry)
        .ok_or_else(|| "missing entry source in bundle".to_string())?;
    let mut doc =
        SourceDocument::parse(entry_src).map_err(|err| format!("{}: {}", err.code, err.message))?;

    let op = Operation::Unset {
        object: vec![node_id.to_owned()],
        field: vec!["params".into(), param_name.to_owned()],
        expect: None,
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
        format!("Reset {node_id}.{param_name}"),
    ))
}
