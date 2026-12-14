//! Observed cancellation on a cohort-layout session, over real NATS: the
//! session-wide stop and the prompt stop fence on the session's own entry
//! numbers, fold what landed behind them, and refuse another incarnation.

use super::*;
use crate::nats_session::cohort_layout_support::{
    cohort_fixture, location_of_session, re_create, Injection, TailGate,
};
use crate::nats_session::interrupt::InterruptOutcome;
use crate::nats_test_common::NatsServerHandle;

fn is_cancel(entry: &SessionLogEntry) -> bool {
    matches!(entry, SessionLogEntry::Cancel { .. })
}

fn cancel_numbers(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    entries
        .iter()
        .filter(|(_, entry)| is_cancel(entry))
        .map(|(seq, _)| *seq)
        .collect()
}

async fn append_neighbor_rows(neighbor: &NatsSessionLog, count: usize) {
    for index in 0..count {
        neighbor
            .append_event_async(&message(
                &format!("n{index}"),
                MessageRole::User,
                "next door",
            ))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_cancels_at_the_entry_number_beside_a_neighbor() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-stop").await;
    assert_eq!(
        session
            .interrupt_observed_session(None, "idle")
            .await
            .unwrap(),
        InterruptOutcome::Idle,
        "an empty log has nothing to stop"
    );
    log.append_event_async(&message("first", MessageRole::User, "first"))
        .await
        .unwrap();
    append_neighbor_rows(&neighbor, 4).await;
    assert_eq!(
        session
            .interrupt_observed_session(None, "stop")
            .await
            .unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2 }
    );
    append_neighbor_rows(&neighbor, 2).await;
    assert_eq!(
        session
            .interrupt_observed_session(None, "again")
            .await
            .unwrap(),
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2 }
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(cancel_numbers(&entries), [2], "one Cancel, no duplicate");
    assert_eq!(neighbor.load_events_latest_async().await.unwrap().len(), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_folds_terminal_rows_as_idle() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-stop-terminal").await;
    log.append_event_async(&message("first", MessageRole::User, "first"))
        .await
        .unwrap();
    log.append_event_async(&terminal(1)).await.unwrap();
    append_neighbor_rows(&neighbor, 3).await;
    assert_eq!(
        session
            .interrupt_observed_session(None, "late")
            .await
            .unwrap(),
        InterruptOutcome::Idle
    );
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 2);
}

/// The stop reads the tail it will fence on, `injections` land behind it, and
/// the stop's first append loses its race.
async fn stop_through_gate(
    name: &str,
    injections: impl FnOnce(&NatsSessionLog, &NatsSessionLog) -> Vec<Injection>,
) -> (
    InterruptOutcome,
    Vec<(u64, SessionLogEntry)>,
    usize,
    NatsSessionLog,
    NatsServerHandle,
) {
    let (server, mut session, log, neighbor) = cohort_fixture(name).await;
    log.append_event_async(&message("first", MessageRole::User, "first"))
        .await
        .unwrap();
    log.append_event_async(&message("reply", MessageRole::Assistant, "partial"))
        .await
        .unwrap();
    let location = location_of_session(&session).await;
    let gate = TailGate::start(&mut session, location, 2, injections(&log, &neighbor)).await;
    let outcome = session
        .interrupt_observed_session(None, "raced")
        .await
        .unwrap();
    let entries = log.load_events_latest_async().await.unwrap();
    (outcome, entries, gate.fired(), neighbor, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_retries_behind_a_new_user_row() {
    let (outcome, entries, fired, _neighbor, _server) =
        stop_through_gate("cohort-stop-queued", |log, _| {
            vec![Injection::Append {
                log: log.clone(),
                entry: message("queued", MessageRole::User, "queued input"),
                advances_tail: true,
            }]
        })
        .await;
    assert_eq!(fired, 1);
    assert_eq!(outcome, InterruptOutcome::Accepted { cancel_seq: 4 });
    assert_eq!(cancel_numbers(&entries), [4], "one Cancel, no duplicate");
    assert_eq!(entries.len(), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_folds_a_terminal_that_lands_behind_it_as_idle() {
    let (outcome, entries, fired, _neighbor, _server) =
        stop_through_gate("cohort-stop-landed-terminal", |log, _| {
            vec![Injection::Append {
                log: log.clone(),
                entry: terminal(1),
                advances_tail: true,
            }]
        })
        .await;
    assert_eq!(fired, 1);
    assert_eq!(outcome, InterruptOutcome::Idle);
    assert!(cancel_numbers(&entries).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_recognizes_a_cancel_that_landed_behind_it() {
    let (outcome, entries, _fired, _neighbor, _server) =
        stop_through_gate("cohort-stop-landed-cancel", |log, _| {
            vec![Injection::Append {
                log: log.clone(),
                entry: SessionLogEntry::cancel_request(
                    "other-stop".into(),
                    "another caller".into(),
                ),
                advances_tail: true,
            }]
        })
        .await;
    assert_eq!(
        outcome,
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 3 }
    );
    assert_eq!(cancel_numbers(&entries), [3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_is_not_delayed_by_a_neighbor_append() {
    let (outcome, entries, fired, neighbor, _server) =
        stop_through_gate("cohort-stop-neighbor-race", |_, neighbor| {
            vec![Injection::Append {
                log: neighbor.clone(),
                entry: message("n", MessageRole::User, "next door"),
                advances_tail: false,
            }]
        })
        .await;
    assert_eq!(fired, 1);
    assert_eq!(outcome, InterruptOutcome::Accepted { cancel_seq: 3 });
    assert_eq!(cancel_numbers(&entries), [3]);
    assert_eq!(neighbor.load_events_latest_async().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_session_stop_refuses_a_new_incarnation_for_explicit_and_handle_pins() {
    for explicit in [true, false] {
        // Each round its own session: the location cache is process-wide.
        let (_server, session, log, _neighbor) =
            cohort_fixture(&format!("cohort-stop-recreated-{explicit}")).await;
        log.append_event_async(&message("first", MessageRole::User, "first"))
            .await
            .unwrap();
        let expected = cancel::cut(&session).await;
        let session = session
            .with_observer_reads_pinned(Some(&expected))
            .await
            .unwrap();
        re_create(&session).await;
        log.append_event_async(&message("replacement", MessageRole::User, "another life"))
            .await
            .unwrap();
        let result = session
            .interrupt_observed_session(explicit.then_some(&expected), "stale stop")
            .await;
        let error = result.expect_err("an old stop must not bind the new incarnation");
        assert!(
            format!("{error:#}").contains("incarnation changed"),
            "unexpected refusal: {error:#}"
        );
        let entries = log.load_events_latest_async().await.unwrap();
        assert!(cancel_numbers(&entries).is_empty());
        assert_eq!(entries.len(), 1, "no Cancel in the new incarnation");
    }
}

/// A user prompt with its admission, so the prompt stop can find its owner.
async fn admitted_prompt(log: &NatsSessionLog) -> u64 {
    let sequence = crate::nats_session::test_support::append_admitted_user(log, "p1", "go")
        .await
        .unwrap();
    assert_eq!(sequence, 1);
    sequence
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_prompt_stop_cancels_at_the_entry_number_beside_a_neighbor() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-prompt-stop").await;
    let prompt = admitted_prompt(&log).await;
    append_neighbor_rows(&neighbor, 3).await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    assert_eq!(
        session
            .interrupt_observed_prompt(prompt, "stop")
            .await
            .unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2 }
    );
    append_neighbor_rows(&neighbor, 1).await;
    assert_eq!(
        session
            .interrupt_observed_prompt(prompt, "again")
            .await
            .unwrap(),
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2 }
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(cancel_numbers(&entries), [2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_prompt_stop_recognizes_its_own_lost_acknowledgement() {
    let (_server, mut session, log, neighbor) = cohort_fixture("cohort-prompt-stop-race").await;
    let prompt = admitted_prompt(&log).await;
    let location = location_of_session(&session).await;
    // The same request's earlier attempt landed behind the stop's cut; a
    // neighbor's row lands after it.
    let gate = TailGate::start(
        &mut session,
        location,
        1,
        vec![
            Injection::Append {
                log: log.clone(),
                entry: SessionLogEntry::cancel_request(
                    format!("prompt-stop:{prompt}"),
                    "same request".into(),
                ),
                advances_tail: true,
            },
            Injection::Append {
                log: neighbor.clone(),
                entry: message("n", MessageRole::User, "next door"),
                advances_tail: false,
            },
        ],
    )
    .await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    let outcome = session
        .interrupt_observed_prompt(prompt, "lost-ack receipt")
        .await
        .unwrap();
    assert!(gate.fired() >= 1);
    assert_eq!(outcome, InterruptOutcome::Accepted { cancel_seq: 2 });
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(cancel_numbers(&entries), [2], "no second Cancel");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_prompt_stop_refuses_a_new_incarnation() {
    let (_server, session, log, _neighbor) = cohort_fixture("cohort-prompt-stop-recreated").await;
    let prompt = admitted_prompt(&log).await;
    // An unpinned stop would legitimately observe the replacement, so pin the
    // cut the caller saw before the stream was recreated.
    let expected = cancel::cut(&session).await;
    let session = session
        .with_observer_reads_pinned(Some(&expected))
        .await
        .unwrap();
    re_create(&session).await;
    log.append_event_async(&message("replacement", MessageRole::User, "another life"))
        .await
        .unwrap();
    let result = session
        .interrupt_observed_prompt(prompt, "stale stop")
        .await;
    let error = result.expect_err("an old stop must not bind the new incarnation");
    assert!(
        format!("{error:#}").contains("incarnation changed"),
        "unexpected refusal: {error:#}"
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert!(cancel_numbers(&entries).is_empty());
}
