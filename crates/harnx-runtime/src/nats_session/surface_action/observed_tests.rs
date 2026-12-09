//! `turn` visibility delivery through an observer-backed session.

use super::*;
use crate::nats_test_common::spawn_nats_server;
use harnx_core::message::{MessageContent, MessageRole};

pub(super) fn row(id: &str, role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

pub(super) async fn observer_fixture(
    name: &str,
) -> (
    crate::nats_test_common::NatsServerHandle,
    NatsSession,
    NatsSessionLog,
) {
    let server = spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let (session, log) = Box::pin(super::super::test_support::session_with_log(
        &server, "agent", name,
    ))
    .await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    (server, session, log)
}

pub(super) fn user_texts(entries: &[(u64, SessionLogEntry)]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|(_, entry)| match entry {
            SessionLogEntry::Message { role, content, .. } if role.is_user() => {
                Some(content.to_text())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_turn_text_already_in_the_log_is_not_enqueued_again() {
    let (_server, session, log) = observer_fixture("turn-text-delivered").await;
    log.append_event_async(&row("typed", MessageRole::User, "deploy now"))
        .await
        .unwrap();
    session.deliver_turn_text_once("deploy now").await.unwrap();
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["deploy now"]);
    assert_eq!(entries.len(), 1, "no second user row, no extra entries");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_turn_text_is_enqueued_once_when_only_other_rows_match() {
    let (_server, session, log) = observer_fixture("turn-text-absent").await;
    // Same text from the assistant or a different user prompt is not a delivery.
    log.append_event_async(&row("reply", MessageRole::Assistant, "deploy now"))
        .await
        .unwrap();
    log.append_event_async(&row("other", MessageRole::User, "something else"))
        .await
        .unwrap();
    session.deliver_turn_text_once("deploy now").await.unwrap();
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["something else", "deploy now"]);

    // A racing submission of the same accepted action finds the new row.
    session.deliver_turn_text_once("deploy now").await.unwrap();
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["something else", "deploy now"]);
    assert_eq!(entries.len(), 3);
}
