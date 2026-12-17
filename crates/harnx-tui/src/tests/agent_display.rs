//! Assistant discovery and picker selection consumers.

use super::*;
use harnx_runtime::config::NatsRouting;

// --- Display discovery consumers ---------------------------------------------

const DEFAULT_ROUTING_AGENTS: &[&str] = &[
    "agent-default@shared",
    "agent-foreign@other",
    "agent-local",
    "test-package/agent-package",
];
const CLUSTER_ROUTING_AGENTS: &[&str] = &["agent-default", "agent-foreign@other"];

fn agent_display_test_config(root: &std::path::Path, routing: NatsRouting) -> GlobalConfig {
    create_agent_stubs(&root.join("agents"), &["agent-local"]);
    create_agent_stubs(
        &root.join("packages/test-package/agents"),
        &["agent-package"],
    );
    std::fs::write(
        root.join("agents/agent-subagent.md"),
        "---\nrole: subagent\n---\nSubagent",
    )
    .unwrap();
    let servers_dir = root.join("nats_servers");
    std::fs::create_dir_all(&servers_dir).unwrap();
    std::fs::write(
        servers_dir.join("shared.yaml"),
        "url: nats://127.0.0.1:4222\nagents:\n  - name: agent-default\n    role: assistant\n  - name: agent-remote-subagent\n    role: subagent\n",
    )
    .unwrap();
    std::fs::write(
        servers_dir.join("other.yaml"),
        "url: nats://127.0.0.1:4223\nagents:\n  - name: agent-foreign\n    role: assistant\n",
    )
    .unwrap();

    // Keep the mock model and no active session: these consumers only read fixtures,
    // so neither Config::load_from_file nor a broker connection is needed.
    let config = test_config();
    {
        let mut guard = config.write();
        guard.nats_routing = routing;
        guard.nats_servers = Config::load_nats_servers_from_dir(&servers_dir).unwrap();
    }
    config
}

fn assert_agent_display_picker(modal: &Option<crate::types::ModalState>, expected: &[&str]) {
    let Some(crate::types::ModalState::AgentPicker {
        agents,
        selected,
        query,
        ..
    }) = modal
    else {
        panic!("expected AgentPicker, got {modal:?}");
    };
    assert_eq!(agents, expected);
    assert_eq!(*selected, 0);
    assert!(query.is_empty());
}

#[tokio::test]
async fn agent_display_startup_default_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), NatsRouting::Default);

    let modal = Tui::resolve_initial_modal(&config).await;
    assert_agent_display_picker(&modal, DEFAULT_ROUTING_AGENTS);
}

#[tokio::test]
async fn agent_display_startup_cluster_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), NatsRouting::Cluster("shared".into()));

    let modal = Tui::resolve_initial_modal(&config).await;
    assert_agent_display_picker(&modal, CLUSTER_ROUTING_AGENTS);
}

#[tokio::test]
async fn agent_display_open_picker_default_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), NatsRouting::Default);
    let mut tui = Tui::init(&config).await.unwrap();

    tui.open_agent_picker().await;
    assert_agent_display_picker(&tui.app.modal, DEFAULT_ROUTING_AGENTS);
}

#[tokio::test]
async fn agent_display_open_picker_cluster_routing() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), NatsRouting::Cluster("shared".into()));
    let mut tui = Tui::init(&config).await.unwrap();

    tui.open_agent_picker().await;
    assert_agent_display_picker(&tui.app.modal, CLUSTER_ROUTING_AGENTS);
}

async fn assert_agent_completions(routing: NatsRouting, expected: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), routing);
    let tui = Tui::init(&config).await.unwrap();

    for line in [".agent agent", ".session "] {
        let mut agents: Vec<String> = tui
            .compute_completions(line, line.len())
            .await
            .into_iter()
            .map(|(agent, _)| agent)
            .collect();
        agents.sort();
        assert_eq!(agents, expected, "completion for {line:?}");
    }
}

#[tokio::test]
async fn agent_display_completion_default_routing() {
    assert_agent_completions(NatsRouting::Default, DEFAULT_ROUTING_AGENTS).await;
}

#[tokio::test]
async fn agent_display_completion_cluster_routing() {
    assert_agent_completions(
        NatsRouting::Cluster("shared".into()),
        CLUSTER_ROUTING_AGENTS,
    )
    .await;
}

async fn assert_escape_reopens_picker(routing: NatsRouting, expected: &[&str]) {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), routing);
    let mut tui = Tui::init(&config).await.unwrap();
    // Match the startup SessionPicker origin without fetching sessions over NATS.
    tui.app.modal = Some(crate::types::ModalState::SessionPicker {
        sessions: vec![],
        selected: 0,
        origin_agent: None,
        origin_session: None,
        error: None,
        match_context: None,
    });

    tui.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
        .await
        .unwrap();
    assert_agent_display_picker(&tui.app.modal, expected);
    assert!(config.read().session.is_none());
    assert!(!tui.app.should_quit);
}

#[tokio::test]
async fn agent_display_escape_reopens_picker_default_routing() {
    assert_escape_reopens_picker(NatsRouting::Default, DEFAULT_ROUTING_AGENTS).await;
}

#[tokio::test]
async fn agent_display_escape_reopens_picker_cluster_routing() {
    assert_escape_reopens_picker(
        NatsRouting::Cluster("shared".into()),
        CLUSTER_ROUTING_AGENTS,
    )
    .await;
}

async fn assert_remote_picker_selection(
    routing: NatsRouting,
    selection: &str,
    expected_target: (&str, &str),
    local_collision: bool,
) {
    let (expected_agent, expected_cluster) = expected_target;
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = agent_display_test_config(tmp.path(), routing);
    if local_collision {
        create_agent_stubs(&tmp.path().join("agents"), &[expected_agent]);
    }
    // Session lookup should fail at URL parsing, never dial a broker. Selection
    // itself only validates the catalog and must still advance to SessionPicker.
    for server in &mut config.write().nats_servers {
        server.url = "invalid://picker-test".into();
    }
    let mut tui = Tui::init(&config).await.unwrap();
    tui.open_agent_picker().await;
    let Some(crate::types::ModalState::AgentPicker {
        agents, selected, ..
    }) = &mut tui.app.modal
    else {
        panic!("expected AgentPicker");
    };
    *selected = agents.iter().position(|name| name == selection).unwrap();

    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();

    assert_eq!(
        config.read().remote_agent,
        Some((expected_agent.into(), expected_cluster.into()))
    );
    assert!(
        config.read().agent.is_none(),
        "must not activate a local agent"
    );
    let Some(crate::types::ModalState::SessionPicker {
        sessions, error, ..
    }) = &tui.app.modal
    else {
        panic!("expected SessionPicker, got {:?}", tui.app.modal);
    };
    assert!(sessions.is_empty());
    assert!(error.is_some(), "invalid URL must fail session lookup");
}

#[tokio::test]
async fn agent_display_enter_selects_bare_remote_without_local_agent() {
    assert_remote_picker_selection(
        NatsRouting::Cluster("shared".into()),
        "agent-default",
        ("agent-default", "shared"),
        false,
    )
    .await;
}

#[tokio::test]
async fn agent_display_enter_prefers_default_remote_over_local_collision() {
    assert_remote_picker_selection(
        NatsRouting::Cluster("shared".into()),
        "agent-default",
        ("agent-default", "shared"),
        true,
    )
    .await;
}

#[tokio::test]
async fn agent_display_enter_preserves_explicit_remote_in_cluster_mode() {
    assert_remote_picker_selection(
        NatsRouting::Cluster("shared".into()),
        "agent-foreign@other",
        ("agent-foreign", "other"),
        false,
    )
    .await;
}

#[tokio::test]
async fn agent_display_enter_preserves_explicit_remote_in_default_mode() {
    assert_remote_picker_selection(
        NatsRouting::Default,
        "agent-default@shared",
        ("agent-default", "shared"),
        false,
    )
    .await;
}

#[tokio::test]
async fn agent_picker_enter_activates_agent_immediately() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());

    // Create a real agent .md file so use_agent_by_name succeeds.
    let agents_dir = tmp.path().join("agents");
    create_agent_stubs(&agents_dir, &["hermes"]);

    let config = picker_test_config();
    let mut tui = Tui::init(&config).await.unwrap();

    tui.app.modal = Some(crate::types::ModalState::AgentPicker {
        agents: vec!["hermes".into()],
        selected: 0,
        query: String::new(),
        resume: Default::default(),
    });

    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();

    assert!(config.read().remote_agent.is_none());
    // Agent should be activated immediately on config.
    let agent_name = config.read().agent.as_ref().map(|a| a.name().to_string());
    assert_eq!(
        agent_name.as_deref(),
        Some("hermes"),
        "agent must be set immediately on Enter"
    );
}

fn remote_submit_test_config(root: &std::path::Path, routing: NatsRouting) -> GlobalConfig {
    let config = agent_display_test_config(root, routing);
    // Keep any accidental broker resolution failing immediately at URL parsing.
    for server in &mut config.write().nats_servers {
        server.url = "invalid://picker-test".into();
    }
    config
}

async fn assert_idle_enter_submits_for_remote_agent(
    routing: NatsRouting,
    agent_ref: &str,
    expected_target: (&str, &str),
) {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let _nats_env = NatsEnvReset::clear();

    let config = remote_submit_test_config(tmp.path(), routing);
    {
        let mut cfg = config.write();
        cfg.use_agent_by_name(agent_ref).unwrap();
        cfg.use_session(Some("remote-session")).unwrap();
        assert!(cfg.agent.is_none());
        assert_eq!(
            cfg.remote_agent,
            Some((expected_target.0.into(), expected_target.1.into()))
        );
    }

    let expected_storage_key = config.read().session.as_ref().unwrap().storage_key();

    let mut tui = Tui::init(&config).await.unwrap();
    tui.set_input_text("hello remote");

    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();

    assert!(
        tui.app.modal.is_none(),
        "idle Enter with remote agent and session must not open a picker, got {:?}",
        tui.app.modal
    );
    assert!(
        tui.app.transcript.iter().any(
            |item| matches!(item, TranscriptItem::UserText { text, .. } if text == "hello remote")
        ),
        "expected submitted message in transcript"
    );
    assert_eq!(tui.app.input.lines().join("\n"), "");
    assert_eq!(
        tui.active_remote_session,
        Some((expected_storage_key, expected_target.1.into()))
    );
    tui.retire_prompt_task();
    assert!(
        !harnx_core::config_paths::nats_runtime_dir().exists(),
        "must not start or join the shared local broker"
    );
}

#[tokio::test]
async fn idle_enter_with_remote_agent_and_session_submits_without_opening_agent_picker() {
    assert_idle_enter_submits_for_remote_agent(
        NatsRouting::Default,
        "agent-default@shared",
        ("agent-default", "shared"),
    )
    .await;
}

#[tokio::test]
async fn idle_enter_with_cluster_routed_remote_agent_and_session_submits_without_opening_agent_picker(
) {
    assert_idle_enter_submits_for_remote_agent(
        NatsRouting::Cluster("shared".into()),
        "agent-default",
        ("agent-default", "shared"),
    )
    .await;
}

#[tokio::test]
async fn idle_enter_with_remote_agent_without_session_opens_session_picker() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let _nats_env = NatsEnvReset::clear();

    let config = remote_submit_test_config(tmp.path(), NatsRouting::Default);
    config
        .write()
        .use_agent_by_name("agent-default@shared")
        .unwrap();

    let mut tui = Tui::init(&config).await.unwrap();
    tui.picker_sessions_override = Some(Arc::new(|_cfg, _abort| {
        Box::pin(async {
            crate::lifecycle::PickerSessions {
                sessions: vec![],
                error: None,
                match_context: None,
            }
        })
    }));
    tui.set_input_text("hello remote");

    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();

    assert!(
        matches!(
            &tui.app.modal,
            Some(crate::types::ModalState::SessionPicker {
                origin_agent: Some(agent),
                origin_session: None,
                ..
            }) if agent == "agent-default@shared"
        ),
        "expected SessionPicker for active remote agent without session, got {:?}",
        tui.app.modal
    );
    assert_eq!(tui.app.input.lines().join("\n"), "hello remote");
    assert!(!tui
        .app
        .transcript
        .iter()
        .any(|item| matches!(item, TranscriptItem::UserText { .. })));
    tui.retire_picker_refresh();
    assert!(
        !harnx_core::config_paths::nats_runtime_dir().exists(),
        "must not start or join the shared local broker"
    );
}

#[tokio::test]
async fn idle_enter_without_active_agent_opens_agent_picker() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let _nats_env = NatsEnvReset::clear();

    let config = remote_submit_test_config(tmp.path(), NatsRouting::Default);
    let mut tui = Tui::init(&config).await.unwrap();
    tui.set_input_text("hello nobody");

    tui.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await
        .unwrap();

    assert_agent_display_picker(&tui.app.modal, DEFAULT_ROUTING_AGENTS);
    assert_eq!(tui.app.input.lines().join("\n"), "hello nobody");
    assert!(!tui
        .app
        .transcript
        .iter()
        .any(|item| matches!(item, TranscriptItem::UserText { .. })));
    tui.retire_resume_load();
    assert!(
        !harnx_core::config_paths::nats_runtime_dir().exists(),
        "must not start or join the shared local broker"
    );
}
