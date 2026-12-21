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

/// [`super::test_support::session_with_log`] for [`AGENT`]: a new session
/// gets the cohort layout by default, so opening it by an explicit id
/// creates the shared stream, and the returned log resolves the session's
/// prefix through its metadata record.
pub(crate) async fn cohort_session_with_log(
    server: &NatsServerHandle,
    id: &str,
) -> (NatsSession, NatsSessionLog) {
    super::test_support::session_with_log(server, AGENT, id).await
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
    misfired: Arc<std::sync::atomic::AtomicUsize>,
}

impl Drop for TailGate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Forward a consumer's pull straight to the broker with the puller's own
/// reply subject, which the broker delivers the pulled messages to, one
/// message each under its stored subject. A proxy that answered a pull as
/// one request would hand back only the first, under the proxy's subject.
/// `false` for any other request, which the proxy answers itself.
pub(crate) async fn forwarded_pull(
    client: &async_nats::Client,
    api_suffix: &str,
    request: &async_nats::Message,
) -> bool {
    if !api_suffix.starts_with("CONSUMER.MSG.NEXT.") {
        return false;
    }
    let reply = request.reply.clone().expect("a pull names its inbox");
    client
        .publish_with_reply(
            format!("$JS.API.{api_suffix}"),
            reply,
            request.payload.clone(),
        )
        .await
        .unwrap();
    true
}

/// The subject of the message a MSG.GET reply carries, if any.
fn returned_subject(payload: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(payload)
        .ok()
        .and_then(|body| body["message"]["subject"].as_str().map(str::to_owned))
}

/// What a [`TailGate`] has seen of the reads passing through it.
struct ReadTracker {
    watch: Watch,
    /// The direct-get API of the watched session's cohort stream.
    get_api: String,
    tail_probe: serde_json::Value,
    /// The last entry read walked the log rather than probing its tail.
    walked: bool,
    probes_after_walks: usize,
    /// An injection landed and no entry read has followed it yet.
    injected: bool,
}

/// How a [`TailGate`] treats one request.
struct ReadKind {
    /// Its reply may trigger the next injection.
    watched: bool,
    /// It walks the log straight after an injection. An append publishes
    /// without a request through the proxy, so the injection landed behind
    /// a plan's probe instead of an append's tail read.
    misfired: bool,
}

impl ReadTracker {
    fn new(location: &CohortLocation, watch: Watch) -> Self {
        Self {
            watch,
            get_api: format!("STREAM.MSG.GET.{}", location.stream),
            tail_probe: serde_json::json!({ "last_by_subj": location.entries_filter() }),
            walked: false,
            probes_after_walks: 0,
            injected: false,
        }
    }

    fn classify(&mut self, api_suffix: &str, payload: &[u8]) -> ReadKind {
        if api_suffix != self.get_api {
            return ReadKind {
                watched: matches!(self.watch, Watch::AnyRead),
                misfired: false,
            };
        }
        let probe = serde_json::from_slice::<serde_json::Value>(payload)
            .is_ok_and(|body| body == self.tail_probe);
        let misfired = std::mem::take(&mut self.injected) && !probe;
        let follows_walk = std::mem::replace(&mut self.walked, !probe);
        let after_walk = probe && follows_walk;
        self.probes_after_walks += usize::from(after_walk);
        let watched = match self.watch {
            Watch::AnyRead => true,
            Watch::AppendTail { skip } => after_walk && self.probes_after_walks > skip,
        };
        ReadKind { watched, misfired }
    }
}

/// Which reads of the watched entry a [`TailGate`] makes its injections
/// after.
#[derive(Clone, Copy)]
pub(crate) enum Watch {
    /// Any read that returns the watched entry: a cut's tail probe, a walk
    /// over the log, or an append's own tail read.
    AnyRead,
    /// Only a fenced append's own tail read, which comes between the read
    /// and the publish. Through the proxy that read looks like a cut's tail
    /// probe, so it is told apart by what comes before it: a plan probes the
    /// tail and then walks the log entry by entry, and the append reads the
    /// tail right after its plan's walk. A plan that follows another plan's
    /// walk with no append between is indistinguishable, so the first
    /// `skip` probes that follow a walk are let through.
    AppendTail { skip: usize },
}

impl TailGate {
    /// Watch entry `tail` of `location`, then each entry an advancing
    /// injection appends, making one of `injections` per watched read.
    pub(crate) async fn start(
        session: &mut NatsSession,
        location: CohortLocation,
        tail: u64,
        injections: Vec<Injection>,
    ) -> Self {
        Self::watching(session, location, tail, injections, Watch::AnyRead).await
    }

    /// [`Self::start`], making the injections only after the reads `watch`
    /// names.
    pub(crate) async fn watching(
        session: &mut NatsSession,
        location: CohortLocation,
        mut tail: u64,
        injections: Vec<Injection>,
        watch: Watch,
    ) -> Self {
        use futures_util::StreamExt as _;
        use std::sync::atomic::Ordering::SeqCst;
        const PREFIX: &str = "COHORT_GATE";
        let client = session.client.clone();
        let mut requests = client.subscribe(format!("{PREFIX}.>")).await.unwrap();
        client.flush().await.unwrap();
        let fired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let misfired = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (count, misses) = (fired.clone(), misfired.clone());
        let mut pending = VecDeque::from(injections);
        let mut reads = ReadTracker::new(&location, watch);
        let task = tokio::spawn(async move {
            while let Some(request) = requests.next().await {
                let suffix = request
                    .subject
                    .as_str()
                    .strip_prefix(PREFIX)
                    .and_then(|rest| rest.strip_prefix('.'))
                    .unwrap();
                if forwarded_pull(&client, suffix, &request).await {
                    continue;
                }
                let read = reads.classify(suffix, &request.payload);
                if read.misfired {
                    misses.fetch_add(1, SeqCst);
                }
                let payload = client
                    .request(format!("$JS.API.{suffix}"), request.payload)
                    .await
                    .unwrap()
                    .payload;
                if read.watched && returned_subject(&payload) == Some(location.entry_subject(tail))
                {
                    if let Some(next) = pending.pop_front() {
                        tail += u64::from(next.make(&client).await);
                        count.fetch_add(1, SeqCst);
                        reads.injected = true;
                    }
                }
                client
                    .publish(request.reply.unwrap(), payload)
                    .await
                    .unwrap();
            }
        });
        session.jetstream = jetstream::with_prefix(session.client.clone(), PREFIX);
        Self {
            task,
            fired,
            misfired,
        }
    }

    /// How many injections were followed by a walk over the log rather than
    /// by the next tail read, so landed behind a plan's probe. Only
    /// [`Watch::AppendTail`] promises none.
    pub(crate) fn misfired(&self) -> usize {
        self.misfired.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many injections have been made.
    pub(crate) fn fired(&self) -> usize {
        self.fired.load(std::sync::atomic::Ordering::SeqCst)
    }
}
