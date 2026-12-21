//! A legacy load over more than a few entries reads through one consumer, a
//! batch at a time, and reads by number whatever the consumer didn't
//! deliver: it costs a bounded number of requests, steps over holes, starts
//! after a deleted head, falls back when the broker refuses consumers and
//! promptly when it doesn't answer, and leaves no consumer behind, even from
//! a blocking load.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::*;
use async_nats::jetstream::Context;
use futures_util::TryStreamExt;
use std::sync::atomic::Ordering;

fn numbers(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    entries.iter().map(|(number, _)| *number).collect()
}

/// Entries `numbers`, as [`legacy_log_of`] stores them.
fn stored(numbers: impl IntoIterator<Item = u64>) -> Vec<(u64, SessionLogEntry)> {
    numbers
        .into_iter()
        .map(|number| (number, user(&number.to_string())))
        .collect()
}

/// A legacy log holding entries `1..=last`, entry `n` the user message `n`.
/// The first append creates the session's own stream; the rest are
/// published straight to its subject, in order, so each one's stream
/// sequence is its number.
async fn legacy_log_of(js: &Context, id: &str, last: u64) -> NatsSessionLog {
    let log = NatsSessionLog::new_with_replicas(js.clone(), id, 1);
    log.append_event_async(&user("1")).await.unwrap();
    let subject = subject_for_session(log.storage_key());
    let mut acks = Vec::new();
    for number in 2..=last {
        let payload = serialize_entry(&user(&number.to_string())).unwrap();
        acks.push(js.publish(subject.clone(), payload.into()).await.unwrap());
    }
    for ack in acks {
        ack.await.unwrap();
    }
    log
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_whole_load_of_500_entries_makes_a_bounded_number_of_requests() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let log = legacy_log_of(&js, &new_id(), 500).await;
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap
        .requests_of(async {
            let entries = log.load_events_async().await?;
            assert_eq!(numbers(&entries), (1..=500).collect::<Vec<_>>());
            anyhow::Ok(())
        })
        .await;

    assert!(
        requests.len() <= 20,
        "{} requests: {requests:?}",
        requests.len()
    );
}

/// The consumer steps over holes itself, so a load whose last entry is
/// still there reads nothing by number.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_batched_load_skips_holes() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let log = legacy_log_of(&js, &new_id(), 50).await;
    let holes = [2, 10, 11, 49];
    delete_sequences(&js, &log, &holes).await;
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap
        .requests_of(async {
            let entries = log.load_events_async().await?;
            assert_eq!(
                entries,
                stored((1..=50).filter(|number| !holes.contains(number)))
            );
            anyhow::Ok(())
        })
        .await;

    assert_creates_and_deletes_a_consumer(&requests);
    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("STREAM.MSG.GET.")),
        "{requests:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_latest_load_after_purged_head() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = legacy_log_of(&js, &new_id(), 50).await;
    delete_sequences(&js, &log, &(1..=20).collect::<Vec<_>>()).await;

    let entries = log.load_events_latest_async().await.unwrap();

    assert_eq!(entries, stored(21..=50));
}

/// The stream sequence each `STREAM.MSG.GET` among `routed` asks for, in
/// order, and whether every one of them came after the consumer's delete.
fn sequences_read_by_number(routed: &[async_nats::Message]) -> (Vec<u64>, bool) {
    let mut deleted = false;
    let mut after_delete = true;
    let mut sequences = Vec::new();
    for message in routed {
        let subject = message.subject.as_str();
        if subject.starts_with("$JS.API.CONSUMER.DELETE.") {
            deleted = true;
        } else if subject.starts_with("$JS.API.STREAM.MSG.GET.") {
            let request: serde_json::Value = serde_json::from_slice(&message.payload).unwrap();
            sequences.push(request["seq"].as_u64().expect("a get by sequence"));
            after_delete &= deleted;
        }
    }
    (sequences, after_delete)
}

/// A stream whose last entries were deleted still reports the last
/// sequence it held, so the consumer runs out before the range does; the
/// load deletes it and reads the rest by number, from just past the last
/// entry it delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_load_reads_what_the_consumer_ran_out_before_by_number() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let log = legacy_log_of(&js, &new_id(), 50).await;
    delete_sequences(&js, &log, &[46, 48, 49, 50]).await;
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let routed = tap
        .routed_by(async {
            let entries = log.load_events_async().await?;
            assert_eq!(entries, stored((1..=47).filter(|number| *number != 46)));
            anyhow::Ok(())
        })
        .await;

    assert_eq!(sequences_read_by_number(&routed), (vec![48, 49, 50], true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_load_falls_back_by_number_when_consumers_are_refused() {
    let id = new_id();
    let config = refusing_consumers_on(&stream_name_for_session(&id));
    let Some(server) = crate::nats_test_common::spawn_configured_nats_server(&config)
        .await
        .unwrap()
    else {
        return;
    };
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = jetstream::new(client.clone());
    let refused = refuse_consumers(&client).await;
    let log = legacy_log_of(&js, &id, 50).await;
    // Without this, a broker that stopped diverting creates would let the
    // test pass on consumer reads.
    let probe = super::batch_consumer::open_consumer(
        js.clone(),
        &js.get_stream(stream_name_for_session(&id)).await.unwrap(),
        super::batch_consumer::ConsumerRead {
            stream_name: &stream_name_for_session(&id),
            filter_subject: subject_for_session(&id),
            start_sequence: 1,
            bound: READ_TIMEOUT,
        },
    )
    .await;
    assert!(probe.is_err(), "the broker created a consumer");
    assert_eq!(refused.load(Ordering::SeqCst), 1, "the probe was refused");

    let entries = log.load_events_async().await.unwrap();

    assert_eq!(entries, stored(1..=50));
    assert_eq!(
        refused.load(Ordering::SeqCst),
        2,
        "the load tried one consumer"
    );
}

/// A consumer that delivers a message past the range's end, as one does
/// when an entry was appended after the read found the stream's last
/// sequence, has passed over everything left of the range: the sequences it
/// skipped are holes, so the read looks none of them up. The message isn't
/// part of the read, so one that doesn't decode changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_range_read_delivered_past_its_end_reads_nothing_by_number() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let log = legacy_log_of(&js, &new_id(), 40).await;
    let subject = subject_for_session(log.storage_key());
    js.publish(subject, "not a session log entry".into())
        .await
        .unwrap()
        .await
        .unwrap();
    delete_sequences(&js, &log, &[38, 39, 40]).await;
    let stream = js
        .get_stream(stream_name_for_session(log.storage_key()))
        .await
        .unwrap();
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let routed = tap
        .routed_by(async {
            let entries = log.read_range(&stream, 1, 40).await?;
            assert_eq!(entries, stored(1..=37));
            anyhow::Ok(())
        })
        .await;

    assert_eq!(sequences_read_by_number(&routed), (vec![], true));
}

/// A stuck server or meta leader that never answers the create costs a
/// load the load's own short bound, not the read timeout, and no entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_load_falls_back_promptly_when_consumer_creates_go_unanswered() {
    let id = new_id();
    let config = unanswered_on("CONSUMER.CREATE", &stream_name_for_session(&id));
    let Some(server) = crate::nats_test_common::spawn_configured_nats_server(&config)
        .await
        .unwrap()
    else {
        return;
    };
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = jetstream::new(client.clone());
    let unanswered = leave_unanswered(&client).await;
    let log = legacy_log_of(&js, &id, 50).await;
    let started = std::time::Instant::now();

    let entries = log.load_events_async().await.unwrap();

    let took = started.elapsed();
    assert_eq!(entries, stored(1..=50));
    // Room for a slow CI broker, yet short of the read timeout.
    assert!(
        took < std::time::Duration::from_secs(8),
        "took {took:?}: the load waited out more than its consumer's bound"
    );
    assert_eq!(
        unanswered.load(Ordering::SeqCst),
        1,
        "the load's create went unanswered"
    );
}

/// A blocking load runs on a runtime dropped as soon as it returns, which
/// would cancel a delete left to the background.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_blocking_load_leaves_no_consumer() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let log = legacy_log_of(&js, &new_id(), 50).await;
    let stream_name = stream_name_for_session(log.storage_key());
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap.requests_of(blocking_load(log, 50)).await;

    assert_creates_and_deletes_a_consumer(&requests);
    let stream = js.get_stream(&stream_name).await.unwrap();
    let names: Vec<String> = stream.consumer_names().try_collect().await.unwrap();
    assert!(names.is_empty(), "{names:?}");
}
