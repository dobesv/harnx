//! `ObserverCut::read_forward` reads a cut's entries in order from one
//! pull consumer: only the session's own, only through the cut, with a
//! legacy stream's holes stepped over, in a bounded number of requests,
//! holding no more than one capped batch, and without leaving its consumer
//! behind.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::*;
use crate::nats_session_metadata::{SessionMetadata, SessionMetadataStore};
use crate::nats_test_common::NatsServerHandle;
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::header::{HeaderMap, NATS_MESSAGE_ID};
use async_nats::jetstream::Context;
use std::time::Duration;

/// A cut over `log`'s session as it is now.
async fn cut_of(js: &Context, log: &NatsSessionLog, metadata: &SessionMetadata) -> ObserverCut {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    DurableObserver::new(log.clone(), store, metadata.created_at)
        .capture_cut()
        .await
        .unwrap()
}

/// Every entry `read` yields, with its number.
async fn drain(mut read: ForwardRead) -> Result<Vec<(u64, SessionLogEntry)>> {
    let mut entries = Vec::new();
    while let Some(entry) = read.next().await? {
        entries.push((entry.number, entry.entry));
    }
    Ok(entries)
}

fn numbers(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    entries.iter().map(|(number, _)| *number).collect()
}

/// A cohort session holding `entries` entries stored directly, and a cut
/// over them.
async fn cohort_cut(js: &Context, entries: u64) -> (SessionMetadata, CohortLocation, ObserverCut) {
    let (metadata, location) = session_with_entries(js, entries).await;
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let cut = cut_of(js, &log, &metadata).await;
    (metadata, location, cut)
}

/// A broker, a cut over a cohort session of stored entries, and a tap on
/// the API requests made through the session's connection.
struct Tapped {
    _server: NatsServerHandle,
    js: Context,
    location: CohortLocation,
    cut: ObserverCut,
    tap: ApiTap,
}

async fn tapped_cohort(entries: u64) -> Option<Tapped> {
    let (server, js) = broker().await?;
    let (_, location, cut) = cohort_cut(&js, entries).await;
    let tap = ApiTap::start(server.url(), js.client()).await;
    Some(Tapped {
        _server: server,
        js,
        location,
        cut,
        tap,
    })
}

/// Publish `text` as entry `number` of `location`, acked.
async fn publish(js: &Context, location: &CohortLocation, number: u64, text: &str) {
    js.publish(
        location.entry_subject(number),
        Bytes::from(serialize_entry(&user(text)).unwrap()),
    )
    .await
    .unwrap()
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_read_yields_every_entry_in_order_past_a_neighbour() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_sessions(&js).await;
    a.append_event_async(&user("a1")).await.unwrap();
    b.append_event_async(&user("b1")).await.unwrap();
    let (a_location, b_location) = (location_of(&js, &a).await, location_of(&js, &b).await);
    assert_eq!(a_location.stream, b_location.stream, "one cohort stream");
    for number in 2..=300 {
        publish(&js, &a_location, number, &format!("a{number}")).await;
        publish(&js, &b_location, number, &format!("b{number}")).await;
    }
    let metadata = SessionMetadataStore::ensure(&js, 1)
        .await
        .unwrap()
        .get(a.storage_key())
        .await
        .unwrap()
        .unwrap()
        .metadata;
    let cut = cut_of(&js, &a, &metadata).await;

    let read = drain(cut.read_forward(0).await.unwrap()).await.unwrap();

    assert_eq!(numbers(&read), (1..=300).collect::<Vec<_>>());
    assert_eq!(read, a.load_events_async().await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_read_stops_at_the_cut() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location, cut) = cohort_cut(&js, 10).await;
    store_entries(&js, &location, 11, 15).await;

    let mut read = cut.read_forward(0).await.unwrap();
    let mut seen = Vec::new();
    while let Some(entry) = read.next().await.unwrap() {
        seen.push(entry.number);
    }

    assert_eq!(seen, (1..=10).collect::<Vec<_>>());
    assert_eq!(read.scanned_through(), 10);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_read_starts_after_the_given_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, _, cut) = cohort_cut(&js, 10).await;

    let read = drain(cut.read_forward(7).await.unwrap()).await.unwrap();

    assert_eq!(numbers(&read), vec![8, 9, 10]);
}

/// An entry under the pinned prefix that carries another incarnation's
/// message id is refused, whether the cut's capture meets it as the tail or
/// the read meets it before the tail, and its payload is never handed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cohort_read_refuses_another_incarnations_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for entries_after_it in [0, 1] {
        let (metadata, location) = session_with_entries(&js, 3).await;
        let foreign = another_incarnation(&location).message_id(&metadata.storage_key(), "x");
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, foreign.as_str());
        js.publish_with_headers(
            location.entry_subject(4),
            headers,
            Bytes::from(serialize_entry(&user("foreign")).unwrap()),
        )
        .await
        .unwrap()
        .await
        .unwrap();
        store_entries(&js, &location, 5, 4 + entries_after_it).await;

        let error = read_whole_session(&js, &metadata)
            .await
            .expect_err("the foreign entry was accepted");
        assert!(
            error.is::<ObserverIdentityLost>(),
            "{entries_after_it} after it: refused for another reason: {error:#}"
        );
    }
}

/// Capture a cut over `metadata`'s session and read all of it, failing if
/// the read hands out the entry stored as "foreign".
async fn read_whole_session(js: &Context, metadata: &SessionMetadata) -> Result<()> {
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let store = SessionMetadataStore::ensure(js, 1).await?;
    let cut = DurableObserver::new(log, store, metadata.created_at)
        .capture_cut()
        .await?;
    let mut read = cut.read_forward(0).await?;
    while let Some(entry) = read.next().await? {
        assert_ne!(entry.entry, user("foreign"), "the foreign entry was read");
    }
    Ok(())
}

/// A legacy session with `entries` entries and a record naming the legacy
/// layout.
async fn legacy_session(js: &Context, entries: u64) -> (SessionMetadata, NatsSessionLog) {
    let id = new_id();
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    for number in 1..=entries {
        log.append_event_async(&user(&number.to_string()))
            .await
            .unwrap();
    }
    let metadata = record(AGENT, &id, SessionLogLayout::Legacy);
    create_record(js, &metadata).await;
    (metadata, log)
}

/// [`legacy_session`] and a cut over all of it.
async fn legacy_cut(js: &Context, entries: u64) -> (NatsSessionLog, ObserverCut) {
    let (metadata, log) = legacy_session(js, entries).await;
    let cut = cut_of(js, &log, &metadata).await;
    (log, cut)
}

/// Drain `read`, failing if it takes as long as a read times out: a read
/// with nothing left to deliver must end at once, not wait for a message.
async fn drained_promptly(read: ForwardRead) -> (Vec<(u64, SessionLogEntry)>, u64) {
    let mut read = read;
    let mut entries = Vec::new();
    tokio::time::timeout(READ_TIMEOUT / 2, async {
        while let Some(entry) = read.next().await.unwrap() {
            entries.push((entry.number, entry.entry));
        }
    })
    .await
    .expect("the read ends without waiting for a message");
    (entries, read.scanned_through())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_read_skips_deleted_early_records() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, log) = legacy_session(&js, 20).await;
    delete_sequences(&js, &log, &[1, 2, 3, 4, 5, 9]).await;
    let cut = cut_of(&js, &log, &metadata).await;

    let (read, scanned) = drained_promptly(cut.read_forward(0).await.unwrap()).await;

    let kept: Vec<u64> = (6..=20).filter(|number| *number != 9).collect();
    assert_eq!(numbers(&read), kept);
    assert_eq!(
        read,
        kept.iter()
            .map(|number| (*number, user(&number.to_string())))
            .collect::<Vec<_>>()
    );
    assert_eq!(scanned, 20);
}

/// Nothing live after `after` up to the cut: everything after it was
/// deleted, or what is left lies past the cut. The read ends at once and
/// reports the cut's bound as scanned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_read_after_the_last_live_record_ends_at_once() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, log) = legacy_session(&js, 20).await;
    delete_sequences(&js, &log, &[18, 19, 20]).await;
    let cut = cut_of(&js, &log, &metadata).await;
    assert_eq!(cut.upper_sequence(), 20);

    let (read, scanned) = drained_promptly(cut.read_forward(17).await.unwrap()).await;
    assert!(read.is_empty());
    assert_eq!(scanned, 20, "everything after the last live record");

    let (read, scanned) = drained_promptly(cut.read_forward(16).await.unwrap()).await;
    assert_eq!(numbers(&read), vec![17]);
    assert_eq!(scanned, 20, "the last live record, then the holes after it");

    log.append_event_async(&user("21")).await.unwrap();
    let (read, scanned) = drained_promptly(cut.read_forward(17).await.unwrap()).await;
    assert!(read.is_empty());
    assert_eq!(scanned, 20, "only records past the cut are left");

    let stream = stream_name_for_session(log.storage_key());
    consumers_gone(&js, &stream, "every read cleaned up").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_read_of_500_entries_makes_a_bounded_number_of_requests() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (_, _, cut) = cohort_cut(&js, 500).await;
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let routed = tap
        .routed_by(async {
            let read = drain(cut.read_forward(0).await?).await?;
            assert_eq!(numbers(&read), (1..=500).collect::<Vec<_>>());
            anyhow::Ok(())
        })
        .await;

    let requests: Vec<_> = routed
        .iter()
        .filter(|message| message.subject.starts_with("$JS.API."))
        .collect();
    let names: Vec<_> = requests
        .iter()
        .map(|message| message.subject.as_str())
        .collect();
    assert!(
        requests.len() <= 20,
        "{} requests: {names:?}",
        requests.len()
    );
    assert!(
        !requests.iter().any(|message| {
            message.subject.starts_with("$JS.API.STREAM.MSG.GET.")
                && String::from_utf8_lossy(&message.payload).contains("next_by_subj")
        }),
        "a per-entry walk: {names:?}"
    );
}

/// A broker, a cohort session of `entries` stored entries, and a forward
/// read of all of them, opened.
struct OpenRead {
    _server: NatsServerHandle,
    js: Context,
    location: CohortLocation,
    read: ForwardRead,
}

async fn open_cohort_read(entries: u64) -> Option<OpenRead> {
    let (server, js) = broker().await?;
    let (_, location, cut) = cohort_cut(&js, entries).await;
    let read = cut.read_forward(0).await.unwrap();
    Some(OpenRead {
        _server: server,
        js,
        location,
        read,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_forward_read_releases_its_consumer() {
    let Some(OpenRead {
        _server,
        js,
        location,
        mut read,
    }) = open_cohort_read(300).await
    else {
        return;
    };
    for number in 1..=3 {
        assert_eq!(read.next().await.unwrap().unwrap().number, number);
    }
    assert_eq!(consumers_on(&js, &location.stream).await, 1);

    drop(read);

    consumers_gone(
        &js,
        &location.stream,
        "the dropped read's consumer is still there",
    )
    .await;
}

/// A read that reaches the cut's bound deletes its consumer itself rather
/// than leaving it to time out, and hands out the last entry without
/// waiting for the delete.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_forward_read_deletes_its_consumer() {
    let Some(Tapped {
        _server,
        js,
        location,
        cut,
        mut tap,
    }) = tapped_cohort(5).await
    else {
        return;
    };

    let requests = tap
        .requests_of(async {
            let read = drain(cut.read_forward(0).await?).await?;
            assert_eq!(read.len(), 5);
            consumers_gone(&js, &location.stream, "the finished read's consumer").await;
            anyhow::Ok(())
        })
        .await;

    let deletes = requests
        .iter()
        .filter(|request| request.starts_with("CONSUMER.DELETE."))
        .count();
    assert_eq!(deletes, 1, "{requests:?}");
}

/// A load on a runtime dropped as soon as it returns can't leave its
/// consumer's delete to a background task: finishing the reading deletes
/// the consumer before it returns, and dropping it then sends no second
/// delete.
#[tokio::test]
async fn finishing_a_reading_deletes_its_consumer_before_returning() {
    use futures_util::TryStreamExt;
    let Some((server, js)) = broker().await else {
        return;
    };
    let (_, location) = session_with_entries(&js, 5).await;
    let stream = cohort::open_stream(&js, &location).await.unwrap();
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap
        .requests_of(async {
            let (mut reading, pending) = super::batch_consumer::open_consumer(
                js.clone(),
                &stream,
                super::batch_consumer::ConsumerRead {
                    stream_name: &location.stream,
                    filter_subject: location.entries_filter(),
                    start_sequence: 1,
                    bound: READ_TIMEOUT,
                },
            )
            .await?;
            assert_eq!(pending, 5);
            assert!(reading.take().await?.is_some());
            reading.finish().await;
            let names: Vec<String> = stream.consumer_names().try_collect().await?;
            assert!(names.is_empty(), "{names:?}");
            anyhow::Ok(())
        })
        .await;
    // A delete spawned when the finished reading was dropped is queued on
    // this single-threaded runtime ahead of the test, so it runs while this
    // round trip on the same connection waits and reaches the broker before
    // the tap's marker.
    let later = tap
        .requests_of(async { anyhow::Ok(js.query_account().await?) })
        .await;

    let deletes = |requests: &[String]| {
        requests
            .iter()
            .filter(|request| request.starts_with("CONSUMER.DELETE."))
            .count()
    };
    assert_eq!(deletes(&requests), 1, "{requests:?}");
    assert_eq!(deletes(&later), 0, "{later:?}");
}

/// Where a broker started by [`reading_with_held_deletes`] diverts every
/// consumer delete, to a subscriber that never answers.
const HELD: &str = "harnx.test.held-delete";

/// A broker on which every consumer delete goes unanswered, a subscription
/// to the deletes it holds, and a reading of a cohort session of 5 entries,
/// opened with `bound`.
async fn reading_with_held_deletes(
    bound: Duration,
) -> Option<(
    NatsServerHandle,
    async_nats::Subscriber,
    Box<super::batch_consumer::Reading>,
)> {
    let config = format!("mappings: {{ \"$JS.API.CONSUMER.DELETE.>\": \"{HELD}.>\" }}\n");
    let server = crate::nats_test_common::spawn_configured_nats_server(&config)
        .await
        .unwrap()?;
    let client = async_nats::connect(server.url()).await.unwrap();
    let js = jetstream::new(client.clone());
    let (_, location) = session_with_entries(&js, 5).await;
    let stream = cohort::open_stream(&js, &location).await.unwrap();
    let held = subscribe_registered(&client, &format!("{HELD}.>")).await;
    let (reading, _) = super::batch_consumer::open_consumer(
        js.clone(),
        &stream,
        super::batch_consumer::ConsumerRead {
            stream_name: &location.stream,
            filter_subject: location.entries_filter(),
            start_sequence: 1,
            bound,
        },
    )
    .await
    .unwrap();
    Some((server, held, reading))
}

/// A finish cancelled before the broker answers its delete, as a load
/// dropped by its caller's timeout would be, leaves the delete to the
/// dropped reading. The broker holds every delete here, so the second one
/// seen is the dropped reading's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_finish_leaves_the_delete_to_the_drop() {
    use futures_util::StreamExt;
    let Some((_server, mut held, reading)) = reading_with_held_deletes(READ_TIMEOUT).await else {
        return;
    };

    let first = tokio::select! {
        () = reading.finish() => panic!("the broker answered a held delete"),
        first = held.next() => first.expect("the subscription stays open"),
    };
    let second = tokio::time::timeout(READ_TIMEOUT, held.next())
        .await
        .expect("the dropped reading deletes its consumer")
        .expect("the subscription stays open");

    assert_eq!(second.subject, first.subject);
}

/// A load's finish gives up on a delete the broker never answers after the
/// load's short bound, and leaves the delete to the dropped reading too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_finish_leaves_the_delete_to_the_drop() {
    use futures_util::StreamExt;
    let bound = super::batch_consumer::LOAD_CONSUMER_TIMEOUT;
    let Some((_server, mut held, reading)) = reading_with_held_deletes(bound).await else {
        return;
    };
    let started = std::time::Instant::now();

    reading.finish().await;

    let took = started.elapsed();
    assert!(took < READ_TIMEOUT, "took {took:?}");
    let first = held.next().await.expect("the subscription stays open");
    let second = tokio::time::timeout(READ_TIMEOUT, held.next())
        .await
        .expect("the dropped reading deletes its consumer")
        .expect("the subscription stays open");
    assert_eq!(second.subject, first.subject);
}

/// Entries of several hundred KiB come a few to a pull, as many as fit the
/// byte cap, and one larger than the cap comes alone: the client never
/// holds more than the cap besides the entry it hands out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forward_read_of_large_entries_holds_one_capped_batch() {
    let Some(server) =
        crate::nats_test_common::spawn_configured_nats_server("max_payload: 4194304\n")
            .await
            .unwrap()
    else {
        return;
    };
    let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
    let (metadata, location) = session_with_entries(&js, 0).await;
    let kib = |size: usize| size * 1024;
    let sizes: Vec<usize> = (1..=24)
        .map(|number| match number {
            9 => kib(1536),
            10 => kib(1100),
            _ => kib(200 + 40 * (number % 7)),
        })
        .collect();
    let text = |number: usize| format!("{number:04}").repeat(sizes[number - 1] / 4);
    for number in 1..=sizes.len() {
        publish(&js, &location, number as u64, &text(number)).await;
    }
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let cut = cut_of(&js, &log, &metadata).await;
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let requests = tap
        .requests_of(async {
            let mut read = cut.read_forward(0).await?;
            let mut numbers = Vec::new();
            while let Some(entry) = read.next().await? {
                let (held_records, held_bytes) = read.held();
                assert!(
                    held_records < FORWARD_BATCH_MESSAGES.unsigned_abs() as usize,
                    "entry {}: {held_records} held",
                    entry.number
                );
                if entry.payload_bytes > FORWARD_BATCH_BYTES {
                    assert_eq!(held_bytes, 0, "entry {} came alone", entry.number);
                } else {
                    assert!(
                        held_bytes + entry.payload_bytes <= FORWARD_BATCH_BYTES,
                        "entry {}: {held_bytes} held besides it",
                        entry.number
                    );
                }
                assert_eq!(entry.entry, user(&text(entry.number as usize)));
                numbers.push(entry.number);
            }
            assert_eq!(numbers, (1..=sizes.len() as u64).collect::<Vec<_>>());
            anyhow::Ok(())
        })
        .await;

    let pulls = requests
        .iter()
        .filter(|request| request.starts_with("CONSUMER.MSG.NEXT."))
        .count();
    // About 6 MiB in pulls of at most 1 MiB, plus the refused pull and the
    // lone pull for the entry larger than the cap.
    assert!((10..=16).contains(&pulls), "{pulls} pulls: {requests:?}");
}

/// A poll that finds a few new entries reads them by number rather than
/// opening a consumer for them; a longer window still reads forward.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_of_three_cohort_entries_is_read_by_number() {
    let Some(Tapped {
        _server,
        location,
        cut,
        mut tap,
        ..
    }) = tapped_cohort(10).await
    else {
        return;
    };
    let entry_gets = |requests: &[String]| {
        let get = format!("STREAM.MSG.GET.{}", location.stream);
        requests.iter().filter(|request| **request == get).count()
    };
    let consumers = |requests: &[String]| {
        requests
            .iter()
            .filter(|request| request.starts_with("CONSUMER.CREATE."))
            .count()
    };

    let short = tap
        .requests_of(async {
            let window = cut.read_window(7).await?;
            assert_eq!(numbers(&window.entries), vec![8, 9, 10]);
            assert_eq!(window.scanned_through, Some(10));
            anyhow::Ok(())
        })
        .await;
    assert_eq!((entry_gets(&short), consumers(&short)), (3, 0), "{short:?}");

    let long = tap
        .requests_of(async {
            let window = cut.read_window(6).await?;
            assert_eq!(numbers(&window.entries), vec![7, 8, 9, 10]);
            anyhow::Ok(())
        })
        .await;
    assert_eq!((entry_gets(&long), consumers(&long)), (1, 1), "{long:?}");
}

/// Records deleted after the read's consumer was opened are holes like any
/// other: the broker has nothing more to deliver, and the read ends at the
/// cut instead of failing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_records_deleted_under_an_open_read_end_it_at_the_cut() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, cut) = legacy_cut(&js, 20).await;
    let read = cut.read_forward(16).await.unwrap();
    delete_sequences(&js, &log, &[17, 18, 19, 20]).await;

    let (read, scanned) = drained_promptly(read).await;

    assert!(read.is_empty(), "{read:?}");
    assert_eq!(scanned, 20);
    let stream = stream_name_for_session(log.storage_key());
    consumers_gone(&js, &stream, "the ended read cleaned up").await;
}

/// A legacy stream replaced under a cut is reported as changed after one
/// look at the stream and the record alone: a second lookup of the stream
/// could only time out and hide the loss already seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_legacy_stream_is_reported_from_the_first_lookup() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (log, cut) = legacy_cut(&js, 3).await;
    let stream = stream_name_for_session(log.storage_key());
    js.delete_stream(&stream).await.unwrap();
    log.append_event_async(&user("another stream"))
        .await
        .unwrap();
    let mut tap = ApiTap::start(server.url(), js.client()).await;

    let mut error = None;
    let requests = tap
        .requests_of(async {
            error = cut.read_forward(0).await.err();
            anyhow::Ok(())
        })
        .await;

    let error = error.expect("the pinned stream is gone");
    assert!(
        matches!(
            error.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::StreamChanged)
        ),
        "{error:#}"
    );
    let lookups = requests
        .iter()
        .filter(|request| **request == format!("STREAM.INFO.{stream}"))
        .count();
    assert_eq!(lookups, 1, "{requests:?}");
}

/// A cohort prefix purged under an open read fails it as a lost prefix,
/// which callers that retire cached state recognize.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_prefix_purged_under_an_open_read_fails_it_as_identity_loss() {
    let Some(OpenRead {
        _server,
        js,
        location,
        mut read,
    }) = open_cohort_read(10).await
    else {
        return;
    };
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .purge()
        .filter(location.entries_filter())
        .await
        .unwrap();

    let error = read.next().await.unwrap_err();

    assert!(error.is::<ObserverIdentityLost>(), "{error:#}");
    consumers_gone(&js, &location.stream, "the failed read cleaned up").await;
}

/// A `next()` cancelled while its pull is answered leaves that pull to the
/// next call, which hands out its entries before asking for more: the read
/// still holds no more than one capped batch, and yields every entry once,
/// in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_next_finishes_its_pull_before_sending_another() {
    use futures_util::FutureExt;
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (metadata, location) = session_with_entries(&js, 0).await;
    let text = |number: u64| format!("{number:04}").repeat(100 * 1024 / 4);
    for number in 1..=40 {
        publish(&js, &location, number, &text(number)).await;
    }
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let cut = cut_of(&js, &log, &metadata).await;

    // Polled once: the pull goes out, then the call is dropped while its
    // answers arrive. On a loaded machine the whole batch can arrive before
    // that one poll ends, which cancels nothing, so open the read again.
    let mut attempts = 0;
    let mut read = loop {
        attempts += 1;
        let mut read = cut.read_forward(0).await.unwrap();
        if read.next().now_or_never().is_none() {
            break read;
        }
        assert!(attempts < 20, "no poll left its pull unanswered");
    };
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut numbers = Vec::new();
    while let Some(entry) = read.next().await.unwrap() {
        let (_, held_bytes) = read.held();
        assert!(
            held_bytes + entry.payload_bytes <= FORWARD_BATCH_BYTES,
            "entry {}: {held_bytes} held besides it",
            entry.number
        );
        assert_eq!(entry.entry, user(&text(entry.number)));
        numbers.push(entry.number);
    }
    assert_eq!(numbers, (1..=40).collect::<Vec<_>>());
}

/// A read cancelled at any point while it opens its consumer leaves none
/// on the broker, so none waits out the inactivity threshold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_cancelled_while_opening_leave_no_consumer() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (_, location, cut) = cohort_cut(&js, 100).await;
    for delay in 0..20 {
        let opened = tokio::time::timeout(Duration::from_millis(delay), cut.read_forward(0)).await;
        drop(opened);
        for _ in 0..delay % 4 {
            tokio::task::yield_now().await;
        }
    }

    consumers_gone(&js, &location.stream, "every cancelled read cleaned up").await;
}
