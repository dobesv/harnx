//! A process whose cached layout predates the record: a session created
//! legacy and then created again with a cohort log, or the reverse.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::{resolve, Freshness};
use super::*;
use crate::nats_session_metadata::{SessionMetadata, SESSION_LOG_NAMESPACE};
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream::Context;

/// A legacy session that has no stream yet, and the record that moves it to
/// a cohort location holding `entries`.
async fn moved_to_a_cohort_log(
    js: &Context,
    entries: &[SessionLogEntry],
) -> (SessionMetadata, SessionMetadata) {
    let legacy = record(AGENT, &new_id(), SessionLogLayout::Legacy);
    create_record(js, &legacy).await;
    let location = move_to_another_day(js, &legacy, entries).await;
    let moved = with_location(&legacy, &location);
    (legacy, moved)
}

/// Make this process cache `stale` for the session, then put `current` back
/// as its record.
async fn cache_stale(js: &Context, stale: &SessionMetadata, current: &SessionMetadata) {
    let key = stale.storage_key();
    put_record(js, stale).await;
    let cached = resolve(js, &key, Freshness::Fresh).await.unwrap();
    put_record(js, current).await;
    assert_eq!(
        resolve(js, &key, Freshness::Cached).await.unwrap(),
        cached,
        "the cache still answers with the stale layout"
    );
}

/// Every read, each from a cached legacy answer, finds the cohort entries.
async fn reads_find_the_cohort_log(
    js: &Context,
    log: &NatsSessionLog,
    legacy: &SessionMetadata,
    moved: &SessionMetadata,
) {
    let all = vec![(1, user("c1")), (2, user("c2"))];
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.load_events_async().await.unwrap(), all, "load");
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.load_events_after_async(1).await.unwrap(), all[1..]);
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.load_events_at_least_async(2).await.unwrap(), all);
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.load_events_latest_async().await.unwrap(), all);
    cache_stale(js, legacy, moved).await;
    let window = log.load_window_async(None, None).await.unwrap();
    assert_eq!(window.entries, all, "window");
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.load_entry_async(2).await.unwrap(), Some(user("c2")));
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.last_entry_async().await.unwrap(), Some((2, user("c2"))));
    cache_stale(js, legacy, moved).await;
    assert_eq!(log.load_events_latest_required_async().await.unwrap(), all);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_handle_reads_a_session_moved_to_a_cohort_log() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (legacy, moved) = moved_to_a_cohort_log(&js, &[user("c1"), user("c2")]).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &legacy.session_id);
    reads_find_the_cohort_log(&js, &log, &legacy, &moved).await;
}

/// A handle that may create the log must not create the session's own
/// stream from a stale answer: its later appends would go there while every
/// other process writes the cohort log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creating_handle_reads_a_moved_session_without_creating_its_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (legacy, moved) = moved_to_a_cohort_log(&js, &[user("c1"), user("c2")]).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &legacy.session_id).with_replicas(1);
    reads_find_the_cohort_log(&js, &log, &legacy, &moved).await;
    let own_stream = js
        .get_stream(stream_name_for_session(log.storage_key()))
        .await;
    assert!(own_stream.is_err(), "a read created the legacy stream");
}

/// A cached legacy answer whose fresh record names a closed location: the
/// transcript was deleted, for the tail as for every other read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn last_entry_of_a_closed_location_is_an_error_from_a_cached_legacy_answer() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (legacy, moved) = moved_to_a_cohort_log(&js, &[user("kept")]).await;
    let mut closed = location_in(&moved);
    closed.closed = true;
    let closed = with_location(&legacy, &closed);
    let id = &legacy.session_id;
    let read_only = NatsSessionLog::for_agent(js.clone(), AGENT, id);
    let creating = NatsSessionLog::for_agent(js.clone(), AGENT, id).with_replicas(1);
    for log in [&read_only, &creating] {
        cache_stale(&js, &legacy, &closed).await;
        let error = log.last_entry_async().await.unwrap_err();
        assert!(format!("{error:#}").contains("deleted"), "{error:#}");
    }
}

/// A cached cohort location whose record no longer names one: the session
/// was created again as a legacy one, and the append goes to its own stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_moved_to_the_legacy_layout_lands_in_its_own_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let cohort = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &cohort).await;
    let mut legacy = cohort.clone();
    legacy.extensions.remove(SESSION_LOG_NAMESPACE);
    cache_stale(&js, &cohort, &legacy).await;

    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(log.append_event_async(&user("x")).await.unwrap(), 1);
    let mut own_stream = js
        .get_stream(stream_name_for_session(log.storage_key()))
        .await
        .expect("the append created the session's own stream");
    assert_eq!(own_stream.info().await.unwrap().state.messages, 1);
    let cohort_stream = js.get_stream(&location_in(&cohort).stream).await;
    assert!(cohort_stream.is_err(), "the cohort stream was created");
    assert_eq!(log.load_events_async().await.unwrap(), [(1, user("x"))]);
}
