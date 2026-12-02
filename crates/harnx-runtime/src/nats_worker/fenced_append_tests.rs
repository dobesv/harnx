//! Fenced appends from one process to one session take turns instead of
//! racing for the tail, while a `Cancel` still ends the turn they belong to.

use super::backend::{
    append_turn_writers, hold_append_turn, test_session_authority, NatsSessionLogBackend,
    TurnInterrupted,
};
use crate::nats_lease::NatsSessionLease;
use crate::nats_session_log::NatsSessionLog;
use crate::nats_session_metadata::{SessionInitializer, SessionMetadata, SessionMetadataStore};
use crate::nats_test_common::spawn_nats_server;
use harnx_core::message::{MessageContent, MessageRole};
use harnx_core::session::SessionLogEntry;
use std::sync::Arc;

/// Well past `FENCED_APPEND_ATTEMPTS`, so racing writers would lose the tail
/// more often than a writer is allowed to retry.
const PARALLEL_WRITERS: usize = 24;

fn note(text: String) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text(text),
        timestamp: None,
        fence_token: None,
    }
}

struct Session {
    jetstream: async_nats::jetstream::Context,
    log: NatsSessionLog,
    lease: Arc<NatsSessionLease>,
    storage_key: String,
    /// Where the log ended before any writer started.
    tail: u64,
}

impl Session {
    async fn seed(url: &str) -> Self {
        let client = async_nats::connect(url).await.unwrap();
        let jetstream = async_nats::jetstream::new(client);
        let metadata = SessionMetadataStore::ensure(&jetstream, 1).await.unwrap();
        let session_id = crate::nats_worker::new_remote_session_id();
        let storage_key = harnx_core::session_identity::session_key(Some("metis"), &session_id);
        metadata
            .create(&SessionMetadata::new(
                &session_id,
                SessionInitializer::named("metis", Default::default()),
            ))
            .await
            .unwrap();
        let log = NatsSessionLog::new_with_replicas(jetstream.clone(), storage_key.clone(), 1);
        let tail = log
            .append_event_async(&note("round start".into()))
            .await
            .unwrap();
        Self {
            lease: test_session_authority(&jetstream, &storage_key, &metadata).await,
            jetstream,
            log,
            storage_key,
            tail,
        }
    }

    /// Start every writer at once, each through a backend of its own the way
    /// separate parts of the worker build them, and collect what each got.
    async fn append_in_parallel(&self, revalidating: bool) -> Vec<anyhow::Result<u64>> {
        let start = Arc::new(tokio::sync::Barrier::new(PARALLEL_WRITERS));
        let writers = (0..PARALLEL_WRITERS).map(|writer| {
            let backend = NatsSessionLogBackend::new(self.jetstream.clone(), &self.storage_key, 1);
            let lease = Arc::clone(&self.lease);
            let start = Arc::clone(&start);
            let tail = self.tail;
            tokio::spawn(async move {
                let entry = note(format!("writer {writer}"));
                start.wait().await;
                if revalidating {
                    backend
                        .append_event_fenced_with_revalidated_lease(&entry, &lease)
                        .await
                } else {
                    backend
                        .append_event_fenced_with_lease(&entry, &lease, tail)
                        .await
                }
            })
        });
        futures_util::future::join_all(writers)
            .await
            .into_iter()
            .map(|joined| joined.expect("writer task panicked"))
            .collect()
    }

    async fn writer_entries(&self) -> usize {
        self.log
            .load_events_async()
            .await
            .unwrap()
            .iter()
            .filter(|(_, entry)| matches!(entry, SessionLogEntry::Message { content, .. } if content.to_text().starts_with("writer ")))
            .count()
    }
}

/// A tool round records each call's result from its own task as the call
/// finishes. A burst of them all expecting the same tail is the worst case:
/// every writer but the first finds the tail moved by a sibling.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_writers_expecting_one_tail_all_land() {
    let Some(server) = spawn_nats_server().await.unwrap() else {
        return;
    };
    let session = Session::seed(server.url()).await;

    let outcomes = session.append_in_parallel(false).await;

    for outcome in &outcomes {
        assert!(outcome.is_ok(), "a sibling append failed: {outcome:?}");
    }
    assert_eq!(session.writer_entries().await, PARALLEL_WRITERS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_revalidating_writers_all_land() {
    let Some(server) = spawn_nats_server().await.unwrap() else {
        return;
    };
    let session = Session::seed(server.url()).await;

    let outcomes = session.append_in_parallel(true).await;

    for outcome in &outcomes {
        assert!(outcome.is_ok(), "a sibling append failed: {outcome:?}");
    }
    assert_eq!(session.writer_entries().await, PARALLEL_WRITERS);
}

/// Taking turns must not let a queued writer slip past an interruption: a
/// `Cancel` written by another process behind the tail the writers expected
/// still ends every one of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_still_stops_queued_writers() {
    let Some(server) = spawn_nats_server().await.unwrap() else {
        return;
    };
    let session = Session::seed(server.url()).await;
    session.log.append_event_async(&cancel()).await.unwrap();

    let outcomes = session.append_in_parallel(false).await;

    for outcome in outcomes {
        let error = outcome.expect_err("a writer appended behind the Cancel");
        assert!(error.is::<TurnInterrupted>(), "unexpected error: {error:#}");
    }
    assert_eq!(session.writer_entries().await, 0);
}

fn cancel() -> SessionLogEntry {
    SessionLogEntry::cancel_request("cancel-1".into(), "frontend".into())
}

/// Wait until `writers` hold or await a turn on the session's queue.
async fn until_queued(storage_key: &str, writers: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while append_turn_writers(storage_key) < writers {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the writer never joined the queue");
}

/// A `Cancel` that lands while a result waits for its turn has to stop that
/// result. Reading the tail once the turn came would take the `Cancel` in as
/// the expected tail and write the result behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_landing_while_a_writer_waits_stops_it() {
    let Some(server) = spawn_nats_server().await.unwrap() else {
        return;
    };
    let session = Session::seed(server.url()).await;
    let turn = hold_append_turn(&session.storage_key).await;
    let backend = NatsSessionLogBackend::new(session.jetstream.clone(), &session.storage_key, 1);
    let lease = Arc::clone(&session.lease);
    let writer = tokio::spawn(async move {
        backend
            .append_event_fenced_with_revalidated_lease(&note("writer 0".into()), &lease)
            .await
    });
    // The test's own guard plus the queued writer.
    until_queued(&session.storage_key, 2).await;
    session.log.append_event_async(&cancel()).await.unwrap();
    drop(turn);

    let error = writer
        .await
        .unwrap()
        .expect_err("the result was written behind the Cancel");
    assert!(error.is::<TurnInterrupted>(), "unexpected error: {error:#}");
    assert_eq!(session.writer_entries().await, 0);
}

/// The worker's own `Cancel` reaches the log while results it is meant to
/// stop are still queued, instead of waiting behind them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancel_does_not_wait_for_queued_results() {
    let Some(server) = spawn_nats_server().await.unwrap() else {
        return;
    };
    let session = Session::seed(server.url()).await;
    let _turn = hold_append_turn(&session.storage_key).await;
    let backend = NatsSessionLogBackend::new(session.jetstream.clone(), &session.storage_key, 1);

    let appended = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        backend.append_event_fenced_with_lease(&cancel(), &session.lease, session.tail),
    )
    .await
    .expect("the Cancel waited for the held turn");

    assert!(appended.unwrap() > session.tail);
}
