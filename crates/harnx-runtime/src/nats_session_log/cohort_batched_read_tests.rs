//! A cohort walk over more than a few entries reads through one consumer, a
//! batch at a time, and goes on by number when the consumer can't: it costs
//! a bounded number of requests, still meets a rewrite, falls back when the
//! broker refuses consumers and promptly when it doesn't answer, and leaves
//! no consumer behind, even from a blocking load.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::*;
use crate::nats_session_metadata::SessionMetadata;
use crate::nats_test_common::NatsServerHandle;
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::jetstream::Context;
use futures_util::TryStreamExt;
use std::ops::ControlFlow;
use std::sync::atomic::Ordering;
use tokio::runtime::Handle;

fn numbers(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    entries.iter().map(|(number, _)| *number).collect()
}

/// Two sessions in one stream, each holding entries `1..=last`, stored one
/// of each in turn; the first one's log.
async fn interleaved_log(js: &Context, last: u64) -> NatsSessionLog {
    let (log, neighbour) = two_sessions(js).await;
    log.append_event_async(&user("1")).await.unwrap();
    neighbour.append_event_async(&user("1")).await.unwrap();
    let (ours, theirs) = (
        location_of(js, &log).await,
        location_of(js, &neighbour).await,
    );
    assert_eq!(ours.stream, theirs.stream);
    for number in 2..=last {
        store_entries(js, &ours, number, number).await;
        store_entries(js, &theirs, number, number).await;
    }
    log
}

/// A broker, an [`interleaved_log`] of 500 entries on it, and a tap on the
/// requests made through the log's connection.
async fn tapped_log_of_500() -> Option<(NatsServerHandle, NatsSessionLog, ApiTap)> {
    let (server, js) = broker().await?;
    let log = interleaved_log(&js, 500).await;
    let tap = ApiTap::start(server.url(), js.client()).await;
    Some((server, log, tap))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn whole_load_of_500_entries_makes_a_bounded_number_of_requests() {
    let Some((_server, log, mut tap)) = tapped_log_of_500().await else {
        return;
    };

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn short_range_reads_by_number() {
    let Some((_server, log, mut tap)) = tapped_log_of_500().await else {
        return;
    };

    let requests = tap
        .requests_of(async {
            let entries = log.load_events_after_async(497).await?;
            assert_eq!(numbers(&entries), [498, 499, 500]);
            anyhow::Ok(())
        })
        .await;

    assert!(
        !requests
            .iter()
            .any(|request| request.starts_with("CONSUMER.CREATE")),
        "{requests:?}"
    );
}

/// Purge `location`'s prefix and store ten fresh entries in its place, from
/// inside a synchronous `visit`.
fn rewrite_in_place(js: &Context, location: &CohortLocation) {
    tokio::task::block_in_place(|| {
        Handle::current().block_on(async {
            purge(js, location).await;
            store_entries(js, location, 1, 10).await;
        })
    });
}

/// A rewrite met mid-walk, or one made between the tail read and the walk,
/// ends the read short; neither is taken for the log the walk set out on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batched_walk_meets_a_rewrite_and_stops_short() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 600).await;
    let mut visited = Vec::new();
    let walked = cohort::walk(&js, &location, 1, 600, |entry| {
        if visited.is_empty() {
            rewrite_in_place(&js, &location);
        }
        visited.push(entry.number);
        Ok(ControlFlow::Continue(()))
    })
    .await
    .unwrap();
    assert_eq!(walked, cohort::Walked::Short, "visited {visited:?}");
    assert_eq!(visited.first(), Some(&1));

    let location = log_with_entries(&js, 600).await;
    let tail = cohort::tail(&js, &location).await.unwrap().unwrap();
    rewrite_in_place(&js, &location);
    let latest = cohort::latest_through(&js, &location, &tail).await.unwrap();
    assert!(matches!(latest, cohort::Latest::Changed), "{latest:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_falls_back_per_entry_when_consumers_are_refused() {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let config = refusing_consumers_on(&location_in(&metadata).stream);
    let Some(server) = crate::nats_test_common::spawn_configured_nats_server(&config)
        .await
        .unwrap()
    else {
        return;
    };
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = jetstream::new(client.clone());
    let refused = refuse_consumers(&client).await;
    let (metadata, location) = store_session(&js, metadata, 50).await;
    // Without this, a broker that stopped diverting creates would let the
    // test pass on consumer reads.
    let probe = super::batch_consumer::open_consumer(
        js.clone(),
        &cohort::open_stream(&js, &location).await.unwrap(),
        super::batch_consumer::ConsumerRead {
            stream_name: &location.stream,
            filter_subject: location.entries_filter(),
            start_sequence: 1,
            bound: READ_TIMEOUT,
        },
    )
    .await;
    let error = probe.err().expect("the broker created a consumer");
    assert!(
        error.refused,
        "a refusal is warned of, not logged at debug: {error:?}"
    );
    assert_eq!(refused.load(Ordering::SeqCst), 1, "the probe was refused");
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());

    let entries = log.load_events_async().await.unwrap();

    assert_eq!(numbers(&entries), (1..=50).collect::<Vec<_>>());
    assert_eq!(
        refused.load(Ordering::SeqCst),
        2,
        "the load tried one consumer"
    );
}

/// A blocking load runs on a runtime dropped as soon as it returns, which
/// would cancel a delete left to the background.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_load_leaves_no_consumer() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 50).await;
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap.requests_of(blocking_load(log, 50)).await;

    assert_creates_and_deletes_a_consumer(&requests);
    let stream = js.get_stream(&location.stream).await.unwrap();
    let names: Vec<String> = stream.consumer_names().try_collect().await.unwrap();
    assert!(names.is_empty(), "{names:?}");
}

/// A broker whose `api` requests for a cohort session's stream go
/// unanswered, the session holding 50 entries on it, and how many requests
/// were left unanswered so far.
async fn unanswered_session(
    api: &str,
) -> Option<(
    NatsServerHandle,
    Context,
    SessionMetadata,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
)> {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let config = unanswered_on(api, &location_in(&metadata).stream);
    let server = crate::nats_test_common::spawn_configured_nats_server(&config)
        .await
        .unwrap()?;
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = jetstream::new(client.clone());
    let unanswered = leave_unanswered(&client).await;
    let (metadata, _) = store_session(&js, metadata, 50).await;
    Some((server, js, metadata, unanswered))
}

/// Load the whole log of `metadata`'s session, which holds 50 entries,
/// and check it comes back whole well within the read timeout. The bound
/// leaves room for a slow CI broker yet fails a load that waits the read
/// timeout out.
async fn loads_whole_and_promptly(js: &Context, metadata: &SessionMetadata) {
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let started = std::time::Instant::now();

    let entries = log.load_events_async().await.unwrap();

    let took = started.elapsed();
    assert_eq!(numbers(&entries), (1..=50).collect::<Vec<_>>());
    assert!(
        took < std::time::Duration::from_secs(8),
        "took {took:?}: the load waited out more than its consumer's bound"
    );
}

/// A stuck server or meta leader that never answers the create costs a
/// load the load's own short bound, not the read timeout, and no entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_falls_back_promptly_when_consumer_creates_go_unanswered() {
    let Some((_server, js, metadata, unanswered)) = unanswered_session("CONSUMER.CREATE").await
    else {
        return;
    };

    loads_whole_and_promptly(&js, &metadata).await;

    assert_eq!(
        unanswered.load(Ordering::SeqCst),
        1,
        "the load's create went unanswered"
    );
}

/// The same for a consumer whose server never answers its pull.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_falls_back_promptly_when_pulls_go_unanswered() {
    let Some((_server, js, metadata, unanswered)) = unanswered_session("CONSUMER.MSG.NEXT").await
    else {
        return;
    };

    loads_whole_and_promptly(&js, &metadata).await;

    assert_eq!(
        unanswered.load(Ordering::SeqCst),
        1,
        "the load's first pull went unanswered"
    );
    let stream = location_in(&metadata).stream;
    assert_eq!(consumers_on(&js, &stream).await, 0, "the load deleted it");
}
