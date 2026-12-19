use super::*;

#[test]
fn scale_guide_identifies_and_snaps_notes_cleanly() {
    let c_maj = ScaleGuide {
        root: 0,
        kind: ScaleKind::Major,
    };
    assert!(c_maj.contains_midi(60)); // C4
    assert!(c_maj.is_tonic(60));
    assert!(!c_maj.contains_midi(61)); // C#4
    assert_eq!(c_maj.snap_midi(61), 62); // snaps to D4
    assert_eq!(c_maj.snap_midi(64), 64); // E4 unchanged

    let a_min = ScaleGuide {
        root: 9,
        kind: ScaleKind::Minor,
    };
    assert!(a_min.contains_midi(69)); // A4
    assert!(a_min.contains_midi(72)); // C5
    assert!(!a_min.contains_midi(70)); // Bb4
    assert_eq!(a_min.snap_midi(70), 71); // B4
}

fn load_hello_project() -> ProjectData {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    crate::project::load_and_compile(&path).expect("compile examples/hello.maac")
}

#[allow(clippy::too_many_arguments)]
fn make_test_view<'a>(
    proj: &'a ProjectData,
    cache: &'a TimelineCache,
    pins: &'a [ReviewPin],
    playhead: u64,
    checkpoint: u64,
    stale: bool,
    zoom: f32,
    scroll: f32,
    visible: &'a [bool],
    audible: &[bool],
    selected: &'a HashSet<String>,
    loop_range: Option<RenderSpan>,
    show_velocity: bool,
    scale_guide: ScaleGuide,
    live: &'a [RecordedNote],
) -> TimelineView<'a> {
    TimelineView {
        project: proj,
        cache,
        visible_tracks: visible,
        audible_tracks: audible.to_vec(),
        selected_notes: selected,
        selected_source_path: None,
        selected_hit_address: None,
        selected_audio_clip_id: None,
        selected_harmony_slot: None,
        show_velocity,
        show_automation: true,
        active_auto_lane: 0,
        selected_auto_point: None,
        playhead_frame: playhead,
        checkpoint_frame: checkpoint,
        loop_range,
        snap_to_bar: true,
        approximate: false,
        stale,
        zoom,
        scroll,
        review_pins: pins,
        ai_highlight: None,
        live_recorded_notes: live,
        scale_guide,
    }
}

#[test]
fn timeline_cache_hits_on_playhead_ticks_and_invalidates_on_static_changes() {
    let proj = load_hello_project();
    let cache = TimelineCache::new();
    let mut visible = vec![true; proj.tracks.len()];
    let mut audible = vec![true; proj.tracks.len()];
    let mut selected = HashSet::new();
    let pins = Vec::new();
    let mut live_notes = Vec::new();
    let size = Size::new(1200.0, 600.0);

    // First draw populates static cache (1 invalidation).
    let v0 = make_test_view(
        &proj,
        &cache,
        &pins,
        0,
        0,
        false,
        1.0,
        0.0,
        &visible,
        &audible,
        &selected,
        None,
        false,
        ScaleGuide::default(),
        &live_notes,
    );
    assert!(cache.sync_static_key(&v0, size));
    assert_eq!(cache.invalidation_count(), 1);

    // 60 frames of playhead movement, checkpoint progress, stale toggle, and live MIDI notes:
    // ZERO static cache invalidations!
    for frame in 1..=60u64 {
        live_notes.push(RecordedNote {
            midi: 60,
            velocity: 0.8,
            start_frame: frame * 100,
            end_frame: frame * 100 + 80,
        });
        let v = make_test_view(
            &proj,
            &cache,
            &pins,
            frame * 768,
            frame * 4096,
            frame % 2 == 0,
            1.0,
            0.0,
            &visible,
            &audible,
            &selected,
            None,
            false,
            ScaleGuide::default(),
            &live_notes,
        );
        assert!(
            !cache.sync_static_key(&v, size),
            "dynamic-only tick {frame} must hit static cache"
        );
    }
    assert_eq!(cache.invalidation_count(), 1);

    // Changing zoom invalidates.
    let v_zoom = make_test_view(
        &proj,
        &cache,
        &pins,
        10_000,
        20_000,
        false,
        2.0,
        0.0,
        &visible,
        &audible,
        &selected,
        None,
        false,
        ScaleGuide::default(),
        &live_notes,
    );
    assert!(cache.sync_static_key(&v_zoom, size));
    assert_eq!(cache.invalidation_count(), 2);

    // Changing scroll invalidates.
    let v_scroll = make_test_view(
        &proj,
        &cache,
        &pins,
        10_000,
        20_000,
        false,
        2.0,
        0.25,
        &visible,
        &audible,
        &selected,
        None,
        false,
        ScaleGuide::default(),
        &live_notes,
    );
    assert!(cache.sync_static_key(&v_scroll, size));
    assert_eq!(cache.invalidation_count(), 3);

    // Resizing viewport invalidates.
    assert!(cache.sync_static_key(&v_scroll, Size::new(1400.0, 720.0)));
    assert_eq!(cache.invalidation_count(), 4);

    // Toggling track visibility invalidates.
    visible[0] = false;
    let v_vis = make_test_view(
        &proj,
        &cache,
        &pins,
        10_000,
        20_000,
        false,
        2.0,
        0.25,
        &visible,
        &audible,
        &selected,
        None,
        false,
        ScaleGuide::default(),
        &live_notes,
    );
    assert!(cache.sync_static_key(&v_vis, Size::new(1400.0, 720.0)));
    assert_eq!(cache.invalidation_count(), 5);

    // Changing selection invalidates.
    if let Some(first_note) = proj.notes.first() {
        selected.insert(first_note.address.clone());
    } else {
        selected.insert("note_0".into());
    }
    let v_sel = make_test_view(
        &proj,
        &cache,
        &pins,
        10_000,
        20_000,
        false,
        2.0,
        0.25,
        &visible,
        &audible,
        &selected,
        None,
        false,
        ScaleGuide::default(),
        &live_notes,
    );
    assert!(cache.sync_static_key(&v_sel, Size::new(1400.0, 720.0)));
    assert_eq!(cache.invalidation_count(), 6);

    // Changing committed loop range or audibility invalidates.
    audible[0] = false;
    let v_loop = make_test_view(
        &proj,
        &cache,
        &pins,
        10_000,
        20_000,
        false,
        2.0,
        0.25,
        &visible,
        &audible,
        &selected,
        Some(RenderSpan {
            start: 0,
            end: 48_000,
        }),
        true,
        ScaleGuide {
            root: 0,
            kind: ScaleKind::Major,
        },
        &live_notes,
    );
    assert!(cache.sync_static_key(&v_loop, Size::new(1400.0, 720.0)));
    assert_eq!(cache.invalidation_count(), 7);
}

#[test]
fn timeline_binary_search_visibility_matches_linear_scan_including_long_notes() {
    let mut proj = load_hello_project();
    // Build a deterministic set of sorted notes including:
    // - early short note strictly before window
    // - long drone note starting before window and extending into window
    // - notes inside window (with a join edge!)
    // - late notes strictly after window
    proj.notes = vec![
        RollNote {
            address: "early".into(),
            source_path: vec![],
            shared_occurrences: 1,
            track_idx: 0,
            on_frame: 100,
            off_frame: 500,
            midi_pitch: 60.0,
            velocity: 0.8,
            join_from: None,
            join_slur: false,
            join_slide_s: None,
            has_pitch_expr: false,
            has_gain_expr: false,
        },
        RollNote {
            address: "long_pad".into(),
            source_path: vec![],
            shared_occurrences: 1,
            track_idx: 0,
            on_frame: 1_000,
            off_frame: 12_000,
            midi_pitch: 48.0,
            velocity: 0.7,
            join_from: None,
            join_slur: false,
            join_slide_s: None,
            has_pitch_expr: false,
            has_gain_expr: false,
        },
        RollNote {
            address: "before_mid".into(),
            source_path: vec![],
            shared_occurrences: 1,
            track_idx: 0,
            on_frame: 2_000,
            off_frame: 3_000,
            midi_pitch: 62.0,
            velocity: 0.8,
            join_from: None,
            join_slur: false,
            join_slide_s: None,
            has_pitch_expr: false,
            has_gain_expr: false,
        },
        RollNote {
            address: "in_a".into(),
            source_path: vec![],
            shared_occurrences: 1,
            track_idx: 0,
            on_frame: 10_000,
            off_frame: 11_000,
            midi_pitch: 64.0,
            velocity: 0.8,
            join_from: None,
            join_slur: false,
            join_slide_s: None,
            has_pitch_expr: false,
            has_gain_expr: false,
        },
        RollNote {
            address: "in_b".into(),
            source_path: vec![],
            shared_occurrences: 1,
            track_idx: 0,
            on_frame: 11_000,
            off_frame: 15_000,
            midi_pitch: 67.0,
            velocity: 0.9,
            join_from: Some("in_a".into()),
            join_slur: true,
            join_slide_s: None,
            has_pitch_expr: false,
            has_gain_expr: false,
        },
        RollNote {
            address: "after".into(),
            source_path: vec![],
            shared_occurrences: 1,
            track_idx: 0,
            on_frame: 25_000,
            off_frame: 26_000,
            midi_pitch: 72.0,
            velocity: 0.8,
            join_from: None,
            join_slur: false,
            join_slide_s: None,
            has_pitch_expr: false,
            has_gain_expr: false,
        },
    ];
    proj.hits = [500_u64, 5_000, 10_000, 14_500, 20_000, 30_000]
        .iter()
        .enumerate()
        .map(|(i, &on)| RollHit {
            address: format!("hit_{i}"),
            source_path: vec![],
            shared_occurrences: 1,
            key: "kick".into(),
            track_idx: 0,
            on_frame: on,
            velocity: 0.85,
        })
        .collect();

    let cache = TimelineCache::new();
    let v0 = 10_000.0;
    let v1 = 20_000.0;

    cache.with_project_index(&proj, |idx| {
        // 1. Precomputed join edges match exact index pair (in_a=3 -> in_b=4).
        assert_eq!(idx.join_edges, vec![(3, 4)]);

        // 2. Piano roll note interval range includes long_pad (1) and excludes early (0) and after (5).
        let nr = idx.visible_note_range(&proj.notes, v0, v1);
        assert_eq!(nr, 1..5);
        let from_range: Vec<&str> = proj.notes[nr]
            .iter()
            .filter(|n| (n.off_frame as f64) >= v0 && (n.on_frame as f64) <= v1)
            .map(|n| n.address.as_str())
            .collect();
        let linear: Vec<&str> = proj
            .notes
            .iter()
            .filter(|n| (n.off_frame as f64) >= v0 && (n.on_frame as f64) <= v1)
            .map(|n| n.address.as_str())
            .collect();
        assert_eq!(from_range, linear);
        assert_eq!(from_range, vec!["long_pad", "in_a", "in_b"]);

        // 3. Velocity onset range matches linear scan exactly (only on_frame in [v0, v1]).
        let or = idx.visible_note_onset_range(&proj.notes, v0, v1);
        let onsets: Vec<&str> = proj.notes[or].iter().map(|n| n.address.as_str()).collect();
        assert_eq!(onsets, vec!["in_a", "in_b"]);

        // 4. Drum hit range matches linear scan exactly.
        let hr = idx.visible_hit_range(&proj.hits, v0, v1);
        let hit_addrs: Vec<&str> = proj.hits[hr].iter().map(|h| h.address.as_str()).collect();
        assert_eq!(hit_addrs, vec!["hit_2", "hit_3", "hit_4"]);
    });
}
