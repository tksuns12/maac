//! F39: `velocity_ramp = (from, to)` on `place` and `use` for crescendo /
//! decrescendo across repetitions and phrase spans, with exact rational
//! scaling, identity-preserving execution hashes, and `materialize-instance`
//! compatibility.

use maac::compiler::compile_bundle_artifact;
use maac::editing::{FoundationEditContext, SourceDocument};
use maac::plan::{EventKind, PlanLimits};
use maac::production_identity::execution_identity;
use maac::{check_bundle_artifact, parse, DiagnosticCode, Rational, SourceBundle};

fn q(n: i64, d: i64) -> Rational {
    Rational::new(n.into(), d.into())
}

fn velocities_of(source: &str) -> Vec<(Rational, Rational)> {
    let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", source))
        .unwrap_or_else(|e| panic!("compile failed: {e}"));
    let end = plan.output().score_end_q.clone();
    let events = plan
        .query_events_score_window_with_limits(&q(0, 1), &end, &PlanLimits::default())
        .unwrap();
    let mut out = Vec::new();
    for ev in events {
        match ev.kind {
            EventKind::Note { velocity, .. } | EventKind::Hit { velocity, .. } => {
                out.push((ev.score_on_q, velocity));
            }
            _ => {}
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

const HEADER: &str = r#"maac 1;
project p { score = [0q, 16q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &s:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node s { type = "core.sine/1"; params = { attack = 1ms; release = 10ms; level = 0.2; }; }
track t { target = &s:events; }
"#;

#[test]
fn place_velocity_ramp_crescendos_across_repetitions_in_exact_rationals() {
    let src = format!(
        r#"{HEADER}
pattern roll {{
  length = 1q;
  note n1 {{ at = 0q; dur = 1/2q; pitch = C4; velocity = 4/5; }}
}}
place cresc {{
  pattern = &roll;
  track = &t;
  at = 0q;
  count = 4;
  velocity_ramp = (1/4, 1);
}}
"#
    );
    // Span is [0q, 4q). Onsets at 0, 1, 2, 3 -> u = 0, 1/4, 1/2, 3/4.
    // Factors = 1/4 + (3/4)*u = 1/4, 7/16, 5/8, 13/16.
    // Base velocity 4/5 * factor = 1/5, 7/20, 1/2, 13/20.
    assert_eq!(
        velocities_of(&src),
        vec![
            (q(0, 1), q(1, 5)),
            (q(1, 1), q(7, 20)),
            (q(2, 1), q(1, 2)),
            (q(3, 1), q(13, 20)),
        ]
    );
}

#[test]
fn use_velocity_ramp_decrescendos_and_clamps_above_one() {
    let src = format!(
        r#"{HEADER}
pattern hit1 {{
  length = 1q;
  note n1 {{ at = 0q; dur = 1/2q; pitch = D4; velocity = 4/5; }}
}}
pattern outer {{
  length = 4q;
  use decr {{
    pattern = &hit1;
    at = 0q;
    count = 4;
    velocity_ramp = (2, 1/2);
  }}
}}
place play {{ pattern = &outer; track = &t; at = 4q; }}
"#
    );
    // Span is [4q, 8q). Onsets at 4, 5, 6, 7 -> u = 0, 1/4, 1/2, 3/4.
    // Factors = 2 - (3/2)*u = 2, 13/8, 5/4, 7/8.
    // Unclamped: 8/5 -> 1, 13/10 -> 1, 1 -> 1, 7/10 -> 7/10.
    assert_eq!(
        velocities_of(&src),
        vec![
            (q(4, 1), q(1, 1)),
            (q(5, 1), q(1, 1)),
            (q(6, 1), q(1, 1)),
            (q(7, 1), q(7, 10)),
        ]
    );
}

#[test]
fn identity_velocity_ramp_preserves_execution_hash() {
    let without = format!(
        r#"{HEADER}
pattern pat {{ length = 2q; note n1 {{ at = 0q; dur = 1q; pitch = C4; velocity = 7/10; }} }}
place p1 {{ pattern = &pat; track = &t; at = 0q; count = 2; }}
"#
    );
    let with_identity = format!(
        r#"{HEADER}
pattern pat {{ length = 2q; note n1 {{ at = 0q; dur = 1q; pitch = C4; velocity = 7/10; }} }}
place p1 {{ pattern = &pat; track = &t; at = 0q; count = 2; velocity_ramp = (1, 1); }}
"#
    );
    let h1 = execution_identity(&parse(&without).unwrap())
        .unwrap()
        .execution_hash;
    let h2 = execution_identity(&parse(&with_identity).unwrap())
        .unwrap()
        .execution_hash;
    assert_eq!(h1, h2);
}

#[test]
fn rejects_invalid_velocity_ramp_units_and_ranges() {
    let with_unit = format!(
        r#"{HEADER}
pattern pat {{ length = 1q; note n1 {{ at = 0q; dur = 1/2q; pitch = C4; velocity = 7/10; }} }}
place p1 {{ pattern = &pat; track = &t; at = 0q; velocity_ramp = (1q, 2q); }}
"#
    );
    let diags = check_bundle_artifact(&SourceBundle::new("main.maac", with_unit)).unwrap_err();
    assert!(diags.iter().any(|d| d.code == DiagnosticCode::Unit));

    let out_of_range = format!(
        r#"{HEADER}
pattern pat {{ length = 1q; note n1 {{ at = 0q; dur = 1/2q; pitch = C4; velocity = 7/10; }} }}
place p1 {{ pattern = &pat; track = &t; at = 0q; velocity_ramp = (-1/2, 1); }}
"#
    );
    let diags = check_bundle_artifact(&SourceBundle::new("main.maac", out_of_range)).unwrap_err();
    assert!(diags.iter().any(|d| d.code == DiagnosticCode::Range));
}

#[test]
fn materialize_instance_preserves_place_and_use_velocity_ramps() {
    let src = format!(
        r#"{HEADER}
pattern cell {{ length = 1q; note n1 {{ at = 0q; dur = 1/2q; pitch = E4; velocity = 4/5; }} }}
pattern block {{
  length = 4q;
  use inner {{ pattern = &cell; at = 0q; count = 4; velocity_ramp = (1/4, 1); }}
}}
place p1 {{ pattern = &block; track = &t; at = 0q; count = 2; velocity_ramp = (1/2, 1); }}
"#
    );
    let before = velocities_of(&src);
    let mut doc = SourceDocument::parse(&src).expect("parse source");
    let ctx = FoundationEditContext;
    let mat = ctx
        .prepare_materialize_instance(doc.authored(), "p1", "p1_mat")
        .expect("prepare materialize");
    doc.apply(&mat.transaction, &ctx)
        .expect("apply materialize");
    let after = velocities_of(doc.source());
    assert_eq!(before, after);
}
