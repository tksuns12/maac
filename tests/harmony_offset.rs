//! F36 & F54: `harmony_offset` on `use`/`place` (entering mid-harmony) and
//! on `chord` leaves (anticipation / suspension).

use maac::compiler::compile_bundle_artifact;
use maac::editing::{
    apply_transaction, AuthoredDocument, FoundationEditContext, Operation, SourceDocument,
    Transaction,
};
use maac::plan::{EventKind, PlanLimits};
use maac::production_identity::execution_identity;
use maac::{check_bundle_artifact, parse, DiagnosticCode, Rational, SourceBundle};
use serde_json::json;

fn q(n: i64, d: i64) -> Rational {
    Rational::new(n.into(), d.into())
}

fn midi_of(hz: f64) -> i32 {
    (69.0 + 12.0 * (hz / 440.0).log2()).round() as i32
}

fn notes_of(source: &str) -> Vec<(Rational, Vec<i32>)> {
    let plan = compile_bundle_artifact(&SourceBundle::new("main.maac", source))
        .unwrap_or_else(|e| panic!("compile failed: {e}"));
    let end = plan.output().score_end_q.clone();
    let events = plan
        .query_events_score_window_with_limits(&q(0, 1), &end, &PlanLimits::default())
        .unwrap();
    let mut by_onset: std::collections::BTreeMap<Rational, Vec<i32>> =
        std::collections::BTreeMap::new();
    for ev in events {
        if let EventKind::Note { pitch_hz, .. } = ev.kind {
            by_onset
                .entry(ev.score_on_q)
                .or_default()
                .push(midi_of(pitch_hz));
        }
    }
    by_onset
        .into_iter()
        .map(|(at, mut pitches)| {
            pitches.sort();
            (at, pitches)
        })
        .collect()
}

const HARMONY_HEADER: &str = r#"maac 1;
project p { score = [0q, 16q]; rate = 48000Hz; tempo = &clock; meter = &metre; output = &s:out; }
tempo clock { points = [(0q, 120bpm, step)]; }
meter metre { points = [(0q, 4, 4)]; }
node s { type = "core.sine/1"; params = { attack = 1ms; release = 10ms; level = 0.2; }; }
track t { target = &s:events; }
voicing v_c  { pitches = [C4, E4, G4]; }
voicing v_am { pitches = [A3, C4, E4]; }
voicing v_f  { pitches = [F3, A3, C4]; }
voicing v_g  { pitches = [G3, B3, D4]; }
voicings vset { chords = [("C", &v_c), ("Am", &v_am), ("F", &v_f), ("G", &v_g)]; }
harmony prog { length = 16q; chords = [(0q, "C"), (4q, "Am"), (8q, "F"), (12q, "G")]; }
"#;

#[test]
fn place_and_use_harmony_offset_enters_mid_progression_and_wraps() {
    // Enter at bar 3 (8q) with harmony_offset = 8q -> plays F (8q), G (12q).
    let src_place = format!(
        r#"{HARMONY_HEADER}
pattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; velocity = 0.7; }} }}
place late {{ pattern = &bar; track = &t; at = 8q; count = 2; harmony = &prog; voicings = &vset; harmony_offset = 8q; }}
"#
    );
    assert_eq!(
        notes_of(&src_place),
        vec![
            (q(8, 1), vec![53, 57, 60]),  // F3, A3, C4
            (q(12, 1), vec![55, 59, 62]), // G3, B3, D4
        ]
    );

    // Negative offset on a nested `use` wraps cleanly: -4q starts on "G", then wraps to "C".
    let src_use = format!(
        r#"{HARMONY_HEADER}
pattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; velocity = 0.7; }} }}
pattern wrap {{ length = 8q;
  use u {{ pattern = &bar; at = 0q; count = 2; harmony = &prog; voicings = &vset; harmony_offset = -4q; }}
}}
place play {{ pattern = &wrap; track = &t; at = 0q; }}
"#
    );
    assert_eq!(
        notes_of(&src_use),
        vec![
            (q(0, 1), vec![55, 59, 62]), // G
            (q(4, 1), vec![60, 64, 67]), // C
        ]
    );
}

#[test]
fn chord_harmony_offset_anticipates_next_chord_and_suspends_previous() {
    // Beat 1 plays current chord; beat 4-and (7/2q) anticipates next bar by +1/2q;
    // beat 2 (1q) with -2q suspends from the previous bar on bar 2+.
    let src = format!(
        r#"{HARMONY_HEADER}
pattern comp {{ length = 4q;
  chord down {{ at = 0q; dur = 1q; velocity = 0.7; }}
  chord push {{ at = 7/2q; dur = 1/2q; harmony_offset = 1/2q; velocity = 0.65; }}
}}
place play {{ pattern = &comp; track = &t; at = 0q; count = 4; harmony = &prog; voicings = &vset; }}
"#
    );
    assert_eq!(
        notes_of(&src),
        vec![
            (q(0, 1), vec![60, 64, 67]),  // Bar 1 beat 1: C
            (q(7, 2), vec![57, 60, 64]),  // Bar 1 beat 4&: anticipates Am!
            (q(4, 1), vec![57, 60, 64]),  // Bar 2 beat 1: Am
            (q(15, 2), vec![53, 57, 60]), // Bar 2 beat 4&: anticipates F!
            (q(8, 1), vec![53, 57, 60]),  // Bar 3 beat 1: F
            (q(23, 2), vec![55, 59, 62]), // Bar 3 beat 4&: anticipates G!
            (q(12, 1), vec![55, 59, 62]), // Bar 4 beat 1: G
            (q(31, 2), vec![60, 64, 67]), // Bar 4 beat 4&: wraps around to C!
        ]
    );

    // Combined place.harmony_offset + chord.harmony_offset + pick = 1 (bass anticipation).
    let src_combined = format!(
        r#"{HARMONY_HEADER}
pattern bass_bar {{ length = 4q;
  chord root {{ at = 0q; dur = 1q; pick = 1; velocity = 0.8; }}
  chord ant  {{ at = 7/2q; dur = 1/2q; pick = 1; harmony_offset = 1/2q; velocity = 0.7; }}
}}
place late_bass {{ pattern = &bass_bar; track = &t; at = 8q; count = 2; harmony = &prog; voicings = &vset; harmony_offset = 8q; }}
"#
    );
    assert_eq!(
        notes_of(&src_combined),
        vec![
            (q(8, 1), vec![53]),  // F3
            (q(23, 2), vec![55]), // anticipates G3
            (q(12, 1), vec![55]), // G3
            (q(31, 2), vec![60]), // wraps to C4
        ]
    );
}

#[test]
fn zero_harmony_offset_preserves_execution_hash_and_materializes_cleanly() {
    let omitted = format!(
        r#"{HARMONY_HEADER}
pattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; velocity = 0.7; }} }}
place play {{ pattern = &bar; track = &t; at = 0q; count = 2; harmony = &prog; voicings = &vset; }}
"#
    );
    let explicit_zero = format!(
        r#"{HARMONY_HEADER}
pattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; harmony_offset = 0q; velocity = 0.7; }} }}
place play {{ pattern = &bar; track = &t; at = 0q; count = 2; harmony = &prog; voicings = &vset; harmony_offset = 0q; }}
"#
    );
    let id1 = execution_identity(&parse(&omitted).unwrap()).unwrap();
    let id2 = execution_identity(&parse(&explicit_zero).unwrap()).unwrap();
    assert_eq!(id1.execution_hash, id2.execution_hash);
    assert_eq!(id1.normalized_source_json, id2.normalized_source_json);

    // Materialize a placement with harmony_offset = 8q + chord anticipation.
    let src = format!(
        r#"{HARMONY_HEADER}
pattern comp {{ length = 4q;
  chord c {{ at = 7/2q; dur = 1/2q; harmony_offset = 1/2q; velocity = 0.7; }}
}}
place late {{ pattern = &comp; track = &t; at = 8q; count = 2; harmony = &prog; voicings = &vset; harmony_offset = 8q; }}
"#
    );
    let before = notes_of(&src);
    let mut doc = SourceDocument::parse(&src).unwrap();
    let plan = FoundationEditContext
        .prepare_materialize_instance(doc.authored(), "late", "late_priv")
        .expect("materialize with harmony_offset");
    doc.apply(&plan.transaction, &FoundationEditContext)
        .expect("apply materialized tx");
    let after = notes_of(doc.source());
    assert_eq!(before, after);
}

#[test]
fn invalid_harmony_offset_uses_are_rejected_by_semantic_compiler_and_editing() {
    let bad_semantic = [
        (
            "place_without_harmony",
            format!(
                "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; pitches = [C4]; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; harmony_offset = 4q; }}"
            ),
            DiagnosticCode::Range,
        ),
        (
            "place_beside_voicing",
            format!(
                "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; voicing = &v_c; harmony_offset = 4q; }}"
            ),
            DiagnosticCode::Range,
        ),
        (
            "place_wrong_unit",
            format!(
                "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; harmony = &prog; voicings = &vset; harmony_offset = 1s; }}"
            ),
            DiagnosticCode::Unit,
        ),
        (
            "chord_beside_pitches",
            format!(
                "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; pitches = [C4]; harmony_offset = 1/2q; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; }}"
            ),
            DiagnosticCode::Range,
        ),
        (
            "chord_beside_voicing",
            format!(
                "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; voicing = &v_c; harmony_offset = 1/2q; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; }}"
            ),
            DiagnosticCode::Range,
        ),
        (
            "chord_wrong_unit",
            format!(
                "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; harmony_offset = 500ms; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; harmony = &prog; voicings = &vset; }}"
            ),
            DiagnosticCode::Unit,
        ),
    ];
    for (name, src, expected) in bad_semantic {
        let err = check_bundle_artifact(&SourceBundle::new("main.maac", src))
            .expect_err(&format!("{name} should fail"));
        assert!(
            err.iter().any(|d| d.code == expected),
            "{name}: expected {expected:?}, got {err}"
        );
    }

    // Nonzero chord.harmony_offset under a single `voicing` supplier fails in BOTH compiler and editing!
    let under_voicing = format!(
        "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; harmony_offset = 1/2q; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; voicing = &v_c; }}"
    );
    let comp_err = compile_bundle_artifact(&SourceBundle::new("main.maac", &under_voicing))
        .expect_err("nonzero chord.harmony_offset under single voicing must fail");
    assert!(comp_err.iter().any(|d| d.code == DiagnosticCode::Range));

    // Also verify editing kernel refuses setting nonzero chord.harmony_offset under a single voicing.
    let valid_under_voicing = format!(
        "{HARMONY_HEADER}\npattern bar {{ length = 4q; chord c {{ at = 0q; dur = 2q; }} }}\nplace play {{ pattern = &bar; track = &t; at = 0q; voicing = &v_c; }}"
    );
    let mut doc = AuthoredDocument::from_document(&parse(&valid_under_voicing).unwrap()).unwrap();
    let tx = Transaction::new(
        doc.revision().to_owned(),
        vec![Operation::Set {
            object: vec!["bar".into(), "c".into()],
            field: vec!["harmony_offset".into()],
            value: json!({"t": "quantity", "n": "1", "d": "2", "u": "q"}),
            expect: None,
            expect_absent: false,
        }],
    )
    .unwrap();
    let edit_err = apply_transaction(&mut doc, &tx, &FoundationEditContext)
        .expect_err("editing kernel must refuse nonzero chord.harmony_offset under single voicing");
    assert_eq!(edit_err.code, "E_RANGE");
}
