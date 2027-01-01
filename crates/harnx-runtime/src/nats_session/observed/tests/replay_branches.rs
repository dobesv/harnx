//! Branch coverage for descriptor-only activation state and prompt lookup.

use super::*;
use harnx_core::{session::ToolOutput, tool::ToolCall};
use serde_json::json;

pub(super) fn calls(ids: &[Option<&str>]) -> SessionLogEntry {
    SessionLogEntry::ToolCalls {
        text: String::new(),
        thought: None,
        calls: ids
            .iter()
            .map(|id| ToolCall::new("read".into(), json!({}), id.map(str::to_owned), None))
            .collect(),
        timestamp: None,
        fence_token: Some(1),
    }
}

fn results(ids: &[&str]) -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        handoff_selection: None,
        timestamp: None,
        results: ids
            .iter()
            .map(|id| ToolOutput {
                user_surfaces: Vec::new(),
                id: Some((*id).into()),
                name: "read".into(),
                output: json!({}),
                markdown: None,
                content: Vec::new(),
                switch_agent: None,
                coalesce_key: None,
            })
            .collect(),
    }
}

pub(super) fn cancel() -> SessionLogEntry {
    SessionLogEntry::cancel_request("stop".into(), "test".into())
}

fn failure() -> SessionLogEntry {
    SessionLogEntry::Error {
        message: "failed".into(),
        fence_token: 1,
        timestamp: None,
    }
}

fn assistant() -> SessionLogEntry {
    message("reply", MessageRole::Assistant, "reply")
}

/// Seed a user prompt at sequence 1, then `rows`, and classify the tail.
async fn activation(
    server: &NatsServerHandle,
    name: &str,
    rows: Vec<SessionLogEntry>,
) -> (Option<u64>, bool) {
    let (session, log) = Box::pin(crate::nats_session::test_support::session_with_log(
        server, "agent", name,
    ))
    .await;
    log.append_event_async(&message("prompt", MessageRole::User, "prompt"))
        .await
        .unwrap();
    for row in &rows {
        log.append_event_async(row).await.unwrap();
    }
    session.observer_plan().await.unwrap().activation_state()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_state_separates_windup_from_resumable_rounds() {
    let server = spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let a = || calls(&[Some("a")]);
    // Sequence 1 is the prompt, so the first row below is sequence 2.
    type Case = (&'static str, Vec<SessionLogEntry>, (Option<u64>, bool));
    let cases: Vec<Case> = vec![
        ("idle", vec![], (None, false)),
        ("open-round", vec![a()], (None, true)),
        (
            "answered-round-stays-resumable",
            vec![a(), results(&["a"])],
            (None, true),
        ),
        ("interrupted-round", vec![a(), cancel()], (Some(3), false)),
        (
            "interrupted-round-answered-late",
            vec![a(), cancel(), results(&["a"])],
            (None, false),
        ),
        (
            "interrupted-partially-answered",
            vec![calls(&[Some("a"), Some("b")]), cancel(), results(&["a"])],
            (Some(3), false),
        ),
        (
            "round-after-cancel-is-not-resumable",
            vec![a(), cancel(), calls(&[Some("b")])],
            (Some(3), false),
        ),
        (
            "round-after-cancel-answered-keeps-windup",
            vec![a(), cancel(), calls(&[Some("b")]), results(&["b"])],
            (Some(3), false),
        ),
        (
            "second-cancel-moves-windup",
            vec![a(), cancel(), calls(&[Some("b")]), cancel()],
            (Some(5), false),
        ),
        (
            "both-interrupted-rounds-answered",
            vec![
                a(),
                cancel(),
                calls(&[Some("b")]),
                cancel(),
                results(&["a"]),
                results(&["b"]),
            ],
            (None, false),
        ),
        (
            "anonymous-call-cannot-be-answered",
            vec![calls(&[None]), cancel(), results(&["a"])],
            (Some(3), false),
        ),
        (
            "assistant-reply-closes-round",
            vec![a(), assistant()],
            (None, false),
        ),
        (
            "assistant-reply-hides-earlier-cancel",
            vec![a(), cancel(), assistant()],
            (None, false),
        ),
        ("error-closes-round", vec![a(), failure()], (None, false)),
        (
            "only-rows-after-reply-count",
            vec![a(), assistant(), calls(&[Some("b")])],
            (None, true),
        ),
    ];
    for (name, rows, expected) in cases {
        assert_eq!(
            activation(&server, &format!("activation-{name}"), rows).await,
            expected,
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn existing_observer_prompt_matches_only_user_rows_and_reports_admission() {
    let (_server, session, log) = fixture("existing-observer-prompt").await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    assert!(session
        .existing_observer_prompt("missing")
        .await
        .unwrap()
        .is_none());

    // A row with the same id but another role is not a prompt.
    log.append_event_async(&message("shared", MessageRole::Assistant, "reply"))
        .await
        .unwrap();
    assert!(session
        .existing_observer_prompt("shared")
        .await
        .unwrap()
        .is_none());

    // A user row nobody admitted has a sequence but no execution.
    let bare = log
        .append_event_async(&message("bare", MessageRole::User, "bare"))
        .await
        .unwrap();
    let found = session
        .existing_observer_prompt("bare")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (found.user_msg_id.as_str(), found.user_msg_seq),
        ("bare", bare)
    );
    assert_eq!(found.execution_id, None);
    assert!(found.events.is_none() && found.live.is_none());

    // An admitted row reports the invocation bound to its prompt id.
    let admitted =
        crate::nats_session::test_support::append_admitted_user(&log, "admitted", "admitted")
            .await
            .unwrap();
    let invocation = session
        .metadata_store
        .prompt_admission(&session.storage_key, "admitted")
        .await
        .unwrap()
        .unwrap()
        .invocation_id
        .as_str()
        .to_owned();
    let found = session
        .existing_observer_prompt("admitted")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.user_msg_seq, admitted);
    assert_eq!(found.execution_id.as_deref(), Some(invocation.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_append_with_a_committed_id_returns_the_existing_receipt() {
    let (_server, session, log) = fixture("observer-committed-id").await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    let content = || MessageContent::Text("retried prompt".into());
    let first = session
        .append_user_content_with_id(content(), "retry-id".into())
        .await
        .unwrap();
    assert_eq!(first.user_msg_id, "retry-id");
    let rows_after_first = log.load_events_latest_async().await.unwrap();
    assert_eq!(rows_after_first.len(), 1);

    // A lost-ack retry finds the committed row instead of appending another.
    let second = session
        .append_user_content_with_id(content(), "retry-id".into())
        .await
        .unwrap();
    assert_eq!(second.user_msg_seq, first.user_msg_seq);
    assert_eq!(second.execution_id, first.execution_id);
    assert!(second.execution_id.is_some());
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 1);
}

/// The row landed after the caller looked for it and before its own append.
/// It has another JetStream message id, so the broker doesn't drop a second one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observer_append_finds_a_row_added_since_the_caller_looked() {
    let (_server, session, log) = fixture("observer-competing-row").await;
    let session = session
        .with_external_admission()
        .with_observer_reads_pinned(None)
        .await
        .unwrap();
    session
        .admit_prompt("raced", true, Some(&MessageContent::Text("raced".into())))
        .await
        .unwrap();
    let row = SessionLogEntry::Message {
        id: Some("raced".into()),
        role: MessageRole::User,
        content: MessageContent::Text("raced".into()),
        timestamp: None,
        fence_token: None,
    };
    let landed = log.append_event_async(&row).await.unwrap();
    let found = session
        .append_observer_prompt(&log, &row, "raced", false)
        .await
        .unwrap();
    assert_eq!(found, landed);
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 1);
}
