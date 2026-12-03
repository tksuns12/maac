use super::*;
use crate::project::{load_and_compile, load_from_edited};
use std::path::Path;

#[test]
fn extracts_and_edits_ferry_mixer_and_fx_nodes() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
    let data = load_and_compile(&path).expect("compile ferry");

    assert!(
        data.mixer_nodes.len() >= 10,
        "expected instruments + fx/mix nodes in ferry, got {}",
        data.mixer_nodes.len()
    );
    let lead = data
        .mixer_nodes
        .iter()
        .find(|n| n.id == "lead")
        .expect("lead node");
    assert_eq!(lead.category, NodeCategory::Instrument);
    let drive = lead
        .params
        .iter()
        .find(|p| p.name == "drive")
        .expect("lead drive");
    assert!(drive.is_automated, "lead.drive should be flagged automated");

    let hall = data
        .mixer_nodes
        .iter()
        .find(|n| n.id == "hall")
        .expect("hall reverb node");
    assert_eq!(hall.category, NodeCategory::Effect);
    assert!(hall.params.iter().any(|p| p.name == "mix"));
    assert!(hall.params.iter().any(|p| p.name == "decay"));

    // Edit reverb mix, compressor threshold, and instrument level atomically.
    let (b1, _) = apply_node_param_edit(
        &data.bundle,
        "hall",
        "mix",
        ParamUnit::Number,
        0.55,
        &data.limits,
        Some(&data.plan),
    )
    .expect("edit hall.mix");
    assert!(b1.compiled_plan.is_some());
    assert!(b1.bundle.sources[&b1.bundle.entry].contains("Morning Ferry"));

    let (b2, _) = apply_node_param_edit(
        &b1.bundle,
        "glue",
        "threshold",
        ParamUnit::Decibels,
        -14.5,
        &data.limits,
        b1.compiled_plan.as_ref(),
    )
    .expect("edit glue.threshold");
    assert!(b2.compiled_plan.is_some());

    let (b3, _) = apply_node_param_edit(
        &b2.bundle,
        "picking",
        "brightness",
        ParamUnit::Hertz,
        4200.0,
        &data.limits,
        b2.compiled_plan.as_ref(),
    )
    .expect("edit picking.brightness");
    assert!(b3.compiled_plan.is_some());

    let recompiled = load_from_edited(
        data.entry_path.clone(),
        data.project_root.clone(),
        b3.clone(),
    )
    .expect("recompile edited ferry");
    let hall2 = recompiled
        .mixer_nodes
        .iter()
        .find(|n| n.id == "hall")
        .unwrap();
    let mix2 = hall2.params.iter().find(|p| p.name == "mix").unwrap();
    assert!((mix2.value - 0.55).abs() < 0.02);

    // Reset picking.brightness back to default.
    let (b4, _) = apply_node_param_reset(
        &b3.bundle,
        "picking",
        "brightness",
        &data.limits,
        Some(&recompiled.plan),
    )
    .expect("reset picking.brightness");
    assert!(b4.compiled_plan.is_some());
    let recompiled2 = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b4)
        .expect("recompile after reset");
    let picking2 = recompiled2
        .mixer_nodes
        .iter()
        .find(|n| n.id == "picking")
        .unwrap();
    let bright2 = picking2
        .params
        .iter()
        .find(|p| p.name == "brightness")
        .unwrap();
    assert!(!bright2.is_authored);
}

#[test]
fn creates_params_record_when_node_had_none_in_hello() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let data = load_and_compile(&path).expect("compile hello");
    let piano = data
        .mixer_nodes
        .iter()
        .find(|n| n.id == "piano")
        .expect("piano node");
    let first_param = piano.params.first().expect("piano control");
    let (edited, _) = apply_node_param_edit(
        &data.bundle,
        "piano",
        &first_param.name,
        first_param.unit,
        first_param.default,
        &data.limits,
        Some(&data.plan),
    )
    .expect("set param on node without existing params record");
    assert!(edited.compiled_plan.is_some());
    load_from_edited(data.entry_path, data.project_root, edited)
        .expect("recompile hello after adding params");
}

#[test]
fn inserts_and_removes_all_native_fx_presets_on_track_and_master_in_hello() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let data = load_and_compile(&path).expect("compile hello");

    // 1. Insert every native FX preset after `piano` track, compile, and remove cleanly.
    for &preset in NATIVE_FX_PRESETS {
        let (b_ins, fx_id, _) = insert_native_fx_after_node(
            &data.bundle,
            Some("piano"),
            preset,
            &data.limits,
            Some(&data.plan),
        )
        .unwrap_or_else(|e| panic!("insert {} after piano failed: {e}", preset.label()));
        assert!(b_ins.compiled_plan.is_some());
        let d_ins = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b_ins)
            .expect("recompile with track FX");
        assert!(
            d_ins.mixer_nodes.iter().any(|n| n.id == fx_id),
            "inserted FX `{fx_id}` must appear in mixer_nodes"
        );

        let (b_rem, _) =
            remove_native_fx_node(&d_ins.bundle, &fx_id, &d_ins.limits, Some(&d_ins.plan))
                .unwrap_or_else(|e| panic!("remove {fx_id} failed: {e}"));
        let d_rem = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b_rem)
            .expect("recompile after track FX removal");
        assert!(!d_rem.mixer_nodes.iter().any(|n| n.id == fx_id));
    }

    // 2. Chain Compressor + Limiter onto Master output (`None`) and remove Compressor from middle.
    let (b_comp, comp_id, _) = insert_native_fx_after_node(
        &data.bundle,
        None,
        NativeFxPreset::Compressor,
        &data.limits,
        Some(&data.plan),
    )
    .expect("insert master comp");
    let d_comp = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b_comp)
        .expect("recompile master comp");

    let (b_lim, lim_id, _) = insert_native_fx_after_node(
        &d_comp.bundle,
        None,
        NativeFxPreset::Limiter,
        &d_comp.limits,
        Some(&d_comp.plan),
    )
    .expect("insert master limiter");
    let d_lim = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b_lim)
        .expect("recompile master limiter");
    assert!(d_lim.mixer_nodes.iter().any(|n| n.id == comp_id));
    assert!(d_lim.mixer_nodes.iter().any(|n| n.id == lim_id));

    // Splice Compressor out from between `mix` and `limiter`
    let (b_mid_rem, _) =
        remove_native_fx_node(&d_lim.bundle, &comp_id, &d_lim.limits, Some(&d_lim.plan))
            .expect("remove middle master comp");
    let d_mid_rem = load_from_edited(
        data.entry_path.clone(),
        data.project_root.clone(),
        b_mid_rem,
    )
    .expect("recompile after middle FX removal");
    assert!(!d_mid_rem.mixer_nodes.iter().any(|n| n.id == comp_id));
    assert!(d_mid_rem.mixer_nodes.iter().any(|n| n.id == lim_id));
}
