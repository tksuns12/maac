use super::*;
use crate::project::{load_and_compile, load_from_edited};
use maac::bundle::SourceBundle;
use std::path::Path;

#[test]
fn pitch_symbol_round_trips() {
    for midi in [36, 48, 60, 61, 69, 72, 83] {
        let sym = midi_to_pitch_symbol(midi);
        assert_eq!(pitch_symbol_to_midi(&sym), Some(midi), "sym={sym}");
    }
}

#[test]
fn edits_note_in_ferry_preserving_comments_and_recompiling() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
    let data = load_and_compile(&path).expect("compile ferry");
    let first_note = data
        .notes
        .iter()
        .find(|n| {
            inspect_note_in_bundle(&data.bundle, &n.source_path)
                .is_some_and(|i| i.kind == "note" && i.pitch_midi.is_some())
        })
        .expect("find editable note");
    let info = inspect_note_in_bundle(&data.bundle, &first_note.source_path).unwrap();
    let orig_midi = info.pitch_midi.unwrap();

    // 1. Transpose +2 semitones (single-compile path reusing compiled artifact)
    let started = std::time::Instant::now();
    let (edited, _) = apply_note_edit(
        &data.bundle,
        &first_note.source_path,
        NoteEdit::SetPitchMidi(orig_midi + 2),
        &data.limits,
        Some(&data.plan),
    )
    .expect("transpose note");
    assert!(edited.compiled_plan.is_some());
    let edited_src = &edited.bundle.sources[&edited.bundle.entry];
    assert!(
        edited_src.contains("Morning Ferry"),
        "top comment must be preserved"
    );
    let recompiled = load_from_edited(
        data.entry_path.clone(),
        data.project_root.clone(),
        edited.clone(),
    )
    .expect("load edited ferry");
    eprintln!(
        "[ferry single-compile edit] note transpose total={:.1} ms",
        started.elapsed().as_secs_f64() * 1000.0
    );
    let updated_info = inspect_note_in_bundle(&recompiled.bundle, &first_note.source_path).unwrap();
    assert_eq!(updated_info.pitch_midi, Some(orig_midi + 2));

    // 2. Adjust velocity
    let (vel_edited, _) = apply_note_edit(
        &recompiled.bundle,
        &first_note.source_path,
        NoteEdit::SetVelocity(0.95),
        &data.limits,
        Some(&recompiled.plan),
    )
    .expect("set velocity");
    assert!(vel_edited.compiled_plan.is_some());
    let vel_info = inspect_note_in_bundle(&vel_edited.bundle, &first_note.source_path).unwrap();
    assert!((vel_info.velocity.unwrap() - 0.95).abs() < 0.01);

    // 3. Duplicate and delete
    let (dup_edited, _) = apply_note_edit(
        &vel_edited.bundle,
        &first_note.source_path,
        NoteEdit::Duplicate,
        &data.limits,
        vel_edited.compiled_plan.as_ref(),
    )
    .expect("duplicate note");
    assert!(dup_edited.compiled_plan.is_some());
    let dup_data = load_from_edited(
        data.entry_path.clone(),
        data.project_root.clone(),
        dup_edited.clone(),
    )
    .expect("load duplicated ferry");
    assert!(dup_data.notes.len() > data.notes.len());

    let (del_edited, _) = apply_note_edit(
        &dup_edited.bundle,
        &first_note.source_path,
        NoteEdit::Delete,
        &data.limits,
        Some(&dup_data.plan),
    )
    .expect("delete note");
    assert!(del_edited.compiled_plan.is_some());
    assert!(inspect_note_in_bundle(&del_edited.bundle, &first_note.source_path).is_none());
}

#[test]
fn materializes_shared_chorus_placement_keeping_note_identity() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
    let data = load_and_compile(&path).expect("compile ferry");
    let shared_note = data
        .notes
        .iter()
        .find(|n| {
            n.shared_occurrences > 1
                && n.source_path.first().map(String::as_str) == Some("melody_chorus")
        })
        .expect("find shared melody_chorus note");
    assert_eq!(shared_note.shared_occurrences, 2);

    let (mat_edited, remapped, _) = materialize_note_placement(
        &data.bundle,
        &shared_note.address,
        &data.limits,
        Some(&data.plan),
    )
    .expect("materialize melody_chorus placement");
    assert!(mat_edited.compiled_plan.is_some());
    let new_addr = remapped.expect("remapped event address");
    let recompiled = load_from_edited(data.entry_path, data.project_root, mat_edited)
        .expect("load materialized ferry");
    let split_note = recompiled
        .notes
        .iter()
        .find(|n| n.address == new_addr)
        .expect("find remapped note in recompiled plan");
    assert_eq!(
        split_note.shared_occurrences, 1,
        "split placement note should now be unique"
    );
}

#[test]
fn batch_transposes_multiple_notes_atomically() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
    let data = load_and_compile(&path).expect("compile ferry");
    let paths: Vec<Vec<String>> = data
        .notes
        .iter()
        .filter(|n| n.source_path.first().map(String::as_str) == Some("melody_chorus"))
        .take(3)
        .map(|n| n.source_path.clone())
        .collect();
    let orig_midis: Vec<i32> = paths
        .iter()
        .map(|p| {
            inspect_note_in_bundle(&data.bundle, p)
                .unwrap()
                .pitch_midi
                .unwrap()
        })
        .collect();

    let (edited, _) = apply_batch_note_edit(
        &data.bundle,
        &paths,
        BatchNoteEdit::ShiftPitchSemitones(2),
        &data.limits,
        Some(&data.plan),
    )
    .expect("batch transpose 3 notes");
    assert!(edited.compiled_plan.is_some());
    for (p, orig) in paths.iter().zip(orig_midis.iter()) {
        let after = inspect_note_in_bundle(&edited.bundle, p)
            .unwrap()
            .pitch_midi
            .unwrap();
        assert_eq!(after, orig + 2);
    }
}

#[test]
fn adds_note_at_score_position_in_ferry() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
    let data = load_and_compile(&path).expect("compile ferry");
    let (edited, new_path, _) = add_note_at_score_pos(
        &data.bundle,
        "lead",
        50.0,
        76,
        &data.limits,
        Some(&data.plan),
    )
    .expect("add note to lead in chorus1");
    assert!(edited.compiled_plan.is_some());
    let info = inspect_note_in_bundle(&edited.bundle, &new_path).expect("inspect newly added note");
    assert_eq!(info.pitch_midi, Some(76));
    let recompiled = load_from_edited(data.entry_path, data.project_root, edited)
        .expect("load ferry with added note");
    assert!(recompiled.notes.len() > data.notes.len());
}

#[test]
fn edits_and_adds_drum_hits_in_ferry() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac");
    let data = load_and_compile(&path).expect("compile ferry");
    let hit = data.hits.first().expect("at least one drum hit in ferry");
    let info =
        inspect_note_in_bundle(&data.bundle, &hit.source_path).expect("inspect drum hit in ferry");
    assert_eq!(info.kind, "hit");
    assert!(info.hit_key.is_some());

    let (b1, _) = apply_note_edit(
        &data.bundle,
        &hit.source_path,
        NoteEdit::SetVelocity(0.92),
        &data.limits,
        Some(&data.plan),
    )
    .expect("set drum hit velocity");
    assert!(b1.compiled_plan.is_some());
    let info1 = inspect_note_in_bundle(&b1.bundle, &hit.source_path).unwrap();
    assert!((info1.velocity.unwrap() - 0.92).abs() < 0.02);

    let (b2, new_path, _) = add_hit_at_score_pos(
        &b1.bundle,
        "drums",
        18.0,
        "kick",
        0.85,
        &data.limits,
        b1.compiled_plan.as_ref(),
    )
    .expect("add drum hit in ferry");
    assert!(b2.compiled_plan.is_some());
    let added = inspect_note_in_bundle(&b2.bundle, &new_path).expect("inspect added hit");
    assert_eq!(added.kind, "hit");
    assert_eq!(added.hit_key.as_deref(), Some("kick"));
    let recompiled = load_from_edited(data.entry_path, data.project_root, b2)
        .expect("load ferry with added hit");
    assert!(recompiled.hits.len() > data.hits.len());
}

#[test]
fn batch_inserts_recorded_midi_notes_and_starter_template_compiles() {
    let src = create_starter_project_source("My New Idea!");
    let mut bundle = maac::SourceBundle::new("starter.maac", src);
    let tmp_dir = std::env::temp_dir().join("maac_studio_starter_test");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let entry = tmp_dir.join("starter.maac");
    std::fs::write(&entry, bundle.sources.get(&bundle.entry).unwrap()).unwrap();
    bundle.entry = "starter.maac".into();

    let data = crate::project::load_from_bundle(entry.clone(), tmp_dir.clone(), bundle)
        .expect("starter template compiles cleanly");
    assert_eq!(data.notes.len(), 8);
    assert_eq!(data.hits.len(), 32);

    let batch = vec![
        BatchInsertNote {
            score_q: 1.0,
            dur_q: 0.5,
            midi_pitch: 62,
            velocity: 0.82,
        },
        BatchInsertNote {
            score_q: 1.5,
            dur_q: 0.75,
            midi_pitch: 65,
            velocity: 0.76,
        },
    ];
    let (edited, paths, summary) = add_notes_batch_at_score_pos(
        &data.bundle,
        "piano",
        &batch,
        &data.limits,
        Some(&data.plan),
    )
    .expect("batch insert MIDI notes");
    assert_eq!(paths.len(), 2);
    assert!(summary.contains("2 MIDI note(s)"));
    assert!(edited.compiled_plan.is_some());
    let after = load_from_edited(entry, tmp_dir.clone(), edited).expect("recompile after batch");
    assert_eq!(after.notes.len(), 10);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn edits_bpm_adds_and_deletes_regions_and_adds_stdlib_tracks_on_hello() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let data = load_and_compile(&path).expect("compile hello");
    assert!((data.tempo_bpm - 84.0).abs() < 0.1);

    // 1. Change BPM atomically from 84 -> 112.
    let (b_bpm, bpm_summary) = set_project_bpm(&data.bundle, 112.0, &data.limits, Some(&data.plan))
        .expect("set BPM to 112");
    assert!(bpm_summary.contains("112 BPM"));
    let d1 = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b_bpm)
        .expect("recompile after BPM edit");
    assert!((d1.tempo_bpm - 112.0).abs() < 0.1);

    // 2. Add a declared region and then delete it cleanly.
    let (b_reg, _) =
        add_region_to_project(&d1.bundle, 0.0, 8.0, "Verse A", &d1.limits, Some(&d1.plan))
            .expect("add region");
    let d2 = load_from_edited(d1.entry_path.clone(), d1.project_root.clone(), b_reg)
        .expect("recompile with region");
    assert_eq!(d2.regions.len(), 1);
    assert_eq!(d2.regions[0].label.as_deref(), Some("Verse A"));

    let reg_id = d2.regions[0].id.clone();
    let (b_del, _) = delete_region_from_project(&d2.bundle, &reg_id, &d2.limits, Some(&d2.plan))
        .expect("delete region");
    let d3 = load_from_edited(d2.entry_path.clone(), d2.project_root.clone(), b_del)
        .expect("recompile after region delete");
    assert!(d3.regions.is_empty());

    // 3. Add a Studio Bass track (reuses existing `studio` import) AND an Orchestra Violins track (adds `orchestra` import).
    let bass_preset = STDLIB_TRACK_PRESETS
        .iter()
        .copied()
        .find(|p| p.instrument_name == "bass")
        .unwrap();
    let (b_bass, bass_id, _) =
        add_stdlib_track_to_project(&d3.bundle, bass_preset, &d3.limits, Some(&d3.plan))
            .expect("add studio bass track");
    assert_eq!(bass_id, "bass");
    let d4 = load_from_edited(d3.entry_path.clone(), d3.project_root.clone(), b_bass)
        .expect("recompile with bass track");
    assert!(d4.tracks.iter().any(|t| t.name == "bass"));

    let violins_preset = STDLIB_TRACK_PRESETS
        .iter()
        .copied()
        .find(|p| p.instrument_name == "violins")
        .unwrap();
    let (b_vln, vln_id, _) =
        add_stdlib_track_to_project(&d4.bundle, violins_preset, &d4.limits, Some(&d4.plan))
            .expect("add orchestra violins track");
    assert_eq!(vln_id, "violins");
    let d5 = load_from_edited(d4.entry_path.clone(), d4.project_root.clone(), b_vln)
        .expect("recompile with violins track");
    assert!(d5.tracks.iter().any(|t| t.name == "violins"));
    assert_eq!(d5.tracks.len(), data.tracks.len() + 2);

    // 4. Verify every remaining curated preset (including kit `drums` and `std/acoustic/1.0.0`)
    //    inserts and compiles cleanly onto a fresh copy of `hello.maac`.
    for &preset in STDLIB_TRACK_PRESETS {
        let (edited, node_id, _) =
            add_stdlib_track_to_project(&data.bundle, preset, &data.limits, Some(&data.plan))
                .unwrap_or_else(|e| panic!("preset `{}` failed: {e}", preset.label));
        assert!(edited.compiled_plan.is_some());
        assert!(!node_id.is_empty());
    }
}

#[test]
fn edits_placements_pattern_length_and_deletes_track_on_hello() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let data = load_and_compile(&path).expect("compile hello");

    let by_node = extract_placements_by_node(&data.bundle);
    let piano_places = by_node.get("piano").expect("piano placements");
    assert_eq!(piano_places.len(), 1);
    assert_eq!(piano_places[0].place_id, "progression");
    assert_eq!(piano_places[0].count, 4);

    // 1. Increase repeat count 4 -> 6 (auto-extends score 16q -> 24q)
    let (b1, _) = edit_placement_count(
        &data.bundle,
        "progression",
        2,
        &data.limits,
        Some(&data.plan),
    )
    .expect("increment repeat count");
    let d1 = load_from_edited(data.entry_path.clone(), data.project_root.clone(), b1)
        .expect("recompile extended count");
    assert!(
        d1.total_frames > data.total_frames,
        "score must auto-extend when placement grows past end"
    );
    assert_eq!(extract_placements_by_node(&d1.bundle)["piano"][0].count, 6);

    // 2. Duplicate placement after itself
    let (b2, _) = duplicate_placement_after(&d1.bundle, "progression", &d1.limits, Some(&d1.plan))
        .expect("duplicate placement");
    let d2 = load_from_edited(d1.entry_path.clone(), d1.project_root.clone(), b2)
        .expect("recompile duplicated placement");
    let places2 = &extract_placements_by_node(&d2.bundle)["piano"];
    assert_eq!(places2.len(), 2);
    let dup_id = places2[1].place_id.clone();

    // 3. Shift duplicated placement +4q and then delete it
    let (b3, _) = edit_placement_at_q(&d2.bundle, &dup_id, (4, 1), &d2.limits, Some(&d2.plan))
        .expect("shift placement at");
    let d3 = load_from_edited(d2.entry_path.clone(), d2.project_root.clone(), b3)
        .expect("recompile shifted placement");
    let (b4, _) =
        delete_placement(&d3.bundle, &dup_id, &d3.limits, Some(&d3.plan)).expect("delete dup");
    let d4 = load_from_edited(d3.entry_path.clone(), d3.project_root.clone(), b4)
        .expect("recompile after dup delete");
    assert_eq!(extract_placements_by_node(&d4.bundle)["piano"].len(), 1);

    // 4. Grow pattern `chords` length +4q (4q -> 8q)
    let (b5, _) = edit_pattern_length_q(&d4.bundle, "chords", (4, 1), &d4.limits, Some(&d4.plan))
        .expect("grow pattern length");
    let d5 = load_from_edited(d4.entry_path.clone(), d4.project_root.clone(), b5)
        .expect("recompile longer pattern");
    assert_eq!(
        extract_placements_by_node(&d5.bundle)["piano"][0].pattern_length_q,
        (8, 1)
    );

    // 5. Delete `drums` track cleanly, then verify deleting the last remaining track is refused
    let (b6, _) = delete_track_from_project(&d5.bundle, "drums", &d5.limits, Some(&d5.plan))
        .expect("delete drums track");
    let d6 = load_from_edited(d5.entry_path.clone(), d5.project_root.clone(), b6)
        .expect("recompile after track delete");
    assert_eq!(d6.tracks.len(), 1);
    assert_eq!(d6.tracks[0].name, "piano");
    assert!(
        delete_track_from_project(&d6.bundle, "piano", &d6.limits, Some(&d6.plan)).is_err(),
        "must refuse to delete last track"
    );
}

#[test]
fn batch_quantizes_off_grid_notes_atomically() {
    let src = create_starter_project_source("QuantizeTest");
    let mut sources = std::collections::BTreeMap::new();
    sources.insert("quant.maac".into(), src);
    let bundle = SourceBundle {
        entry: "quant.maac".into(),
        sources,
        assets: std::collections::BTreeMap::new(),
    };
    let proj = crate::project::load_from_bundle(
        std::path::PathBuf::from("quant.maac"),
        std::path::PathBuf::from("."),
        bundle,
    )
    .expect("compile starter");

    // Nudge first note +1/4q off the beat (0q -> 1/4q), then quantize to 1/4-note grid (subdiv=1) -> back to 0q.
    let n1_path = vec!["melody".to_owned(), "n1".to_owned()];
    let (b_off, _) = apply_note_edit(
        &proj.bundle,
        &n1_path,
        NoteEdit::ShiftAtQuarter16ths(1),
        &proj.limits,
        Some(&proj.plan),
    )
    .expect("nudge note off grid");
    assert_eq!(
        inspect_note_in_bundle(&b_off.bundle, &n1_path)
            .unwrap()
            .at_q,
        (1, 4)
    );
    let (b_q, _) = apply_batch_note_edit(
        &b_off.bundle,
        std::slice::from_ref(&n1_path),
        BatchNoteEdit::QuantizeAt(1),
        &proj.limits,
        b_off.compiled_plan.as_ref(),
    )
    .expect("quantize note back to beat");
    assert_eq!(
        inspect_note_in_bundle(&b_q.bundle, &n1_path).unwrap().at_q,
        (0, 1)
    );
}

#[test]
fn edits_chord_pitches_strum_and_note_expressions_and_slur_slide() {
    // 1. Edit `chord c` in `examples/hello.maac` (add 7th B4, invert, toggle strum down/up/off)
    let hello_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let hello = load_and_compile(&hello_path).expect("compile hello");
    let chord_path = vec!["chords".to_owned(), "c".to_owned()];
    let info = inspect_note_in_bundle(&hello.bundle, &chord_path).expect("inspect chord");
    assert_eq!(info.kind, "chord");
    assert_eq!(info.chord_pitches, vec!["C3", "E4", "G4"]);

    let mut extended = info.chord_pitches_midi.clone();
    extended.push(71); // B4 (Cmaj7)
    let (b_ch, _) = apply_note_edit(
        &hello.bundle,
        &chord_path,
        NoteEdit::SetChordPitches(extended),
        &hello.limits,
        Some(&hello.plan),
    )
    .expect("set chord pitches");
    let info2 = inspect_note_in_bundle(&b_ch.bundle, &chord_path).unwrap();
    assert_eq!(info2.chord_pitches, vec!["C3", "E4", "G4", "B4"]);

    let (b_strum, _) = apply_note_edit(
        &b_ch.bundle,
        &chord_path,
        NoteEdit::SetChordStrum(Some("down".into())),
        &hello.limits,
        b_ch.compiled_plan.as_ref(),
    )
    .expect("set chord strum down");
    assert_eq!(
        inspect_note_in_bundle(&b_strum.bundle, &chord_path)
            .unwrap()
            .strum_dir
            .as_deref(),
        Some("down")
    );
    let (b_unstrum, _) = apply_note_edit(
        &b_strum.bundle,
        &chord_path,
        NoteEdit::SetChordStrum(None),
        &hello.limits,
        b_strum.compiled_plan.as_ref(),
    )
    .expect("clear chord strum");
    assert_eq!(
        inspect_note_in_bundle(&b_unstrum.bundle, &chord_path)
            .unwrap()
            .strum_dir,
        None
    );

    // 2. Apply Vibrato, PitchScoop, PitchFall, GainSwell, and ClearAll on `examples/pitch-expression.maac`
    let expr_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/pitch-expression.maac");
    let expr_proj = load_and_compile(&expr_path).expect("compile pitch-expression");
    let note_path = vec!["duet".to_owned(), "rising".to_owned()];
    let mut cur_bundle = (*expr_proj.bundle).clone();
    let mut cur_plan = Some(expr_proj.plan.clone());
    for preset in [
        ExpressionPreset::Vibrato,
        ExpressionPreset::PitchScoop,
        ExpressionPreset::PitchFall,
        ExpressionPreset::GainSwell,
    ] {
        let (edited, _) = apply_note_edit(
            &cur_bundle,
            &note_path,
            NoteEdit::ApplyExpressionPreset(preset),
            &expr_proj.limits,
            cur_plan.as_ref(),
        )
        .unwrap_or_else(|e| panic!("preset {preset:?} failed: {e}"));
        cur_bundle = edited.bundle;
        cur_plan = edited.compiled_plan;
    }
    let after_expr = inspect_note_in_bundle(&cur_bundle, &note_path).unwrap();
    assert!(
        after_expr.expressions.len() >= 2,
        "expected pitch + gain expressions, got {:?}",
        after_expr.expressions
    );
    let (b_cleared, _) = apply_note_edit(
        &cur_bundle,
        &note_path,
        NoteEdit::ApplyExpressionPreset(ExpressionPreset::ClearAll),
        &expr_proj.limits,
        cur_plan.as_ref(),
    )
    .expect("clear note expressions");
    assert!(inspect_note_in_bundle(&b_cleared.bundle, &note_path)
        .unwrap()
        .expressions
        .is_empty());

    // 3. Toggle slur & slide on a connected instrument (`examples/rain/rain.maac` tenor sax)
    let rain_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/rain/rain.maac");
    let rain = load_and_compile(&rain_path).expect("compile rain");
    let slurred_note = rain
        .notes
        .iter()
        .find(|n| n.join_slur && inspect_note_in_bundle(&rain.bundle, &n.source_path).is_some())
        .expect("find slurred sax note in rain");
    let (b_slide, _) = apply_note_edit(
        &rain.bundle,
        &slurred_note.source_path,
        NoteEdit::SetSlideMs(Some(60)),
        &rain.limits,
        Some(&rain.plan),
    )
    .expect("set 60ms slide on rain sax note");
    assert_eq!(
        inspect_note_in_bundle(&b_slide.bundle, &slurred_note.source_path)
            .unwrap()
            .slide_ms,
        Some(60)
    );
    let (b_unslur, _) = apply_note_edit(
        &b_slide.bundle,
        &slurred_note.source_path,
        NoteEdit::SetSlur(false),
        &rain.limits,
        b_slide.compiled_plan.as_ref(),
    )
    .expect("clear slur on rain sax note");
    assert!(
        !inspect_note_in_bundle(&b_unslur.bundle, &slurred_note.source_path)
            .unwrap()
            .slur
    );
}
