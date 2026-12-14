//! Observed manual compaction on a cohort-layout session, over real NATS. The
//! session's entries sit under its own prefix of a stream it shares with a
//! neighbor, so the request's fence and the announced sequence are entry
//! numbers, and the neighbor's appends must neither move them nor conflict.

use super::*;
use crate::nats_session::cohort_layout_support::{
    cohort_session_with_log, location_of_session, neighbor_of, re_create, session_metadata,
    Injection, TailGate,
};

async fn cohort_fixture(
    name: &str,
) -> (
    NatsServerHandle,
    NatsSession,
    NatsSessionLog,
    NatsSessionLog,
) {
    harnx_core::require_nextest();
    let server = spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let (session, log) = Box::pin(cohort_session_with_log(&server, name)).await;
    log.append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    assert!(session.observer_admission.is_some());
    let neighbor = neighbor_of(&session).await;
    // Stream sequences and entry numbers part ways from here on.
    for _ in 0..3 {
        neighbor
            .append_event_async(&SessionLogEntry::Clear)
            .await
            .unwrap();
    }
    (server, session, log, neighbor)
}

fn compact_requests(entries: &[(u64, SessionLogEntry)], id: &str) -> Vec<u64> {
    entries
        .iter()
        .filter(|(_, entry)| {
            matches!(entry, SessionLogEntry::CompactRequest { compaction_id, .. } if compaction_id == id)
        })
        .map(|(sequence, _)| *sequence)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_submits_at_the_entry_number() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-compact-failed").await;
    log.append_event_async(&SessionLogEntry::compact_result(
        "previous",
        CompactOutcome::Failed("summary failed".into()),
    ))
    .await
    .unwrap();
    let mut announcements = Announcements::subscribe(&session).await;
    let result = session
        .request_compaction(Some("web".into()))
        .await
        .unwrap();
    let CompactSubmit::Submitted { compaction_id } = result else {
        panic!("expected submitted, got {result:?}")
    };
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(compact_requests(&entries, &compaction_id), [3]);
    assert_eq!(
        neighbor.load_events_latest_async().await.unwrap().len(),
        3,
        "the neighbor's log is untouched"
    );
    // The activation names the entry number, not the shared stream's sequence.
    announcements
        .assert_submitted(&session, &compaction_id, 3)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_skips_pending_and_completed_tails() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-compact-skips").await;
    let mut announcements = Announcements::subscribe(&session).await;
    let cases = [
        (
            SessionLogEntry::compact_request("pending", Some("other".into())),
            CompactSubmit::AlreadyInFlight {
                compaction_id: "pending".into(),
            },
        ),
        (
            SessionLogEntry::compact_result("done", CompactOutcome::Compacted),
            CompactSubmit::NothingToDo {
                outcome: CompactOutcome::Compacted,
            },
        ),
        (
            SessionLogEntry::compact_result(
                "unchanged",
                CompactOutcome::Unchanged(UnchangedReason::NothingEligible),
            ),
            CompactSubmit::NothingToDo {
                outcome: CompactOutcome::Unchanged(UnchangedReason::NothingEligible),
            },
        ),
    ];
    for (tail, expected) in cases {
        log.append_event_async(&tail).await.unwrap();
        // The neighbor's newer row is not the session's tail.
        neighbor
            .append_event_async(&SessionLogEntry::Clear)
            .await
            .unwrap();
        let before = log.load_events_latest_async().await.unwrap();
        assert_eq!(
            session
                .request_compaction(Some("web".into()))
                .await
                .unwrap(),
            expected
        );
        assert_eq!(log.load_events_latest_async().await.unwrap(), before);
        assert_eq!(
            session
                .metadata_store
                .admission_head(&session.storage_key)
                .await
                .unwrap(),
            None
        );
        announcements.assert_quiet(&session).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_retries_stale_tail_and_announces_committed_number() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-compact-conflict").await;
    let mut announcements = Announcements::subscribe(&session).await;
    let plan = session.observer_plan().await.unwrap();
    let request = request(&session);
    session
        .admit_prompt(&request.compaction_id, true, None)
        .await
        .unwrap();
    let id = request.compaction_id.clone();
    // The first attempt loses its fence to this row, with a neighbor row on
    // each side of it.
    neighbor
        .append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    let competitor = log
        .append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    neighbor
        .append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    let stale_tail = plan.cut().upper_sequence();
    assert_eq!(competitor, stale_tail + 1);
    assert_eq!(
        session
            .append_observed_compaction(plan, request)
            .await
            .unwrap(),
        CompactSubmit::Submitted {
            compaction_id: id.clone()
        }
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(compact_requests(&entries, &id), [competitor + 1]);
    announcements
        .assert_submitted(&session, &id, competitor + 1)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_ignores_neighbor_appends_after_the_cut() {
    let (_server, session, log, neighbor) = cohort_fixture("cohort-compact-neighbor").await;
    let mut announcements = Announcements::subscribe(&session).await;
    let plan = session.observer_plan().await.unwrap();
    let request = request(&session);
    session
        .admit_prompt(&request.compaction_id, true, None)
        .await
        .unwrap();
    let id = request.compaction_id.clone();
    let tail = plan.cut().upper_sequence();
    for _ in 0..4 {
        neighbor
            .append_event_async(&SessionLogEntry::Clear)
            .await
            .unwrap();
    }
    assert_eq!(
        session
            .append_observed_compaction(plan, request)
            .await
            .unwrap(),
        CompactSubmit::Submitted {
            compaction_id: id.clone()
        }
    );
    let entries = log.load_events_latest_async().await.unwrap();
    assert_eq!(compact_requests(&entries, &id), [tail + 1]);
    assert_eq!(entries.len() as u64, tail + 1, "no gap, no second request");
    announcements
        .assert_submitted(&session, &id, tail + 1)
        .await;
}

async fn conflict_skip(name: &str, tail: SessionLogEntry, expected: CompactSubmit) {
    let (_server, session, log, neighbor) = cohort_fixture(name).await;
    let mut announcements = Announcements::subscribe(&session).await;
    let plan = session.observer_plan().await.unwrap();
    let request = request(&session);
    session
        .admit_prompt(&request.compaction_id, true, None)
        .await
        .unwrap();
    let competitor = log.append_event_async(&tail).await.unwrap();
    neighbor
        .append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    assert!(competitor > plan.cut().upper_sequence());
    let before = log.load_events_latest_async().await.unwrap();
    assert_eq!(
        session
            .append_observed_compaction(plan, request)
            .await
            .unwrap(),
        expected
    );
    assert_eq!(log.load_events_latest_async().await.unwrap(), before);
    announcements.assert_quiet(&session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_conflict_rechecks_pending_tail() {
    conflict_skip(
        "cohort-compact-conflict-pending",
        SessionLogEntry::compact_request("winner", None),
        CompactSubmit::AlreadyInFlight {
            compaction_id: "winner".into(),
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_conflict_rechecks_completed_tail() {
    conflict_skip(
        "cohort-compact-conflict-completed",
        SessionLogEntry::compact_result("winner", CompactOutcome::Compacted),
        CompactSubmit::NothingToDo {
            outcome: CompactOutcome::Compacted,
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_refuses_a_new_incarnation() {
    let (_server, session, _log, _neighbor) = cohort_fixture("cohort-compact-recreated").await;
    let mut announcements = Announcements::subscribe(&session).await;
    let plan = session.observer_plan().await.unwrap();
    let request = request(&session);
    session
        .admit_prompt(&request.compaction_id, true, None)
        .await
        .unwrap();
    let new = re_create(&session).await;
    assert_eq!(location_of_session(&session).await, new);

    // The cut predates the new incarnation: its append is refused.
    let result = session.append_observed_compaction(plan, request).await;
    assert_incarnation_refused(result);
    // So is a fresh request through the session's pinned reader.
    assert_incarnation_refused(session.request_compaction(Some("web".into())).await);

    let stream = session.jetstream.get_stream(&new.stream).await.unwrap();
    assert!(
        stream
            .get_last_raw_message_by_subject(&new.entries_filter())
            .await
            .is_err(),
        "nothing was written to the new incarnation"
    );
    announcements.assert_quiet(&session).await;
}

/// The session is deleted and created again, with as many entries as the
/// old one had, after the writer's last validation and before its publish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_observed_compaction_refuses_a_session_created_again_mid_append() {
    let (_server, mut session, log, _neighbor) =
        cohort_fixture("cohort-compact-recreated-mid-append").await;
    let tail = log.load_events_latest_async().await.unwrap().len() as u64;
    let mut announcements = Announcements::subscribe(&session).await;
    let old = location_of_session(&session).await;
    // The gate fires on the append's own read of entry `tail`: the
    // session's pinned reads go to the broker without it.
    let re_creation = Injection::ReCreate {
        metadata: session_metadata(&session).await,
        entries: tail,
    };
    let gate = TailGate::start(&mut session, old.clone(), tail, vec![re_creation]).await;

    let result = session.request_compaction(Some("web".into())).await;
    assert_eq!(gate.fired(), 1, "the session was created again mid-append");
    assert_incarnation_refused(result);

    let new = location_of_session(&session).await;
    assert_ne!(new.incarnation, old.incarnation);
    let stream = session.jetstream.get_stream(&new.stream).await.unwrap();
    let last = stream
        .get_last_raw_message_by_subject(&new.entries_filter())
        .await
        .unwrap();
    assert_eq!(
        last.subject.as_str(),
        new.entry_subject(tail),
        "the new incarnation holds only the entries its creator stored"
    );
    let old_stream = session.jetstream.get_stream(&old.stream).await.unwrap();
    assert!(
        old_stream
            .get_last_raw_message_by_subject(&old.entries_filter())
            .await
            .is_err(),
        "nothing was written to the purged old prefix"
    );
    announcements.assert_quiet(&session).await;
}

fn assert_incarnation_refused(result: Result<CompactSubmit>) {
    let error = result.expect_err("a stale incarnation must not append");
    assert!(
        format!("{error:#}").contains("incarnation changed"),
        "unexpected refusal: {error:#}"
    );
}
