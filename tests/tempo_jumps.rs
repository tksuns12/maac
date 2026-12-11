//! F64: instant tempo jump right after a linear ramp endpoint.

use maac::compiler::compile_bundle_artifact;
use maac::midi_export::{export_plan_to_midi, MidiExportOptions};
use maac::music::{TempoPoint, TempoShape};
use maac::plan::PlanLimits;
use maac::tempo::RampTempoMap;
use maac::{
    check_bundle_artifact, render_artifact, DiagnosticCode, PlanArtifact, Rational, SourceBundle,
};

fn q(n: i64, d: i64) -> Rational {
    Rational::new(n.into(), d.into())
}

fn song(tempo_points: &str, score_end_q: &str) -> String {
    format!(
        r#"maac 1;
project p {{ score = [0q, {score_end_q}]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &s:out; tail = 0s; }}
tempo clock {{ points = [{tempo_points}]; }}
meter metre {{ points = [(0q, 4, 4)]; }}
node s {{ type = "core.sine/1"; params = {{ attack = 1ms; release = 10ms; level = 0.25; }}; }}
pattern line {{ length = {score_end_q};
  note n1 {{ at = 0q; dur = 2q; pitch = A4; }}
  note n2 {{ at = 4q; dur = 2q; pitch = C5; }}
}}
track t {{ target = &s:events; }}
place play {{ pattern = &line; track = &t; at = 0q; }}
"#
    )
}

#[test]
fn linear_ramp_can_jump_immediately_to_new_step_or_ramp_tempo() {
    // 0q..4q: linear ramp 60 -> 120 bpm.
    // Exact integral: 60 / ((120 - 60)/4) * ln(120/60) = 4 * ln(2) ~= 2.7725887222 s.
    // 4q..8q: instant jump to 240 bpm step -> 4 * 60 / 240 = 1.0 s.
    // Total = 4 * ln(2) + 1.0 ~= 3.7725887222 s.
    let map = RampTempoMap::new(vec![
        TempoPoint::new(q(0, 1), q(60, 1), TempoShape::Linear),
        TempoPoint::new(q(4, 1), q(120, 1), TempoShape::Step),
        TempoPoint::new(q(4, 1), q(240, 1), TempoShape::Step),
    ])
    .expect("valid ramp-to-jump map");

    let t4 = map
        .seconds_at(&q(4, 1))
        .unwrap()
        .approximate_seconds()
        .unwrap();
    let expected_t4 = 4.0 * 2.0_f64.ln();
    assert!(
        (t4 - expected_t4).abs() < 1e-12,
        "t4={t4} expected={expected_t4}"
    );

    let t8 = map
        .seconds_at(&q(8, 1))
        .unwrap()
        .approximate_seconds()
        .unwrap();
    let expected_t8 = expected_t4 + 1.0;
    assert!(
        (t8 - expected_t8).abs() < 1e-12,
        "t8={t8} expected={expected_t8}"
    );

    // Right-handed ownership at 4q: 4q..5q runs at 240 bpm -> exact 1/4 second.
    let dt = map
        .seconds_between(&q(4, 1), &q(5, 1))
        .unwrap()
        .as_rational()
        .cloned()
        .expect("step segment is exact rational");
    assert_eq!(dt, q(1, 4));

    // Chained ramp -> jump -> ramp (Sanjo jinyangjo -> jungmori style).
    let src = song(
        "(0q, 60bpm, linear), (4q, 120bpm, step), (4q, 180bpm, linear), (8q, 240bpm, step)",
        "8q",
    );
    let bundle = SourceBundle::new("main.maac", src);
    check_bundle_artifact(&bundle).expect("check passes");
    let plan = compile_bundle_artifact(&bundle).expect("compile passes");
    // Plan JSON round-trip reloads cleanly.
    let bytes = plan.to_json().expect("serialize plan");
    let reloaded = PlanArtifact::from_json(&bytes).expect("reload plan");
    let expected_total = 4.0 * 2.0_f64.ln() + (4.0 * 60.0 / 60.0) * (240.0_f64 / 180.0).ln();
    let expected_frames = (expected_total * 48000.0).ceil() as u64;
    assert_eq!(reloaded.output().total_frames, expected_frames);

    // Renders deterministically and exports clean MIDI.
    let mut rendered = 0u64;
    render_artifact(&reloaded, |_| {
        rendered += 1;
        Ok(())
    })
    .expect("render passes");
    assert_eq!(rendered, expected_frames);

    let midi = export_plan_to_midi(
        &reloaded,
        &PlanLimits::default(),
        &MidiExportOptions::default(),
    )
    .expect("midi export passes");
    assert!(midi.note_count == 2);
    assert!(midi.tempo_changes >= 2);
}

#[test]
fn score_clock_delay_and_automation_handle_tempo_jumps() {
    let src = r#"maac 1;
project p { score = [0q, 8q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &echo:out; tail = 0.1s; }
tempo clock { points = [(0q, 60bpm, linear), (4q, 120bpm, step), (4q, 180bpm, linear), (8q, 240bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
effect beat_echo { channels = 1;
  shared main { channels = 1; output = &d:out;
    node d { type = "synth.delay/1"; config = { channels = 1; clock = score; max = 1s; }; }
    connect c1 { from = &input:out; to = &d:in; }
  }
  control time { target = &main.d.params.time; default = 1/2q; }
}
node s { type = "core.sine/1"; params = { attack = 1ms; release = 10ms; level = 0.3; }; }
node echo { effect = &beat_echo; }
connect c2 { from = &s:out; to = &echo:in; }
curve swell { clock = score; points = [(0q, 0.2, linear), (8q, 0.5, step)]; }
automation a { target = &s.params.level; curve = &swell; at = 0q; }
pattern line { length = 8q;
  note n1 { at = 0q; dur = 2q; pitch = A4; }
  note n2 { at = 4q; dur = 2q; pitch = E5; }
}
track t { target = &s:events; }
place play { pattern = &line; track = &t; at = 0q; }
"#;
    let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", src))
        .expect("delay + score automation across tempo jump compiles");
    let mut peak = 0.0_f64;
    render_artifact(&plan, |frame| {
        peak = peak.max(frame[0].abs());
        Ok(())
    })
    .expect("renders cleanly");
    assert!(peak > 0.05);
}

#[test]
fn malformed_duplicate_tempo_points_are_rejected() {
    let bad_cases = [
        // Duplicate at start
        "(0q, 60bpm, step), (0q, 90bpm, step)",
        // Duplicate after a step segment (no incoming linear ramp)
        "(0q, 60bpm, step), (4q, 120bpm, step), (4q, 90bpm, step)",
        // Landing point itself uses linear shape instead of step
        "(0q, 60bpm, linear), (4q, 120bpm, linear), (4q, 90bpm, step)",
        // Redundant jump to the same BPM
        "(0q, 60bpm, linear), (4q, 120bpm, step), (4q, 120bpm, step)",
        // Three points at the same position
        "(0q, 60bpm, linear), (4q, 120bpm, step), (4q, 90bpm, step), (4q, 100bpm, step)",
        // Decreasing position
        "(0q, 60bpm, linear), (4q, 120bpm, step), (3q, 90bpm, step)",
    ];
    for pts in bad_cases {
        let src = song(pts, "8q");
        let err = check_bundle_artifact(&SourceBundle::new("main.maac", src))
            .expect_err(&format!("expected E_TEMPO for: {pts}"));
        assert!(
            err.iter().any(|d| d.code == DiagnosticCode::Tempo),
            "expected E_TEMPO for {pts}, got: {err}"
        );
    }
}
