//! Full-screen snapshots of the session picker and the agent picker's
//! "Resume session:" section with realistic, long titles, repository URLs
//! and branch names. Short test data hid rows overflowing the modal; these
//! keep the multi-line layout (agent, id and title on the first line,
//! repo/branch on the second) and its per-line truncation visible.
//!
//! Snapshots use `screen_contents_marking_highlight`: a `▌` in the first
//! column marks rows drawn with the selection highlight (the composer's
//! cursor row at the bottom of the screen is marked too).

use super::normalize_screen;
use crate::resume_candidates::ResumeCandidate;
use crate::test_utils::TuiTestHarness;
use crate::types::{ModalState, ResumeSection};
use harnx_core::execution_context::{
    ExecutionContextObservation, GitRemoteObservation, GitRepositoryObservation,
    EXECUTION_CONTEXT_VERSION,
};
use harnx_runtime::config::{PickerMatchMode, PickerQueryContext, SessionMeta};
use std::sync::Arc;

/// A common terminal size: wide enough for the modal to be wide, too
/// narrow for these labels on one line.
const WIDTH: u16 = 120;
const HEIGHT: u16 = 34;

const HARNX_REPO: &str = "github.com/dobesv/harnx";
const HARNX_BRANCH: &str = "dobesv/tui-streamline-session-resumption";
const INFRA_REPO: &str =
    "github.com/example-organization/platform-infrastructure-terraform-modules";
const INFRA_BRANCH: &str = "feature/jetstream-consumer-redelivery-storm-after-broker-failover";

fn observation(repo: Option<&str>, branch: Option<&str>, cwd: &str) -> ExecutionContextObservation {
    ExecutionContextObservation {
        version: EXECUTION_CONTEXT_VERSION,
        observed_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        workspace_root: cwd.to_string(),
        working_directory: cwd.to_string(),
        repository: (repo.is_some() || branch.is_some()).then(|| GitRepositoryObservation {
            worktree_root: cwd.to_string(),
            branch: branch.map(str::to_string),
            remotes: repo
                .map(|repo| GitRemoteObservation {
                    name: "origin".to_string(),
                    repository: repo.to_string(),
                    primary: true,
                })
                .into_iter()
                .collect(),
        }),
        provenance: None,
    }
}

/// The checkout the pickers open in.
fn here() -> ExecutionContextObservation {
    observation(
        Some(HARNX_REPO),
        Some(HARNX_BRANCH),
        "/home/dobes/projects/harnx/tui-streamline-session-resumption",
    )
}

fn session(
    id: &str,
    title: Option<&str>,
    unread: bool,
    contexts: Vec<ExecutionContextObservation>,
) -> SessionMeta {
    SessionMeta {
        id: id.to_string(),
        session_id: Some(id.to_string()),
        agent_name: None,
        title: title.map(str::to_string),
        user_id: None,
        modified: None,
        contexts,
        unread,
    }
}

/// Sessions covering each label shape: matching and unread, a title and
/// repo/branch too long for the modal with extra repositories, untitled,
/// and one recorded outside any repository.
fn sessions() -> Vec<SessionMeta> {
    vec![
        session(
            "axYSKw",
            Some("Streamlining session resumption in the harnx TUI"),
            true,
            vec![here()],
        ),
        session(
            "Qm7tLp",
            Some(
                "Investigate intermittent NATS JetStream consumer redelivery storms after \
                 broker failover in the staging cluster",
            ),
            false,
            vec![
                observation(Some(INFRA_REPO), Some(INFRA_BRANCH), "/srv/work/infra"),
                observation(
                    Some("github.com/example-organization/jetstream-consumer-service"),
                    Some("main"),
                    "/srv/work/consumer",
                ),
                observation(
                    Some("github.com/example-organization/observability-dashboards"),
                    Some("main"),
                    "/srv/work/dashboards",
                ),
            ],
        ),
        session(
            "k3Rm9Q",
            None,
            false,
            vec![observation(
                Some("gitlab.example.com/platform/deploy-pipelines"),
                Some("release/2026-12-hotfix-rollback-automation"),
                "/srv/work/pipelines",
            )],
        ),
        session(
            "Pz81aB",
            Some("Draft release notes for the December maintenance window"),
            false,
            vec![observation(None, None, "/home/dobes/notes")],
        ),
    ]
}

fn here_context() -> Arc<PickerQueryContext> {
    Arc::new(PickerQueryContext {
        observation: here(),
        mode: PickerMatchMode::Local,
    })
}

fn render(harness: &mut TuiTestHarness) -> String {
    harness.render();
    normalize_screen(&harness.screen_contents_marking_highlight())
}

fn row<'a>(rendered: &'a str, needle: &str) -> &'a str {
    rendered
        .lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("no row with {needle:?}:\n{rendered}"))
}

/// Highlighted rows inside the modal (the composer's cursor row is
/// highlighted too, below it).
fn modal_highlights(rendered: &str) -> Vec<&str> {
    rendered
        .lines()
        .filter(|line| line.starts_with('▌') && line.contains('│'))
        .collect()
}

/// Text between a modal row's borders.
fn modal_text(line: &str) -> &str {
    line.trim_end()
        .trim_end_matches('│')
        .split_once('│')
        .map_or("", |(_, text)| text.trim())
}

#[tokio::test(flavor = "multi_thread")]
async fn session_picker_long_labels_snapshot() {
    let mut harness = TuiTestHarness::with_size(WIDTH, HEIGHT).await;
    harness.tui().app.modal = Some(ModalState::SessionPicker {
        sessions: sessions(),
        // The long two-line session (after "New session" and axYSKw).
        selected: 2,
        origin_agent: None,
        origin_session: None,
        error: None,
        match_context: Some(here_context()),
    });
    let rendered = render(&mut harness);

    // Id and title share the first line; repo/branch is the next one.
    assert!(
        row(&rendered, "axYSKw").contains("◆ ● axYSKw  Streamlining session resumption"),
        "{rendered}"
    );
    assert!(
        row(&rendered, HARNX_BRANCH).contains(&format!("{HARNX_REPO} @ {HARNX_BRANCH}")),
        "{rendered}"
    );
    // The overlong title is cut on its own line; the id stays visible.
    let long = row(&rendered, "Qm7tLp");
    assert!(long.contains("Qm7tLp  Investigate"), "{rendered}");
    assert!(long.contains('…'), "{rendered}");
    // Both lines of the selected item are highlighted, and only those.
    let highlighted = modal_highlights(&rendered);
    assert_eq!(highlighted.len(), 2, "{rendered}");
    assert!(highlighted[0].contains("Qm7tLp"), "{rendered}");
    assert!(highlighted[1].contains(INFRA_REPO), "{rendered}");
    // Untitled: the id alone. No repo context: no second line.
    assert_eq!(modal_text(row(&rendered, "k3Rm9Q")), "k3Rm9Q", "{rendered}");
    let notes = rendered
        .lines()
        .position(|line| line.contains("Pz81aB"))
        .unwrap();
    assert_eq!(
        modal_text(rendered.lines().nth(notes + 1).unwrap()),
        "",
        "{rendered}"
    );
    // Paths never show.
    assert!(!rendered.contains("/srv/"), "{rendered}");
    assert!(!rendered.contains("/home/"), "{rendered}");
    insta::assert_snapshot!("session_picker_long_labels", rendered);
}

/// A short terminal scrolls by lines: the selected two-line item stays
/// whole at the bottom of the window.
#[tokio::test(flavor = "multi_thread")]
async fn session_picker_long_labels_scrolled_snapshot() {
    let mut harness = TuiTestHarness::with_size(WIDTH, 14).await;
    harness.tui().app.modal = Some(ModalState::SessionPicker {
        sessions: sessions(),
        selected: 3,
        origin_agent: None,
        origin_session: None,
        error: Some("cluster prod: listing timed out".to_string()),
        match_context: Some(here_context()),
    });
    let rendered = render(&mut harness);
    let highlighted = modal_highlights(&rendered);
    assert_eq!(highlighted.len(), 2, "{rendered}");
    assert!(highlighted[0].contains("k3Rm9Q"), "{rendered}");
    assert!(
        highlighted[1].contains("gitlab.example.com/platform/deploy-pipelines"),
        "{rendered}"
    );
    insta::assert_snapshot!("session_picker_long_labels_scrolled", rendered);
}

fn candidate(display: &str, session: SessionMeta) -> ResumeCandidate {
    ResumeCandidate {
        display: display.to_string(),
        cluster: "shared".to_string(),
        agent: display.split('@').next().unwrap().to_string(),
        session,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_picker_resume_long_labels_snapshot() {
    let mut harness = TuiTestHarness::with_size(WIDTH, HEIGHT).await;
    let [atlas, infra, untitled, notes] = <[SessionMeta; 4]>::try_from(sessions()).unwrap();
    // Resume suggestions only list matching sessions; give the long ones
    // the current checkout as a later context so their label keeps the
    // long repo/branch first.
    let mut infra = infra;
    infra.contexts.push(here());
    harness.tui().app.modal = Some(ModalState::AgentPicker {
        agents: vec![
            "pantheon/atlas".to_string(),
            "pantheon/hephaestus".to_string(),
            "pantheon/sisyphus@prod-us-east".to_string(),
            "pantheon/athena".to_string(),
        ],
        // The second suggestion: the long two-line one.
        selected: 1,
        query: String::new(),
        resume: ResumeSection {
            candidates: vec![
                candidate("pantheon/atlas", atlas),
                candidate("pantheon/hephaestus", infra),
                candidate("pantheon/sisyphus@prod-us-east", untitled),
                candidate("pantheon/athena", notes),
            ],
            error: None,
            touched: false,
        },
    });
    let rendered = render(&mut harness);

    // Agent, id and title on the first line, in that order, so a long
    // title can't hide the agent.
    assert!(
        row(&rendered, "axYSKw")
            .contains("◆ ● pantheon/atlas  axYSKw  Streamlining session resumption"),
        "{rendered}"
    );
    let long = row(&rendered, "Qm7tLp");
    assert!(
        long.contains("◆ pantheon/hephaestus  Qm7tLp  Investigate"),
        "{rendered}"
    );
    assert!(long.contains('…'), "{rendered}");
    assert!(
        row(&rendered, "k3Rm9Q").contains("◆ pantheon/sisyphus@prod-us-east  k3Rm9Q"),
        "{rendered}"
    );
    assert!(
        row(&rendered, "Pz81aB").contains("◆ pantheon/athena  Pz81aB  Draft release notes"),
        "{rendered}"
    );
    let highlighted = modal_highlights(&rendered);
    assert_eq!(highlighted.len(), 2, "{rendered}");
    assert!(highlighted[0].contains("Qm7tLp"), "{rendered}");
    assert!(highlighted[1].contains(INFRA_REPO), "{rendered}");
    // The agent section is unchanged: one line per agent.
    assert!(
        rendered
            .lines()
            .any(|line| line.contains("│  pantheon/hephaestus ")),
        "{rendered}"
    );
    assert!(!rendered.contains("/srv/"), "{rendered}");
    assert!(!rendered.contains("/home/"), "{rendered}");
    insta::assert_snapshot!("agent_picker_resume_long_labels", rendered);
}
