//! `submit_surface_action` on a cohort-layout session over real NATS. The
//! publication's `publish_seq`, the action's fence and the turn text all use
//! the session's own entry numbers, however many rows a neighbor session
//! puts in the shared stream.

use super::observed_submit_tests::{
    action_rows, fake_worker, plain, publish, reply, shorten_recovery_budget, submission,
    submit_acknowledged, with_env,
};
use super::observed_tests::{row, user_texts};
use super::*;
use crate::nats_session::cohort_layout_support::{
    cohort_fixture, location_of_session, re_create, Injection, TailGate,
};
use crate::nats_session_log::{DurableObserver, ObserverCut};
use harnx_core::message::MessageRole;

type CohortFixture = (
    crate::nats_test_common::NatsServerHandle,
    NatsSession,
    NatsSessionLog,
    NatsSessionLog,
);

/// For tests without a worker, which reach the idle fallback.
async fn observed_cohort_fixture(name: &str) -> CohortFixture {
    shorten_recovery_budget();
    observed_cohort_fixture_for_worker(name).await
}

/// For tests where a [`fake_worker`] answers.
async fn observed_cohort_fixture_for_worker(name: &str) -> CohortFixture {
    let (server, session, log, neighbor) = cohort_fixture(name).await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    (server, session, log, neighbor)
}

async fn neighbor_rows(neighbor: &NatsSessionLog, count: usize) {
    for index in 0..count {
        neighbor
            .append_event_async(&row(&format!("n{index}"), MessageRole::User, "next door"))
            .await
            .unwrap();
    }
}

async fn cut(session: &NatsSession) -> ObserverCut {
    let metadata = session
        .metadata_store
        .get(&session.storage_key)
        .await
        .unwrap()
        .unwrap()
        .metadata;
    DurableObserver::new(
        NatsSessionLog::new(session.jetstream.clone(), session.storage_key.clone()),
        session.metadata_store.clone(),
        metadata.created_at,
    )
    .capture_cut()
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_idle_turn_action_records_once_beside_a_neighbor() {
    let (_server, session, log, neighbor) = observed_cohort_fixture("cohort-idle-turn").await;
    neighbor_rows(&neighbor, 3).await;
    let seq = publish(&log, "s-1", "turn").await;
    neighbor_rows(&neighbor, 2).await;
    assert_eq!(
        seq, 1,
        "publish_seq is the entry number, not the stream sequence"
    );

    let outcome = session
        .submit_surface_action(&plain("s-1", seq))
        .await
        .unwrap();
    assert_eq!(outcome, SurfaceActionOutcome::Applied);
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(action_rows(&entries).len(), 1, "one durable action record");
    assert_eq!(user_texts(&entries), ["ship it"]);
    assert_eq!(
        entries.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
        [1, 2, 3],
        "publication, action, turn text: contiguous entry numbers"
    );
    assert_eq!(neighbor.load_events_latest_async().await.unwrap().len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_idle_note_action_records_without_a_user_turn() {
    let (_server, session, log, neighbor) = observed_cohort_fixture("cohort-idle-note").await;
    let seq = publish(&log, "s-1", "note").await;
    neighbor_rows(&neighbor, 2).await;
    assert_eq!(
        session
            .submit_surface_action(&plain("s-1", seq))
            .await
            .unwrap(),
        SurfaceActionOutcome::Applied
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(action_rows(&entries).len(), 1);
    assert!(user_texts(&entries).is_empty(), "note never starts a turn");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_retry_reuses_the_recorded_outcome_without_rerecording() {
    let (_server, session, log, neighbor) = observed_cohort_fixture("cohort-retry").await;
    let seq = publish(&log, "s-1", "turn").await;
    let first = submission("s-1", seq, with_env("prod"));
    assert_eq!(
        session.submit_surface_action(&first).await.unwrap(),
        SurfaceActionOutcome::Applied
    );
    neighbor_rows(&neighbor, 3).await;
    let before = log.load_events_latest_async().await.unwrap();

    assert_eq!(
        session.submit_surface_action(&first).await.unwrap(),
        SurfaceActionOutcome::AlreadyApplied
    );
    assert_eq!(
        session
            .submit_surface_action(&submission("s-1", seq, with_env("dev")))
            .await
            .unwrap(),
        SurfaceActionOutcome::Conflicting
    );
    let after = log.load_events_latest_async().await.unwrap();
    assert_eq!(after.len(), before.len(), "retries append nothing");
    assert_eq!(action_rows(&after).len(), 1);
    assert_eq!(user_texts(&after), ["ship it"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_lookup_selects_the_surface_by_entry_number_and_id() {
    let (_server, session, log, neighbor) = observed_cohort_fixture("cohort-lookup").await;
    neighbor_rows(&neighbor, 4).await;
    let other = publish(&log, "s-other", "turn").await;
    neighbor_rows(&neighbor, 1).await;
    let wanted = publish(&log, "s-1", "turn").await;
    assert_eq!((other, wanted), (1, 2));

    // The neighbor's stream sequences are not this session's entry numbers.
    for (surface_id, publish_seq) in [("s-1", other), ("s-other", wanted), ("s-1", 5), ("s-1", 7)] {
        assert_eq!(
            session
                .submit_surface_action(&plain(surface_id, publish_seq))
                .await
                .unwrap(),
            SurfaceActionOutcome::UnknownSurface,
            "{surface_id}@{publish_seq}"
        );
    }
    assert_eq!(log.load_events_latest_async().await.unwrap().len(), 2);
    assert_eq!(
        session
            .submit_surface_action(&plain("s-1", wanted))
            .await
            .unwrap(),
        SurfaceActionOutcome::Applied
    );
}

/// Submit through a gate that makes `injection` once the publication, the
/// session's last row, has been read, so the idle append's fence loses.
async fn submit_through_gate(
    name: &str,
    injection: impl FnOnce(&NatsSessionLog, &NatsSessionLog, u64) -> Injection,
) -> (
    SurfaceActionOutcome,
    Vec<(u64, SessionLogEntry)>,
    usize,
    NatsSessionLog,
    crate::nats_test_common::NatsServerHandle,
) {
    let (server, mut session, log, neighbor) = observed_cohort_fixture(name).await;
    let seq = publish(&log, "s-1", "turn").await;
    let location = location_of_session(&session).await;
    let injection = injection(&log, &neighbor, seq);
    let gate = TailGate::start(&mut session, location, seq, vec![injection]).await;
    let outcome = session
        .submit_surface_action(&plain("s-1", seq))
        .await
        .unwrap();
    let entries = log.load_events_latest_async().await.unwrap();
    (outcome, entries, gate.fired(), neighbor, server)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_idle_action_retries_once_behind_a_competing_append() {
    let (outcome, entries, fired, _neighbor, _server) =
        submit_through_gate("cohort-idle-race", |log, _, _| Injection::Append {
            log: log.clone(),
            entry: row("queued", MessageRole::User, "queued input"),
            advances_tail: true,
        })
        .await;
    assert_eq!(fired, 1);
    assert_eq!(outcome, SurfaceActionOutcome::Applied);
    assert_eq!(
        action_rows(&entries).len(),
        1,
        "no lost or duplicate record"
    );
    assert_eq!(user_texts(&entries), ["queued input", "ship it"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_idle_action_sees_the_same_action_recorded_by_a_racing_client() {
    let (outcome, entries, fired, _neighbor, _server) =
        submit_through_gate("cohort-idle-same-action", |log, _, seq| {
            let declaration = harnx_core::interaction::non_modal::SurfaceActionDeclaration {
                visibility: SurfaceVisibility::Turn,
                tool: None,
            };
            Injection::Append {
                log: log.clone(),
                entry: surfaces::surface_action_entry(
                    &plain("s-1", seq),
                    &declaration,
                    Some("ship it"),
                    1,
                ),
                advances_tail: true,
            }
        })
        .await;
    assert_eq!(fired, 1);
    assert_eq!(outcome, SurfaceActionOutcome::AlreadyApplied);
    assert_eq!(action_rows(&entries).len(), 1, "first writer wins, once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_idle_action_is_not_delayed_by_a_neighbor_append() {
    let (outcome, entries, fired, neighbor, _server) =
        submit_through_gate("cohort-idle-neighbor-race", |_, neighbor, _| {
            Injection::Append {
                log: neighbor.clone(),
                entry: row("n", MessageRole::User, "next door"),
                advances_tail: false,
            }
        })
        .await;
    assert_eq!(fired, 1);
    assert_eq!(outcome, SurfaceActionOutcome::Applied);
    assert_eq!(action_rows(&entries).len(), 1);
    assert_eq!(user_texts(&entries), ["ship it"]);
    assert_eq!(neighbor.load_events_latest_async().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_idle_action_refuses_a_new_incarnation() {
    let (_server, session, log, _neighbor) = observed_cohort_fixture("cohort-idle-recreated").await;
    let seq = publish(&log, "s-1", "turn").await;
    let expected = cut(&session).await;
    let session = session
        .with_observer_reads_pinned(Some(&expected))
        .await
        .unwrap();
    re_create(&session).await;
    log.append_event_async(&row("replacement", MessageRole::User, "another life"))
        .await
        .unwrap();

    let error = session
        .submit_surface_action(&plain("s-1", seq))
        .await
        .expect_err("an old submission must not bind the new incarnation");
    assert!(
        format!("{error:#}").contains("incarnation changed"),
        "unexpected refusal: {error:#}"
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert!(action_rows(&entries).is_empty());
    assert_eq!(entries.len(), 1, "nothing recorded in the new incarnation");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_worker_reply_turn_text_enqueues_once_beside_a_neighbor() {
    let (_server, session, log, neighbor) =
        observed_cohort_fixture_for_worker("cohort-worker-turn").await;
    let seq = publish(&log, "s-1", "turn").await;
    neighbor_rows(&neighbor, 3).await;
    let (worker, seen) = fake_worker(
        &session,
        vec![
            reply(SurfaceActionOutcome::Pending, None),
            reply(SurfaceActionOutcome::Applied, Some("go ahead")),
        ],
    )
    .await;
    submit_acknowledged(&session, &plain("s-1", seq), &seen).await;
    worker.abort();
    let _ = worker.await;

    // A neighbor row lands between the two replies; the retried reply finds
    // the first turn row by content and starts nothing new.
    neighbor_rows(&neighbor, 1).await;
    let (worker, _) = fake_worker(
        &session,
        vec![reply(
            SurfaceActionOutcome::AlreadyApplied,
            Some("go ahead"),
        )],
    )
    .await;
    assert_eq!(
        session
            .submit_surface_action(&plain("s-1", seq))
            .await
            .unwrap(),
        SurfaceActionOutcome::AlreadyApplied
    );
    worker.abort();
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(user_texts(&entries), ["go ahead"], "turn started once");
    assert_eq!(entries.len(), 2, "publication and the turn row only");
}
