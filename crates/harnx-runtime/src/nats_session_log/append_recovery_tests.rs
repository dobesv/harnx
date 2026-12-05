//! A cohort append that can't tell from the tail alone what happened: its
//! own entry behind a newer one, a refusal that arrives before the winner is
//! visible, and a tail written under a newer incarnation of the session.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::{forget, resolve, Freshness};
use super::*;
use crate::session_log_layout::SessionLogLayout;
use async_nats::header::{HeaderMap, NATS_MESSAGE_ID};
use async_nats::jetstream::Context;

/// Store `entry` as entry `number` of `location` with `message_id`, as
/// another process would, without touching this process's cache.
async fn store_directly(
    js: &Context,
    location: &crate::session_log_layout::CohortLocation,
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

async fn tail_message_id(
    js: &Context,
    location: &crate::session_log_layout::CohortLocation,
) -> String {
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

/// The ack of entry 2 was lost and another writer appended entry 3 before
/// the retry: the retry finds its own entry 2 behind the new tail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_finds_its_own_entry_behind_a_newer_one() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let writer = cohort_log(&js, AGENT, &id).await;
    assert_eq!(writer.append_event_async(&user("1")).await.unwrap(), 1);
    let location = location_of(&js, &writer).await;
    let key = writer.storage_key().to_owned();
    let mine = location.message_id(&key, "mine");
    store_directly(&js, &location, 2, &mine, &user("2")).await;
    let theirs = location.message_id(&key, "theirs");
    store_directly(&js, &location, 3, &theirs, &user("3")).await;

    // The writer that held entry 1, and a handle that has to read the tail.
    let fresh = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    for log in [&writer, &fresh] {
        let retried = log
            .append_event_with_expected_last_sequence_and_message_id_async(&user("2"), 1, "mine")
            .await
            .unwrap();
        assert_eq!(retried, 2);
    }
    assert_eq!(writer.load_events_async().await.unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_largest_expected_entry_is_a_conflict() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    log.append_event_with_message_id_async(&user("1"), "one")
        .await
        .unwrap();
    let error = log
        .append_event_with_expected_last_sequence_async(&user("2"), u64::MAX)
        .await
        .unwrap_err();
    assert!(is_sequence_conflict(&error), "{error:#}");
    assert!(matches!(
        log.append_fenced(&user("2"), u64::MAX, "max")
            .await
            .unwrap(),
        FencedAppend::Conflict { .. }
    ));
}

/// The session was deleted and created again on the same day: same stream
/// and prefix, new incarnation, and another process has written entry 1.
/// An append through the old cached location must use the new incarnation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_append_after_a_same_day_re_creation_uses_the_new_incarnation() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for fenced in [false, true] {
        let id = new_id();
        let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
        create_record(&js, &metadata).await;
        let key = metadata.storage_key();
        let old = location_in(&metadata);
        forget(&key);
        assert_eq!(
            resolve(&js, &key, Freshness::Fresh).await.unwrap(),
            location::LogLocation::Cohort(old.clone())
        );
        js.get_or_create_stream(old.stream_config(1)).await.unwrap();

        let mut new = old.clone();
        new.incarnation = uuid::Uuid::new_v4().simple().to_string();
        put_record(&js, &with_location(&metadata, &new)).await;
        store_directly(&js, &new, 1, &new.message_id(&key, "first"), &user("1")).await;

        let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
        let number = if fenced {
            log.append_event_with_expected_last_sequence_and_message_id_async(
                &user("2"),
                1,
                "second",
            )
            .await
        } else {
            log.append_event_with_message_id_async(&user("2"), "second")
                .await
        };
        assert_eq!(number.unwrap(), 2, "fenced: {fenced}");
        assert_eq!(
            tail_message_id(&js, &new).await,
            new.message_id(&key, "second"),
            "fenced: {fenced}"
        );
    }
}

/// Several handles race a fenced append after the same tail on a
/// three-replica stream. A loser can be refused before the winner's entry is
/// visible; its conflict must still carry that entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_loser_of_a_replicated_race_sees_the_winner() {
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await.unwrap() else {
        return;
    };
    let js = jetstream::new(async_nats::connect(cluster[0].url()).await.unwrap());
    let id = new_id();
    create_record(&js, &record(AGENT, &id, SessionLogLayout::Cohort)).await;
    let first = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(cluster.len());
    assert_eq!(first.append_event_async(&user("first")).await.unwrap(), 1);

    const RACES: u64 = 10;
    const WRITERS: usize = 6;
    let mut logs = Vec::with_capacity(WRITERS);
    for server in cluster.iter().cycle().take(WRITERS) {
        let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
        logs.push(NatsSessionLog::for_agent(js, AGENT, &id).with_replicas(cluster.len()));
    }
    for tail in 1..=RACES {
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(WRITERS));
        let racers: Vec<_> = logs
            .iter()
            .cloned()
            .enumerate()
            .map(|(writer, log)| {
                let barrier = barrier.clone();
                tokio::spawn(async move {
                    let entry = user(&format!("{tail}-{writer}"));
                    barrier.wait().await;
                    log.append_fenced(&entry, tail, &format!("{tail}-{writer}"))
                        .await
                        .unwrap()
                })
            })
            .collect();
        let mut won = 0;
        for racer in racers {
            match racer.await.unwrap() {
                FencedAppend::Appended(number) => {
                    assert_eq!(number, tail + 1);
                    won += 1;
                }
                FencedAppend::Conflict { entries } => {
                    assert!(
                        !entries.is_empty(),
                        "race after {tail}: a conflict with nothing newer"
                    );
                }
            }
        }
        assert_eq!(won, 1, "race after {tail}");
    }
}
