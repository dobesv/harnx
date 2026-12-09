//! Listing a cohort stream's session prefixes, and the tail of each.

use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_log::fenced_tests::user;
use crate::nats_session_log::{list_cohort_prefixes, prefix_tail, CohortPrefixes, PrefixTail};
use crate::session_log_layout::{CohortLocation, CohortStream};
use async_nats::jetstream::Context;

fn stream_of(location: &CohortLocation) -> CohortStream {
    CohortStream::parse(&location.stream).expect("a minted stream name parses")
}

// qual:test_helper
async fn listing(js: &Context, stream: &CohortStream) -> CohortPrefixes {
    list_cohort_prefixes(js, stream).await.unwrap()
}

/// Two sessions of one stream holding 3 and 1 entries; their locations.
// qual:test_helper
async fn two_logs(js: &Context) -> (CohortLocation, CohortLocation) {
    let (a, b) = two_sessions(js).await;
    a.append_event_async(&user("1")).await.unwrap();
    b.append_event_async(&user("1")).await.unwrap();
    let (a, b) = (location_of(js, &a).await, location_of(js, &b).await);
    store_entries(js, &a, 2, 3).await;
    (a, b)
}

fn sorted(mut locations: Vec<CohortLocation>) -> Vec<CohortLocation> {
    locations.sort_by(|x, y| x.prefix.cmp(&y.prefix));
    locations
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_prefix_with_entries_is_listed_once() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_logs(&js).await;
    let again = another_incarnation(&a);
    store_entries(&js, &again, 1, 2).await;

    let listed = listing(&js, &stream_of(&a)).await;

    assert_eq!(
        sorted(listed.locations),
        sorted(vec![a, b, again]),
        "one open location per prefix"
    );
    assert!(listed.unparsed.is_empty(), "{:?}", listed.unparsed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_purged_prefix_is_not_listed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_logs(&js).await;
    purge(&js, &a).await;

    let listed = listing(&js, &stream_of(&a)).await;

    assert_eq!(listed.locations, vec![b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_stream_lists_nothing() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let stream = CohortStream::parse("SESSIONS_20261203_never").unwrap();

    let listed = listing(&js, &stream).await;

    assert!(listed.locations.is_empty() && listed.unparsed.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tail_reports_the_entry_count_and_last_write() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    // Whole seconds, rounded down like the tail's: the broker stores the
    // entries between the two readings of the same clock.
    let before = chrono::Utc::now().timestamp().unsigned_abs();
    let (a, _) = two_logs(&js).await;

    let tail: PrefixTail = prefix_tail(&js, &a).await.unwrap().expect("a has entries");

    let after = chrono::Utc::now().timestamp().unsigned_abs();
    assert_eq!(tail.entries, 3);
    assert!(
        (before..=after).contains(&tail.last_write_unix_secs),
        "written at {}, not within {before}..={after}",
        tail.last_write_unix_secs
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_prefix_has_no_tail() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, _) = two_logs(&js).await;
    let empty = another_incarnation(&a);
    assert!(prefix_tail(&js, &empty).await.unwrap().is_none());

    let never = CohortStream::parse("SESSIONS_20261203_never")
        .unwrap()
        .location_of(&format!(
            "slog.20261203.never.k1.{}.1",
            uuid::Uuid::new_v4().simple()
        ))
        .unwrap();
    assert!(
        prefix_tail(&js, &never).await.unwrap().is_none(),
        "a missing stream holds no entries"
    );
}
