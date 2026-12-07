//! Agent-picker resume rows: routing to the right cluster and agent, and
//! one-step activation including its failure paths.

use super::*;

// --- Routing ----------------------------------------------------------------------

/// `coder` (default cluster, shown bare) and `coder@other` share a name;
/// `reviewer` shares a session id with both.
fn duplicate_listings() -> HashMap<&'static str, Listing> {
    HashMap::from([
        (
            "shared",
            Listing::Ready(vec![
                matching("dup", "coder", 30),
                matching("dup", "reviewer", 20),
            ]),
        ),
        ("other", Listing::Ready(vec![matching("dup", "coder", 10)])),
    ])
}

#[tokio::test(flavor = "multi_thread")]
async fn duplicate_agent_names_and_session_ids_activate_their_own_target() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let targets = [
        (
            resume_item("shared", "coder", "dup"),
            "coder",
            remote("coder", "shared"),
        ),
        (
            resume_item("shared", "reviewer", "dup"),
            "reviewer",
            remote("reviewer", "shared"),
        ),
        (
            resume_item("other", "coder", "dup"),
            "coder@other",
            remote("coder", "other"),
        ),
    ];
    for (item, display, route) in targets {
        let config = cluster_config(tmp.path());
        let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
        install_loader(harness.tui(), duplicate_listings());
        let tui = harness.tui();
        tui.open_agent_picker().await;
        wait_for(tui, "all suggestions", |tui| resume_count(tui) == 3).await;
        let shown = picker(tui)
            .3
            .candidates
            .iter()
            .find(|candidate| candidate.item() == item)
            .map(|candidate| candidate.display.clone());
        assert_eq!(shown.as_deref(), Some(display), "{item:?}");
        select(tui, &item).await;
        press(tui, KeyCode::Enter).await;
        assert_eq!(active(&config), (route, Some("dup".into())), "{item:?}");
    }
}

// --- One-step activation ------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn one_step_resume_matches_two_step_flow() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let mut target = matching("s-target", "coder", 10);
    target.unread = true;

    // One step: Enter on the suggestion.
    let one_config = cluster_config(tmp.path());
    let mut one = TuiTestHarness::with_config_and_size(one_config.clone(), 90, 16).await;
    install_loader(
        one.tui(),
        HashMap::from([("other", Listing::Ready(vec![target.clone()]))]),
    );
    let tui = one.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the suggestion", |tui| resume_count(tui) == 1).await;
    assert_eq!(
        selected_item(tui),
        Some(resume_item("other", "coder", "s-target"))
    );
    press(tui, KeyCode::Enter).await;
    tui.flush_history_work_for_test().await;

    // Two steps: the agent, then the session in the session picker.
    let two_config = cluster_config(tmp.path());
    let mut two = TuiTestHarness::with_config_and_size(two_config.clone(), 90, 16).await;
    install_loader(two.tui(), HashMap::new());
    install_session_listing(two.tui(), vec![target]);
    let tui = two.tui();
    tui.open_agent_picker().await;
    select(tui, &AgentPickerItem::Agent("coder@other".into())).await;
    press(tui, KeyCode::Enter).await;
    wait_for(tui, "the session listing", |tui| {
        matches!(&tui.app.modal, Some(ModalState::SessionPicker { sessions, .. }) if sessions.len() == 1)
    })
    .await;
    press(tui, KeyCode::Down).await;
    press(tui, KeyCode::Enter).await;
    tui.flush_history_work_for_test().await;

    assert_eq!(
        active(&one_config),
        (remote("coder", "other"), Some("s-target".into()))
    );
    assert_eq!(active(&one_config), active(&two_config));
    let (one, two) = (one.tui(), two.tui());
    assert!(one.app.modal.is_none() && two.app.modal.is_none());
    assert!(one.app.current_session_unread);
    assert_eq!(
        one.app.current_session_unread,
        two.app.current_session_unread
    );
    assert_eq!(
        format!("{:?}", one.app.transcript),
        format!("{:?}", two.app.transcript)
    );
    assert_eq!(
        one.config.read().active_agent_ref(),
        two.config.read().active_agent_ref()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_agent_activation_keeps_picker_open_with_error() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
    install_loader(
        harness.tui(),
        HashMap::from([("missing", Listing::Ready(vec![matching("s1", "ghost", 10)]))]),
    );
    // A picker entry routed to a cluster that isn't configured: listing
    // works in this test, activation can't.
    let tui = harness.tui();
    tui.app.modal = Some(ModalState::agent_picker(vec![
        "ghost@missing".into(),
        "coder".into(),
    ]));
    tui.spawn_resume_load();
    wait_for(tui, "the suggestion", |tui| resume_count(tui) == 1).await;

    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .expect("activation failure must not end the TUI");
    let error = picker(tui).3.error.clone().expect("error shown in picker");
    assert!(error.contains("missing"), "{error}");
    assert_eq!(active(&config), (None, None));
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(
        rendered.contains("remote agent validation failed"),
        "{rendered}"
    );
    assert!(rendered.contains(RESUME_SECTION_HEADER), "{rendered}");

    // The error clears on the next navigation.
    press(harness.tui(), KeyCode::Down).await;
    assert_eq!(picker(harness.tui()).3.error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_session_switch_from_startup_lands_in_session_picker() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
    install_loader(
        harness.tui(),
        HashMap::from([("shared", Listing::Ready(vec![matching("s1", "coder", 10)]))]),
    );
    install_session_listing(harness.tui(), vec![matching("s1", "coder", 10)]);
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the suggestion", |tui| resume_count(tui) == 1).await;
    tui.resume_session_failure = Some("session s1 is gone".into());
    press(tui, KeyCode::Enter).await;

    assert_eq!(active(&config), (remote("coder", "shared"), None));
    assert_eq!(
        session_picker_error(tui).as_deref(),
        Some("session s1 is gone")
    );
    wait_for(tui, "the session listing", |tui| {
        matches!(&tui.app.modal, Some(ModalState::SessionPicker { sessions, .. }) if sessions.len() == 1)
    })
    .await;
    assert_eq!(
        session_picker_error(tui).as_deref(),
        Some("session s1 is gone"),
        "a successful refresh keeps the activation error"
    );
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(rendered.contains("session s1 is gone"), "{rendered}");

    // Startup had no origin: Esc goes back to the agent picker.
    let tui = harness.tui();
    press(tui, KeyCode::Esc).await;
    assert!(matches!(
        tui.app.modal,
        Some(ModalState::AgentPicker { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_session_switch_from_active_session_restores_it_on_esc() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = resume_config(tmp.path(), NatsRouting::Default);
    {
        let mut guard = config.write();
        guard.use_agent_by_name("apollo").unwrap();
        guard.use_session(Some("old-session")).unwrap();
    }
    let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
    install_loader(
        harness.tui(),
        HashMap::from([("shared", Listing::Ready(vec![matching("s1", "coder", 10)]))]),
    );
    install_session_listing(harness.tui(), vec![matching("s1", "coder", 10)]);
    let tui = harness.tui();
    // `.agent` opens the picker over the active session.
    tui.open_agent_picker().await;
    wait_for(tui, "the suggestion", |tui| resume_count(tui) == 1).await;
    tui.resume_session_failure = Some("session s1 is gone".into());
    press(tui, KeyCode::Enter).await;

    assert_eq!(active(&config), (remote("coder", "shared"), None));
    wait_for(tui, "the session listing", |tui| {
        matches!(&tui.app.modal, Some(ModalState::SessionPicker { sessions, .. }) if sessions.len() == 1)
    })
    .await;
    assert_eq!(
        session_picker_error(tui).as_deref(),
        Some("session s1 is gone")
    );

    press(tui, KeyCode::Esc).await;
    assert!(tui.app.modal.is_none(), "{:?}", tui.app.modal);
    let cfg = config.read();
    assert!(cfg.remote_agent.is_none());
    assert_eq!(cfg.agent.as_ref().map(|agent| agent.name()), Some("apollo"));
    assert_eq!(
        cfg.session.as_ref().map(|session| session.id()),
        Some("old-session")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_on_startup_picker_with_suggestions_still_exits() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    install_loader(
        harness.tui(),
        HashMap::from([("shared", Listing::Ready(vec![matching("s1", "coder", 10)]))]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the suggestion", |tui| resume_count(tui) == 1).await;
    press(tui, KeyCode::Esc).await;
    assert!(tui.app.should_quit, "Esc on the startup picker exits");
}
