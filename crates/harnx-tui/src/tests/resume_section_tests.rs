//! "Resume session:" section of the agent picker: row mapping, background
//! per-cluster loading (gating, merging, fencing, cancellation, failures)
//! and one-step activation.

use super::{create_agent_stubs, normalize_screen, test_config};
use crate::lifecycle::PickerSessions;
use crate::resume_candidates::{ResumeCandidate, TestResumeLoader};
use crate::test_utils::{TestEnvironment, TuiTestHarness, ENV_LOCK};
use crate::types::{
    AgentPickerItem, AgentPickerRow, ModalState, ResumeSection, Tui, TuiEvent,
    AGENT_SECTION_HEADER, RESUME_SECTION_HEADER,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use harnx_core::execution_context::{
    ExecutionContextObservation, GitRemoteObservation, GitRepositoryObservation,
    EXECUTION_CONTEXT_VERSION,
};
use harnx_runtime::config::{Config, GlobalConfig, NatsRouting, PickerQueryContext, SessionMeta};
use harnx_runtime::utils::AbortSignal;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;

fn observation(repo: &str, branch: &str, cwd: &str) -> ExecutionContextObservation {
    ExecutionContextObservation {
        version: EXECUTION_CONTEXT_VERSION,
        observed_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        workspace_root: cwd.to_string(),
        working_directory: cwd.to_string(),
        repository: Some(GitRepositoryObservation {
            worktree_root: cwd.to_string(),
            branch: Some(branch.to_string()),
            remotes: vec![GitRemoteObservation {
                name: "origin".to_string(),
                repository: repo.to_string(),
                primary: true,
            }],
        }),
        provenance: None,
    }
}

/// The checkout the tests run "in".
fn here() -> ExecutionContextObservation {
    observation("github.com/acme/harnx", "feat-x", "/work/harnx")
}

fn elsewhere() -> ExecutionContextObservation {
    observation("github.com/acme/other", "main", "/work/other")
}

fn session_at(
    id: &str,
    agent: &str,
    secs: u64,
    context: ExecutionContextObservation,
) -> SessionMeta {
    SessionMeta {
        parent_session_id: None,
        id: id.to_string(),
        session_id: Some(id.to_string()),
        agent_name: Some(agent.to_string()),
        title: Some(format!("{agent} work")),
        user_id: None,
        modified: Some(std::time::UNIX_EPOCH + Duration::from_secs(secs)),
        contexts: vec![context],
        unread: false,
    }
}

/// A session recorded in the current checkout.
fn matching(id: &str, agent: &str, secs: u64) -> SessionMeta {
    session_at(id, agent, secs, here())
}

/// How the fake listing of one cluster behaves.
#[derive(Clone)]
enum Listing {
    Ready(Vec<SessionMeta>),
    /// Waits for a permit on the semaphore, then returns the sessions.
    Gated(Arc<Semaphore>, Vec<SessionMeta>),
    Fail,
}

/// Observes the fake listings: how many finished and the abort signals
/// each cluster task was given.
#[derive(Clone, Default)]
struct LoadProbe {
    state: Arc<Mutex<ProbeState>>,
}

#[derive(Default)]
struct ProbeState {
    finished: usize,
    /// Listings that completed or were dropped by cancellation.
    ended: usize,
    aborts: Vec<(String, AbortSignal)>,
}

/// Counts a fake listing as ended when its future completes or is dropped.
struct EndGuard(Arc<Mutex<ProbeState>>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.0.lock().unwrap().ended += 1;
    }
}

impl LoadProbe {
    fn finished(&self) -> usize {
        self.state.lock().unwrap().finished
    }

    fn ended(&self) -> usize {
        self.state.lock().unwrap().ended
    }

    fn listed(&self) -> usize {
        self.state.lock().unwrap().aborts.len()
    }

    fn abort_for(&self, cluster: &str) -> AbortSignal {
        self.state
            .lock()
            .unwrap()
            .aborts
            .iter()
            .rev()
            .find(|(name, _)| name == cluster)
            .map(|(_, abort)| abort.clone())
            .unwrap_or_else(|| panic!("cluster {cluster} was never listed"))
    }
}

fn install_loader(tui: &mut Tui, listings: HashMap<&str, Listing>) -> LoadProbe {
    let listings: HashMap<String, Listing> = listings
        .into_iter()
        .map(|(cluster, listing)| (cluster.to_string(), listing))
        .collect();
    let probe = LoadProbe::default();
    let hook = probe.clone();
    tui.resume_load_override = Some(TestResumeLoader {
        list: Arc::new(move |cluster, abort| {
            hook.state
                .lock()
                .unwrap()
                .aborts
                .push((cluster.clone(), abort));
            let listing = listings.get(&cluster).cloned();
            let state = hook.state.clone();
            let guard = EndGuard(hook.state.clone());
            Box::pin(async move {
                let _guard = guard;
                let listed = match listing {
                    None => Ok(Vec::new()),
                    Some(Listing::Ready(sessions)) => Ok(sessions),
                    Some(Listing::Gated(gate, sessions)) => {
                        let _permit = gate.acquire().await.unwrap();
                        Ok(sessions)
                    }
                    Some(Listing::Fail) => Err(anyhow::anyhow!("cluster {cluster} unreachable")),
                };
                state.lock().unwrap().finished += 1;
                listed
            })
        }),
        context: Arc::new(|mode| PickerQueryContext {
            observation: here(),
            mode,
        }),
        timeout: None,
    });
    probe
}

/// Session listings for the two-step flow and for the session picker a
/// failed resume opens: always succeed with `sessions`.
fn install_session_listing(tui: &mut Tui, sessions: Vec<SessionMeta>) {
    tui.picker_sessions_override = Some(Arc::new(move |_config, _abort| {
        let sessions = sessions.clone();
        Box::pin(async move {
            PickerSessions {
                sessions,
                error: None,
                match_context: None,
            }
        })
    }));
}

/// Clusters `shared` (coder, reviewer) and `other` (coder), unreachable by
/// URL so nothing dials a broker; local agents apollo and hermes.
fn resume_config(root: &std::path::Path, routing: NatsRouting) -> GlobalConfig {
    create_agent_stubs(&root.join("agents"), &["apollo", "hermes"]);
    let servers = root.join("nats_servers");
    std::fs::create_dir_all(&servers).unwrap();
    std::fs::write(
        servers.join("shared.yaml"),
        "url: nats://127.0.0.1:4222\nagents:\n  - name: coder\n    role: assistant\n  - name: reviewer\n    role: assistant\n  - name: helper\n    role: subagent\n",
    )
    .unwrap();
    std::fs::write(
        servers.join("other.yaml"),
        "url: nats://127.0.0.1:4223\nagents:\n  - name: coder\n    role: assistant\n",
    )
    .unwrap();
    let config = test_config();
    {
        let mut guard = config.write();
        guard.nats_routing = routing;
        guard.nats_servers = Config::load_nats_servers_from_dir(&servers).unwrap();
        for server in &mut guard.nats_servers {
            server.url = "invalid://resume-test".into();
        }
    }
    config
}

/// Cluster-client mode on `shared`: the picker lists `coder`, `reviewer`
/// (bare, default cluster) and `coder@other`.
fn cluster_config(root: &std::path::Path) -> GlobalConfig {
    resume_config(root, NatsRouting::Cluster("shared".into()))
}

async fn drain(tui: &mut Tui) {
    while let Ok(event) = tui.event_rx.try_recv() {
        tui.handle_tui_event(event).await.unwrap();
    }
}

/// Apply queued events until `done` holds.
async fn wait_for(tui: &mut Tui, what: &str, done: impl Fn(&Tui) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        drain(tui).await;
        if done(tui) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}; modal: {:?}",
            tui.app.modal
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

fn picker(tui: &Tui) -> (&[String], usize, &str, &ResumeSection) {
    match &tui.app.modal {
        Some(ModalState::AgentPicker {
            agents,
            selected,
            query,
            resume,
        }) => (agents, *selected, query, resume),
        other => panic!("expected agent picker, got {other:?}"),
    }
}

fn resume_count(tui: &Tui) -> usize {
    match &tui.app.modal {
        Some(ModalState::AgentPicker { resume, .. }) => resume.candidates.len(),
        _ => 0,
    }
}

fn selected_item(tui: &Tui) -> Option<AgentPickerItem> {
    let (agents, selected, query, resume) = picker(tui);
    ModalState::agent_picker_item(agents, resume, query, selected)
}

fn resume_item(cluster: &str, agent: &str, session_id: &str) -> AgentPickerItem {
    AgentPickerItem::Resume {
        cluster: cluster.into(),
        agent: agent.into(),
        session_id: session_id.into(),
    }
}

/// Selectable rows that are resume rows.
fn shown_resume_rows(tui: &Tui) -> Vec<AgentPickerItem> {
    let (agents, _, query, resume) = picker(tui);
    ModalState::agent_picker_items(agents, resume, query)
        .into_iter()
        .filter(|item| matches!(item, AgentPickerItem::Resume { .. }))
        .collect()
}

async fn press(tui: &mut Tui, code: KeyCode) {
    tui.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
        .await
        .unwrap();
}

/// Move the highlight to `item`, as a user would with the arrow keys.
async fn select(tui: &mut Tui, item: &AgentPickerItem) {
    let (agents, selected, query, resume) = picker(tui);
    let target = ModalState::agent_picker_index(agents, resume, query, item)
        .unwrap_or_else(|| panic!("{item:?} is not a picker row"));
    let key = if target < selected {
        KeyCode::Up
    } else {
        KeyCode::Down
    };
    for _ in 0..target.abs_diff(selected) {
        press(tui, key).await;
    }
    assert_eq!(selected_item(tui).as_ref(), Some(item));
}

fn active(config: &GlobalConfig) -> (Option<(String, String)>, Option<String>) {
    let cfg = config.read();
    (
        cfg.remote_agent.clone(),
        cfg.session.as_ref().map(|session| session.id().to_string()),
    )
}

fn remote(agent: &str, cluster: &str) -> Option<(String, String)> {
    Some((agent.to_string(), cluster.to_string()))
}

fn session_picker_error(tui: &Tui) -> Option<String> {
    match &tui.app.modal {
        Some(ModalState::SessionPicker { error, .. }) => error.clone(),
        other => panic!("expected session picker, got {other:?}"),
    }
}

fn candidate(cluster: &str, agent: &str, id: &str, secs: u64) -> ResumeCandidate {
    ResumeCandidate {
        display: agent.to_string(),
        cluster: cluster.to_string(),
        agent: agent.to_string(),
        session: matching(id, agent, secs),
    }
}

// --- Row mapping --------------------------------------------------------------

#[test]
fn row_mapping_skips_headers_and_keeps_error_out_of_rows() {
    let agents = vec!["coder".to_string(), "reviewer".to_string()];
    let resume = ResumeSection {
        candidates: vec![
            candidate("shared", "coder", "s2", 20),
            candidate("shared", "coder", "s1", 10),
        ],
        error: Some("activation failed".into()),
        touched: false,
    };
    let rows = ModalState::agent_picker_rows(&agents, &resume, "");
    let kinds: Vec<String> = rows
        .iter()
        .map(|row| match row {
            AgentPickerRow::Header(text) => format!("header:{text}"),
            AgentPickerRow::Resume(c) => format!("resume:{}", c.session.id),
            AgentPickerRow::Agent(name) => format!("agent:{name}"),
        })
        .collect();
    assert_eq!(
        kinds,
        vec![
            // The error renders above the list, not as a scrollable row.
            format!("header:{RESUME_SECTION_HEADER}"),
            "resume:s2".into(),
            "resume:s1".into(),
            format!("header:{AGENT_SECTION_HEADER}"),
            "agent:coder".into(),
            "agent:reviewer".into(),
        ]
    );
    let items = ModalState::agent_picker_items(&agents, &resume, "");
    assert_eq!(
        items,
        vec![
            resume_item("shared", "coder", "s2"),
            resume_item("shared", "coder", "s1"),
            AgentPickerItem::Agent("coder".into()),
            AgentPickerItem::Agent("reviewer".into()),
        ]
    );
    assert_eq!(
        ModalState::agent_picker_item(&agents, &resume, "", 2),
        Some(AgentPickerItem::Agent("coder".into()))
    );
    assert_eq!(ModalState::agent_picker_item(&agents, &resume, "", 4), None);
    assert_eq!(
        ModalState::agent_picker_index(
            &agents,
            &resume,
            "",
            &AgentPickerItem::Agent("reviewer".into())
        ),
        Some(3)
    );
    // Selectable index 2 is display row 4 (after the header, two resume
    // rows and the second header); the error adds no row.
    let (labels, highlight) = crate::render::agent_picker_items(&agents, &resume, "", 2);
    assert_eq!(highlight, 4);
    assert_eq!(labels[4].heading, "  coder");
}

#[test]
fn row_mapping_hides_resume_section_while_querying() {
    let agents = vec!["coder".to_string(), "reviewer".to_string()];
    let resume = ResumeSection {
        candidates: vec![candidate("shared", "reviewer", "s1", 10)],
        ..Default::default()
    };
    assert_eq!(
        ModalState::agent_picker_items(&agents, &resume, "rev"),
        vec![AgentPickerItem::Agent("reviewer".into())]
    );
    assert!(ModalState::agent_picker_rows(&agents, &resume, "rev")
        .iter()
        .all(|row| matches!(row, AgentPickerRow::Agent(_))));
    assert_eq!(
        ModalState::agent_picker_index(
            &agents,
            &resume,
            "rev",
            &resume_item("shared", "reviewer", "s1")
        ),
        None
    );
    // Without candidates the rows are the plain agent list.
    let (labels, highlight) =
        crate::render::agent_picker_items(&agents, &ResumeSection::default(), "", 1);
    assert_eq!(
        labels
            .into_iter()
            .map(|row| row.heading)
            .collect::<Vec<_>>(),
        agents
    );
    assert_eq!(highlight, 1);
}

// --- Rendering ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn resume_section_snapshot_shows_headers_markers_and_selects_first() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 20).await;
    let mut unread = matching("s-newest", "coder", 50);
    unread.unread = true;
    unread.title = Some(
        "Plan production readiness for resident worker subtasks and review the rollout sequence"
            .into(),
    );
    // `other` lands second, so the newest suggestion is the one that was
    // auto-selected first (later arrivals keep the highlight).
    let gate = Arc::new(Semaphore::new(0));
    install_loader(
        harness.tui(),
        HashMap::from([
            (
                "shared",
                Listing::Ready(vec![
                    unread,
                    // More recent and in the same checkout, but not selectable.
                    matching("s-hidden", "helper", 100),
                    matching("s-review", "reviewer", 40),
                    session_at("s-unrelated", "coder", 90, elsewhere()),
                ]),
            ),
            (
                "other",
                Listing::Gated(gate.clone(), vec![matching("s-other", "coder", 30)]),
            ),
        ]),
    );
    harness.tui().open_agent_picker().await;
    wait_for(harness.tui(), "the shared cluster", |tui| {
        resume_count(tui) == 2
    })
    .await;
    gate.add_permits(1);
    wait_for(harness.tui(), "three suggestions", |tui| {
        resume_count(tui) == 3
    })
    .await;
    assert_eq!(
        selected_item(harness.tui()),
        Some(resume_item("shared", "coder", "s-newest"))
    );
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(rendered.contains(RESUME_SECTION_HEADER), "{rendered}");
    assert!(rendered.contains(AGENT_SECTION_HEADER), "{rendered}");
    assert!(!rendered.contains("s-hidden"), "{rendered}");
    // Agent identity survives a long title, including the routed suffix.
    assert!(rendered.contains("◆ ● coder  ·  s-newest"), "{rendered}");
    assert!(rendered.contains("◆ coder@other  ·  s-other"), "{rendered}");
    assert!(!rendered.contains("s-unrelated"), "{rendered}");
    insta::assert_snapshot!("agent_picker_with_resume_section", rendered);

    harness.terminal.backend_mut().resize(136, 24);
    harness.render();
    let wide = harness.screen_contents();
    assert!(wide.contains("review the rollout sequence"), "{wide}");
    assert!(wide.contains("github.com/acme/harnx @ feat-x"), "{wide}");
}

/// A 16-line terminal clamps the modal below ten rows; scrolling must use
/// the rows that actually fit, so the last agent stays visible when picked.
#[tokio::test(flavor = "multi_thread")]
async fn short_terminal_keeps_last_agent_visible() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let sessions = (1..=5)
        .map(|n| matching(&format!("s{n}"), "coder", n))
        .collect();
    install_loader(
        harness.tui(),
        HashMap::from([("shared", Listing::Ready(sessions))]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "five suggestions", |tui| resume_count(tui) == 5).await;
    let last = picker(tui).0.last().cloned().unwrap();
    select(tui, &AgentPickerItem::Agent(last.clone())).await;

    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    let row = format!("│  {last} ");
    assert!(
        rendered.lines().any(|line| line.contains(&row)),
        "selected agent {last} is off screen:\n{rendered}"
    );
    assert!(
        rendered.contains("Esc cancel"),
        "footer clipped:\n{rendered}"
    );
}

// --- Gated loads ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn gated_load_keeps_picker_usable_and_respects_moved_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    let probe = install_loader(
        harness.tui(),
        HashMap::from([(
            "shared",
            Listing::Gated(gate.clone(), vec![matching("s1", "coder", 10)]),
        )]),
    );
    install_session_listing(harness.tui(), Vec::new());
    harness.tui().open_agent_picker().await;

    // Before the load finishes: the plain agent list renders and navigates.
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(rendered.contains("reviewer"), "{rendered}");
    assert!(!rendered.contains(RESUME_SECTION_HEADER), "{rendered}");
    let tui = harness.tui();
    let reviewer = AgentPickerItem::Agent("reviewer".into());
    select(tui, &reviewer).await;

    gate.add_permits(1);
    wait_for(tui, "the suggestion to merge", |tui| {
        resume_count(tui) == 1 && probe.finished() == 2
    })
    .await;
    assert_eq!(probe.finished(), 2);
    assert_eq!(selected_item(tui), Some(reviewer), "highlight kept");
    press(tui, KeyCode::Enter).await;
    assert_eq!(active(&config).0, remote("reviewer", "shared"));
    assert!(matches!(
        tui.app.modal,
        Some(ModalState::SessionPicker { .. })
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn typing_before_load_finishes_hides_suggestions() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    let probe = install_loader(
        harness.tui(),
        HashMap::from([(
            "shared",
            Listing::Gated(gate.clone(), vec![matching("s1", "reviewer", 10)]),
        )]),
    );
    harness.tui().open_agent_picker().await;
    for ch in "rev".chars() {
        press(harness.tui(), KeyCode::Char(ch)).await;
    }

    gate.add_permits(1);
    // The suggestion arrives but stays hidden while the query is set.
    wait_for(harness.tui(), "the suggestion to arrive", |tui| {
        resume_count(tui) == 1 && probe.finished() == 2
    })
    .await;
    assert_eq!(probe.finished(), 2);
    assert!(shown_resume_rows(harness.tui()).is_empty());
    assert_eq!(
        selected_item(harness.tui()),
        Some(AgentPickerItem::Agent("reviewer".into()))
    );
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(!rendered.contains(RESUME_SECTION_HEADER), "{rendered}");
    assert!(!rendered.contains("s1"), "{rendered}");

    // Clearing the query brings the section back.
    for _ in 0..3 {
        press(harness.tui(), KeyCode::Backspace).await;
    }
    assert_eq!(
        shown_resume_rows(harness.tui()),
        vec![resume_item("shared", "reviewer", "s1")]
    );
}

// --- Incremental results ---------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn slow_cluster_merges_later_and_keeps_selected_row() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    let probe = install_loader(
        harness.tui(),
        HashMap::from([
            (
                "shared",
                Listing::Ready(vec![
                    matching("a1", "coder", 20),
                    matching("a2", "reviewer", 10),
                ]),
            ),
            (
                "other",
                Listing::Gated(gate.clone(), vec![matching("b1", "coder", 30)]),
            ),
        ]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the fast cluster", |tui| resume_count(tui) == 2).await;
    assert_eq!(probe.finished(), 1, "slow cluster still listing");
    assert_eq!(
        selected_item(tui),
        Some(resume_item("shared", "coder", "a1"))
    );

    let a2 = resume_item("shared", "reviewer", "a2");
    select(tui, &a2).await;
    gate.add_permits(1);
    wait_for(tui, "the slow cluster", |tui| resume_count(tui) == 3).await;
    assert_eq!(
        shown_resume_rows(tui),
        vec![
            resume_item("other", "coder", "b1"),
            resume_item("shared", "coder", "a1"),
            a2.clone(),
        ]
    );
    assert_eq!(selected_item(tui), Some(a2));
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_selected_suggestion_stays_when_a_newer_one_arrives() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    install_loader(
        harness.tui(),
        HashMap::from([
            ("shared", Listing::Ready(vec![matching("a1", "coder", 20)])),
            (
                "other",
                Listing::Gated(gate.clone(), vec![matching("b1", "coder", 30)]),
            ),
        ]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the fast cluster", |tui| resume_count(tui) == 1).await;
    let a1 = resume_item("shared", "coder", "a1");
    assert_eq!(
        selected_item(tui),
        Some(a1.clone()),
        "first suggestion auto-selected"
    );
    assert!(!picker(tui).3.touched);

    // A newer suggestion sorts above it, but the row Enter would activate
    // doesn't change under the user.
    gate.add_permits(1);
    wait_for(tui, "the slow cluster", |tui| resume_count(tui) == 2).await;
    assert_eq!(
        shown_resume_rows(tui),
        vec![resume_item("other", "coder", "b1"), a1.clone()]
    );
    assert_eq!(selected_item(tui), Some(a1));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_activation_keeps_highlight_when_suggestions_arrive() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    install_loader(
        harness.tui(),
        HashMap::from([(
            "shared",
            Listing::Gated(gate.clone(), vec![matching("s1", "coder", 10)]),
        )]),
    );
    let tui = harness.tui();
    tui.app.modal = Some(ModalState::agent_picker(vec![
        "ghost@missing".into(),
        "coder".into(),
    ]));
    tui.spawn_resume_load();
    let ghost = AgentPickerItem::Agent("ghost@missing".into());
    assert_eq!(selected_item(tui), Some(ghost.clone()));

    // Enter on the untouched first row fails: the cluster isn't configured.
    let _ = tui
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
        .await;
    assert_eq!(active(&config), (None, None));
    assert!(picker(tui).3.touched, "accepting counts as a user choice");

    gate.add_permits(1);
    wait_for(tui, "the suggestion", |tui| resume_count(tui) == 1).await;
    assert_eq!(selected_item(tui), Some(ghost), "highlight not moved");
}

#[tokio::test(flavor = "multi_thread")]
async fn activation_error_stays_visible_when_a_low_row_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 24).await;
    let ghosts: Vec<SessionMeta> = (1..=5)
        .map(|n| matching(&format!("g{n}"), "ghost", 10 + n))
        .collect();
    install_loader(
        harness.tui(),
        HashMap::from([("missing", Listing::Ready(ghosts))]),
    );
    let tui = harness.tui();
    let mut agents = vec!["ghost@missing".to_string(), "coder".to_string()];
    agents.extend((1..=4).map(|n| format!("extra{n}")));
    tui.app.modal = Some(ModalState::agent_picker(agents));
    tui.spawn_resume_load();
    wait_for(tui, "five suggestions", |tui| resume_count(tui) == 5).await;

    // The oldest suggestion is far enough down that the list scrolls.
    select(tui, &resume_item("missing", "ghost", "g1")).await;
    press(tui, KeyCode::Enter).await;
    assert!(picker(tui).3.error.is_some());
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(
        rendered.contains("remote agent validation failed"),
        "{rendered}"
    );
    assert!(rendered.contains("g1"), "{rendered}");
}

#[tokio::test(flavor = "multi_thread")]
async fn selected_resume_row_survives_eviction_and_activates() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config.clone(), 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    let newer: Vec<SessionMeta> = (1..=5)
        .map(|n| matching(&format!("new{n}"), "coder", 100 + n))
        .collect();
    install_loader(
        harness.tui(),
        HashMap::from([
            (
                "shared",
                Listing::Ready(vec![
                    matching("old1", "coder", 2),
                    matching("old2", "reviewer", 1),
                ]),
            ),
            ("other", Listing::Gated(gate.clone(), newer)),
        ]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the fast cluster", |tui| resume_count(tui) == 2).await;
    let old2 = resume_item("shared", "reviewer", "old2");
    select(tui, &old2).await;

    gate.add_permits(1);
    wait_for(tui, "the newer matches", |tui| {
        shown_resume_rows(tui).contains(&resume_item("other", "coder", "new5"))
    })
    .await;
    let rows = shown_resume_rows(tui);
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(rows.last(), Some(&old2), "selected row kept past the cap");
    assert!(!rows.contains(&resume_item("shared", "coder", "old1")));
    assert_eq!(selected_item(tui), Some(old2));

    press(tui, KeyCode::Enter).await;
    assert_eq!(
        active(&config),
        (remote("reviewer", "shared"), Some("old2".into()))
    );
    assert!(tui.app.modal.is_none(), "{:?}", tui.app.modal);
}

// --- Fencing, cancellation and failures ------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn stale_resume_events_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let probe = install_loader(harness.tui(), HashMap::new());
    let tui = harness.tui();
    tui.open_agent_picker().await;
    // Empty listings publish nothing, so ending is the settled state.
    wait_for(tui, "both listings to end", |_| probe.ended() == 2).await;
    let current = tui.resume_load.seq;

    // From a superseded load.
    tui.handle_tui_event(TuiEvent::AgentPickerResumeLoaded {
        seq: current - 1,
        candidates: vec![candidate("shared", "coder", "stale", 10)],
    })
    .await
    .unwrap();
    assert_eq!(resume_count(tui), 0);

    // The current load's own result, but after the picker closed.
    tui.app.modal = None;
    tui.handle_tui_event(TuiEvent::AgentPickerResumeLoaded {
        seq: current,
        candidates: vec![candidate("shared", "coder", "late", 10)],
    })
    .await
    .unwrap();
    assert!(tui.app.modal.is_none());

    // A reopened picker starts a new load; the old sequence no longer applies.
    tui.open_agent_picker().await;
    assert!(tui.resume_load.seq > current);
    tui.handle_tui_event(TuiEvent::AgentPickerResumeLoaded {
        seq: current,
        candidates: vec![candidate("shared", "coder", "late", 10)],
    })
    .await
    .unwrap();
    assert_eq!(resume_count(tui), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_picker_cancels_the_load() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    // An active agent makes Esc dismiss the picker instead of exiting.
    config.write().use_agent_by_name("reviewer").unwrap();
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let gate = Arc::new(Semaphore::new(0));
    let probe = install_loader(
        harness.tui(),
        HashMap::from([(
            "shared",
            Listing::Gated(gate.clone(), vec![matching("s1", "coder", 10)]),
        )]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the listing to start", |_| {
        probe.listed() == 2 && probe.finished() == 1
    })
    .await;
    let abort = probe.abort_for("shared");
    assert!(!abort.aborted());

    press(tui, KeyCode::Esc).await;
    assert!(tui.app.modal.is_none());
    assert!(abort.aborted(), "closing the picker aborts its listings");
    gate.add_permits(1);
    wait_for(tui, "the cancelled listing to be dropped", |_| {
        probe.ended() == 2
    })
    .await;
    assert!(tui.app.modal.is_none());
    assert_eq!(probe.finished(), 1, "the cancelled listing never finished");
}

#[tokio::test(flavor = "multi_thread")]
async fn failing_cluster_does_not_hide_others() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let probe = install_loader(
        harness.tui(),
        HashMap::from([
            ("shared", Listing::Fail),
            ("other", Listing::Ready(vec![matching("b1", "coder", 10)])),
        ]),
    );
    let tui = harness.tui();
    tui.open_agent_picker().await;
    wait_for(tui, "the healthy cluster", |tui| {
        resume_count(tui) == 1 && probe.ended() == 2
    })
    .await;
    assert_eq!(
        shown_resume_rows(tui),
        vec![resume_item("other", "coder", "b1")]
    );
    assert_eq!(picker(tui).3.error, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn all_clusters_failing_leaves_plain_agent_list() {
    let tmp = tempfile::tempdir().unwrap();
    let _lock = ENV_LOCK.lock().await;
    let _env = TestEnvironment::set(tmp.path());
    let config = cluster_config(tmp.path());
    let mut harness = TuiTestHarness::with_config_and_size(config, 90, 16).await;
    let probe = install_loader(
        harness.tui(),
        HashMap::from([("shared", Listing::Fail), ("other", Listing::Fail)]),
    );
    harness.tui().open_agent_picker().await;
    // Failed listings publish nothing, so ending is the settled state.
    wait_for(harness.tui(), "both listings to end", |_| {
        probe.ended() == 2
    })
    .await;
    let (agents, _, _, resume) = picker(harness.tui());
    assert_eq!(resume, &ResumeSection::default());
    let rows = ModalState::agent_picker_rows(agents, resume, "");
    assert!(rows
        .iter()
        .all(|row| matches!(row, AgentPickerRow::Agent(_))));
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(!rendered.contains(RESUME_SECTION_HEADER), "{rendered}");
    assert!(!rendered.contains("unreachable"), "{rendered}");
}

// Routing and one-step activation tests share the helpers above.
mod activation;
mod bounds;
