//! A legacy session whose stream exists makes the JetStream requests it
//! always made, from a process that has never looked the session up: the
//! layout check reads nothing until the session's own stream is missing.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::{resolve, Freshness, LogLocation};
use super::*;
use crate::nats_admin::stream_missing;
use crate::session_log_layout::SessionLogLayout;
use futures_util::StreamExt;
use std::future::Future;

/// Everything the broker routes, seen from one subscription for the whole
/// test, so no request can fall between two measurements.
struct Observer {
    messages: async_nats::Subscriber,
    /// The connection the calls go out on.
    calls: async_nats::Client,
}

const MEASURED: &str = "harnx.test.measured";

impl Observer {
    async fn start(url: &str, calls: async_nats::Client) -> Self {
        let observer = async_nats::connect(url).await.unwrap();
        // The echo the helper waits for is seen by this subscription too;
        // `requests_of` passes over it as it does any other subject.
        let messages = subscribe_registered(&observer, ">").await;
        Self { messages, calls }
    }

    /// The JetStream API requests `call` makes, with the API prefix and the
    /// session's stream name taken out, and `PUB` for a publish to the
    /// session's subject. Requests about anything else, such as the metadata
    /// bucket, keep their names. A marker sent on the calls' connection after
    /// the call ends the list: the broker delivers one connection's messages
    /// in the order it sent them.
    async fn requests_of<T>(
        &mut self,
        log: &NatsSessionLog,
        call: impl Future<Output = Result<T>>,
    ) -> Vec<String> {
        call.await.unwrap();
        self.calls.publish(MEASURED, "".into()).await.unwrap();
        self.calls.flush().await.unwrap();
        let stream = stream_name_for_session(log.storage_key());
        let subject = subject_for_session(log.storage_key());
        let mut seen = Vec::new();
        loop {
            let message = tokio::time::timeout(READ_TIMEOUT, self.messages.next())
                .await
                .expect("the marker arrives")
                .expect("the subscription stays open");
            let routed = message.subject.as_str();
            if routed == MEASURED {
                return seen;
            }
            if routed == subject {
                seen.push("PUB".to_string());
            } else if let Some(request) = routed.strip_prefix("$JS.API.") {
                seen.push(request.replace(&stream, "S"));
            }
        }
    }
}

fn expected(requests: &[&str]) -> Vec<String> {
    requests.iter().map(|request| request.to_string()).collect()
}

const INFO: &str = "STREAM.INFO.S";
const GET: &str = "STREAM.MSG.GET.S";
const KV_INFO: &str = "STREAM.INFO.KV_harnx_sessions";
const KV_GET: &str = "STREAM.MSG.GET.KV_harnx_sessions";

/// The requests main makes for every public operation, for one handle on a
/// log holding entries 1 and 2. Appends leave entries behind, so they come
/// last and are fenced on the tail they find.
async fn assert_main_requests(observer: &mut Observer, log: &NatsSessionLog) {
    // Open the stream, read its bounds, fetch each entry.
    assert_eq!(
        observer.requests_of(log, log.load_events_async()).await,
        expected(&[INFO, INFO, GET, GET]),
        "load_events"
    );
    assert_eq!(
        observer
            .requests_of(log, log.load_events_after_async(1))
            .await,
        expected(&[INFO, INFO, GET]),
        "load_events_after"
    );
    assert_eq!(
        observer.requests_of(log, log.replay_from_async(1)).await,
        expected(&[INFO, INFO, GET]),
        "replay_from"
    );
    // Open, wait for the bound, then the whole load, which opens again.
    assert_eq!(
        observer
            .requests_of(log, log.load_events_at_least_async(2))
            .await,
        expected(&[INFO, INFO, INFO, INFO, GET, GET]),
        "load_events_at_least"
    );
    // Open, the tail, the first sequence, each entry.
    assert_eq!(
        observer
            .requests_of(log, log.load_events_latest_async())
            .await,
        expected(&[INFO, GET, INFO, GET, GET]),
        "load_events_latest"
    );
    assert_eq!(
        observer
            .requests_of(log, log.load_window_async(None, None))
            .await,
        expected(&[INFO, INFO, GET, GET]),
        "load_window"
    );
    assert_eq!(
        observer.requests_of(log, log.load_entry_async(2)).await,
        expected(&[INFO, GET]),
        "load_entry"
    );
    assert_eq!(
        observer.requests_of(log, log.last_entry_async()).await,
        expected(&[INFO, GET]),
        "last_entry"
    );
    // The stream's info, which opening it returns, holds the tail.
    assert_eq!(
        observer.requests_of(log, log.tail_number_async()).await,
        expected(&[INFO]),
        "tail_number"
    );
    // Open the stream, then the consumer the follower reads from.
    let client = observer.calls.clone();
    assert_eq!(
        observer
            .requests_of(log, log.follow_after(&client, 2, None))
            .await,
        expected(&[INFO, "CONSUMER.CREATE.S"]),
        "follow_after"
    );
    // Reopened on the log an earlier follower was on: the same requests.
    assert_eq!(
        observer
            .requests_of(
                log,
                log.follow_after(&client, 2, Some(&FollowedLog::Legacy))
            )
            .await,
        expected(&[INFO, "CONSUMER.CREATE.S"]),
        "follow_after on the same log"
    );
    // Open, check for a retention gap, then as load_events_latest.
    assert_eq!(
        observer
            .requests_of(log, log.load_events_latest_required_async())
            .await,
        expected(&[INFO, INFO, GET, INFO, GET, GET]),
        "load_events_latest_required"
    );
    // Every append opens the stream and publishes.
    let tail = 2;
    assert_eq!(
        observer
            .requests_of(log, log.append_fenced(&user("f"), tail, "fenced"))
            .await,
        expected(&[INFO, PUB]),
        "append_fenced"
    );
    assert_eq!(
        observer
            .requests_of(
                log,
                log.append_event_with_expected_last_sequence_async(&user("e"), tail + 1),
            )
            .await,
        expected(&[INFO, PUB]),
        "append_event_with_expected_last_sequence"
    );
    assert_eq!(
        observer
            .requests_of(log, log.append_event_async(&user("u")))
            .await,
        expected(&[INFO, PUB]),
        "append_event"
    );
    assert_eq!(
        observer
            .requests_of(
                log,
                log.append_event_with_message_id_async(&user("m"), new_id()),
            )
            .await,
        expected(&[INFO, PUB]),
        "append_event_with_message_id"
    );
}

const PUB: &str = "PUB";

/// A legacy log with entries 1 and 2 and its two handles. On a missing
/// stream the first append reads the metadata and finds no record; the
/// cache keeps that as "no answer", so the calls measured afterwards start
/// as they would on a cold cache. The setup's own requests are measured and
/// dropped.
async fn legacy_log(
    js: &async_nats::jetstream::Context,
    observer: &mut Observer,
    with_record: bool,
) -> (NatsSessionLog, NatsSessionLog) {
    let id = new_id();
    let creating = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    observer
        .requests_of(&creating, async {
            creating.append_event_async(&user("one")).await?;
            creating.append_event_async(&user("two")).await?;
            if with_record {
                create_record(js, &record(AGENT, &id, SessionLogLayout::Legacy)).await;
            }
            anyhow::Ok(())
        })
        .await;
    let read_only = NatsSessionLog::for_agent(js.clone(), AGENT, &id);
    (read_only, creating)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_logs_make_the_requests_they_always_made() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let mut observer = Observer::start(server.url(), js.client()).await;
    for with_record in [true, false] {
        let (read_only, _) = legacy_log(&js, &mut observer, with_record).await;
        assert_main_requests(&mut observer, &read_only).await;
        // Another log for the creating handle, so its appends follow the
        // same two entries.
        let (_, creating) = legacy_log(&js, &mut observer, with_record).await;
        assert_main_requests(&mut observer, &creating).await;
        // Only a handle with a replica count ensures a log; an existing
        // stream is found with the one lookup and no record read.
        assert_eq!(
            observer
                .requests_of(&creating, creating.ensure_log_async())
                .await,
            expected(&[INFO]),
            "ensure_log"
        );
    }
}

/// A legacy session deleted after this process read its record: its stream
/// is gone and its record purged. A handle with a replica count reads the
/// record once more before it would create the stream, finds the purge
/// marker and refuses the session as deleted: from `ensure_log_async`, or
/// from a first append that finds the stream missing. Neither creates the
/// stream, and the append is not retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_session_whose_record_was_purged_is_refused_as_deleted() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let mut observer = Observer::start(server.url(), js.client()).await;

    let ensured = deleted_legacy_log(&js, &mut observer).await;
    assert_eq!(
        observer
            .requests_of(&ensured, refused_as_deleted(ensured.ensure_log_async()))
            .await,
        expected(&[INFO, KV_INFO, KV_GET, INFO, KV_INFO, KV_GET]),
        "ensure_log"
    );
    assert!(!ensured.own_stream_exists().await.unwrap());

    let appended = deleted_legacy_log(&js, &mut observer).await;
    assert_eq!(
        observer
            .requests_of(
                &appended,
                refused_as_deleted(appended.append_event_async(&user("again")))
            )
            .await,
        expected(&[INFO, KV_INFO, KV_GET, INFO, KV_INFO, KV_GET]),
        "a first append"
    );
    assert!(!appended.own_stream_exists().await.unwrap());
}

/// `call`, which must fail as a deleted session.
async fn refused_as_deleted<T>(call: impl Future<Output = Result<T>>) -> Result<()> {
    match call.await {
        Ok(_) => anyhow::bail!("a deleted session was given its stream again"),
        Err(error) if log_ended(&error) => Ok(()),
        Err(error) => Err(error.context("refused for another reason")),
    }
}

/// The same deleted legacy session through a handle from
/// `NatsSessionLog::new`, which creates nothing: an append and a required
/// read fail with the stream-not-found error they always did, after the
/// requests they always made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_legacy_session_keeps_its_stream_not_found_errors() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let mut observer = Observer::start(server.url(), js.client()).await;

    let deleted = deleted_legacy_log(&js, &mut observer)
        .await
        .storage_key()
        .to_owned();
    let open_only = NatsSessionLog::new(js.clone(), deleted);
    assert_eq!(
        observer
            .requests_of(&open_only, async {
                let error = open_only.append_event_async(&user("again")).await;
                assert!(is_stream_not_found(&error.unwrap_err()));
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO, KV_INFO, KV_GET, INFO]),
        "an append"
    );
    assert_eq!(
        observer
            .requests_of(&open_only, async {
                let error = open_only.load_events_latest_required_async().await;
                assert!(is_stream_not_found(&error.unwrap_err()));
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO, KV_INFO, KV_GET]),
        "a required read"
    );
}

/// A legacy log with a record, whose record this process has read, then
/// deleted as the cascade deletes a legacy session: its stream, then its
/// record. The setup's own requests are measured and dropped.
async fn deleted_legacy_log(
    js: &async_nats::jetstream::Context,
    observer: &mut Observer,
) -> NatsSessionLog {
    let (_, creating) = legacy_log(js, observer, true).await;
    let key = creating.storage_key().to_owned();
    observer
        .requests_of(&creating, async {
            assert_eq!(
                resolve(js, &key, Freshness::Fresh).await?,
                LogLocation::Legacy
            );
            js.delete_stream(stream_name_for_session(&key)).await?;
            purge_record(js, &key).await;
            anyhow::Ok(())
        })
        .await;
    creating
}

/// A claim asks whether the session's own stream exists with one lookup,
/// whatever the answer, and asking never creates the stream, even through a
/// handle that could.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_for_the_own_stream_is_one_lookup_that_creates_nothing() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let mut observer = Observer::start(server.url(), js.client()).await;
    let (existing, _) = legacy_log(&js, &mut observer, false).await;
    assert_eq!(
        observer
            .requests_of(&existing, async {
                assert!(existing.own_stream_exists().await?);
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO]),
        "an existing stream"
    );
    let missing = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    assert_eq!(
        observer
            .requests_of(&missing, async {
                assert!(!missing.own_stream_exists().await?);
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO]),
        "a missing stream"
    );
    let error = js
        .get_stream(stream_name_for_session(missing.storage_key()))
        .await
        .expect_err("asking created the stream");
    assert!(stream_missing(&error.kind()), "{error:?}");
}

/// A claim that tolerates an empty stream of its own asks whether the stream
/// holds a message, with the same single lookup and the same promise that
/// asking creates nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_whether_the_own_stream_holds_entries_is_one_lookup_that_creates_nothing() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let mut observer = Observer::start(server.url(), js.client()).await;
    let empty = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    // Measured only so the observer has read the setup's requests before the
    // lookup under test.
    observer.requests_of(&empty, empty.ensure_log_async()).await;
    assert_eq!(
        observer
            .requests_of(&empty, async {
                assert!(empty.own_stream_exists().await?);
                assert!(!empty.own_stream_holds_entries().await?);
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO, INFO]),
        "an empty stream"
    );
    let (written, _) = legacy_log(&js, &mut observer, true).await;
    assert_eq!(
        observer
            .requests_of(&written, async {
                assert!(written.own_stream_holds_entries().await?);
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO]),
        "a stream with an entry"
    );
    let missing = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    assert_eq!(
        observer
            .requests_of(&missing, async {
                assert!(!missing.own_stream_holds_entries().await?);
                anyhow::Ok(())
            })
            .await,
        expected(&[INFO]),
        "a missing stream"
    );
    let error = js
        .get_stream(stream_name_for_session(missing.storage_key()))
        .await
        .expect_err("asking created the stream");
    assert!(stream_missing(&error.kind()), "{error:?}");
}
