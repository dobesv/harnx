//! Broker and metadata helpers shared by the cohort append and read tests.

pub(crate) use super::fenced_tests::user;
use super::location::{resolve, Freshness, LogLocation};
use super::*;
use crate::nats_session_metadata::{
    metadata_key, recorded_session_log_location, SessionInitializer, SessionMetadata,
    SessionMetadataStore, SESSION_LOG_NAMESPACE,
};
use crate::nats_test_common::{spawn_configured_nats_server, spawn_nats_server, NatsServerHandle};
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::header::{HeaderMap, NATS_MESSAGE_ID};
use async_nats::jetstream::Context;
use harnx_core::agent_config::AgentVariables;
use std::future::Future;

pub(crate) const AGENT: &str = "agent/a";

pub(crate) async fn broker() -> Option<(NatsServerHandle, Context)> {
    let server = spawn_nats_server().await.unwrap()?;
    let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    Some((server, js))
}

/// A session ID no other test uses: the location cache is process-wide.
pub(crate) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) fn record(agent: &str, id: &str, layout: SessionLogLayout) -> SessionMetadata {
    let init = SessionInitializer::named(agent, AgentVariables::default())
        .with_log_layout(layout)
        .unwrap();
    SessionMetadata::new(id, init)
}

pub(crate) async fn create_record(js: &Context, metadata: &SessionMetadata) {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    store.create(metadata).await.unwrap().unwrap();
}

/// Delete the messages at `sequences` from `log`'s own stream, leaving holes
/// in a legacy log.
pub(crate) async fn delete_sequences(js: &Context, log: &NatsSessionLog, sequences: &[u64]) {
    let stream = js
        .get_stream(stream_name_for_session(log.storage_key()))
        .await
        .unwrap();
    for sequence in sequences {
        assert!(stream.delete_message(*sequence).await.unwrap());
    }
}

/// Overwrite a session's record, as a delete and re-create or a deletion
/// cascade would leave it.
pub(crate) async fn put_record(js: &Context, metadata: &SessionMetadata) {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    store
        .kv_store()
        .put(
            metadata_key(&metadata.storage_key()),
            serde_json::to_vec(metadata).unwrap().into(),
        )
        .await
        .unwrap();
}

/// Purge the session's record, as the deletion cascade's last step does.
pub(crate) async fn purge_record(js: &Context, storage_key: &str) {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    store
        .kv_store()
        .purge(metadata_key(storage_key))
        .await
        .unwrap();
}

/// `metadata` carrying `location`. A location minted for another day comes
/// with a record created that day, as a session created again would have,
/// so the location still belongs to the session.
pub(crate) fn with_location(
    metadata: &SessionMetadata,
    location: &CohortLocation,
) -> SessionMetadata {
    let mut changed = metadata.clone();
    let date = location.prefix.split('.').nth(1).unwrap_or_default();
    if let Ok(day) = chrono::NaiveDate::parse_from_str(date, "%Y%m%d") {
        changed.created_at = day.and_time(changed.created_at.time()).and_utc();
    }
    changed.extensions.insert(
        SESSION_LOG_NAMESPACE.into(),
        serde_json::to_value(location).unwrap(),
    );
    changed
}

pub(crate) fn location_in(metadata: &SessionMetadata) -> CohortLocation {
    crate::nats_session_metadata::session_log_location(metadata)
        .unwrap()
        .unwrap()
}

pub(crate) async fn cohort_log(js: &Context, agent: &str, id: &str) -> NatsSessionLog {
    create_record(js, &record(agent, id, SessionLogLayout::Cohort)).await;
    NatsSessionLog::for_agent(js.clone(), agent, id).with_replicas(1)
}

pub(crate) async fn location_of(js: &Context, log: &NatsSessionLog) -> CohortLocation {
    match resolve(js, log.storage_key(), Freshness::Fresh)
        .await
        .unwrap()
    {
        LogLocation::Cohort(location) => location,
        LogLocation::Legacy => panic!("{} is not a cohort session", log.storage_key()),
    }
}

/// Two cohort sessions of the same agent created at one instant, so they
/// share a stream even when the test runs across midnight.
pub(crate) async fn two_sessions(js: &Context) -> (NatsSessionLog, NatsSessionLog) {
    let created_at = chrono::Utc::now();
    let mut logs = Vec::with_capacity(2);
    for _ in 0..2 {
        let id = new_id();
        let mut metadata = record(AGENT, &id, SessionLogLayout::Cohort);
        metadata.created_at = created_at;
        let location =
            CohortLocation::mint(Some(AGENT), &metadata.storage_key(), created_at).unwrap();
        create_record(js, &with_location(&metadata, &location)).await;
        logs.push(NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1));
    }
    let b = logs.pop().unwrap();
    (logs.pop().unwrap(), b)
}

/// Point the session's record at a location minted a day earlier and publish
/// `entries` there, numbered from 1, straight to the broker: a writer in this
/// process would refresh the shared location cache, and the tests need it
/// stale.
pub(super) async fn move_to_another_day(
    js: &Context,
    metadata: &SessionMetadata,
    entries: &[SessionLogEntry],
) -> CohortLocation {
    let moved = CohortLocation::mint(
        Some(AGENT),
        &metadata.storage_key(),
        metadata.created_at - chrono::Duration::days(1),
    )
    .unwrap();
    put_record(js, &with_location(metadata, &moved)).await;
    js.get_or_create_stream(moved.stream_config(1).unwrap())
        .await
        .unwrap();
    for (number, entry) in (1..).zip(entries) {
        js.publish(
            moved.entry_subject(number),
            Bytes::from(serialize_entry(entry).unwrap()),
        )
        .await
        .unwrap()
        .await
        .unwrap();
    }
    moved
}

/// Store `entry` as entry `number` of `location` with `message_id`, as
/// another process would, without touching this process's cache.
pub(super) async fn store_directly(
    js: &Context,
    location: &CohortLocation,
    number: u64,
    message_id: &str,
    entry: &SessionLogEntry,
) {
    let mut headers = HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, message_id);
    js.publish_with_headers(
        location.entry_subject(number),
        headers,
        Bytes::from(serialize_entry(entry).unwrap()),
    )
    .await
    .unwrap()
    .await
    .unwrap();
}

pub(super) async fn tail_message_id(js: &Context, location: &CohortLocation) -> String {
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .get_last_raw_message_by_subject(&location.entries_filter())
        .await
        .unwrap()
        .headers
        .get(NATS_MESSAGE_ID)
        .unwrap()
        .to_string()
}

/// `old` after the session is deleted and created again on the same day:
/// the same stream, a new incarnation and the prefix that ends in it.
pub(crate) fn another_incarnation(old: &CohortLocation) -> CohortLocation {
    let (session, _) = old
        .prefix
        .rsplit_once('.')
        .expect("a minted prefix ends in its incarnation");
    let incarnation = uuid::Uuid::new_v4().simple().to_string();
    CohortLocation {
        prefix: format!("{session}.{incarnation}"),
        incarnation,
        ..old.clone()
    }
}

/// The location the session's stored record names, read straight from the
/// bucket so this process's location cache stays as the test left it.
async fn recorded_location(js: &Context, storage_key: &str) -> CohortLocation {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    let record = store
        .kv_store()
        .get(metadata_key(storage_key))
        .await
        .unwrap()
        .expect("the session has a record");
    recorded_session_log_location(&record, storage_key)
        .unwrap()
        .expect("the session is a cohort session")
}

/// Delete the session and create it again at `new`, as another process
/// would: purge the prefix the record names now, then point the record at
/// `new`.
pub(crate) async fn re_create_at(js: &Context, metadata: &SessionMetadata, new: &CohortLocation) {
    purge(js, &recorded_location(js, &metadata.storage_key()).await).await;
    put_record(js, &with_location(metadata, new)).await;
}

/// Remove every entry under `location`'s prefix, as deleting the session
/// does.
pub(crate) async fn purge(js: &Context, location: &CohortLocation) {
    purge_cohort_log(js, location).await.unwrap();
}

/// Store entries `first..=last` straight to the broker, acked together.
pub(crate) async fn store_entries(js: &Context, location: &CohortLocation, first: u64, last: u64) {
    let mut acks = Vec::new();
    for number in first..=last {
        let payload = serialize_entry(&user(&number.to_string())).unwrap();
        acks.push(
            js.publish(location.entry_subject(number), Bytes::from(payload))
                .await
                .unwrap(),
        );
    }
    for ack in acks {
        ack.await.unwrap();
    }
}

/// A cohort session with a record, holding `entries` entries stored
/// directly.
pub(crate) async fn session_with_entries(
    js: &Context,
    entries: u64,
) -> (SessionMetadata, CohortLocation) {
    store_session(
        js,
        record(AGENT, &new_id(), SessionLogLayout::Cohort),
        entries,
    )
    .await
}

/// Create `metadata`'s record and the stream its location is in, and store
/// `entries` entries there directly.
pub(crate) async fn store_session(
    js: &Context,
    metadata: SessionMetadata,
    entries: u64,
) -> (SessionMetadata, CohortLocation) {
    create_record(js, &metadata).await;
    let location = location_in(&metadata);
    js.get_or_create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    store_entries(js, &location, 1, entries).await;
    (metadata, location)
}

/// Point the record at another incarnation of `old` in the same stream, as
/// creating the session again does, without purging `old`, and store one
/// entry there; the new location.
pub(crate) async fn created_again_with_an_entry(
    js: &Context,
    metadata: &SessionMetadata,
    old: &CohortLocation,
) -> CohortLocation {
    let new = another_incarnation(old);
    put_record(js, &with_location(metadata, &new)).await;
    store_entries(js, &new, 1, 1).await;
    new
}

/// A cohort log holding entries `1..=last`: the first appended, which
/// creates the stream, the rest stored directly.
pub(super) async fn log_with_entries(js: &Context, last: u64) -> CohortLocation {
    let log = cohort_log(js, AGENT, &new_id()).await;
    log.append_event_async(&user("1")).await.unwrap();
    let location = location_of(js, &log).await;
    store_entries(js, &location, 2, last).await;
    location
}

/// [`re_create_at`] another incarnation of the session's recorded location,
/// with `first` stored as its entry 1 as another process would; the new
/// location.
pub(super) async fn re_create_with(
    js: &Context,
    metadata: &SessionMetadata,
    first: &SessionLogEntry,
) -> CohortLocation {
    let new = another_incarnation(&location_in(metadata));
    re_create_at(js, metadata, &new).await;
    let message_id = new.message_id(&metadata.storage_key(), "first");
    store_directly(js, &new, 1, &message_id, first).await;
    new
}

/// Subscribe `client` to `subject` and return once the server has the
/// subscription. `Client::flush` only empties the client's write buffer; the
/// server handles one connection's commands in order, so a message this
/// connection publishes afterwards and gets back shows the subscription is
/// in place before another connection publishes to it.
pub(crate) async fn subscribe_registered(
    client: &async_nats::Client,
    subject: &str,
) -> async_nats::Subscriber {
    use futures_util::StreamExt;
    let subscription = client.subscribe(subject.to_string()).await.unwrap();
    let echo = client.new_inbox();
    let mut echoed = client.subscribe(echo.clone()).await.unwrap();
    client.publish(echo, "".into()).await.unwrap();
    tokio::time::timeout(READ_TIMEOUT, echoed.next())
        .await
        .expect("the server echoes within the read timeout")
        .expect("the connection stays open");
    subscription
}

/// The JetStream domain of a [`broker_without_leader_for`] a stream.
pub(crate) const LEADERLESS_DOMAIN: &str = "sweep";
/// Where that broker diverts requests for the stream's info.
const REDIRECTED: &str = "tests.redirected";

/// `reply` as a replica of a stream with no leader gives it, when it is a
/// stream's info; a refusal passes unchanged.
fn as_a_replica_without_leader(reply: &[u8]) -> bytes::Bytes {
    let mut info: serde_json::Value = serde_json::from_slice(reply).unwrap();
    if info.get("config").is_some() {
        info["cluster"] = serde_json::json!({ "name": "lost-leader" });
        info["state"]["messages"] = 0.into();
    }
    serde_json::to_vec(&info).unwrap().into()
}

/// A broker on which every `STREAM.INFO` request for `stream` is answered as
/// a replica that lost the stream's messages would while no leader is
/// elected: from its own store, naming no leader. A `mappings` rule diverts
/// the requests to a forwarder. The API of [`LEADERLESS_DOMAIN`] is left
/// alone.
// qual:test_helper
pub(crate) async fn broker_without_leader_for(stream: &str) -> Option<(NatsServerHandle, Context)> {
    let api = format!("STREAM.INFO.{stream}");
    let config = format!(
        "jetstream: {{ domain: {LEADERLESS_DOMAIN} }}\nmappings: {{ \"$JS.API.{api}\": \"{REDIRECTED}\" }}"
    );
    let server = spawn_configured_nats_server(&config).await.unwrap()?;
    let client = async_nats::connect(server.url()).await.unwrap();
    use futures_util::StreamExt;
    let mut requests = subscribe_registered(&client, REDIRECTED).await;
    let forwarder = client.clone();
    tokio::spawn(async move {
        let target = format!("$JS.{LEADERLESS_DOMAIN}.API.{api}");
        while let Some(request) = requests.next().await {
            let Ok(reply) = forwarder.request(target.clone(), request.payload).await else {
                return;
            };
            if let Some(reply_to) = request.reply {
                let answer = as_a_replica_without_leader(&reply.payload);
                let _ = forwarder.publish(reply_to, answer).await;
            }
        }
    });
    Some((server, jetstream::new(client)))
}

/// Where a broker started with [`refusing_consumers_on`]'s config diverts
/// a consumer create, to a refusal.
const REFUSED: &str = "harnx.test.refused";

/// A broker config diverting every consumer create on `stream` to
/// [`REFUSED`], where [`refuse_consumers`] answers it.
// qual:test_helper
pub(crate) fn refusing_consumers_on(stream: &str) -> String {
    format!(
        "mappings: {{\n  \"$JS.API.CONSUMER.CREATE.{stream}\": \"{REFUSED}\"\n  \
         \"$JS.API.CONSUMER.CREATE.{stream}.>\": \"{REFUSED}.>\"\n}}\n"
    )
}

/// Answer every consumer create the broker diverts with a JetStream error,
/// as a broker out of consumers would; how many it refused so far.
// qual:test_helper
pub(crate) async fn refuse_consumers(
    client: &async_nats::Client,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use futures_util::StreamExt;
    use std::sync::atomic::Ordering;
    let refused = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for subject in [REFUSED.to_owned(), format!("{REFUSED}.>")] {
        let mut creates = subscribe_registered(client, &subject).await;
        let (client, refused) = (client.clone(), refused.clone());
        tokio::spawn(async move {
            while let Some(create) = creates.next().await {
                refused.fetch_add(1, Ordering::SeqCst);
                let refusal = r#"{"error":{"code":400,"err_code":10026,"description":"maximum consumers limit reached"}}"#;
                let reply = create.reply.expect("a create is a request");
                client.publish(reply, refusal.into()).await.unwrap();
            }
        });
    }
    refused
}

/// Where a broker started with [`unanswered_on`]'s config diverts requests,
/// to [`leave_unanswered`].
const UNANSWERED: &str = "harnx.test.unanswered";

/// A broker config diverting every `$JS.API.<api>.<stream>` request, and
/// every one under it, to [`UNANSWERED`]: `CONSUMER.CREATE` for a create,
/// `CONSUMER.MSG.NEXT` for a pull.
// qual:test_helper
pub(crate) fn unanswered_on(api: &str, stream: &str) -> String {
    format!(
        "mappings: {{\n  \"$JS.API.{api}.{stream}\": \"{UNANSWERED}\"\n  \
         \"$JS.API.{api}.{stream}.>\": \"{UNANSWERED}.>\"\n}}\n"
    )
}

/// Take every request the broker diverts and never answer it, as a stuck
/// server or meta leader would; how many it took so far. A subscription
/// counts as a responder, so the requester gets no `503` and waits out its
/// own timeout.
// qual:test_helper
pub(crate) async fn leave_unanswered(
    client: &async_nats::Client,
) -> std::sync::Arc<std::sync::atomic::AtomicUsize> {
    use futures_util::StreamExt;
    use std::sync::atomic::Ordering;
    let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for subject in [UNANSWERED.to_owned(), format!("{UNANSWERED}.>")] {
        let mut requests = subscribe_registered(client, &subject).await;
        let taken = taken.clone();
        tokio::spawn(async move {
            while requests.next().await.is_some() {
                taken.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    taken
}

/// Load `log` through the blocking `SessionLog::load_events` from a thread
/// of its own, as a caller outside any runtime does: on a runtime dropped as
/// soon as the load returns. The load must find `entries` entries.
// qual:test_helper
pub(crate) async fn blocking_load(log: NatsSessionLog, entries: usize) -> Result<()> {
    let loaded = tokio::task::block_in_place(|| {
        std::thread::spawn(move || log.load_events())
            .join()
            .unwrap()
    })?;
    assert_eq!(loaded.len(), entries);
    Ok(())
}

/// `requests`, as [`ApiTap::requests_of`] lists them, created one consumer
/// and deleted one.
// qual:test_helper
pub(crate) fn assert_creates_and_deletes_a_consumer(requests: &[String]) {
    for request in ["CONSUMER.CREATE.", "CONSUMER.DELETE."] {
        let made = requests
            .iter()
            .filter(|made| made.starts_with(request))
            .count();
        assert_eq!(made, 1, "{request} in {requests:?}");
    }
}

/// A cohort stream of `created_at`'s date holding entry 2 of a prefix and
/// nothing else: messages under no prefix's entry 1, of a key no record
/// names.
// qual:test_helper
pub(crate) async fn stream_without_a_first_entry(
    js: &Context,
    created_at: chrono::DateTime<chrono::Utc>,
) -> CohortLocation {
    let key = record(AGENT, &new_id(), SessionLogLayout::Cohort).storage_key();
    let location = CohortLocation::mint(Some(AGENT), &key, created_at).unwrap();
    js.get_or_create_stream(location.stream_config(1).unwrap())
        .await
        .unwrap();
    store_entries(js, &location, 2, 2).await;
    location
}

/// The info of a [`stream_without_a_first_entry`] as a stream listing
/// reports it, holding one message, taken before the stream is emptied: a
/// listing that is stale by the time a pass reads the stream.
// qual:test_helper
pub(crate) async fn listed_then_emptied(
    js: &Context,
    created_at: chrono::DateTime<chrono::Utc>,
) -> jetstream::stream::Info {
    let location = stream_without_a_first_entry(js, created_at).await;
    let mut stream = js.get_stream(&location.stream).await.unwrap();
    let listed = stream.info().await.unwrap().clone();
    assert_eq!(listed.state.messages, 1);
    stream.purge().await.unwrap();
    listed
}

/// How many consumers `stream` has.
// qual:test_helper
pub(crate) async fn consumers_on(js: &Context, stream: &str) -> usize {
    js.get_stream(stream)
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .state
        .consumer_count
}

/// Wait until `stream` has no consumer left: reads delete theirs in the
/// background.
// qual:test_helper
pub(crate) async fn consumers_gone(js: &Context, stream: &str, why: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while consumers_on(js, stream).await > 0 {
        assert!(tokio::time::Instant::now() < deadline, "{why}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Everything the broker routes, seen from one subscription held for the
/// whole test, so no request can fall between two measurements.
pub(crate) struct ApiTap {
    messages: async_nats::Subscriber,
    /// The connection the measured calls go out on.
    calls: async_nats::Client,
}

const MEASURED: &str = "harnx.test.measured";

impl ApiTap {
    pub async fn start(url: &str, calls: async_nats::Client) -> Self {
        let tap = async_nats::connect(url).await.unwrap();
        // The echo the helper waits for is seen by this subscription too;
        // `routed_by` passes over it as it does any other message.
        let messages = subscribe_registered(&tap, ">").await;
        Self { messages, calls }
    }

    /// `$JS.API.` requests `call` made, prefix stripped, in order.
    pub async fn requests_of<T>(&mut self, call: impl Future<Output = Result<T>>) -> Vec<String> {
        self.routed_by(call)
            .await
            .iter()
            .filter_map(|message| message.subject.as_str().strip_prefix("$JS.API."))
            .map(str::to_owned)
            .collect()
    }

    /// Every message the broker routed while `call` ran, in order, the
    /// call's requests among them. A marker sent on the calls' connection
    /// after the call ends the list: the broker delivers one connection's
    /// messages in the order it sent them.
    pub async fn routed_by<T>(
        &mut self,
        call: impl Future<Output = Result<T>>,
    ) -> Vec<async_nats::Message> {
        use futures_util::StreamExt;
        call.await.unwrap();
        self.calls.publish(MEASURED, "".into()).await.unwrap();
        self.calls.flush().await.unwrap();
        let mut seen = Vec::new();
        loop {
            let message = tokio::time::timeout(READ_TIMEOUT, self.messages.next())
                .await
                .expect("the marker arrives")
                .expect("the subscription stays open");
            if message.subject.as_str() == MEASURED {
                return seen;
            }
            seen.push(message);
        }
    }
}
