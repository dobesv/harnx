//! Session-picker match marker: rows whose session matches the listing's
//! observed context get `◆`, from the context carried by the listing and the
//! fenced refresh (never re-observed while rendering). Also holds the
//! pre-resume-section baseline snapshot of the agent picker.

use super::normalize_screen;
use crate::lifecycle::PickerSessions;
use crate::render::SESSION_MATCH_MARKER;
use crate::test_utils::TuiTestHarness;
use crate::types::{ModalState, Tui, TuiEvent};
use harnx_core::execution_context::{
    ExecutionContextObservation, GitRemoteObservation, GitRepositoryObservation,
    EXECUTION_CONTEXT_VERSION,
};
use harnx_runtime::config::{
    sort_sessions_for_picker_with_context, PickerMatchMode, PickerQueryContext, SessionMeta,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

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

fn session(
    id: &str,
    title: &str,
    modified_secs: u64,
    context: ExecutionContextObservation,
) -> SessionMeta {
    SessionMeta {
        parent_session_id: None,
        id: id.to_string(),
        session_id: Some(id.to_string()),
        agent_name: None,
        title: Some(title.to_string()),
        user_id: None,
        modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified_secs)),
        contexts: vec![context],
        unread: false,
    }
}

fn sessions() -> Vec<SessionMeta> {
    vec![
        session(
            "s-feat",
            "Fix picker",
            10,
            observation("github.com/acme/harnx", "feat-x", "/work/harnx"),
        ),
        session(
            "s-main",
            "Release prep",
            30,
            observation("github.com/acme/other", "main", "/work/other"),
        ),
        session(
            "s-branch",
            "Same branch elsewhere",
            20,
            observation("github.com/elsewhere/tool", "feat-x", "/work/tool"),
        ),
    ]
}

/// Context of a checkout of acme/harnx on `feat-x`: only `s-feat` matches.
fn feat_context() -> PickerQueryContext {
    PickerQueryContext {
        observation: observation("github.com/acme/harnx", "feat-x", "/work/harnx"),
        mode: PickerMatchMode::Local,
    }
}

/// Context of a checkout of acme/other on `main`: only `s-main` matches.
fn main_context() -> PickerQueryContext {
    PickerQueryContext {
        observation: observation("github.com/acme/other", "main", "/work/other"),
        mode: PickerMatchMode::Local,
    }
}

fn listing(context: PickerQueryContext) -> PickerSessions {
    PickerSessions {
        sessions: sort_sessions_for_picker_with_context(sessions(), &context),
        error: None,
        match_context: Some(Arc::new(context)),
    }
}

fn picker_context(tui: &Tui) -> Option<PickerQueryContext> {
    match &tui.app.modal {
        Some(ModalState::SessionPicker { match_context, .. }) => match_context.as_deref().cloned(),
        other => panic!("expected session picker, got {other:?}"),
    }
}

/// Apply queued events until the open picker has a listing context.
async fn apply_until_listed(tui: &mut Tui) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        while let Ok(event) = tui.event_rx.try_recv() {
            tui.handle_tui_event(event).await.unwrap();
        }
        if matches!(
            &tui.app.modal,
            Some(ModalState::SessionPicker {
                match_context: Some(_),
                ..
            })
        ) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for picker listing"
        );
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
}

fn marked_rows(rendered: &str) -> Vec<&str> {
    rendered
        .lines()
        .filter(|line| line.contains(SESSION_MATCH_MARKER))
        .collect()
}

#[tokio::test]
async fn short_session_picker_keeps_selected_context_below_long_title() {
    let mut harness = TuiTestHarness::with_size(56, 12).await;
    let mut entries = sessions();
    entries[2].title = Some("長い".repeat(40));
    harness.tui().app.modal = Some(ModalState::SessionPicker {
        sessions: entries,
        selected: 3,
        origin_agent: None,
        origin_session: None,
        error: None,
        match_context: None,
    });
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    let mut lines = rendered
        .lines()
        .skip_while(|line| !line.contains("s-branch"));
    assert!(lines.next().unwrap().contains('…'), "{rendered}");
    assert!(
        lines
            .next()
            .unwrap()
            .contains("github.com/elsewhere/tool @ feat-x"),
        "{rendered}"
    );
    assert!(rendered.contains("Esc cancel"), "{rendered}");

    // With space for only one line, preserve the selected heading and
    // show that more sessions are reachable in either direction.
    if let Some(ModalState::SessionPicker { selected, .. }) = &mut harness.tui().app.modal {
        *selected = 2;
    }
    harness.terminal.backend_mut().resize(56, 5);
    harness.render();
    let tiny = harness.screen_contents();
    for expected in ["s-main", "↑ more", "↓ more", "Esc cancel"] {
        assert!(tiny.contains(expected), "{tiny}");
    }
    assert!(!tiny.contains("github.com"), "{tiny}");
}

#[tokio::test(flavor = "multi_thread")]
async fn session_picker_marks_matching_rows_after_load_and_fenced_refresh() {
    let mut harness = TuiTestHarness::with_size(80, 16).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_hook = calls.clone();
    harness.tui().picker_sessions_override = Some(Arc::new(move |_cfg, _abort| {
        // First listing observes the feat-x checkout, every later one the
        // main checkout, as if the user switched branches in between.
        let context = if calls_hook.fetch_add(1, Ordering::SeqCst) == 0 {
            feat_context()
        } else {
            main_context()
        };
        Box::pin(async move { listing(context) })
    }));

    harness.tui().open_session_picker_with_origin(None, None);
    apply_until_listed(harness.tui()).await;
    assert_eq!(picker_context(harness.tui()), Some(feat_context()));
    harness.render();
    let initial = normalize_screen(&harness.screen_contents());
    let marked = marked_rows(&initial);
    assert_eq!(marked.len(), 1, "one matching row expected:\n{initial}");
    assert!(marked[0].contains("s-feat"), "{initial}");
    insta::assert_snapshot!("session_picker_match_marker_initial", initial);

    // Refresh: a completion from a superseded request must not replace the
    // context, the fenced current one must.
    harness
        .tui()
        .handle_tui_event(TuiEvent::RefreshSessionList)
        .await
        .unwrap();
    let stale_seq = harness.tui().picker_refresh_seq - 1;
    let stale = TuiEvent::PickerSessionsLoaded {
        seq: stale_seq,
        picker_incarnation: harness.tui().picker_incarnation,
        target: harness.tui().current_picker_target(),
        sessions: sessions(),
        fetch_error: None,
        match_context: Some(Arc::new(main_context())),
    };
    harness.tui().handle_tui_event(stale).await.unwrap();
    assert_eq!(
        picker_context(harness.tui()),
        Some(feat_context()),
        "stale completion must not replace the picker context"
    );

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while picker_context(harness.tui()) != Some(main_context()) {
        while let Ok(event) = harness.tui().event_rx.try_recv() {
            harness.tui().handle_tui_event(event).await.unwrap();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for refreshed listing"
        );
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    harness.render();
    let refreshed = normalize_screen(&harness.screen_contents());
    let marked = marked_rows(&refreshed);
    assert_eq!(marked.len(), 1, "one matching row expected:\n{refreshed}");
    assert!(marked[0].contains("s-main"), "{refreshed}");
    insta::assert_snapshot!("session_picker_match_marker_after_refresh", refreshed);
}

#[tokio::test(flavor = "multi_thread")]
async fn session_picker_without_context_has_no_marker() {
    let mut harness = TuiTestHarness::with_size(80, 14).await;
    harness.tui().app.modal = Some(ModalState::SessionPicker {
        sessions: sessions(),
        selected: 0,
        origin_agent: None,
        origin_session: None,
        error: None,
        match_context: None,
    });
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(rendered.contains("s-feat"), "{rendered}");
    assert!(marked_rows(&rendered).is_empty(), "{rendered}");
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_reservation_restores_picker_with_its_context() {
    let mut harness = TuiTestHarness::with_size(80, 14).await;
    let tui = harness.tui();
    let listed = listing(feat_context());
    tui.new_session_reservation_seq = 4;
    tui.handle_tui_event(TuiEvent::NewSessionReservationFailed {
        seq: 4,
        error: "reservation failed".to_string(),
        sessions: listed.sessions,
        selected: 0,
        origin_agent: None,
        origin_session: None,
        match_context: listed.match_context,
    })
    .await
    .unwrap();
    assert_eq!(picker_context(harness.tui()), Some(feat_context()));
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(rendered.contains("reservation failed"), "{rendered}");
    let marked = marked_rows(&rendered);
    assert_eq!(marked.len(), 1, "{rendered}");
    assert!(marked[0].contains("s-feat"), "{rendered}");
}

/// Baseline for the agent picker before the resume section exists: with no
/// resumable sessions it must keep rendering exactly like this.
#[tokio::test(flavor = "multi_thread")]
async fn agent_picker_baseline_snapshot() {
    let mut harness = TuiTestHarness::with_size(80, 14).await;
    harness.tui().app.modal = Some(ModalState::AgentPicker {
        agents: vec![
            "coder".to_string(),
            "reviewer".to_string(),
            "athena@prod".to_string(),
        ],
        selected: 0,
        query: String::new(),
        resume: Default::default(),
    });
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    assert!(rendered.contains("Select Agent"), "{rendered}");
    insta::assert_snapshot!("agent_picker_baseline", rendered);
}

/// With a finished resume load that found nothing to suggest, the agent
/// picker renders exactly like the baseline (R2).
#[tokio::test(flavor = "multi_thread")]
async fn agent_picker_without_suggestions_matches_baseline() {
    let mut harness = TuiTestHarness::with_size(80, 14).await;
    let listed = Arc::new(AtomicUsize::new(0));
    let listed_hook = listed.clone();
    harness.tui().resume_load_override = Some(crate::resume_candidates::TestResumeLoader {
        list: Arc::new(move |_cluster, _abort| {
            listed_hook.fetch_add(1, Ordering::SeqCst);
            // Sessions exist, but none was recorded in the current checkout.
            let mut unrelated = sessions();
            for session in &mut unrelated {
                session.agent_name = Some("coder".to_string());
            }
            Box::pin(async move { Ok(unrelated) })
        }),
        context: Arc::new(|mode| PickerQueryContext {
            observation: observation("github.com/acme/elsewhere", "dev", "/work/elsewhere"),
            mode,
        }),
        timeout: None,
    });
    harness.tui().app.modal = Some(ModalState::agent_picker(vec![
        "coder".to_string(),
        "reviewer".to_string(),
        "athena@prod".to_string(),
    ]));
    harness.tui().spawn_resume_load();
    // Both cluster tasks have finished, so anything they publish is queued.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        harness.tui().join_resume_load_for_test(),
    )
    .await
    .expect("resume load never finished");
    assert_eq!(listed.load(Ordering::SeqCst), 2, "both clusters listed");
    while let Ok(event) = harness.tui().event_rx.try_recv() {
        harness.tui().handle_tui_event(event).await.unwrap();
    }
    harness.render();
    let rendered = normalize_screen(&harness.screen_contents());
    insta::assert_snapshot!("agent_picker_baseline", rendered);
}
