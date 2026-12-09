use super::*;
use crate::nats_session::interrupt::InterruptOutcome;
use crate::nats_session_log::{DurableObserver, ObserverCut};
use futures_util::StreamExt;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};

/// Reject old raw reads while forwarding real broker metadata and healthy tail
/// reads. Tail injection occurs after fetching the old row and before replying,
/// so the stop's first append deterministically loses its physical-tail CAS.
struct ReadGate {
    task: tokio::task::JoinHandle<()>,
    reads: Arc<Mutex<Vec<u64>>>,
    injected: Arc<AtomicBool>,
}

impl Drop for ReadGate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ReadGate {
    async fn start(
        session: &mut NatsSession,
        log: NatsSessionLog,
        tail: u64,
        injection: Vec<SessionLogEntry>,
        allow_initial_prefix: bool,
    ) -> Self {
        let client = session.client.clone();
        let mut requests = client.subscribe("CANCEL_TEST.>").await.unwrap();
        client.flush().await.unwrap();
        let reads = Arc::new(Mutex::new(Vec::new()));
        let injected = Arc::new(AtomicBool::new(false));
        let observed_reads = reads.clone();
        let did_inject = injected.clone();
        let task = tokio::spawn(async move {
            let mut initial = allow_initial_prefix;
            while let Some(request) = requests.next().await {
                let suffix = request
                    .subject
                    .as_str()
                    .strip_prefix("CANCEL_TEST.")
                    .unwrap();
                let seq = if suffix.starts_with("STREAM.MSG.GET.") {
                    let query: serde_json::Value =
                        serde_json::from_slice(&request.payload).unwrap();
                    let seq = query["seq"]
                        .as_u64()
                        .expect("stop reads explicit physical sequence");
                    observed_reads.lock().unwrap().push(seq);
                    Some(seq)
                } else {
                    None
                };
                let payload = if seq.is_some_and(|seq| seq < tail) && !initial {
                    serde_json::to_vec(&serde_json::json!({"error": {
                        "code": 503, "err_code": 10008,
                        "description": "historical raw reads are unavailable"
                    }}))
                    .unwrap()
                    .into()
                } else {
                    let payload = client
                        .request(format!("$JS.API.{suffix}"), request.payload)
                        .await
                        .unwrap()
                        .payload;
                    if seq == Some(tail) && !did_inject.swap(true, Ordering::SeqCst) {
                        for entry in &injection {
                            log.append_event_async(entry).await.unwrap();
                        }
                        initial = false;
                    }
                    payload
                };
                client
                    .publish(request.reply.unwrap(), payload)
                    .await
                    .unwrap();
            }
        });
        session.jetstream =
            async_nats::jetstream::with_prefix(session.client.clone(), "CANCEL_TEST");
        Self {
            task,
            reads,
            injected,
        }
    }

    fn sequences(&self) -> Vec<u64> {
        self.reads.lock().unwrap().clone()
    }
}

pub(super) async fn cut(session: &NatsSession) -> ObserverCut {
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

async fn seed(log: &NatsSessionLog, rows: u64) {
    for seq in 1..=rows {
        log.append_event_async(&message(
            &format!("history-{seq}"),
            MessageRole::User,
            "history",
        ))
        .await
        .unwrap();
    }
}

async fn long_history_fixture(name: &str) -> (NatsServerHandle, NatsSession, NatsSessionLog) {
    let fixture = fixture(name).await;
    seed(&fixture.2, 2_000).await;
    fixture
}

/// `budget: None` runs the production stop with its real deadline. A test
/// whose harness appends a large suffix inside that window passes its own.
async fn stop_with_suffix(
    session: &mut NatsSession,
    log: &NatsSessionLog,
    suffix: Vec<SessionLogEntry>,
    reason: &str,
    budget: Option<Duration>,
) -> (ReadGate, anyhow::Result<InterruptOutcome>) {
    let gate = ReadGate::start(session, log.clone(), 2_000, suffix, false).await;
    let expected = cut(session).await;
    let result = match budget {
        None => {
            session
                .interrupt_observed_session(Some(&expected), reason)
                .await
        }
        Some(budget) => {
            session
                .interrupt_observed_session_within(Some(&expected), reason, budget)
                .await
        }
    };
    (gate, result)
}

async fn long_stop(pinned: bool) {
    let (_server, mut session, log) = long_history_fixture("long-stop").await;

    let gate = ReadGate::start(&mut session, log.clone(), 2_000, vec![], false).await;
    let expected = if pinned {
        Some(cut(&session).await)
    } else {
        None
    };
    let result = session
        .interrupt_observed_session(expected.as_ref(), "regression")
        .await;
    assert!(
        matches!(result, Ok(InterruptOutcome::Accepted { cancel_seq: 2_001 })),
        "healthy-tail cancellation must not read old history: {result:?}; raw reads {:?}",
        gate.sequences()
    );
    assert_eq!(gate.sequences(), vec![2_000]);
    let again = session
        .interrupt_observed_session(expected.as_ref(), "again")
        .await
        .unwrap();
    assert_eq!(
        again,
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2_001 }
    );
    assert_eq!(gate.sequences(), vec![2_000, 2_001]);
    assert!(matches!(
        log.last_entry_async().await.unwrap(),
        Some((
            2_001,
            SessionLogEntry::Cancel {
                cancellation_id: Some(_),
                ..
            }
        ))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_pinned_ignores_unreadable_long_prefix() {
    long_stop(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_unpinned_ignores_unreadable_long_prefix() {
    long_stop(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_conflict_reads_only_newer_suffix_and_reuses_id() {
    let (_server, mut session, log) = long_history_fixture("stop-conflict").await;

    let mut publishes = session
        .client
        .subscribe(format!("sessions.{}.log", session.storage_key))
        .await
        .unwrap();
    session.client.flush().await.unwrap();
    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        vec![message("queued", MessageRole::User, "queued input")],
        "conflict",
        None,
    )
    .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2_002 }
    );
    assert!(gate.injected.load(Ordering::SeqCst));
    assert_eq!(gate.sequences(), vec![2_000, 2_001]);
    let mut ids = Vec::new();
    for _ in 0..3 {
        let wire = tokio::time::timeout(Duration::from_secs(2), publishes.next())
            .await
            .unwrap()
            .unwrap();
        let entry: SessionLogEntry = serde_yaml::from_slice(&wire.payload).unwrap();
        if let SessionLogEntry::Cancel {
            cancellation_id: Some(id),
            ..
        } = entry
        {
            assert_eq!(
                wire.headers
                    .as_ref()
                    .unwrap()
                    .get("Nats-Msg-Id")
                    .unwrap()
                    .as_str(),
                id
            );
            ids.push(id);
        }
    }
    assert_eq!(ids.len(), 2, "one rejected CAS and one accepted append");
    assert_eq!(
        ids[0], ids[1],
        "one stable cancellation identity across conflicts"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_conflict_terminal_with_nonuser_suffix_is_idle() {
    let (_server, mut session, log) = long_history_fixture("stop-terminal").await;

    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        vec![
            terminal(2_000),
            message("late", MessageRole::Assistant, "late reply"),
        ],
        "conflict",
        None,
    )
    .await;
    assert_eq!(result.unwrap(), InterruptOutcome::Idle);
    assert_eq!(gate.sequences(), vec![2_000, 2_001, 2_002]);
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 2_002);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_prompt_cancel_uncompacted_conflict_advances_suffix_and_recognizes_own_receipt() {
    let (_server, mut session, log) = fixture("prompt-stop-conflict").await;
    seed(&log, 64).await;
    let gate = ReadGate::start(
        &mut session,
        log.clone(),
        64,
        vec![SessionLogEntry::cancel_request(
            "prompt-stop:1".into(),
            "same request".into(),
        )],
        true,
    )
    .await;
    let session = session.with_observer_reads_pinned(None).await.unwrap();
    let result = session
        .interrupt_observed_prompt(1, "lost-ack receipt")
        .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 65 }
    );
    let reads = gate.sequences();
    let first_tail = reads.iter().position(|seq| *seq == 64).unwrap();
    assert!(
        reads[first_tail + 1..].iter().all(|seq| *seq > 64),
        "old prefix refetched after CAS: {reads:?}"
    );
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 65);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_conflict_folds_terminal_across_bounded_windows() {
    let (_server, mut session, log) = long_history_fixture("stop-pages").await;

    let mut suffix = vec![SessionLogEntry::cancel_request(
        "other-stop".into(),
        "another caller".into(),
    )];
    for seq in 0..1_001 {
        suffix.push(message(
            &format!("wind-up-{seq}"),
            MessageRole::Assistant,
            "wind-up",
        ));
    }
    // The gate appends all 1,002 suffix rows before answering the tail read,
    // then every suffix read takes two broker hops through the proxy. Both are
    // harness costs inside the stop's window: on a loaded host they alone ate
    // over half the production two-second budget. Deadline adherence is pinned
    // by the long-prefix tests; this one proves window paging and folding.
    let (gate, result) = stop_with_suffix(
        &mut session,
        &log,
        suffix,
        "paged conflict",
        Some(Duration::from_secs(60)),
    )
    .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::AlreadyInterrupted { cancel_seq: 2_001 }
    );
    assert_eq!(gate.sequences(), (2_000..=3_002).collect::<Vec<_>>());
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 3_002);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_rejects_recreated_stream_for_explicit_and_handle_pins() {
    for explicit in [true, false] {
        let (_server, session, log) = fixture("stop-recreated").await;
        seed(&log, 2).await;
        let expected = cut(&session).await;
        let session = session
            .with_observer_reads_pinned(Some(&expected))
            .await
            .unwrap();
        session
            .jetstream
            .delete_stream(crate::nats_session_log::stream_name_for_session(
                log.storage_key(),
            ))
            .await
            .unwrap();
        log.append_event_async(&message(
            "replacement",
            MessageRole::User,
            "another incarnation",
        ))
        .await
        .unwrap();
        let result = session
            .interrupt_observed_session(explicit.then_some(&expected), "stale stop")
            .await;
        assert!(
            result.is_err(),
            "old stop must not bind replacement stream: {result:?}"
        );
        assert_eq!(
            log.last_entry_async().await.unwrap().unwrap().0,
            1,
            "no Cancel in replacement"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observed_session_cancel_fences_physical_tail_after_last_row_deleted() {
    let (_server, mut session, log) = long_history_fixture("stop-tail-gap").await;

    let stream = session
        .jetstream
        .get_stream(crate::nats_session_log::stream_name_for_session(
            log.storage_key(),
        ))
        .await
        .unwrap();
    assert!(stream.delete_message(2_000).await.unwrap());
    let gate = ReadGate::start(&mut session, log.clone(), 1_999, vec![], false).await;
    let expected = cut(&session).await;
    assert_eq!(expected.retained_tail(), 1_999);
    assert_eq!(expected.upper_sequence(), 2_000);
    let result = session
        .interrupt_observed_session(Some(&expected), "deleted physical tail")
        .await;
    assert_eq!(
        result.unwrap(),
        InterruptOutcome::Accepted { cancel_seq: 2_001 }
    );
    assert_eq!(gate.sequences(), vec![1_999]);
    assert!(matches!(
        log.last_entry_async().await.unwrap(),
        Some((2_001, SessionLogEntry::Cancel { .. }))
    ));
}
