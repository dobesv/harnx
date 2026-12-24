//! Observed manual compaction on a session with a stream of its own, whose
//! appends these tests watch on that stream's subject along with the
//! expected-last-sequence fence each one carries. `cohort` holds the same
//! cases for a session in a shared stream.

mod cohort;

use super::*;
use crate::nats_session::test_support::legacy_session_with_log;
use crate::nats_session::InterruptOutcome;
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use crate::nats_worker::{control_subject, notify_subject, ControlCommand, SessionActivate};
use futures_util::{FutureExt, StreamExt};
use harnx_core::session::{CompactOutcome, UnchangedReason};
use std::time::Duration;

async fn fixture(name: &str) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    harnx_core::require_nextest();
    let server = spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let (session, log) = Box::pin(legacy_session_with_log(&server, "agent", name)).await;
    log.append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    assert!(session.observer_admission.is_some());
    (server, session, log)
}

struct Announcements {
    control: async_nats::Subscriber,
    activation: async_nats::Subscriber,
}

impl Announcements {
    async fn subscribe(session: &NatsSession) -> Self {
        let control = session
            .client
            .subscribe(control_subject(&session.storage_key))
            .await
            .unwrap();
        let activation = session
            .client
            .subscribe(notify_subject(&session.config.cluster))
            .await
            .unwrap();
        // A broker round trip proves both subscriptions are registered before submission.
        session.jetstream.query_account().await.unwrap();
        Self {
            control,
            activation,
        }
    }

    async fn assert_submitted(&mut self, session: &NatsSession, id: &str, sequence: u64) {
        let hint = tokio::time::timeout(Duration::from_secs(30), self.control.next())
            .await
            .unwrap()
            .expect("worker compact hint");
        assert!(
            matches!(serde_json::from_slice::<ControlCommand>(&hint.payload).unwrap(),
            ControlCommand::Compact { compaction_id } if compaction_id == id)
        );
        let activation = tokio::time::timeout(Duration::from_secs(30), self.activation.next())
            .await
            .unwrap()
            .expect("worker activation");
        let activation: SessionActivate = serde_json::from_slice(&activation.payload).unwrap();
        assert_eq!(activation.session_id, session.storage_key);
        assert_eq!(activation.requested_seq, Some(sequence));
        assert_eq!(activation.target_worker_id, None);
        let bound = session
            .metadata_store
            .prompt_admission(&session.storage_key, id)
            .await
            .unwrap()
            .expect("compaction admission binding");
        assert_eq!(bound.invocation_id.as_str(), id);
        assert_eq!(bound.prompt_content, None);
        assert_eq!(
            session
                .metadata_store
                .admission_head(&session.storage_key)
                .await
                .unwrap()
                .as_deref(),
            Some(id)
        );
    }

    async fn assert_quiet(&mut self, session: &NatsSession) {
        session.jetstream.query_account().await.unwrap();
        assert!(
            self.control.next().now_or_never().is_none(),
            "skip must not announce a compact hint"
        );
        assert!(
            self.activation.next().now_or_never().is_none(),
            "skip must not activate a worker"
        );
    }
}

async fn tap_appends(session: &NatsSession) -> async_nats::Subscriber {
    let tap = session
        .client
        .subscribe(crate::nats_session_log::subject_for_session(
            &session.storage_key,
        ))
        .await
        .unwrap();
    session.jetstream.query_account().await.unwrap();
    tap
}

async fn assert_attempts(
    session: &NatsSession,
    tap: &mut async_nats::Subscriber,
    id: &str,
    expected_tails: &[u64],
) {
    for tail in expected_tails {
        let message = tokio::time::timeout(Duration::from_secs(30), tap.next())
            .await
            .unwrap()
            .expect("fenced compaction publish");
        let headers = message.headers.as_ref().expect("CAS headers");
        assert_eq!(
            headers.get("Nats-Expected-Last-Sequence").unwrap().as_str(),
            tail.to_string()
        );
        assert_eq!(headers.get("Nats-Msg-Id").unwrap().as_str(), id);
        assert!(
            matches!(crate::nats_session_log::deserialize_entry(&message.payload).unwrap(),
            SessionLogEntry::CompactRequest { compaction_id, .. } if compaction_id == id)
        );
    }
    session.jetstream.query_account().await.unwrap();
    assert!(
        tap.next().now_or_never().is_none(),
        "unexpected extra append attempt"
    );
}

fn request(session: &NatsSession) -> CompactionRequest {
    CompactionRequest {
        session_id: session.storage_key.clone(),
        cluster: session.config.cluster.clone(),
        replicas: session.attachment_replicas,
        compaction_id: uuid::Uuid::new_v4().to_string(),
        requested_by: Some("test".into()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_compaction_submits_after_failed_result() {
    let (_server, session, log) = fixture("compact-failed").await;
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
    assert!(
        matches!(&entries[2].1, SessionLogEntry::CompactRequest { compaction_id: id, requested_by, .. }
        if id == &compaction_id && requested_by.as_deref() == Some("web"))
    );
    announcements
        .assert_submitted(&session, &compaction_id, 3)
        .await;
}

/// The turn a compaction request joined belongs to whoever started it, so a
/// compaction client that gives up must not stop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_releasing_a_joined_compaction_leaves_the_running_turn_alone() {
    let (_server, session, log) = fixture("compact-joined").await;
    session
        .append_user_content(harnx_core::message::MessageContent::Text(
            "running turn".into(),
        ))
        .await
        .unwrap();
    let result = session.request_compaction(None).await.unwrap();
    let CompactSubmit::Submitted { compaction_id } = result else {
        panic!("expected submitted, got {result:?}")
    };
    let before = log.load_events_latest_async().await.unwrap();

    let released = session.release_compaction(&compaction_id).await.unwrap();

    assert!(
        matches!(released, InterruptOutcome::Idle),
        "a running turn was interrupted"
    );
    assert_eq!(log.load_events_latest_async().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_compaction_skips_pending_and_completed_tails() {
    let (_server, session, log) = fixture("compact-skips").await;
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
async fn nats_observed_compaction_retries_stale_tail_and_announces_committed_sequence() {
    let (_server, session, log) = fixture("compact-conflict-append").await;
    let mut announcements = Announcements::subscribe(&session).await;
    let plan = session.observer_plan().await.unwrap();
    let request = request(&session);
    session
        .admit_prompt(&request.compaction_id, true, None)
        .await
        .unwrap();
    let id = request.compaction_id.clone();
    // Reproduce the race after discovery/admission without sleeps or a mocked append:
    // the first publish must lose its real expected-last-sequence CAS to this row.
    let competitor = log
        .append_event_async(&SessionLogEntry::Clear)
        .await
        .unwrap();
    let stale_tail = plan.cut().upper_sequence();
    assert!(competitor > stale_tail);
    let mut tap = tap_appends(&session).await;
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
    assert_eq!(entries[2].0, competitor + 1);
    assert!(
        matches!(&entries[2].1, SessionLogEntry::CompactRequest { compaction_id, .. } if compaction_id == &id)
    );
    assert_attempts(&session, &mut tap, &id, &[stale_tail, competitor]).await;
    announcements
        .assert_submitted(&session, &id, competitor + 1)
        .await;
}

async fn conflict_skip(name: &str, tail: SessionLogEntry, expected: CompactSubmit) {
    let (_server, session, log) = fixture(name).await;
    let mut announcements = Announcements::subscribe(&session).await;
    let plan = session.observer_plan().await.unwrap();
    let request = request(&session);
    session
        .admit_prompt(&request.compaction_id, true, None)
        .await
        .unwrap();
    let id = request.compaction_id.clone();
    let competitor = log.append_event_async(&tail).await.unwrap();
    let stale_tail = plan.cut().upper_sequence();
    assert!(competitor > stale_tail);
    let mut tap = tap_appends(&session).await;
    let before = log.load_events_latest_async().await.unwrap();
    assert_eq!(
        session
            .append_observed_compaction(plan, request)
            .await
            .unwrap(),
        expected
    );
    assert_eq!(log.load_events_latest_async().await.unwrap(), before);
    assert_attempts(&session, &mut tap, &id, &[stale_tail]).await;
    announcements.assert_quiet(&session).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_compaction_conflict_rechecks_pending_tail() {
    conflict_skip(
        "compact-conflict-pending",
        SessionLogEntry::compact_request("winner", None),
        CompactSubmit::AlreadyInFlight {
            compaction_id: "winner".into(),
        },
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_observed_compaction_conflict_rechecks_completed_tail() {
    conflict_skip(
        "compact-conflict-completed",
        SessionLogEntry::compact_result("winner", CompactOutcome::Compacted),
        CompactSubmit::NothingToDo {
            outcome: CompactOutcome::Compacted,
        },
    )
    .await;
}
