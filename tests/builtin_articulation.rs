use std::collections::BTreeMap;

use maac::articulation::{SourceLabelIndex, TrackArticulationBinding};
use maac::bundle::SourceBundle;
use maac::compiler::{check_bundle_artifact_with_limits, compile_bundle_artifact_with_limits};
use maac::dsp::DspEngine;
use maac::midi_export::{export_plan_to_midi, MidiExportOptions};
use maac::plan::PlanLimits;

fn render_rms_window(source: &str, start_frame: usize, end_frame: usize) -> f64 {
    let bundle = SourceBundle::new("main.maac", source);
    let limits = PlanLimits::song();
    let plan = compile_bundle_artifact_with_limits(&bundle, &limits).expect("compile");
    let mut engine = DspEngine::new_artifact_with_limits(&plan, &limits).expect("engine");
    let mut sq = 0.0_f64;
    let mut count = 0usize;
    let mut frame_idx = 0usize;
    engine
        .render(|frame| {
            if frame_idx >= start_frame && frame_idx < end_frame {
                for &s in frame {
                    sq += s * s;
                    count += 1;
                }
            }
            frame_idx += 1;
            Ok(())
        })
        .expect("render");
    (sq / (count.max(1) as f64)).sqrt()
}

#[test]
fn orchestra_violins_switch_articulation_on_one_node_and_break_bow_join() {
    let with_artic = r#"
maac 1;
import orch { builtin = "std/orchestra/1.0.0"; }
project song {
  score = [0q, 12q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &vln:out;
  tail = 0.2s;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node vln {
  instrument = &orch.violins;
  params = { level = 0.3; attack = 250ms; release = 1500ms; vibrato = 12; };
  articulation spiccato {
    params = { attack = 8ms; release = 150ms; vibrato = 0; };
  }
}
track t_vln { target = &vln:events; }
pattern two_notes {
  length = 4q;
  note a { at = 0q; dur = 2q; pitch = A4; velocity = 0.8; }
  note b { at = 2q; dur = 2q; pitch = B4; velocity = 0.8; }
}
place intro { pattern = &two_notes; track = &t_vln; at = 0q; }
place chase { pattern = &two_notes; track = &t_vln; at = 4q; articulation = "spiccato"; }
place outro { pattern = &two_notes; track = &t_vln; at = 8q; }
"#;

    let bundle = SourceBundle::new("main.maac", with_artic);
    let limits = PlanLimits::song();
    let plan = compile_bundle_artifact_with_limits(&bundle, &limits).expect("compile with artic");
    let json = plan.to_json_with_limits(&limits).expect("plan json");
    let value: serde_json::Value = serde_json::from_slice(&json).expect("parse plan json");

    // Verify synthesized step automation lanes exist for attack, release, vibrato.
    let automations = value["automation"].as_array().expect("automation array");
    assert_eq!(
        automations.len(),
        3,
        "expected 3 synthesized articulation lanes, got {automations:?}"
    );

    // Verify connected bow joins: inside each placement touching notes still join,
    // while the articulation boundaries at chase/0/a (4q) and outro/0/a (8q) break cleanly!
    let events = value["events"].as_array().expect("events array");
    let join_for = |addr: &str| {
        events
            .iter()
            .find(|e| e["address"].as_str() == Some(addr))
            .expect("event exists")
            .get("join")
            .cloned()
    };
    assert!(
        join_for("intro/0/b").is_some(),
        "notes inside default intro should still join"
    );
    assert!(
        join_for("chase/0/a").is_none(),
        "default -> spiccato boundary must break bow join"
    );
    assert!(
        join_for("chase/0/b").is_some(),
        "notes inside spiccato should still join"
    );
    assert!(
        join_for("outro/0/a").is_none(),
        "spiccato -> default boundary must break bow join"
    );

    // Also verify measurable attack-envelope difference when starting cleanly
    // from silence: 0q (baseline 250ms attack) vs 6q (spiccato 8ms attack) vs
    // 12q (restored baseline 250ms attack) on the exact same node.
    let isolated = r#"
maac 1;
import orch { builtin = "std/orchestra/1.0.0"; }
project song {
  score = [0q, 14q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &vln:out;
  tail = 0.2s;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node vln {
  instrument = &orch.violins;
  params = { level = 0.3; attack = 250ms; release = 150ms; vibrato = 12; };
  articulation spiccato {
    params = { attack = 8ms; release = 80ms; vibrato = 0; };
  }
}
track t_vln { target = &vln:events; }
pattern one_note {
  length = 2q;
  note a { at = 0q; dur = 1q; pitch = A4; velocity = 0.8; }
}
place intro { pattern = &one_note; track = &t_vln; at = 0q; }
place chase { pattern = &one_note; track = &t_vln; at = 6q; articulation = "spiccato"; }
place outro { pattern = &one_note; track = &t_vln; at = 12q; }
"#;
    // 120 BPM @ 48 kHz: 1q = 24_000 frames. Measure first 50 ms (2400 frames) of each onset.
    let rms_intro = render_rms_window(isolated, 0, 2_400);
    let rms_spicc = render_rms_window(isolated, 6 * 24_000, 6 * 24_000 + 2_400);
    let rms_outro = render_rms_window(isolated, 12 * 24_000, 12 * 24_000 + 2_400);
    assert!(
        rms_spicc > rms_intro * 1.5,
        "expected spiccato 8ms attack to rise much faster than 250ms baseline (spicc={rms_spicc:.5}, intro={rms_intro:.5})"
    );
    assert!(
        rms_spicc > rms_outro * 1.5,
        "expected baseline 250ms attack to be restored after spiccato ends (spicc={rms_spicc:.5}, outro={rms_outro:.5})"
    );
}

#[test]
fn custom_instrument_articulation_and_nested_use_override() {
    let source = r#"
maac 1;
project song {
  score = [0q, 8q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &lead:out;
  tail = 0.1s;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
instrument custom_lead {
  channels = 1;
  voice v {
    channels = 1;
    amplitude = &amp;
    output = &flt:out;
    node amp { type = "synth.adsr/1"; params = { attack = 5ms; decay = 50ms; sustain = 1; release = 40ms; }; }
    node osc { type = "synth.saw/1"; }
    node flt { type = "synth.onepole/1"; config = { channels = 1; }; params = { cutoff = 2000Hz; }; }
    connect osc_flt { from = &osc:out; to = &flt:in; }
  }
  shared s {
    channels = 1;
    output = &g:out;
    node g { type = "synth.gain/1"; config = { channels = 1; }; params = { level = 0.25; }; }
    connect in_g { from = &input:out; to = &g:in; }
  }
  control cutoff { target = &v.flt.params.cutoff; default = 2000Hz; }
  control level { target = &s.g.params.level; default = 0.25; }
  articulation bright { params = { cutoff = 8000Hz; level = 0.4; }; }
  articulation muted { params = { cutoff = 350Hz; level = 0.1; }; }
}
node lead {
  instrument = &custom_lead;
  articulation muted { params = { cutoff = 250Hz; level = 0.08; }; }
}
track t_lead { target = &lead:events; }
pattern bar2 {
  length = 2q;
  note n { at = 0q; dur = 3/2q; pitch = C4; velocity = 0.8; }
}
pattern composite {
  length = 8q;
  use a { pattern = &bar2; at = 0q; }
  use b { pattern = &bar2; at = 2q; articulation = "muted"; }
  use c { pattern = &bar2; at = 4q; }
  use d { pattern = &bar2; at = 6q; }
}
place main_p {
  pattern = &composite;
  track = &t_lead;
  at = 0q;
  articulation = "bright";
}
"#;

    // 120 BPM => 1q = 24_000 frames.
    // 0q..2q (bright, level 0.4) vs 2q..4q (nested muted override, level 0.08) vs 4q..6q (back to bright).
    let rms_a = render_rms_window(source, 2_000, 30_000);
    let rms_b = render_rms_window(source, 48_000 + 2_000, 48_000 + 30_000);
    let rms_c = render_rms_window(source, 96_000 + 2_000, 96_000 + 30_000);
    assert!(
        rms_a > rms_b * 3.0,
        "nested muted override should be far quieter than outer bright (a={rms_a:.5}, b={rms_b:.5})"
    );
    assert!(
        (rms_a - rms_c).abs() < 0.02,
        "after nested muted ends, outer bright must resume cleanly (a={rms_a:.5}, c={rms_c:.5})"
    );
}

#[test]
fn authored_articulation_drives_midi_keyswitches_with_empty_builtin_params() {
    let source = r#"
maac 1;
project song {
  score = [0q, 12q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &vln:out;
  tail = 0.1s;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node vln {
  type = "core.sine/1";
  params = { attack = 40ms; release = 100ms; level = 0.2; };
  articulation pizz {}
  articulation spiccato { params = { attack = 5ms; release = 40ms; }; }
}
track t_vln { target = &vln:events; }
pattern phrase {
  length = 4q;
  note n1 { at = 0q; dur = 2q; pitch = E4; velocity = 0.7; }
}
place p_long  { pattern = &phrase; track = &t_vln; at = 0q; }
place p_pizz  { pattern = &phrase; track = &t_vln; at = 4q; articulation = "pizz"; }
place p_spicc { pattern = &phrase; track = &t_vln; at = 8q; articulation = "spiccato"; }
"#;

    let bundle = SourceBundle::new("main.maac", source);
    let limits = PlanLimits::song();
    let plan = compile_bundle_artifact_with_limits(&bundle, &limits).expect("compile");

    let mut bindings = BTreeMap::new();
    bindings.insert(
        "vln".to_owned(),
        TrackArticulationBinding::auto("bbcso_strings"),
    );
    let smf = export_plan_to_midi(
        &plan,
        &limits,
        &MidiExportOptions {
            title: "artic_test".into(),
            articulation_bindings: bindings,
            source_labels: SourceLabelIndex::from_source(source),
            ..Default::default()
        },
    )
    .expect("export midi");

    assert_eq!(
        smf.keyswitch_count, 3,
        "expected Long(0) -> Pizzicato(2) -> Spiccato(1) keyswitches, got {smf:?}"
    );
    assert_eq!(smf.tracks.len(), 1);
    assert_eq!(smf.tracks[0].keyswitch_count, 3);
}

#[test]
fn articulation_validation_errors() {
    let base = r#"
maac 1;
project song {
  score = [0q, 8q];
  rate = 48000Hz;
  tempo = &t;
  meter = &m;
  output = &vln:out;
  tail = 0.1s;
}
tempo t { points = [(0q, 120bpm, step)]; }
meter m { points = [(0q, 4, 4)]; }
node vln {
  type = "core.sine/1";
  params = { attack = 40ms; release = 100ms; level = 0.2; };
  articulation spiccato { params = { attack = 5ms; }; }
  articulation tremolo { params = { attack = 15ms; }; }
}
track t_vln { target = &vln:events; }
pattern p { length = 4q; note n { at = 0q; dur = 2q; pitch = A4; velocity = 0.7; } }
"#;

    // 1. Unknown articulation name -> E_REFERENCE
    let bad_name = format!(
        "{base}place a {{ pattern = &p; track = &t_vln; at = 0q; articulation = \"spicato\"; }}\n"
    );
    let err = check_bundle_artifact_with_limits(
        &SourceBundle::new("main.maac", &bad_name),
        &PlanLimits::song(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code.as_str() == "E_REFERENCE"),
        "expected E_REFERENCE, got {err:?}"
    );

    // 2. Overlapping conflicting articulations on the same node -> E_AUTOMATION_WRITER
    let overlap = format!(
        "{base}place a {{ pattern = &p; track = &t_vln; at = 0q; articulation = \"spiccato\"; }}\nplace b {{ pattern = &p; track = &t_vln; at = 2q; articulation = \"tremolo\"; }}\n"
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle::new("main.maac", &overlap),
        &PlanLimits::song(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code.as_str() == "E_AUTOMATION_WRITER"),
        "expected E_AUTOMATION_WRITER for overlapping conflicting articulations, got {err:?}"
    );

    // 3. Manual automation overlapping same parameter as articulation -> E_AUTOMATION_WRITER
    let manual_conflict = format!(
        "{base}curve c {{ clock = score; points = [(0q, 20ms, step), (4q, 30ms, step)]; }}\nautomation auto_atk {{ target = &vln.params.attack; curve = &c; at = 0q; }}\nplace a {{ pattern = &p; track = &t_vln; at = 0q; articulation = \"spiccato\"; }}\n"
    );
    let err = compile_bundle_artifact_with_limits(
        &SourceBundle::new("main.maac", &manual_conflict),
        &PlanLimits::song(),
    )
    .unwrap_err();
    assert!(
        err.iter().any(|d| d.code.as_str() == "E_AUTOMATION_WRITER"),
        "expected E_AUTOMATION_WRITER for manual automation conflict, got {err:?}"
    );
}
