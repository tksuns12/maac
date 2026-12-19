use super::*;

#[test]
fn studio_app_mute_solo_precedence_and_dirty_title() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let proj = load_and_compile(&path).expect("compile hello");
    assert!(
        proj.tracks.len() >= 2,
        "expected at least 2 tracks in hello"
    );
    let first = proj.tracks[0].name.clone();
    let second = proj.tracks[1].name.clone();

    let (mut app, _) = StudioApp::new(None);
    app.saved_source = proj.bundle.sources.get(&proj.bundle.entry).cloned();
    let proj_title = proj.title.clone();
    app.project = Some(proj);

    assert!(!app.is_dirty());
    assert_eq!(app.title(), format!("MaaC Studio — {proj_title}"));

    // Changing saved baseline marks the document dirty in both flag and window title.
    app.saved_source = Some("// older\n".into());
    assert!(app.is_dirty());
    assert_eq!(app.title(), format!("MaaC Studio — {proj_title} *"));

    let proj_ref = app.project.as_ref().unwrap();
    // Muting track 0 silences only track 0.
    app.muted_tracks.insert(first.clone());
    assert_eq!(
        app.effective_muted_nodes(proj_ref),
        HashSet::from([first.clone()])
    );
    assert!(!app.audible_track_flags(proj_ref)[0]);
    assert!(app.audible_track_flags(proj_ref)[1]);

    // Soloing track 0 overrides mute and mutes track 1 instead.
    app.solo_tracks.insert(first.clone());
    let muted_under_solo = app.effective_muted_nodes(proj_ref);
    assert!(!muted_under_solo.contains(&first));
    assert!(muted_under_solo.contains(&second));
    assert!(app.audible_track_flags(proj_ref)[0]);
    assert!(!app.audible_track_flags(proj_ref)[1]);
}

#[test]
fn ai_first_workspace_defaults_and_drawers() {
    let (mut app, _) = StudioApp::new(None);
    assert_eq!(app.sidebar_tab, SidebarTab::Ai);
    assert!(app.show_collab);
    assert!(!app.show_daw_tools);
    assert!(!app.show_pins_drawer);

    let _ = app.update(Message::ToggleDawTools);
    assert!(app.show_daw_tools);
    let _ = app.update(Message::ToggleDawTools);
    assert!(!app.show_daw_tools);

    let _ = app.update(Message::SelectSidebarTab(SidebarTab::Arrange));
    assert_eq!(app.sidebar_tab, SidebarTab::Arrange);
    assert!(!app.show_collab);

    let _ = app.update(Message::OpenQuickPin);
    assert_eq!(app.sidebar_tab, SidebarTab::Ai);
    assert!(app.show_collab);
    assert!(app.show_pins_drawer);

    let _ = app.update(Message::PickWelcomeStarter("Warm lo-fi groove".into()));
    assert_eq!(app.welcome_prompt, "Warm lo-fi groove");
}

#[test]
fn updater_state_transitions_and_dirty_save_guard() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let proj = load_and_compile(&path).expect("compile hello");

    let (mut app, _) = StudioApp::new(None);
    assert_eq!(app.update_status, UpdateStatus::Idle);
    assert!(app.available_update.is_none());

    // Silent startup check errors remain completely quiet (offline-first).
    let _ = app.update(Message::UpdateCheckFinished {
        manual: false,
        result: Err("offline".into()),
    });
    assert_eq!(app.update_status, UpdateStatus::Idle);

    // Manual check reports UpToDate cleanly.
    let _ = app.update(Message::UpdateCheckFinished {
        manual: true,
        result: Ok(UpdateCheckOutcome::UpToDate {
            current: CURRENT_VERSION.into(),
        }),
    });
    assert_eq!(app.update_status, UpdateStatus::UpToDate);

    // Receiving a newer release surfaces the update banner.
    let info = UpdateInfo {
        version: "9.9.9".into(),
        tag: "v9.9.9".into(),
        release_url: format!("{RELEASES_PAGE_PREFIX}tag/v9.9.9"),
        release_summary: "Self-updater test release".into(),
        archive_name: Some("maac-studio-v9.9.9-aarch64-apple-darwin.tar.gz".into()),
        archive_url: Some(
            "https://github.com/tksuns12/maac/releases/download/v9.9.9/maac-studio-v9.9.9-aarch64-apple-darwin.tar.gz"
                .into(),
        ),
        sha256_url: Some(
            "https://github.com/tksuns12/maac/releases/download/v9.9.9/maac-studio-v9.9.9-aarch64-apple-darwin.tar.gz.sha256"
                .into(),
        ),
        archive_size_bytes: Some(12_000_000),
    };
    let _ = app.update(Message::UpdateCheckFinished {
        manual: false,
        result: Ok(UpdateCheckOutcome::Available(Box::new(info.clone()))),
    });
    assert_eq!(app.available_update, Some(info));
    assert!(!app.update_banner_dismissed);

    // Dirty project blocks install with a friendly save warning instead of losing edits.
    app.project = Some(proj);
    app.saved_source = Some("// unsaved diff\n".into());
    assert!(app.is_dirty());
    let _ = app.update(Message::InstallAvailableUpdate);
    assert!(matches!(app.update_status, UpdateStatus::Error(ref s) if s.contains("Save")));

    // Dismissing preserves available_update so clicking the footer badge re-opens it.
    let _ = app.update(Message::DismissUpdateBanner);
    assert!(app.update_banner_dismissed);
    assert!(app.available_update.is_some());
    let _ = app.update(Message::CheckForUpdates { manual: true });
    assert!(!app.update_banner_dismissed);
}

#[test]
fn view_code_focused_window_clamps_empty_and_stale_highlights() {
    let stale_hl = SourceHighlight {
        label: "note / stale".into(),
        start_line: 50,
        end_line: 60,
    };
    let empty: Vec<&str> = Vec::new();
    let (s, e) = view_code::focused_line_window(empty.len(), Some(&stale_hl), true);
    assert_eq!((s, e), (0, 0));
    assert!(empty[s..e].is_empty());

    let short = ["line 1", "line 2", "line 3", "line 4", "line 5"];
    let (s, e) = view_code::focused_line_window(short.len(), Some(&stale_hl), true);
    assert_eq!((s, e), (5, 5));
    assert!(short[s..e].is_empty());

    let huge_hl = SourceHighlight {
        label: "overflow".into(),
        start_line: usize::MAX,
        end_line: usize::MAX,
    };
    let (s, e) = view_code::focused_line_window(short.len(), Some(&huge_hl), true);
    assert!(s <= e && e <= short.len());
    assert!(short[s..e].is_empty());

    let normal_hl = SourceHighlight {
        label: "melody / n1".into(),
        start_line: 20,
        end_line: 25,
    };
    assert_eq!(
        view_code::focused_line_window(100, Some(&normal_hl), true),
        (6, 39)
    );
    assert_eq!(
        view_code::focused_line_window(100, Some(&normal_hl), false),
        (0, 100)
    );
}

#[test]
fn dirty_edits_are_protected_from_watcher_and_clean_reloads_still_apply() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let proj = load_and_compile(&path).expect("compile hello");
    let orig_src = proj.bundle.sources.get(&proj.bundle.entry).unwrap().clone();

    let (mut app, _) = StudioApp::new(None);
    let _ = app.update(Message::ProjectCompiled {
        path: path.clone(),
        is_reload: false,
        force_reload: false,
        project_gen: app.project_gen,
        result: Ok(Box::new(proj.clone())),
    });
    assert!(!app.is_dirty());
    let gen_after_open = app.project_gen;
    assert!(gen_after_open > 0);

    // 1. Clean (non-dirty) external reload applies seamlessly.
    let mut external_proj = proj.clone();
    let external_src = format!("{orig_src}\n// external clean edit\n");
    let entry_key = external_proj.bundle.entry.clone();
    Arc::make_mut(&mut external_proj.bundle)
        .sources
        .insert(entry_key, external_src.clone());
    let _ = app.update(Message::ProjectCompiled {
        path: path.clone(),
        is_reload: true,
        force_reload: false,
        project_gen: gen_after_open,
        result: Ok(Box::new(external_proj)),
    });
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .bundle
            .sources
            .get(&proj.bundle.entry)
            .map(String::as_str),
        Some(external_src.as_str())
    );
    assert!(!app.is_dirty());
    assert!(!app.pending_external_reload);

    // 2. Make an unsaved in-memory edit (dirty buffer + undo history).
    let unsaved_src = format!("{external_src}\n// unsaved studio edit\n");
    Arc::make_mut(&mut app.project.as_mut().unwrap().bundle)
        .sources
        .insert(proj.bundle.entry.clone(), unsaved_src.clone());
    app.undo_stack.push(external_src.clone());
    assert!(app.is_dirty());

    // 3. Watcher firing in Tick while dirty must NOT start auto-compile or drop undo_stack.
    app.auto_watch = true;
    app.last_self_save = None;
    app.pending_watch_at = Some(Instant::now() - Duration::from_secs(1));
    let _ = app.update(Message::Tick);
    assert!(!app.compiling, "dirty buffer must suppress watcher compile");
    assert!(app.pending_external_reload);
    assert_eq!(app.undo_stack.len(), 1);

    // 4. Even an already-in-flight auto reload arriving while dirty must be blocked.
    let mut newer_disk = proj.clone();
    let newer_disk_src = format!("{orig_src}\n// newer disk version\n");
    let newer_entry = newer_disk.bundle.entry.clone();
    Arc::make_mut(&mut newer_disk.bundle)
        .sources
        .insert(newer_entry, newer_disk_src.clone());
    let _ = app.update(Message::ProjectCompiled {
        path: path.clone(),
        is_reload: true,
        force_reload: false,
        project_gen: app.project_gen,
        result: Ok(Box::new(newer_disk.clone())),
    });
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .bundle
            .sources
            .get(&proj.bundle.entry)
            .map(String::as_str),
        Some(unsaved_src.as_str())
    );
    assert_eq!(app.undo_stack.len(), 1);
    assert!(app.pending_external_reload);

    // 5. Explicit user reload (`force_reload: true`) loads the disk version and clears the banner.
    let _ = app.update(Message::ProjectCompiled {
        path,
        is_reload: true,
        force_reload: true,
        project_gen: app.project_gen,
        result: Ok(Box::new(newer_disk)),
    });
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .bundle
            .sources
            .get(&proj.bundle.entry)
            .map(String::as_str),
        Some(newer_disk_src.as_str())
    );
    assert!(!app.pending_external_reload);
    assert!(!app.is_dirty());
}

#[test]
fn stale_project_gen_and_agent_running_guard_reject_races() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let proj = load_and_compile(&path).expect("compile hello");
    let orig_src = proj.bundle.sources.get(&proj.bundle.entry).unwrap().clone();

    let (mut app, _) = StudioApp::new(None);
    let _ = app.update(Message::ProjectCompiled {
        path: path.clone(),
        is_reload: false,
        force_reload: false,
        project_gen: app.project_gen,
        result: Ok(Box::new(proj.clone())),
    });
    let gen_a = app.project_gen;

    // While an AI turn is running, watcher auto-reloads and concurrent user edits are suppressed.
    app.agent_running = true;
    app.last_self_save = Some(Instant::now() - Duration::from_secs(5));
    app.pending_watch_at = Some(Instant::now() - Duration::from_secs(1));
    let _ = app.update(Message::Tick);
    assert!(!app.compiling);
    assert!(app.pending_watch_at.is_none());

    app.undo_stack.push("// old".into());
    let _ = app.update(Message::Undo);
    assert!(!app.editing, "Undo must be blocked while agent_running");
    let _ = app.update(Message::SaveToDisk);
    assert!(app
        .last_reload_note
        .as_deref()
        .is_some_and(|s| s.contains("Wait for AI")));

    // Switch project (increments project_gen and clears in-flight flags).
    let _ = app.begin_open_project(path.clone());
    let gen_b = app.project_gen;
    assert_ne!(gen_a, gen_b);
    assert!(!app.agent_running);
    assert!(app.compiling);

    // Stale async completions from gen_a are cleanly dropped without mutating gen_b state.
    let mut stale_proj = proj.clone();
    Arc::make_mut(&mut stale_proj.bundle)
        .sources
        .insert(proj.bundle.entry.clone(), "// stale gen_a\n".into());

    let _ = app.update(Message::NoteEditApplied {
        project_gen: gen_a,
        prev_source: orig_src.clone(),
        summary: "stale edit".into(),
        result: Ok(Box::new(stale_proj.clone())),
    });
    let _ = app.update(Message::FreezeFinished {
        project_gen: gen_a,
        prev_source: orig_src.clone(),
        target: SlotTarget::MasterInsert,
        result: Err("stale freeze err".into()),
    });
    let _ = app.update(Message::AgentTurnFinished {
        project_gen: gen_a,
        before_source: orig_src.clone(),
        before_project: Box::new(proj.clone()),
        prompt_label: "stale".into(),
        result: Err("stale agent err".into()),
    });
    let _ = app.update(Message::ProjectCompiled {
        path,
        is_reload: true,
        force_reload: false,
        project_gen: gen_a,
        result: Ok(Box::new(stale_proj)),
    });

    assert!(
        app.compiling,
        "stale compile must not clear new compile flag"
    );
    assert!(app.edit_error.is_none());
    assert!(app.collab_chat.is_empty());
    assert_eq!(
        app.project
            .as_ref()
            .unwrap()
            .bundle
            .sources
            .get(&proj.bundle.entry)
            .map(String::as_str),
        Some(orig_src.as_str())
    );
}

#[test]
fn undo_and_redo_preserve_revisions_when_restore_fails() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let proj = load_and_compile(&path).expect("compile hello");
    let current_src = proj.bundle.sources.get(&proj.bundle.entry).unwrap().clone();
    let earlier_src = format!("{current_src}\n// earlier revision\n");

    let (mut app, _) = StudioApp::new(None);
    let _ = app.update(Message::ProjectCompiled {
        path,
        is_reload: false,
        force_reload: false,
        project_gen: app.project_gen,
        result: Ok(Box::new(proj.clone())),
    });
    let gen = app.project_gen;
    app.undo_stack.push(earlier_src.clone());

    // Start Undo -> revision stays on undo_stack until restore succeeds.
    let _ = app.update(Message::Undo);
    assert!(app.editing);
    assert_eq!(app.undo_stack, vec![earlier_src.clone()]);

    // Simulate failed restore -> undo_stack keeps the revision intact.
    let _ = app.update(Message::HistoryRestored {
        project_gen: gen,
        kind: HistoryRestoreKind::Undo,
        prev_source: current_src.clone(),
        result: Err("simulated parse failure".into()),
    });
    assert!(!app.editing);
    assert!(app.edit_error.is_some());
    assert_eq!(app.undo_stack, vec![earlier_src.clone()]);
    assert!(app.redo_stack.is_empty());

    // Retry Undo and succeed -> pops undo_stack and pushes onto redo_stack.
    let _ = app.update(Message::Undo);
    let _ = app.update(Message::HistoryRestored {
        project_gen: gen,
        kind: HistoryRestoreKind::Undo,
        prev_source: current_src.clone(),
        result: Ok(Box::new(proj)),
    });
    assert!(!app.editing);
    assert!(app.edit_error.is_none());
    assert!(app.undo_stack.is_empty());
    assert_eq!(app.redo_stack, vec![current_src.clone()]);

    // Start Redo and fail -> redo_stack keeps the revision intact.
    let _ = app.update(Message::Redo);
    assert!(app.editing);
    assert_eq!(app.redo_stack, vec![current_src.clone()]);
    let _ = app.update(Message::HistoryRestored {
        project_gen: gen,
        kind: HistoryRestoreKind::Redo,
        prev_source: earlier_src,
        result: Err("simulated compile failure".into()),
    });
    assert!(!app.editing);
    assert!(app.edit_error.is_some());
    assert_eq!(app.redo_stack, vec![current_src]);
    assert!(app.undo_stack.is_empty());
}

#[test]
fn collab_seek_clamps_and_accept_reject_surface_write_errors() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/hello.maac");
    let proj = load_and_compile(&path).expect("compile hello");
    let orig_src = proj.bundle.sources.get(&proj.bundle.entry).unwrap().clone();

    let (mut app, _) = StudioApp::new(None);
    let _ = app.update(Message::ProjectCompiled {
        path,
        is_reload: false,
        force_reload: false,
        project_gen: app.project_gen,
        result: Ok(Box::new(proj.clone())),
    });

    // Review pin past EOF must clamp via `seek_to`.
    app.collab_pins.push(ReviewPin {
        id: 42,
        frame: proj.total_frames.saturating_add(99_999),
        end_frame: None,
        bar_label: "Bar 999.1".into(),
        track: None,
        text: "Check ending".into(),
        resolved: false,
        created_by: PinAuthor::Human,
    });
    let _ = app.update(Message::JumpToReviewPin(42));
    assert_eq!(app.playhead_frame, proj.total_frames.saturating_sub(1));

    // Point `entry_path` at a directory so `std::fs::write` deterministically fails.
    let unwritable_dir =
        std::env::temp_dir().join(format!("maac-studio-unwritable-dir-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&unwritable_dir);

    let mut bad_proj = proj.clone();
    bad_proj.entry_path = unwritable_dir.clone();
    let after_src = format!("{orig_src}\n// ai edit\n");
    let mut after_files = BTreeMap::new();
    after_files.insert(bad_proj.bundle.entry.clone(), after_src.clone());
    let mut before_files = BTreeMap::new();
    before_files.insert(bad_proj.bundle.entry.clone(), orig_src.clone());

    app.saved_source = Some("// baseline".into());
    app.ab_comparison = Some(AbComparison {
        label: "Test AI edit".into(),
        before_source: orig_src,
        before_files,
        before_project: bad_proj.clone(),
        after_source: after_src,
        after_files,
        after_project: bad_proj,
        active_side: AbSide::After,
        highlight: Default::default(),
    });

    let _ = app.update(Message::AcceptAiEdit);
    assert!(app.edit_error.is_some());
    assert!(
        app.ab_comparison.is_some(),
        "failed AcceptAiEdit must preserve A/B comparison"
    );
    assert_eq!(app.saved_source.as_deref(), Some("// baseline"));
    assert!(app.undo_stack.is_empty());

    app.edit_error = None;
    let _ = app.update(Message::RejectAiEdit);
    assert!(app.edit_error.is_some());
    assert!(
        app.ab_comparison.is_some(),
        "failed RejectAiEdit must preserve A/B comparison"
    );
    assert_eq!(app.saved_source.as_deref(), Some("// baseline"));

    let _ = std::fs::remove_dir_all(&unwritable_dir);
}

#[test]
fn run_blocking_resolves_value_and_handles_panic_cleanly() {
    let ok = iced::futures::executor::block_on(run_blocking(|| 40 + 2));
    assert_eq!(ok, Ok(42));

    let panicked = iced::futures::executor::block_on(run_blocking(|| -> i32 {
        panic!("intentional worker panic test");
    }));
    assert_eq!(panicked, Err(()));
}
