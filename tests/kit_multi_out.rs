//! F69: drum kit per-piece parallel output ports (`&drums:<piece_id>`).

use maac::analyze::{analyze_artifact, AnalyzeOptions};
use maac::compiler::compile_bundle_artifact;
use maac::dsp::{DspEngine, RenderSpan};
use maac::plan::{PlanLimits, PortRef};
use maac::{render_artifact, DiagnosticCode, PlanArtifact, SourceBundle};

fn plan(source: &str) -> PlanArtifact {
    compile_bundle_artifact(&SourceBundle::new("main.maac", source))
        .unwrap_or_else(|e| panic!("expected compile success:\n{e}"))
}

fn samples(plan: &PlanArtifact) -> Vec<f64> {
    let mut out = Vec::new();
    render_artifact(plan, |frame| {
        out.extend_from_slice(frame);
        Ok(())
    })
    .expect("renders");
    out
}

fn bits(samples: &[f64]) -> Vec<u64> {
    samples.iter().map(|s| s.to_bits()).collect()
}

fn error_codes(source: &str) -> Vec<DiagnosticCode> {
    compile_bundle_artifact(&SourceBundle::new("main.maac", source))
        .expect_err("expected compile failure")
        .iter()
        .map(|d| d.code)
        .collect()
}

#[test]
fn kit_piece_outputs_are_isolated_and_preserve_out_bit_identity() {
    // Beat at 120 bpm (1q = 0.5 s = 24000 frames at 48 kHz):
    // kick at 0q, hat at 1/2q, snare at 2q.
    let base = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &drums:out; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node drums { instrument = &studio.drums; }
pattern beat {
  length = 4q;
  hit k1 { at = 0q; key = "kick"; velocity = 0.9; }
  hit h1 { at = 1/2q; key = "hat"; velocity = 0.7; }
  hit s1 { at = 2q; key = "snare"; velocity = 0.85; }
}
track t { target = &drums:events; }
place main { pattern = &beat; track = &t; at = 0q; }
"#;

    let parallel_send = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &mix:out; tail = 0s; requires = ["maac.production/1"]; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node drums { instrument = &studio.drums; }
node rev { type = "fx.reverb/1"; config = { channels = 2; }; params = { decay = 1.5s; mix = 1.0; }; }
node wet_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 0.4; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect c_dry { from = &drums:out; to = &mix:in; }
connect c_snare_tap { from = &drums:snare; to = &rev:in; }
connect c_wet { from = &rev:out; to = &wet_gain:in; }
connect c_wet_mix { from = &wet_gain:out; to = &mix:in; }
pattern beat {
  length = 4q;
  hit k1 { at = 0q; key = "kick"; velocity = 0.9; }
  hit h1 { at = 1/2q; key = "hat"; velocity = 0.7; }
  hit s1 { at = 2q; key = "snare"; velocity = 0.85; }
}
track t { target = &drums:events; }
place main { pattern = &beat; track = &t; at = 0q; }
"#;

    let base_plan = plan(base);
    let send_plan = plan(parallel_send);

    let base_out = samples(&base_plan);

    // Capture :out, :snare, :kick, :hat, and :mix:out in one render of the parallel-send graph.
    let mut engine = DspEngine::new_artifact(&send_plan).expect("engine");
    let ports = vec![
        PortRef::new("drums", "out").unwrap(),
        PortRef::new("drums", "snare").unwrap(),
        PortRef::new("drums", "kick").unwrap(),
        PortRef::new("drums", "hat").unwrap(),
        PortRef::new("mix", "out").unwrap(),
    ];
    let mut captured: Vec<Vec<f64>> = vec![Vec::new(); ports.len()];
    engine
        .render_ports(&ports, |outputs| {
            for (buf, frame) in captured.iter_mut().zip(outputs) {
                buf.extend_from_slice(frame);
            }
            Ok(())
        })
        .expect("render_ports");

    // 1. :out is bit-for-bit identical whether or not piece taps are wired.
    assert_eq!(bits(&base_out), bits(&captured[0]));

    // 2. Before snare onset at 2q (frame 48000 = sample index 96000), :snare is strictly 0.0
    //    and the mix with snare reverb is bit-identical to the dry kit output!
    let snare_onset_sample = 48_000 * 2;
    assert!(
        captured[1][..snare_onset_sample].iter().all(|s| *s == 0.0),
        "snare tap must be exact zero before snare onset"
    );
    assert!(
        captured[1][snare_onset_sample..]
            .iter()
            .any(|s| s.abs() > 1e-4),
        "snare tap must be audible at snare onset"
    );
    assert_eq!(
        bits(&base_out[..snare_onset_sample]),
        bits(&captured[4][..snare_onset_sample]),
        "mix before snare onset must be untouched by snare-only reverb"
    );
    assert_ne!(
        bits(&base_out[snare_onset_sample..]),
        bits(&captured[4][snare_onset_sample..]),
        "mix after snare onset must include snare reverb"
    );

    // 3. Summing the three active piece outputs in piece order (kick, snare, hat) matches :out bit-for-bit.
    let manual_sum: Vec<f64> = (0..base_out.len())
        .map(|i| captured[2][i] + captured[1][i] + captured[3][i])
        .collect();
    assert_eq!(bits(&base_out), bits(&manual_sum));
}

#[test]
fn kit_kick_port_drives_sidechain_compressor_directly() {
    // Kick hits at 0q, snare hits at 2q; a steady pad is sidechained strictly from &drums:kick.
    let source = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &duck:out; tail = 0s; requires = ["maac.production/1"]; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node drums { instrument = &studio.drums; }
node pad { instrument = &studio.pad; }
node duck {
  type = "fx.compressor/1";
  config = { channels = 2; detector = external; sidechain_channels = 2; };
  params = { threshold = -30dB; ratio = 12; knee = 0dB; attack = 2ms; release = 40ms; makeup = 0dB; };
}
connect c_pad { from = &pad:out; to = &duck:in; }
connect c_sc { from = &drums:kick; to = &duck:sidechain; }
pattern beat {
  length = 4q;
  hit k1 { at = 0q; key = "kick"; velocity = 1.0; }
  hit s1 { at = 2q; key = "snare"; velocity = 1.0; }
}
pattern drone {
  length = 4q;
  note n1 { at = 0q; dur = 4q; pitch = C4; velocity = 0.8; }
}
track td { target = &drums:events; }
track tp { target = &pad:events; }
place pd { pattern = &beat; track = &td; at = 0q; }
place pp { pattern = &drone; track = &tp; at = 0q; }
"#;

    let artifact = plan(source);
    let mut engine = DspEngine::new_artifact(&artifact).expect("engine");
    let ports = vec![
        PortRef::new("pad", "out").unwrap(),
        PortRef::new("duck", "out").unwrap(),
    ];
    let mut pad_kick_e = 0.0_f64;
    let mut duck_kick_e = 0.0_f64;
    let mut pad_snare_e = 0.0_f64;
    let mut duck_snare_e = 0.0_f64;
    let mut frame = 0u64;
    engine
        .render_ports(&ports, |outputs| {
            let p = outputs[0][0] * outputs[0][0] + outputs[0][1] * outputs[0][1];
            let d = outputs[1][0] * outputs[1][0] + outputs[1][1] * outputs[1][1];
            // Kick window: 10..100ms (480..4800 frames) after pad has started.
            if (480..4_800).contains(&frame) {
                pad_kick_e += p;
                duck_kick_e += d;
            }
            // Snare window: 2q = 1.0s..1.1s (48000..52800 frames), long after kick release.
            if (48_000..52_800).contains(&frame) {
                pad_snare_e += p;
                duck_snare_e += d;
            }
            frame += 1;
            Ok(())
        })
        .expect("render_ports");

    assert!(
        pad_kick_e > 1e-6 && pad_snare_e > 1e-6,
        "pad must be audible"
    );
    let kick_ratio = duck_kick_e / pad_kick_e;
    let snare_ratio = duck_snare_e / pad_snare_e;
    assert!(
        kick_ratio < 0.5,
        "expected strong sidechain ducking on kick, energy ratio was {kick_ratio}"
    );
    assert!(
        (snare_ratio - 1.0).abs() < 1e-4,
        "snare must not trigger kick-only sidechain, energy ratio was {snare_ratio}"
    );
}

#[test]
fn kit_piece_as_project_output_survives_json_checkpoints_chunks_and_analyze() {
    let source = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &drums:snare; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node drums { instrument = &studio.drums; }
pattern beat {
  length = 4q;
  hit k1 { at = 0q; key = "kick"; velocity = 0.9; }
  hit s1 { at = 1q; key = "snare"; velocity = 0.9; }
}
track t { target = &drums:events; }
place main { pattern = &beat; track = &t; at = 0q; }
"#;

    let artifact = plan(source);
    let json = artifact.to_json().expect("to_json");
    let reloaded = PlanArtifact::from_json(&json).expect("from_json");

    let reference = samples(&reloaded);
    assert!(reference[..24_000 * 2].iter().all(|s| *s == 0.0));
    assert!(reference[24_000 * 2..].iter().any(|s| s.abs() > 1e-4));

    // Checkpoints + restore produce bit-identical output.
    let mut engine = DspEngine::new_artifact(&reloaded).expect("engine");
    let mut full = Vec::new();
    let checkpoints = engine
        .render_with_checkpoints(12_000, |frame| {
            full.extend_from_slice(frame);
            Ok(())
        })
        .expect("render_with_checkpoints");
    assert_eq!(bits(&reference), bits(&full));
    let cp = checkpoints
        .iter()
        .find(|c| c.frame() == 24_000)
        .expect("checkpoint at 24000");
    let mut resumed_engine = DspEngine::new_artifact(&reloaded).expect("resumed engine");
    resumed_engine.restore_from(cp).expect("restore");
    let mut tail = Vec::new();
    resumed_engine
        .render_span(
            RenderSpan {
                start: 24_000,
                end: reloaded.output().total_frames,
            },
            |frame| {
                tail.extend_from_slice(frame);
                Ok(())
            },
        )
        .expect("render_span");
    assert_eq!(bits(&reference[24_000 * 2..]), bits(&tail));

    // Chunked rendering also produces bit-identical output.
    let mut chunk_engine = DspEngine::new_artifact(&reloaded).expect("chunk engine");
    let mut chunked = Vec::new();
    let total = reloaded.output().total_frames;
    for start in (0..total).step_by(8_000) {
        let end = (start + 8_000).min(total);
        chunk_engine
            .render_chunk(RenderSpan { start, end }, |frame| {
                chunked.extend_from_slice(frame);
                Ok(())
            })
            .expect("render_chunk");
    }
    assert_eq!(bits(&reference), bits(&chunked));

    // Split-out graph (no :out connected at all) analyzes cleanly with zero false silent_note findings.
    let split = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &mix:out; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node drums { instrument = &studio.drums; }
node k_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1.0; }; }
node s_gain { type = "core.gain/1"; config = { channels = 2; }; params = { gain = 1.0; }; }
node mix { type = "core.sum/1"; config = { channels = 2; }; }
connect c1 { from = &drums:kick; to = &k_gain:in; }
connect c2 { from = &drums:snare; to = &s_gain:in; }
connect c3 { from = &k_gain:out; to = &mix:in; }
connect c4 { from = &s_gain:out; to = &mix:in; }
pattern beat {
  length = 4q;
  hit k1 { at = 0q; key = "kick"; velocity = 0.9; }
  hit s1 { at = 2q; key = "snare"; velocity = 0.9; }
}
track t { target = &drums:events; }
place main { pattern = &beat; track = &t; at = 0q; }
"#;
    let split_plan = plan(split);
    let report = analyze_artifact(
        &split_plan,
        None,
        &AnalyzeOptions::default(),
        &PlanLimits::default(),
    )
    .expect("analyze split kit");
    let silent_notes: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.kind == "silent_note")
        .collect();
    assert!(
        silent_notes.is_empty(),
        "split-out kit hits must not produce false silent_note findings: {silent_notes:?}"
    );
}

#[test]
fn kit_piece_port_validation_and_reserved_names() {
    let unknown_port = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &drums:cowbell; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import studio { builtin = "std/studio/1.2.0"; }
node drums { instrument = &studio.drums; }
"#;
    assert!(error_codes(unknown_port).contains(&DiagnosticCode::Reference));

    let reserved_out = r#"maac 1;
project p { score = [0q, 4q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &drums:out; tail = 0s; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
import basic { builtin = "std/basic/1.0.0"; }
instrument bad_kit {
  channels = 2;
  piece out { instrument = &basic.kick; key = "kick"; gate = 100ms; }
}
node drums { instrument = &bad_kit; }
"#;
    assert!(error_codes(reserved_out).contains(&DiagnosticCode::Range));

    let reserved_events = reserved_out.replace("piece out {", "piece events {");
    assert!(error_codes(&reserved_events).contains(&DiagnosticCode::Range));

    // Built-in catalog exposes piece port names.
    let catalog = maac::stdlib::catalog_for("std/studio/1.2.0").expect("studio 1.2.0");
    let drums = catalog
        .kits
        .iter()
        .find(|k| k.name == "drums")
        .expect("drums kit");
    let ports: Vec<&str> = drums.pieces.iter().map(|p| p.port.as_str()).collect();
    assert_eq!(
        ports,
        vec!["clap", "crash", "hat", "high_tom", "kick", "low_tom", "open_hat", "snare"]
    );
}
