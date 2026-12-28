//! When the follower reports that the session is idle, and how it notices
//! that the session is gone.

use super::*;
use crate::nats_test_common::{spawn_configured_nats_server, NatsServerHandle};

async fn assert_idle(follower: &mut SessionFollower) {
    let item = next(follower).await.unwrap();
    assert!(matches!(item, FollowItem::Idle), "not idle: {item:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn everything_in_the_log_comes_before_idle() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _) = session(&js, SessionLogLayout::Cohort, 5).await;
    let mut follower = open(&log, SessionPosition::default()).await.unwrap();
    for number in 1..=5 {
        assert_next(&mut follower, number).await;
    }
    assert_idle(&mut follower).await;
    assert_eq!(follower.position().entry, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_session_is_not_idle() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, lease, mut follower) = held_after_entry_1(&js).await;
    assert_idle_only_once_released(&mut follower, lease, Duration::from_secs(4)).await;
}

/// Nothing is returned for as long as `held`, and `Idle` is after that, when
/// the lease is released.
async fn assert_idle_only_once_released(
    follower: &mut SessionFollower,
    lease: NatsSessionLease,
    held: Duration,
) {
    let early = tokio::time::timeout(held, follower.next()).await;
    assert!(early.is_err(), "returned while held: {early:?}");
    lease.release().await.unwrap();
    assert_idle(follower).await;
}

/// Where a [`broker_with_a_lagging_replica`] sends direct gets of leases.
const LAGGING: &str = "harnx.test.lagging";

/// A broker on which the first direct get of a lease is answered as usual, and
/// every later one with that same answer, as by a replica that has applied no
/// write since. Other reads see every write.
async fn broker_with_a_lagging_replica() -> Option<(NatsServerHandle, jetstream::Context)> {
    let api = "API.DIRECT.GET.KV_harnx_leases";
    let config =
        format!("jetstream: {{ domain: lag }}\nmappings: {{ \"$JS.{api}.>\": \"{LAGGING}.>\" }}\n");
    let server = spawn_configured_nats_server(&config).await.unwrap()?;
    let client = async_nats::connect(server.url()).await.unwrap();
    let mut gets = subscribe_registered(&client, &format!("{LAGGING}.>")).await;
    let replica = client.clone();
    tokio::spawn(async move {
        let mut applied = None;
        while let Some(get) = gets.next().await {
            if applied.is_none() {
                let key = get.subject.strip_prefix(LAGGING).unwrap();
                // The mapping leaves the domain's own API alone.
                let real = format!("$JS.lag.{api}{key}");
                applied = Some(replica.request(real, get.payload).await.unwrap());
            }
            let answer = applied.clone().unwrap();
            let headers = answer.headers.expect("a direct get's answer has headers");
            replica
                .publish_with_headers(get.reply.unwrap(), headers, answer.payload)
                .await
                .unwrap();
        }
    });
    Some((server, jetstream::new(client)))
}

/// A notice tells its listener that the lease was just taken, so the read that
/// decides must not be one that a replica can answer with the lease before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_that_lags_does_not_make_a_held_session_idle() {
    let Some((_server, js)) = broker_with_a_lagging_replica().await else {
        return;
    };
    let (log, _, mut follower) = after_entry_1(&js, SessionLogLayout::Cohort).await;
    hold(&log).await.release().await.unwrap();
    let seen = crate::nats_lease::session_has_active_lease(&js, log.storage_key());
    assert!(!seen.await.unwrap(), "the replica has seen the release");
    let lease = hold(&log).await;
    assert_idle_only_once_released(&mut follower, lease, Duration::from_secs(4)).await;
}

/// The other way round, a worker could write its last entries and release the
/// lease between the two reads, and they would be missed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_deciding_check_reads_the_lease_from_the_leader_and_then_the_tail() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (log, metadata, mut follower) = after_entry_1(&js, SessionLogLayout::Cohort).await;
    // Creates the bucket, so that the checks read the lease itself.
    hold(&log).await.release().await.unwrap();
    let mut tap = ApiTap::start(server.url(), js.client()).await;
    let requests = tap.requests_of(next(&mut follower)).await;
    let tail_read = format!("STREAM.MSG.GET.{}", location_in(&metadata).stream);
    let reads: Vec<&str> = requests
        .iter()
        .map(String::as_str)
        .filter(|request| request.contains("GET.KV_harnx_leases") || *request == tail_read)
        .collect();
    let deciding = ["STREAM.MSG.GET.KV_harnx_leases", tail_read.as_str()];
    assert!(reads.ends_with(&deciding), "{requests:?}");
}

/// A cohort session whose follower has returned entry 1 and then found no
/// lease twice. The second answer hasn't been taken: its caller polled only
/// long enough to ask, and went away. A worker holds the session now.
async fn taken_after_the_second_check(
    js: &jetstream::Context,
) -> (NatsSessionLog, NatsSessionLease, SessionFollower) {
    let (log, _, mut follower) = after_entry_1(js, SessionLogLayout::Cohort).await;
    // Creates the bucket, so that the checks read the lease itself.
    hold(&log).await.release().await.unwrap();
    // The first check takes a second, and so does the wait for the second.
    let first = tokio::time::timeout(Duration::from_millis(1500), follower.next()).await;
    assert!(first.is_err(), "returned after one check: {first:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let second = follower.next().now_or_never();
    assert!(second.is_none(), "answered in one poll: {second:?}");
    // The answer arrives before the lease is taken.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let lease = hold(&log).await;
    (log, lease, follower)
}

/// How long the caller of [`taken_after_the_second_check`] stays away.
const AWAY: Duration = Duration::from_secs(3);

/// Long enough for one more check.
const ONE_CHECK: Duration = Duration::from_millis(1500);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_from_before_the_lease_was_taken_is_not_idle() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, lease, mut follower) = taken_after_the_second_check(&js).await;
    tokio::time::sleep(AWAY).await;
    assert_idle_only_once_released(&mut follower, lease, ONE_CHECK).await;
}

/// The same after the worker's first entry, which the follower returns
/// before it takes the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_from_before_the_last_entry_is_not_idle() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, lease, mut follower) = taken_after_the_second_check(&js).await;
    append(&log, 2).await;
    tokio::time::sleep(AWAY).await;
    assert_next(&mut follower, 2).await;
    assert_idle_only_once_released(&mut follower, lease, ONE_CHECK).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_after_idle_is_followed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _, mut follower) = after_entry_1(&js, SessionLogLayout::Legacy).await;
    assert_idle(&mut follower).await;
    append(&log, 2).await;
    assert_next(&mut follower, 2).await;
}

/// The next `Idle` takes two checks again, not one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_check_starts_over_after_idle() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, _, mut follower) = after_entry_1(&js, SessionLogLayout::Cohort).await;
    assert_idle(&mut follower).await;
    let reported = tokio::time::Instant::now();
    assert_idle(&mut follower).await;
    assert!(reported.elapsed() > Duration::from_millis(1500));
}

/// Neither the wait nor the reads of a check start again with each call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_next_does_not_restart_the_check() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, _, mut follower) = after_entry_1(&js, SessionLogLayout::Cohort).await;
    let item = next_by_single_polls(&mut follower).await.unwrap();
    assert!(matches!(item, FollowItem::Idle), "not idle: {item:?}");
}

/// The follower's next answer is the end of its log.
async fn assert_ended(follower: &mut SessionFollower, expected: LogEnded) {
    let error = next(follower).await.unwrap_err();
    let ended = error.downcast_ref::<LogEndedError>();
    assert_eq!(ended.map(|ended| ended.ended), Some(expected), "{error:#}");
}

/// A cohort session deleted under a follower that has returned its one entry.
async fn deleted_after_entry_1(js: &jetstream::Context) -> (SessionMetadata, SessionFollower) {
    let (_, metadata, follower) = after_entry_1(js, SessionLogLayout::Cohort).await;
    delete(js, &metadata).await;
    (metadata, follower)
}

/// The consumer of a deleted session just goes quiet, so only the check can
/// notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_ends_the_follower() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, mut follower) = deleted_after_entry_1(&js).await;
    assert_ended(&mut follower, LogEnded::Deleted).await;
    assert_ended(&mut follower, LogEnded::Deleted).await;
}

/// The new log's tail is where the follower is, so by the tail alone the
/// session would look idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_created_again_ends_the_follower() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, mut follower) = deleted_after_entry_1(&js).await;
    let new = another_incarnation(&location_in(&metadata));
    put_record(&js, &with_location(&metadata, &new)).await;
    store_entries(&js, &new, 1, 1).await;
    assert_ended(&mut follower, LogEnded::CreatedAgain).await;
}

/// Its missing stream is a failed read like any other, so it takes a few
/// checks to be returned, and then every check returns it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_with_its_own_stream_ends_the_follower() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _, mut follower) = after_entry_1(&js, SessionLogLayout::Legacy).await;
    let stream = stream_name_for_session(log.storage_key());
    js.delete_stream(&stream).await.unwrap();
    for _ in 0..2 {
        let error = next(&mut follower).await.unwrap_err();
        assert!(!log_ended(&error), "{error:#}");
        assert!(format!("{error:#}").contains(&stream), "{error:#}");
    }
}

/// Nobody answers a lookup of the lease bucket, which says nothing about
/// whether the session is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_lease_is_an_error_and_not_idle() {
    let config = "mappings: { \"$JS.API.STREAM.INFO.KV_harnx_leases\": \"harnx.test.nobody\" }\n";
    let Some(server) = spawn_configured_nats_server(config).await.unwrap() else {
        return;
    };
    let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    let (_, _, mut follower) = after_entry_1(&js, SessionLogLayout::Cohort).await;
    for _ in 0..2 {
        let error = next(&mut follower).await.unwrap_err();
        assert!(format!("{error:#}").contains("lease bucket"), "{error:#}");
    }
}
