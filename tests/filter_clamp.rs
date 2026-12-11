//! F59: opt-in `config.clamp = true` on `synth.onepole/1`, `synth.highpass/1`,
//! and `synth.svf/1` clamps modulated cutoff to `[1 Hz, 0.495 * rate]` without
//! changing default `E_NONFINITE` behavior or execution hashes.

use maac::compiler::compile_bundle_artifact;
use maac::production_identity::execution_identity;
use maac::{parse, render_artifact, SourceBundle};

fn render_bits(source: &str) -> Result<Vec<u64>, String> {
    let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", source))
        .map_err(|e| e.to_string())?;
    let mut bits = Vec::new();
    render_artifact(&plan, |frame| {
        bits.push(frame[0].to_bits());
        Ok(())
    })
    .map_err(|e| format!("{e:?}"))?;
    Ok(bits)
}

fn swept_filter(filter_node: &str, depth_hz: &str) -> String {
    format!(
        r#"maac 1;
project p {{ score = [0q, 1q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &sound:out; tail = 0.05s; }}
tempo clock {{ points = [(0q, 120bpm, step)]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
instrument swept {{ channels = 1;
  voice v {{ channels = 1; amplitude = &amp; output = &tone:out;
    node amp {{ type = "synth.adsr/1"; params = {{ sustain = 1; release = 20ms; }}; }}
    node osc {{ type = "synth.saw/1"; }}
    node sweep {{ type = "synth.lfo/1"; params = {{ frequency = 6Hz; }}; }}
    {filter_node}
    connect osc_tone {{ from = &osc:out; to = &tone:in; }}
    modulate swing {{ from = &sweep:out; to = &tone.params.cutoff; depth = {depth_hz}; }}
  }}
}}
node sound {{ instrument = &swept; }}
pattern line {{ length = 1q;
  note low {{ at = 0q; dur = 1/2q; pitch = C2; velocity = 0.8; }}
  note high {{ at = 1/2q; dur = 1/2q; pitch = C6; velocity = 0.8; }}
}}
track t {{ target = &sound:events; }}
place play {{ pattern = &line; track = &t; at = 0q; }}
"#
    )
}

#[test]
fn clamp_true_prevents_nonfinite_below_zero_and_above_nyquist() {
    for (name, node_no_clamp, node_clamp, depth) in [
        (
            "svf_lowpass_subzero",
            r#"node tone { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; }; params = { cutoff = 800Hz; ratio = 1; }; }"#,
            r#"node tone { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; clamp = true; }; params = { cutoff = 800Hz; ratio = 1; }; }"#,
            "-2000Hz",
        ),
        (
            "svf_bandpass_nyquist",
            r#"node tone { type = "synth.svf/1"; config = { channels = 1; mode = bandpass; }; params = { cutoff = 18000Hz; ratio = 4; }; }"#,
            r#"node tone { type = "synth.svf/1"; config = { channels = 1; mode = bandpass; clamp = true; }; params = { cutoff = 18000Hz; ratio = 4; }; }"#,
            "12000Hz",
        ),
        (
            "onepole_subzero_and_nyquist",
            r#"node tone { type = "synth.onepole/1"; config = { channels = 1; }; params = { cutoff = 1000Hz; }; }"#,
            r#"node tone { type = "synth.onepole/1"; config = { channels = 1; clamp = true; }; params = { cutoff = 1000Hz; }; }"#,
            "30000Hz",
        ),
        (
            "highpass_subzero_and_nyquist",
            r#"node tone { type = "synth.highpass/1"; config = { channels = 1; }; params = { cutoff = 1000Hz; }; }"#,
            r#"node tone { type = "synth.highpass/1"; config = { channels = 1; clamp = true; }; params = { cutoff = 1000Hz; }; }"#,
            "-2000Hz",
        ),
    ] {
        // Default (clamp omitted) still fails on out-of-range modulated cutoff.
        assert!(
            render_bits(&swept_filter(node_no_clamp, depth)).is_err(),
            "{name}: default without clamp should fail"
        );
        // With clamp = true, rendering succeeds cleanly and produces finite audio.
        let clamped = render_bits(&swept_filter(node_clamp, depth))
            .unwrap_or_else(|e| panic!("{name}: clamp = true failed: {e}"));
        assert!(clamped.len() > 20_000, "{name}: rendered frames");
        assert!(
            clamped.iter().any(|&b| f64::from_bits(b).abs() > 1e-4),
            "{name}: expected non-silent clamped output"
        );
    }
}

#[test]
fn clamp_false_omits_wire_field_and_preserves_execution_hash() {
    let omitted = swept_filter(
        r#"node tone { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; }; params = { cutoff = 1200Hz; }; }"#,
        "400Hz",
    );
    let explicit_false = swept_filter(
        r#"node tone { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; clamp = false; }; params = { cutoff = 1200Hz; }; }"#,
        "400Hz",
    );
    let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", &explicit_false)).unwrap();
    let json = String::from_utf8(plan.to_json().unwrap()).unwrap();
    assert!(
        !json.contains("\"clamp\""),
        "default clamp=false must omit wire field"
    );

    let doc_omitted = parse(&omitted).unwrap();
    let doc_false = parse(&explicit_false).unwrap();
    let id_omitted = execution_identity(&doc_omitted).unwrap();
    let id_false = execution_identity(&doc_false).unwrap();
    assert_eq!(
        id_omitted.execution_hash, id_false.execution_hash,
        "explicit clamp = false must share execution hash with omitted clamp"
    );
    assert_eq!(
        id_omitted.normalized_source_json,
        id_false.normalized_source_json
    );
    assert_eq!(
        render_bits(&omitted).unwrap(),
        render_bits(&explicit_false).unwrap()
    );
}

#[test]
fn svf_key_tracking_survives_negative_modulated_cutoff_before_clamping() {
    // At C5 (~523.25 Hz), ratio = 4 gives 2093 Hz; base cutoff 200 Hz + mod -1000 Hz = -800 Hz,
    // so effective cutoff is 2093 - 800 = 1293 Hz (brighter than 1 Hz floor!).
    // Compare against explicit fixed effective cutoff with clamp = true at ratio = 0, cutoff = 1Hz.
    let src_tracked = r#"maac 1;
project p { score = [0q, 1/2q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &sound:out; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
instrument tracked { channels = 1;
  voice v { channels = 1; amplitude = &amp; output = &tone:out;
    node amp { type = "synth.adsr/1"; params = { sustain = 1; release = 10ms; }; }
    node osc { type = "synth.saw/1"; }
    node env { type = "synth.adsr/1"; params = { sustain = 1; release = 10ms; }; }
    node tone { type = "synth.svf/1"; config = { channels = 1; mode = lowpass; clamp = true; }; params = { cutoff = 200Hz; ratio = 4; }; }
    connect c1 { from = &osc:out; to = &tone:in; }
    modulate m1 { from = &env:out; to = &tone.params.cutoff; depth = -1000Hz; }
  }
}
node sound { instrument = &tracked; }
pattern line { length = 1/2q; note n1 { at = 0q; dur = 1/2q; pitch = C5; velocity = 0.8; } }
track t { target = &sound:events; }
place play { pattern = &line; track = &t; at = 0q; }
"#;
    let src_expected = src_tracked
        .replace(
            "cutoff = 200Hz; ratio = 4;",
            "cutoff = 1293.004522414852Hz; ratio = 0;",
        )
        .replace("depth = -1000Hz;", "depth = 0Hz;");
    let tracked_bits = render_bits(src_tracked).unwrap();
    let expected_bits = render_bits(&src_expected).unwrap();
    let max_diff = tracked_bits
        .iter()
        .zip(&expected_bits)
        .map(|(&a, &b)| (f64::from_bits(a) - f64::from_bits(b)).abs())
        .fold(0.0_f64, f64::max);
    assert!(
        max_diff < 1e-4,
        "key tracking should offset negative modulated cutoff before clamp, max_diff={max_diff}"
    );
}
