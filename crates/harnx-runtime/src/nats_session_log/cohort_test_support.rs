//! Broker and metadata helpers shared by the cohort append and read tests.

use super::location::{resolve, Freshness, LogLocation};
use super::*;
use crate::nats_session_metadata::{
    metadata_key, SessionInitializer, SessionMetadata, SessionMetadataStore, SESSION_LOG_NAMESPACE,
};
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::header::{HeaderMap, NATS_MESSAGE_ID};
use async_nats::jetstream::Context;
use harnx_core::agent_config::AgentVariables;

pub(super) const AGENT: &str = "agent/a";

pub(super) async fn broker() -> Option<(NatsServerHandle, Context)> {
    let server = spawn_nats_server().await.unwrap()?;
    let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    Some((server, js))
}

/// A session ID no other test uses: the location cache is process-wide.
pub(super) fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(super) fn record(agent: &str, id: &str, layout: SessionLogLayout) -> SessionMetadata {
    let init = SessionInitializer::named(agent, AgentVariables::default())
        .with_log_layout(layout)
        .unwrap();
    SessionMetadata::new(id, init)
}

pub(super) async fn create_record(js: &Context, metadata: &SessionMetadata) {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    store.create(metadata).await.unwrap().unwrap();
}

/// Overwrite a session's record, as a delete and re-create or a deletion
/// cascade would leave it.
pub(super) async fn put_record(js: &Context, metadata: &SessionMetadata) {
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

/// `metadata` carrying `location`. A location minted for another day comes
/// with a record created that day, as a session created again would have,
/// so the location still belongs to the session.
pub(super) fn with_location(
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

pub(super) fn location_in(metadata: &SessionMetadata) -> CohortLocation {
    crate::nats_session_metadata::session_log_location(metadata)
        .unwrap()
        .unwrap()
}

pub(super) async fn cohort_log(js: &Context, agent: &str, id: &str) -> NatsSessionLog {
    create_record(js, &record(agent, id, SessionLogLayout::Cohort)).await;
    NatsSessionLog::for_agent(js.clone(), agent, id).with_replicas(1)
}

pub(super) async fn location_of(js: &Context, log: &NatsSessionLog) -> CohortLocation {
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
pub(super) async fn two_sessions(js: &Context) -> (NatsSessionLog, NatsSessionLog) {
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
    js.get_or_create_stream(moved.stream_config(1))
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
/// the same stream and prefix under a new incarnation.
pub(super) fn another_incarnation(old: &CohortLocation) -> CohortLocation {
    let mut new = old.clone();
    new.incarnation = uuid::Uuid::new_v4().simple().to_string();
    new
}

/// Delete the session and create it again at `new`, as another process
/// would: purge the prefix, then point the record at `new`.
pub(super) async fn re_create_at(js: &Context, metadata: &SessionMetadata, new: &CohortLocation) {
    js.get_stream(&new.stream)
        .await
        .unwrap()
        .purge()
        .filter(new.entries_filter())
        .await
        .unwrap();
    put_record(js, &with_location(metadata, new)).await;
}

/// Subscribe `client` to `subject` and return once the server has the
/// subscription. `Client::flush` only empties the client's write buffer; the
/// server handles one connection's commands in order, so a message this
/// connection publishes afterwards and gets back shows the subscription is
/// in place before another connection publishes to it.
pub(super) async fn subscribe_registered(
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
