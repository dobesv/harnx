//! Cohort-layout fixtures for the observer-backed write-path tests: a session
//! whose entries live under its own prefix of a shared stream, a neighbor
//! session in that same stream, and a delete-and-create of the session.

use super::*;
use crate::nats_session_log::cohort_test_support::{
    another_incarnation, create_record, location_in, re_create_at, record, store_entries,
    with_location,
};
use crate::nats_session_metadata::SessionMetadata;
use crate::nats_test_common::NatsServerHandle;
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use std::collections::VecDeque;

/// The agent every cohort-layout write-path test uses.
pub(crate) const AGENT: &str = "agent";

/// [`super::test_support::session_with_log`] for a cohort-layout session.
/// Opening it by an explicit id creates the shared stream, and the returned
/// log resolves the session's prefix through its metadata record.
pub(crate) async fn cohort_session_with_log(
    server: &NatsServerHandle,
    id: &str,
) -> (NatsSession, NatsSessionLog) {
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = jetstream::new(client.clone());
    let config = NatsSessionConfig {
        cluster: "local".into(),
        initializer: SessionInitializer::named(AGENT, Default::default())
            .with_log_layout(SessionLogLayout::Cohort)
            .unwrap(),
        session_id: Some(id.into()),
        activation_route: SessionActivationRoute::ClusterShared,
    };
    let session = NatsSession::new(
        config,
        client,
        js.clone(),
        harnx_core::abort::create_abort_signal(),
    )
    .await
    .unwrap()
    .with_external_admission();
    let log = NatsSessionLog::new_with_replicas(
        js,
        session.storage_key.clone(),
        session.attachment_replicas,
    );
    (session, log)
}

/// A cohort session, its log, and a neighbor's log in the same stream. The
/// session is not observer-pinned; tests that want pinned reads call
/// `with_observer_reads_pinned`.
pub(crate) async fn cohort_fixture(
    name: &str,
) -> (
    NatsServerHandle,
    NatsSession,
    NatsSessionLog,
    NatsSessionLog,
) {
    harnx_core::require_nextest();
    let server = crate::nats_test_common::spawn_nats_server()
        .await
        .unwrap()
        .expect("real NATS required");
    let (session, log) = Box::pin(cohort_session_with_log(&server, name)).await;
    let neighbor = neighbor_of(&session).await;
    (server, session, log, neighbor)
}

pub(crate) async fn session_metadata(session: &NatsSession) -> SessionMetadata {
    session
        .metadata_store
        .get(&session.storage_key)
        .await
        .unwrap()
        .unwrap()
        .metadata
}

pub(crate) async fn location_of_session(session: &NatsSession) -> CohortLocation {
    location_in(&session_metadata(session).await)
}

/// Another cohort session of the same agent, created at the same instant so
/// it shares the session's stream even across midnight. Its entry numbers
/// start at 1 like the session's, while its stream sequences interleave.
pub(crate) async fn neighbor_of(session: &NatsSession) -> NatsSessionLog {
    let created_at = session_metadata(session).await.created_at;
    let id = uuid::Uuid::new_v4().to_string();
    let mut metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    metadata.created_at = created_at;
    let location = CohortLocation::mint(Some(AGENT), &metadata.storage_key(), created_at).unwrap();
    assert_eq!(
        location.stream,
        location_of_session(session).await.stream,
        "the neighbor must share the session's stream"
    );
    create_record(&session.jetstream, &with_location(&metadata, &location)).await;
    NatsSessionLog::for_agent(session.jetstream.clone(), AGENT, &id).with_replicas(1)
}

/// Delete the session and create it again on the same day, as another
/// process would: the same stream and prefix under a new incarnation and
/// with no entries. The caller's `session` still holds the old identity.
pub(crate) async fn re_create(session: &NatsSession) -> CohortLocation {
    re_create_from(&session.jetstream, &session_metadata(session).await).await
}

async fn re_create_from(js: &jetstream::Context, metadata: &SessionMetadata) -> CohortLocation {
    let new = another_incarnation(&location_in(metadata));
    re_create_at(js, metadata, &new).await;
    new
}

/// One write for a [`TailGate`] to make behind a reader's back.
pub(crate) enum Injection {
    Append {
        log: NatsSessionLog,
        entry: SessionLogEntry,
        /// Whether the append lands in the observed session's own log,
        /// moving the entry the gate watches for; a neighbor's append does
        /// not.
        advances_tail: bool,
    },
    /// Delete the session `metadata` describes and create it again, as
    /// [`re_create`] does, then store `entries` entries under the new
    /// incarnation. The watched prefix is purged, so the gate fires no more.
    ReCreate {
        metadata: SessionMetadata,
        entries: u64,
    },
}

impl Injection {
    /// Make the write; `true` when it moved the watched tail.
    async fn make(self, client: &async_nats::Client) -> bool {
        match self {
            Self::Append {
                log,
                entry,
                advances_tail,
            } => {
                log.append_event_async(&entry).await.unwrap();
                advances_tail
            }
            Self::ReCreate { metadata, entries } => {
                let js = jetstream::new(client.clone());
                let new = re_create_from(&js, &metadata).await;
                store_entries(&js, &new, 1, entries).await;
                false
            }
        }
    }
}

/// Routes the session's JetStream API through a proxy that forwards every
/// request, and makes the next [`Injection`] once a read has returned the
/// watched entry of the session's log. The injection lands after the reader
/// holds that entry and before the caller acts on it, so a fenced append that
/// follows lost its race for real: no mocked append, no sleeps.
pub(crate) struct TailGate {
    task: tokio::task::JoinHandle<()>,
    fired: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for TailGate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TailGate {
    /// Watch entry `tail` of `location`, then each entry an advancing
    /// injection appends, making one of `injections` per watched read.
    pub(crate) async fn start(
        session: &mut NatsSession,
        location: CohortLocation,
        mut tail: u64,
        injections: Vec<Injection>,
    ) -> Self {
        use futures_util::StreamExt as _;
        const PREFIX: &str = "COHORT_GATE";
        let client = session.client.clone();
        let mut requests = client.subscribe(format!("{PREFIX}.>")).await.unwrap();
        client.flush().await.unwrap();
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = fired.clone();
        let mut pending = VecDeque::from(injections);
        let task = tokio::spawn(async move {
            while let Some(request) = requests.next().await {
                let suffix = request
                    .subject
                    .as_str()
                    .strip_prefix(PREFIX)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .unwrap();
                let payload = client
                    .request(format!("$JS.API.{suffix}"), request.payload)
                    .await
                    .unwrap()
                    .payload;
                let read = serde_json::from_slice::<serde_json::Value>(&payload)
                    .ok()
                    .and_then(|body| body["message"]["subject"].as_str().map(str::to_owned));
                if read.as_deref() == Some(location.entry_subject(tail).as_str()) {
                    if let Some(next) = pending.pop_front() {
                        tail += u64::from(next.make(&client).await);
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                client
                    .publish(request.reply.unwrap(), payload)
                    .await
                    .unwrap();
            }
        });
        session.jetstream = jetstream::with_prefix(session.client.clone(), PREFIX);
        Self { task, fired }
    }

    /// How many injections have been made.
    pub(crate) fn fired(&self) -> usize {
        self.fired.load(std::sync::atomic::Ordering::SeqCst)
    }
}
