use super::cohort_test_support::{
    create_record, location_in, new_id, purge, purge_record, record, AGENT,
};
use super::fenced_tests::user;
use super::location::{resolve, Freshness, LogLocation};
use super::{log_ended, NatsSessionLog};
use crate::nats_admin::kv_bucket_missing;
use crate::nats_session_metadata::{
    metadata_key, session_log_location, SessionInitializer, SessionMetadata, SessionMetadataStore,
    SESSION_LOG_NAMESPACE, SESSION_METADATA_BUCKET,
};
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream;
use harnx_core::agent_config::AgentVariables;

/// A record for a session ID no other test uses, since the location cache is
/// shared by everything in the process.
fn metadata(layout: SessionLogLayout) -> SessionMetadata {
    let init = SessionInitializer::named("alpha", AgentVariables::default())
        .with_log_layout(layout)
        .unwrap();
    SessionMetadata::new(uuid::Uuid::new_v4().to_string(), init)
}

async fn broker() -> Option<(NatsServerHandle, jetstream::Context)> {
    let server = spawn_nats_server().await.unwrap()?;
    let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    Some((server, js))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolves_legacy_without_a_bucket() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    assert_eq!(
        resolve(&js, "k", Freshness::Fresh).await.unwrap(),
        LogLocation::Legacy
    );
    let error = js.get_key_value(SESSION_METADATA_BUCKET).await.unwrap_err();
    assert!(kv_bucket_missing(&error), "{error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolves_legacy_for_a_record_without_the_extension() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let metadata = metadata(SessionLogLayout::Legacy);
    store.create(&metadata).await.unwrap().unwrap();
    assert_eq!(
        resolve(&js, &metadata.storage_key(), Freshness::Fresh)
            .await
            .unwrap(),
        LogLocation::Legacy
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolves_cohort_from_the_recorded_extension() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let metadata = metadata(SessionLogLayout::Cohort);
    store.create(&metadata).await.unwrap().unwrap();
    let expected = session_log_location(&metadata).unwrap().unwrap();
    assert_eq!(
        resolve(&js, &metadata.storage_key(), Freshness::Fresh)
            .await
            .unwrap(),
        LogLocation::Cohort(expected)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_answer_survives_a_changed_record_until_asked_fresh() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let first = metadata(SessionLogLayout::Cohort);
    let key = first.storage_key();
    store.create(&first).await.unwrap().unwrap();
    let a = resolve(&js, &key, Freshness::Fresh).await.unwrap();
    assert_eq!(
        a,
        LogLocation::Cohort(session_log_location(&first).unwrap().unwrap())
    );

    // The session is deleted and created again: same key, new incarnation.
    store.kv_store().delete(metadata_key(&key)).await.unwrap();
    let init = SessionInitializer::named("alpha", AgentVariables::default())
        .with_log_layout(SessionLogLayout::Cohort)
        .unwrap();
    let second = SessionMetadata::new(&first.session_id, init);
    assert_eq!(second.storage_key(), key);
    store.create(&second).await.unwrap().unwrap();

    assert_eq!(resolve(&js, &key, Freshness::Cached).await.unwrap(), a);
    let b = resolve(&js, &key, Freshness::Fresh).await.unwrap();
    assert_eq!(
        b,
        LogLocation::Cohort(session_log_location(&second).unwrap().unwrap())
    );
    assert_ne!(b, a);
    assert_eq!(resolve(&js, &key, Freshness::Cached).await.unwrap(), b);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undecodable_extension_is_an_error() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let mut metadata = metadata(SessionLogLayout::Legacy);
    metadata
        .extensions
        .insert(SESSION_LOG_NAMESPACE.into(), serde_json::json!("x"));
    store.create(&metadata).await.unwrap().unwrap();
    let error = resolve(&js, &metadata.storage_key(), Freshness::Fresh)
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("decode dev.harnx.session_log extension"),
        "{error:#}"
    );
}

/// Store `metadata` with a top-level field this release doesn't know, as a
/// later release might write it.
async fn put_with_a_future_field(js: &jetstream::Context, metadata: &SessionMetadata) {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    let mut record = serde_json::to_value(metadata).unwrap();
    record
        .as_object_mut()
        .unwrap()
        .insert("added_later".into(), serde_json::json!({ "any": 1 }));
    store
        .kv_store()
        .put(
            metadata_key(&metadata.storage_key()),
            serde_json::to_vec(&record).unwrap().into(),
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_with_an_unknown_field_still_resolves() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let legacy = metadata(SessionLogLayout::Legacy);
    put_with_a_future_field(&js, &legacy).await;
    assert_eq!(
        resolve(&js, &legacy.storage_key(), Freshness::Fresh)
            .await
            .unwrap(),
        LogLocation::Legacy
    );

    let cohort = metadata(SessionLogLayout::Cohort);
    put_with_a_future_field(&js, &cohort).await;
    assert_eq!(
        resolve(&js, &cohort.storage_key(), Freshness::Fresh)
            .await
            .unwrap(),
        LogLocation::Cohort(session_log_location(&cohort).unwrap().unwrap())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_that_is_not_json_is_an_error() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    store
        .kv_store()
        .put(metadata_key("k"), "not json".into())
        .await
        .unwrap();
    let error = resolve(&js, "k", Freshness::Fresh).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("decode the session metadata record"),
        "{error:#}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cache_miss_answers_legacy_without_asking_the_broker() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    // Nothing answers this API prefix, so any request fails.
    let mut silent = jetstream::with_prefix(js.client(), "SILENT");
    silent.set_timeout(std::time::Duration::from_millis(100));
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    let cohort = metadata(SessionLogLayout::Cohort);
    store.create(&cohort).await.unwrap().unwrap();
    let key = cohort.storage_key();

    assert_eq!(
        resolve(&silent, &key, Freshness::Cached).await.unwrap(),
        LogLocation::Legacy,
        "an unknown session is taken for legacy until its stream is missing"
    );
    assert!(resolve(&silent, &key, Freshness::Fresh).await.is_err());
    // Only a fresh answer is remembered.
    let fresh = resolve(&js, &key, Freshness::Fresh).await.unwrap();
    assert!(matches!(fresh, LogLocation::Cohort(_)));
    assert_eq!(
        resolve(&silent, &key, Freshness::Cached).await.unwrap(),
        fresh
    );
}

/// A cohort session on the broker `js` connects to, holding one entry and
/// then deleted as the cascade deletes it, through a handle that appends
/// again and is refused: this process knows the session there as deleted.
async fn known_deleted_on(js: &jetstream::Context, id: &str) {
    let metadata = record(AGENT, id, SessionLogLayout::Cohort);
    create_record(js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    assert_eq!(log.append_event_async(&user("1")).await.unwrap(), 1);
    purge(js, &location_in(&metadata)).await;
    purge_record(js, log.storage_key()).await;
    let error = log.append_event_async(&user("2")).await.unwrap_err();
    assert!(log_ended(&error), "{error:#}");
}

/// The same agent and session ID on two clusters are two sessions. On B the
/// session is legacy, with no record, as a log used without one is, or with
/// a legacy record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_deleted_on_one_broker_is_still_created_on_another() {
    let (Some((_a, on_a)), Some((_b, on_b))) = (broker().await, broker().await) else {
        return;
    };
    for with_record in [false, true] {
        let id = new_id();
        known_deleted_on(&on_a, &id).await;
        let legacy = record(AGENT, &id, SessionLogLayout::Legacy);
        if with_record {
            create_record(&on_b, &legacy).await;
        }
        let log_b = NatsSessionLog::new_with_replicas(on_b.clone(), legacy.storage_key(), 1);
        let appended = log_b.append_event_async(&user("1")).await;
        let number =
            appended.unwrap_or_else(|error| panic!("record on B {with_record}: {error:#}"));
        assert_eq!(number, 1);
        assert!(log_b.own_stream_exists().await.unwrap());
    }
}

/// Connections to one server share its answers, so a caller that opens a
/// connection per request still finds what an earlier one read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_connection_to_the_same_server_shares_the_answer() {
    let Some((server, first)) = broker().await else {
        return;
    };
    let second = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    let cohort = metadata(SessionLogLayout::Cohort);
    create_record(&first, &cohort).await;
    let key = cohort.storage_key();
    let expected = LogLocation::Cohort(session_log_location(&cohort).unwrap().unwrap());

    assert_eq!(
        resolve(&first, &key, Freshness::Fresh).await.unwrap(),
        expected
    );
    assert_eq!(
        resolve(&second, &key, Freshness::Cached).await.unwrap(),
        expected,
        "an answer read through one connection to a server is that server's"
    );
}
