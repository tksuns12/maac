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
