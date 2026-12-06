//! A cohort read walks the log after it reads the tail. When the log is
//! purged or started again in between, the walk ends short of the tail it
//! was given: a page must not claim the entries up to that tail were
//! examined, and a transcript must not be answered with part of a log.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::window::cohort_window_through;
use super::*;
use crate::session_log_layout::CohortLocation;
use async_nats::jetstream::Context;

/// Store entries `first..=last` straight to the broker, acked together.
async fn store_entries(js: &Context, location: &CohortLocation, first: u64, last: u64) {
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

async fn purge(js: &Context, location: &CohortLocation) {
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .purge()
        .filter(location.entries_filter())
        .await
        .unwrap();
}

/// A cohort log holding entries `1..=last`: the first appended, which
/// creates the stream, the rest stored directly.
async fn log_with_entries(js: &Context, last: u64) -> CohortLocation {
    let log = cohort_log(js, AGENT, &new_id()).await;
    log.append_event_async(&user("1")).await.unwrap();
    let location = location_of(js, &log).await;
    store_entries(js, &location, 2, last).await;
    location
}

fn shape(window: &LogWindow) -> (Vec<u64>, Option<u64>, bool) {
    let numbers = window.entries.iter().map(|(number, _)| *number).collect();
    (numbers, window.scanned_through, window.capped)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_walk_short_of_a_stale_tail_reports_no_page() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 4).await;

    let page = |min, max| cohort_window_through(&js, &location, 4, min, max);
    let whole = page(None, None).await.unwrap().unwrap();
    assert_eq!(shape(&whole), (vec![1, 2, 3, 4], Some(4), false));
    let middle = page(Some(2), Some(3)).await.unwrap().unwrap();
    assert_eq!(shape(&middle), (vec![2, 3], Some(3), false));

    purge(&js, &location).await;
    store_entries(&js, &location, 1, 2).await;
    assert!(
        page(None, None).await.unwrap().is_none(),
        "a log started again with fewer entries"
    );
    purge(&js, &location).await;
    assert!(page(Some(2), None).await.unwrap().is_none(), "a purged log");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capped_page_keeps_its_shape_past_a_stale_tail() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let last = SCAN_RECORD_LIMIT as u64 + 1;
    let location = log_with_entries(&js, last).await;

    let limit = SCAN_RECORD_LIMIT as u64;
    for tail in [last, last + 10] {
        let window = cohort_window_through(&js, &location, tail, None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            shape(&window),
            ((1..=limit).collect(), Some(limit), true),
            "tail {tail}"
        );
    }
}

/// A walk that meets an entry past the range's end has examined the whole
/// range: the log goes on, so a number it didn't take is a lost entry, not
/// the sign of a log purged or started again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_entry_at_the_range_s_end_is_a_gap_in_the_page() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 2).await;
    store_entries(&js, &location, 4, 4).await;

    let page = cohort_window_through(&js, &location, 4, Some(1), Some(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shape(&page), (vec![1, 2], Some(3), false));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entries_short_of_a_stale_tail_are_no_answer() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 4).await;

    let (js, location) = (&js, &location);
    let numbers = |first| async move {
        let found = cohort::entries(js, location, first, 4).await.unwrap()?;
        Some(found.iter().map(|entry| entry.number).collect::<Vec<_>>())
    };
    assert_eq!(numbers(2).await, Some(vec![2, 3, 4]));
    assert_eq!(numbers(5).await, Some(vec![]), "past the tail");

    purge(js, location).await;
    store_entries(js, location, 1, 2).await;
    assert_eq!(numbers(1).await, None, "started again with fewer entries");
    purge(js, location).await;
    assert_eq!(numbers(1).await, None, "purged");
}
