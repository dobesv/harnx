//! While a view of a session is held, a whole-log read costs one request
//! when the log hasn't changed and walks only what was written since when it
//! has, and always answers what a full read would: a prefix written again
//! and another incarnation are read whole, and an emptied prefix reads as
//! before. The view goes with its last hold.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::held_view::{hold_log_view, is_held, whole_log, HeldLogView};
use super::*;
use crate::session_log_layout::CohortLocation;
use async_nats::jetstream::Context;
use bytes::Bytes;

type Entries = Vec<(u64, SessionLogEntry)>;

fn numbers(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    entries.iter().map(|(number, _)| *number).collect()
}

/// A cohort log holding entries `1..=last`, and where it is.
async fn log_of(js: &Context, last: u64) -> (NatsSessionLog, CohortLocation) {
    let log = cohort_log(js, AGENT, &new_id()).await;
    log.append_event_async(&user("1")).await.unwrap();
    let location = location_of(js, &log).await;
    store_entries(js, &location, 2, last).await;
    (log, location)
}

/// What a read without a view finds at `location`.
async fn full_read(js: &Context, location: &CohortLocation) -> Option<Entries> {
    cohort::entries_after(js, location, 0).await.unwrap()
}

/// Store entries `1..=last` under `location` again, each saying `again`.
async fn store_again(js: &Context, location: &CohortLocation, last: u64) {
    for number in 1..=last {
        let payload = serialize_entry(&user(&format!("again {number}"))).unwrap();
        js.publish(location.entry_subject(number), Bytes::from(payload))
            .await
            .unwrap()
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_log_costs_one_request() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (log, _) = log_of(&js, 50).await;
    let _view = hold_log_view(log.storage_key());
    let first = log.load_events_latest_async().await.unwrap();
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap
        .requests_of(async {
            assert_eq!(log.load_events_latest_async().await?, first);
            assert_eq!(log.load_events_async().await?, first);
            assert_eq!(log.load_events_at_least_async(50).await?, first);
            anyhow::Ok(())
        })
        .await;

    let reads: Vec<_> = requests
        .iter()
        .filter(|request| !request.starts_with("STREAM.MSG.GET.KV_"))
        .collect();
    assert_eq!(reads.len(), 4, "{requests:?}");
    assert!(
        reads
            .iter()
            .all(|request| request.starts_with("STREAM.MSG.GET.")),
        "{requests:?}"
    );
}

/// A cohort log of `last` entries with a view held and read once.
async fn viewed_log(js: &Context, last: u64) -> (String, CohortLocation, HeldLogView) {
    let (log, location) = log_of(js, last).await;
    let view = hold_log_view(log.storage_key());
    whole_log(js, log.storage_key(), &location).await.unwrap();
    (log.storage_key().to_owned(), location, view)
}

/// A viewed log of 20 entries, purged and written again up to `again`:
/// what the view reads then, and what a read without it finds.
async fn written_again_up_to(again: u64) -> Option<(Entries, Option<Entries>)> {
    let (_server, js) = broker().await?;
    let (key, location, _view) = viewed_log(&js, 20).await;
    purge(&js, &location).await;
    store_again(&js, &location, again).await;
    let entries = whole_log(&js, &key, &location).await.unwrap().unwrap();
    Some((entries, full_read(&js, &location).await))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entries_written_since_are_read_alone() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (key, location, _view) = viewed_log(&js, 50).await;
    store_entries(&js, &location, 51, 53).await;
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let mut entries = None;
    let requests = tap
        .requests_of(async {
            entries = whole_log(&js, &key, &location).await?;
            anyhow::Ok(())
        })
        .await;

    let entries = entries.unwrap();
    assert_eq!(numbers(&entries), (1..=53).collect::<Vec<_>>());
    assert_eq!(Some(entries), full_read(&js, &location).await);
    // The tail, the copy's newest entry, and the three new ones.
    assert!(
        requests.len() <= 6
            && requests
                .iter()
                .all(|request| request.starts_with("STREAM.MSG.GET.")),
        "{requests:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefix_written_again_past_the_copy_is_read_whole() {
    let Some((entries, full)) = written_again_up_to(25).await else {
        return;
    };
    assert_eq!(entries[0].1, user("again 1"));
    assert_eq!(Some(entries), full);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prefix_written_again_as_far_as_the_copy_is_read_whole() {
    let Some((entries, full)) = written_again_up_to(20).await else {
        return;
    };
    assert_eq!(entries[19].1, user("again 20"));
    assert_eq!(Some(entries), full);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_incarnation_is_read_whole() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, old) = session_with_entries(&js, 5).await;
    let key = metadata.storage_key();
    let _view = hold_log_view(&key);
    whole_log(&js, &key, &old).await.unwrap();
    let new = created_again_with_an_entry(&js, &metadata, &old).await;

    let entries = whole_log(&js, &key, &new).await.unwrap().unwrap();

    assert_eq!(numbers(&entries), [1]);
    assert_eq!(Some(entries), full_read(&js, &new).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_emptied_prefix_reads_as_without_a_view() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (key, location, _view) = viewed_log(&js, 5).await;
    purge(&js, &location).await;

    assert_eq!(whole_log(&js, &key, &location).await.unwrap(), None);
    store_again(&js, &location, 2).await;
    let entries = whole_log(&js, &key, &location).await.unwrap();
    assert_eq!(entries, full_read(&js, &location).await);
}

/// A stream that allows single-message deletion, as hand-made streams and
/// old development builds do, keeps no copy: a deleted entry is gone from
/// the next read, as it is from a full read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_allows_single_deletes_keeps_no_copy() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    let location = location_of(&js, &log).await;
    let mut config = location.stream_config(1).unwrap();
    config.deny_delete = false;
    let stream = js.create_stream(config).await.unwrap();
    for text in ["1", "2", "3"] {
        log.append_event_async(&user(text)).await.unwrap();
    }
    let _view = hold_log_view(log.storage_key());
    whole_log(&js, log.storage_key(), &location).await.unwrap();
    let first = stream
        .get_last_raw_message_by_subject(&location.entry_subject(1))
        .await
        .unwrap();
    assert!(stream.delete_message(first.sequence).await.unwrap());

    let entries = whole_log(&js, log.storage_key(), &location)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(numbers(&entries), [2, 3]);
}

#[test]
fn the_view_goes_with_its_last_hold() {
    let key = format!("{AGENT}/{}", new_id());
    let first = hold_log_view(&key);
    let second = hold_log_view(&key);
    drop(first);
    assert!(is_held(&key));
    drop(second);
    assert!(!is_held(&key));
}
