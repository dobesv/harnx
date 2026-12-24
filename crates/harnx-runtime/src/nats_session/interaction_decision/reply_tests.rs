//! Late and lost worker replies: whose answer the caller is told was recorded.

use super::*;
use crate::nats_session::test_support::session_with_log;
use crate::nats_session_log::NatsSessionLog;
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use futures_util::StreamExt;
use harnx_core::session::SessionLogEntry;
use harnx_core::tool::ToolCall;
use serde_json::json;
use InteractionDecisionOutcome::{AfterComplete, AlreadyApplied, Applied};

const REQUEST_SEQ: u64 = 2;

fn answer() -> InteractionResponse {
    InteractionResponse {
        action: "approve".into(),
        data: Default::default(),
        note: None,
    }
}

fn recorded_answer() -> SessionLogEntry {
    SessionLogEntry::InteractionResponse {
        request_seq: REQUEST_SEQ,
        interaction_id: "int-1".into(),
        tool_call_id: "call-1".into(),
        response: answer(),
        fence_token: 1,
    }
}

/// A session whose log holds one tool call and its unanswered interaction.
async fn session_with_request(name: &str) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    let server = spawn_nats_server().await.unwrap().expect("NATS required");
    let (session, log) = Box::pin(session_with_log(&server, "agent", name)).await;
    let rows = [
        SessionLogEntry::ToolCalls {
            text: String::new(),
            thought: None,
            calls: vec![ToolCall::new(
                "deploy".into(),
                json!({}),
                Some("call-1".into()),
                None,
            )],
            timestamp: None,
            fence_token: Some(1),
        },
        SessionLogEntry::InteractionRequested {
            tool_round_seq: 1,
            tool_call_id: "call-1".into(),
            interaction_id: "int-1".into(),
            producer: "test".into(),
            step_path: vec![],
            key: "key".into(),
            kind: "confirm".into(),
            payload: json!({}),
            summary: "confirm".into(),
            chain_version: "v1".into(),
            checkpoint: "cp".into(),
            fence_token: 1,
        },
    ];
    for row in rows {
        log.append_event_async(&row).await.unwrap();
    }
    (server, session, log)
}

fn round_results() -> SessionLogEntry {
    SessionLogEntry::ToolResults {
        results: vec![],
        handoff_selection: None,
        timestamp: None,
    }
}

/// A worker that appends `rows` only once the command has been sent twice,
/// then sends `replies`, one per send in order; `None` is a lost reply.
async fn record_after_resend(
    session: &NatsSession,
    log: NatsSessionLog,
    rows: Vec<SessionLogEntry>,
    replies: [Option<InteractionDecisionOutcome>; 2],
) -> tokio::task::JoinHandle<()> {
    let client = session.client.clone();
    let mut commands = client
        .subscribe(control_subject(&session.storage_key))
        .await
        .unwrap();
    client.flush().await.unwrap();
    tokio::spawn(async move {
        let sends = [
            commands.next().await.unwrap(),
            commands.next().await.unwrap(),
        ];
        for row in rows {
            log.append_event_async(&row).await.unwrap();
        }
        for (send, reply) in sends.into_iter().zip(replies) {
            let Some(reply) = reply else { continue };
            let payload = serde_json::to_vec(&reply).unwrap();
            client
                .publish(send.reply.unwrap(), payload.into())
                .await
                .unwrap();
        }
        // Stay subscribed: with no listener the broker refuses further sends.
        while commands.next().await.is_some() {}
    })
}

async fn decide(session: &NatsSession) -> InteractionDecisionOutcome {
    session
        .decide_interaction("int-1", REQUEST_SEQ, &answer())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_to_the_first_send_that_arrives_after_the_resend_is_used() {
    let (_server, session, log) = session_with_request("late-reply").await;
    let worker = record_after_resend(
        &session,
        log,
        vec![recorded_answer()],
        [Some(Applied), Some(AlreadyApplied)],
    )
    .await;
    assert_eq!(decide(&session).await, Applied);
    worker.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resend_that_finds_this_calls_own_answer_reports_it_applied() {
    let (_server, session, log) = session_with_request("lost-reply").await;
    let worker = record_after_resend(
        &session,
        log,
        vec![recorded_answer()],
        [None, Some(AlreadyApplied)],
    )
    .await;
    assert_eq!(decide(&session).await, Applied);
    worker.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_calls_own_answer_is_applied_even_if_the_round_ends_before_a_reply() {
    for (name, reply) in [
        ("ended-replied", Some(AfterComplete)),
        ("ended-silent", None),
    ] {
        let (_server, session, log) = session_with_request(name).await;
        let rows = vec![recorded_answer(), round_results()];
        let worker = record_after_resend(&session, log, rows, [None, reply]).await;
        assert_eq!(decide(&session).await, Applied, "{name}");
        worker.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_round_that_ends_without_this_calls_answer_is_reported_as_complete() {
    let (_server, session, log) = session_with_request("ended-elsewhere").await;
    let rows = vec![round_results()];
    let worker = record_after_resend(&session, log, rows, [None, Some(AfterComplete)]).await;
    assert_eq!(decide(&session).await, AfterComplete);
    worker.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_recorded_before_the_call_stays_a_duplicate_when_no_reply_arrives() {
    let (_server, session, log) = session_with_request("silent-duplicate").await;
    log.append_event_async(&recorded_answer()).await.unwrap();
    // Subscribed but silent, so the outcome can come only from the log.
    let silent = session
        .client
        .subscribe(control_subject(&session.storage_key))
        .await
        .unwrap();
    session.client.flush().await.unwrap();
    assert_eq!(decide(&session).await, AlreadyApplied);
    drop(silent);
}
