use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::forget;
use super::*;
use crate::nats_session_metadata::SessionMetadata;
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream::Context;
use futures_util::TryStreamExt;
use harnx_nats_common::recovery::RECOVERY_TIMEOUT;
use std::time::Instant;

async fn stream_exists(js: &Context, name: &str) -> bool {
    js.get_stream(name).await.is_ok()
}

async fn stream_names(js: &Context) -> Vec<String> {
    js.stream_names().try_collect().await.unwrap()
}

/// A session whose record names a cohort location, and that location.
async fn cohort_session(js: &Context) -> (SessionMetadata, CohortLocation) {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    create_record(js, &metadata).await;
    let location = location_in(&metadata);
    (metadata, location)
}

fn assert_deleted(result: Result<()>) {
    let error = result.expect_err("a deleted transcript is refused");
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handle_that_only_opens_logs_writes_entry_one_after_ensure() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, _) = cohort_session(&js).await;
    let key = metadata.storage_key();
    NatsSessionLog::new_with_replicas(js.clone(), &key, 1)
        .ensure_log_async()
        .await
        .unwrap();
    let opening = NatsSessionLog::new(js.clone(), &key);
    assert_eq!(opening.append_event_async(&user("x")).await.unwrap(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_ensure_the_first_entry_is_refused_as_stream_not_found() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = cohort_session(&js).await;
    let opening = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let started = Instant::now();
    let error = opening.append_event_async(&user("x")).await.unwrap_err();
    assert!(is_stream_not_found(&error), "{error:?}");
    // Refused by the stream lookup before the publish, not after a publish
    // to a subject no stream covers is retried for the recovery window.
    assert!(
        started.elapsed() < RECOVERY_TIMEOUT / 2,
        "refused after {:?}",
        started.elapsed()
    );
    assert!(!stream_exists(&js, &location.stream).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensure_refuses_a_closed_location() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, open) = cohort_session(&js).await;
    let key = metadata.storage_key();
    let log = NatsSessionLog::new_with_replicas(js.clone(), &key, 1);
    // This process caches the open location, then another closes it.
    assert_eq!(location_of(&js, &log).await, open);
    let mut closed = open.clone();
    closed.closed = true;
    put_record(&js, &with_location(&metadata, &closed)).await;

    assert_deleted(log.ensure_log_async().await);
    // And from a process that never read the record.
    forget(&key);
    assert_deleted(log.ensure_log_async().await);

    assert!(!stream_exists(&js, &open.stream).await);
    assert!(!stream_exists(&js, &stream_name_for_session(&key)).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensure_creates_a_legacy_stream_and_no_cohort_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for with_record in [true, false] {
        let id = new_id();
        let metadata = record(AGENT, &id, SessionLogLayout::Legacy);
        if with_record {
            create_record(&js, &metadata).await;
        }
        let key = metadata.storage_key();
        NatsSessionLog::new_with_replicas(js.clone(), &key, 1)
            .ensure_log_async()
            .await
            .unwrap();
        assert!(stream_exists(&js, &stream_name_for_session(&key)).await);
        // Ensuring again opens the stream it made.
        NatsSessionLog::new_with_replicas(js.clone(), &key, 1)
            .ensure_log_async()
            .await
            .unwrap();
    }
    let cohort_streams: Vec<_> = stream_names(&js)
        .await
        .into_iter()
        .filter(|name| name.starts_with("SESSIONS_"))
        .collect();
    assert!(cohort_streams.is_empty(), "{cohort_streams:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensure_on_a_cohort_session_creates_no_session_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = cohort_session(&js).await;
    let key = metadata.storage_key();
    let log = NatsSessionLog::new_with_replicas(js.clone(), &key, 1);
    // From a process that never read the record, then from one that
    // cached it.
    log.ensure_log_async().await.unwrap();
    log.ensure_log_async().await.unwrap();

    assert!(stream_exists(&js, &location.stream).await);
    assert!(!stream_exists(&js, &stream_name_for_session(&key)).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensure_without_a_replica_count_is_an_error() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = cohort_session(&js).await;
    let key = metadata.storage_key();
    let error = NatsSessionLog::new(js.clone(), &key)
        .ensure_log_async()
        .await
        .expect_err("a handle without a replica count cannot ensure a log");
    assert!(
        format!("{error:#}").contains("has no creation replica count"),
        "{error:#}"
    );
    assert!(!stream_exists(&js, &location.stream).await);
    assert!(!stream_exists(&js, &stream_name_for_session(&key)).await);
}
