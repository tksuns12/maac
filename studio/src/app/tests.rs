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
