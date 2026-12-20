mod cancel;
mod child_repair;
mod cohort_admission;
mod cohort_cancel;
mod controls;
mod pending_activation;
mod replay_branches;

use super::*;
use crate::nats_session::ApprovalRef;
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use harnx_core::{
    event::{AgentEvent, AgentEventSink},
    input::Input,
};
use harnx_core::{
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use std::time::Duration;

async fn fixture(name: &str) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    let server = spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let (session, log) = Box::pin(super::super::test_support::session_with_log(
        &server, "agent", name,
    ))
    .await;
    (server, session, log)
}

/// [`fixture`] on a stream of its own, for the tests that delete that stream
/// or single messages from it, which a shared cohort stream does not allow.
async fn legacy_fixture(name: &str) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    let server = spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let (session, log) = Box::pin(super::super::test_support::legacy_session_with_log(
        &server, "agent", name,
    ))
    .await;
    (server, session, log)
}

fn input(text: &str) -> Input {
    Input::new(text.into(), (text.into(), Vec::new()), Default::default())
}

fn message(id: &str, role: MessageRole, text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: Some(id.into()),
        role,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn terminal(prompt: u64) -> SessionLogEntry {
    SessionLogEntry::TurnEnd {
        through_seq: prompt,
        fence_token: 1,
        timestamp: None,
        usage: None,
        context_tokens: None,
    }
}

#[derive(Default)]
struct Sink {
    advisories: std::sync::Mutex<Vec<crate::nats_event_sink::AdvisoryEnvelope>>,
}
impl AgentEventSink for Sink {
    fn emit(&self, _: AgentEvent) {}
}
impl ObservedEventSink for Sink {
    fn emit_observed(
        &self,
        envelope: crate::nats_event_sink::AdvisoryEnvelope,
        _: crate::nats_event_sink::LiveEventState,
    ) {
        self.advisories.lock().unwrap().push(envelope);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_receipt_pins_created_stream_and_follow_rejects_recreation() {
    let (_server, session, log) = legacy_fixture("first-pin").await;
    let receipt = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    assert!(receipt.initial_cut().identity().log.is_some());
    assert_eq!(
        receipt.initial_cut().upper_sequence(),
        receipt.user_msg_seq()
    );
    session
        .jetstream
        .delete_stream(crate::nats_session_log::stream_name_for_session(
            log.storage_key(),
        ))
        .await
        .unwrap();
    log.append_event_async(&message("new", MessageRole::User, "new incarnation"))
        .await
        .unwrap();
    assert!(receipt.initial_cut().validate().await.is_err());
    assert!(session
        .follow_observed_prompt(receipt, Arc::new(Sink::default()), None, Default::default())
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_append_uses_physical_tail_after_last_row_deleted() {
    let (_server, session, log) = legacy_fixture("append-gap").await;
    log.append_event_async(&message("old", MessageRole::User, "old"))
        .await
        .unwrap();
    log.append_event_async(&terminal(1)).await.unwrap();
    log.append_event_async(&message("deleted", MessageRole::Assistant, "deleted"))
        .await
        .unwrap();
    let stream = session
        .jetstream
        .get_stream(crate::nats_session_log::stream_name_for_session(
            log.storage_key(),
        ))
        .await
        .unwrap();
    assert!(stream.delete_message(3).await.unwrap());
    let receipt = session
        .admit_observed_input(&input("new"), None)
        .await
        .unwrap();
    assert_eq!(receipt.user_msg_seq(), 4);
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_interrupt_without_actor_cut_handles_idle_and_deleted_tail() {
    let (_server, session, log) = legacy_fixture("stop-gap").await;
    assert_eq!(
        session
            .interrupt_observed_session(None, "test")
            .await
            .unwrap(),
        super::super::interrupt::InterruptOutcome::Idle
    );
    log.append_event_async(&message("first", MessageRole::User, "first"))
        .await
        .unwrap();
    log.append_event_async(&message("reply", MessageRole::Assistant, "reply"))
        .await
        .unwrap();
    log.append_event_async(&message("deleted", MessageRole::Assistant, "deleted"))
        .await
        .unwrap();
    session
        .jetstream
        .get_stream(crate::nats_session_log::stream_name_for_session(
            log.storage_key(),
        ))
        .await
        .unwrap()
        .delete_message(3)
        .await
        .unwrap();
    assert_eq!(
        session
            .interrupt_observed_session(None, "test")
            .await
            .unwrap(),
        super::super::interrupt::InterruptOutcome::Accepted { cancel_seq: 4 }
    );
    assert_eq!(
        session
            .interrupt_observed_session(None, "test")
            .await
            .unwrap(),
        super::super::interrupt::InterruptOutcome::AlreadyInterrupted { cancel_seq: 4 }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reconnect_does_not_switch_watched_prompt_or_follow_covered_work() {
    let (_server, session, log) = fixture("reconnect").await;
    let first = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    let cut = crate::observer_replay::ReplayPlan::discover(first.initial_cut().clone())
        .await
        .unwrap();
    let second = super::super::test_support::append_admitted_user(&log, "second", "second")
        .await
        .unwrap();
    let reconnected = session
        .observe_existing_prompt_pinned(&cut, first.user_msg_seq())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reconnected.user_msg_seq(), first.user_msg_seq());
    assert_ne!(reconnected.user_msg_seq(), second);
    log.append_event_async(&terminal(second)).await.unwrap();
    assert!(session
        .observe_existing_prompt_pinned(&cut, first.user_msg_seq())
        .await
        .unwrap()
        .is_none());
    assert!(session
        .observe_existing_prompt_pinned(&cut, 0)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn polling_settles_without_any_terminal_advisory_or_response_assembly() {
    let (_server, session, log) = fixture("no-advisory").await;
    let receipt = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    let prompt = receipt.user_msg_seq();
    let sink = Arc::new(Sink::default());
    let following = {
        let session = session.clone();
        let sink = sink.clone();
        tokio::spawn(async move {
            Box::pin(session.follow_observed_prompt(receipt, sink, None, Default::default())).await
        })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    log.append_event_async(&message(
        "reply",
        MessageRole::Assistant,
        &"response".repeat(32_000),
    ))
    .await
    .unwrap();
    log.append_event_async(&terminal(prompt)).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), following)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(result.response.is_none());
    assert!(result.error.is_none());
    assert!(!result.was_cancelled);
    assert!(sink.advisories.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeated_activation_recovery_does_not_duplicate_or_resurrect_prompt() {
    let (_server, session, log) = fixture("recovery").await;
    let receipt = session
        .admit_observed_input(&input("first"), None)
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(session
            .republish_observed_activation(&current_plan(receipt.initial_cut()).await)
            .await
            .unwrap());
    }
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 1);
    log.append_event_async(&SessionLogEntry::EditEntries {
        from: receipt.user_msg_seq() as usize,
        to: receipt.user_msg_seq() as usize,
        replacements: Vec::new(),
    })
    .await
    .unwrap();
    assert!(!session
        .republish_observed_activation(&current_plan(receipt.initial_cut()).await)
        .await
        .unwrap());
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 2);
}

/// The plan an attaching frontend holds: the same incarnation, read through
/// the log's current tail.
async fn current_plan(
    pinned: &crate::nats_session_log::ObserverCut,
) -> crate::observer_replay::ReplayPlan {
    let cut = pinned.durable_observer().capture_cut().await.unwrap();
    crate::observer_replay::ReplayPlan::discover(cut)
        .await
        .unwrap()
}
