use super::*;
use crate::nats_event_sink::{events_subject, AdvisoryEnvelope};
use crate::nats_lease::{NatsLeaseAcquireParams, NatsSessionLease};
use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_log::{log_ended, stream_name_for_session, subject_for_session};
use crate::nats_session_metadata::SessionMetadata;
use crate::session_log_layout::SessionLogLayout;
use futures_util::{FutureExt, TryStreamExt};
use harnx_core::event::{ContentBlock, ModelEvent};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

mod idle;

/// How long a test waits for the follower's next item.
const NEXT_WITHIN: Duration = Duration::from_secs(10);

/// A session with a record, holding entries "e1" to "e`entries`".
async fn session(
    js: &jetstream::Context,
    layout: SessionLogLayout,
    entries: u64,
) -> (NatsSessionLog, SessionMetadata) {
    let metadata = record(AGENT, &new_id(), layout);
    create_record(js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    for number in 1..=entries {
        append(&log, number).await;
    }
    (log, metadata)
}

/// A session of one entry, and a follower opened at its start.
async fn before_entry_1(
    js: &jetstream::Context,
    layout: SessionLogLayout,
) -> (NatsSessionLog, SessionMetadata, SessionFollower) {
    let (log, metadata) = session(js, layout, 1).await;
    let follower = open(&log, SessionPosition::default()).await.unwrap();
    (log, metadata, follower)
}

/// A session of one entry, and a follower that has returned it.
async fn after_entry_1(
    js: &jetstream::Context,
    layout: SessionLogLayout,
) -> (NatsSessionLog, SessionMetadata, SessionFollower) {
    let (log, metadata, mut follower) = before_entry_1(js, layout).await;
    assert_next(&mut follower, 1).await;
    (log, metadata, follower)
}

/// Take the session's lease, as the worker running it does.
async fn hold(log: &NatsSessionLog) -> NatsSessionLease {
    NatsSessionLease::acquire(NatsLeaseAcquireParams {
        jetstream: log.jetstream().clone(),
        session_id: log.storage_key(),
        worker_id: "worker".into(),
        generation: 1,
        config: Default::default(),
        session_metadata: None,
    })
    .await
    .unwrap()
    .expect("nobody else holds the session")
}

/// [`before_entry_1`] on a cohort session that a worker holds, so that
/// waiting for the follower's next item doesn't give `Idle`.
async fn held_before_entry_1(
    js: &jetstream::Context,
) -> (NatsSessionLog, NatsSessionLease, SessionFollower) {
    let (log, _, follower) = before_entry_1(js, SessionLogLayout::Cohort).await;
    let lease = hold(&log).await;
    (log, lease, follower)
}

/// [`held_before_entry_1`], with entry 1 returned.
async fn held_after_entry_1(
    js: &jetstream::Context,
) -> (NatsSessionLog, NatsSessionLease, SessionFollower) {
    let (log, lease, mut follower) = held_before_entry_1(js).await;
    assert_next(&mut follower, 1).await;
    (log, lease, follower)
}

/// Append entry `number`, "e`number`".
async fn append(log: &NatsSessionLog, number: u64) {
    let appended = log
        .append_event_async(&user(&format!("e{number}")))
        .await
        .unwrap();
    assert_eq!(appended, number);
}

async fn open(log: &NatsSessionLog, from: SessionPosition) -> Result<SessionFollower> {
    SessionFollower::open(log.jetstream().clone(), log.storage_key(), from).await
}

async fn next(follower: &mut SessionFollower) -> Result<FollowItem> {
    tokio::time::timeout(NEXT_WITHIN, follower.next())
        .await
        .expect("the follower answers in time")
}

/// The follower's next item is entry `number`, "e`number`", and its position
/// is there.
async fn assert_next(follower: &mut SessionFollower, number: u64) {
    assert_entry(next(follower).await.unwrap(), number);
    assert_eq!(follower.position().entry, number);
}

fn assert_entry(item: FollowItem, expected: u64) {
    match item {
        FollowItem::Entry { number, entry } => {
            assert_eq!((number, *entry), (expected, user(&format!("e{expected}"))));
        }
        other => panic!("expected entry {expected}, got {other:?}"),
    }
}

/// Publish to the session's live events, and wait until the client has sent
/// it.
async fn publish_live(log: &NatsSessionLog, payload: Vec<u8>) {
    let client = log.jetstream().client();
    client
        .publish(events_subject(log.storage_key()), payload.into())
        .await
        .unwrap();
    client.flush().await.unwrap();
}

/// Publish "c`after`", text generated after entry `after`.
async fn publish_chunk(log: &NatsSessionLog, after: u64) {
    publish_numbered_chunk(log, after, after).await;
}

/// Publish "c`number`", text generated after entry `after`.
async fn publish_numbered_chunk(log: &NatsSessionLog, after: u64, number: u64) {
    let blocks = vec![ContentBlock::Text(format!("c{number}"))];
    let event = AgentEvent::Model(ModelEvent::MessageChunk { blocks });
    let envelope = AdvisoryEnvelope::new(after, event);
    publish_live(log, envelope.to_bytes().unwrap()).await;
}

/// The number in a chunk's text: for a [`publish_chunk`] event, the entry it
/// came after.
fn chunk_number(event: &AgentEvent) -> u64 {
    let AgentEvent::Model(ModelEvent::MessageChunk { blocks }) = event else {
        panic!("not a chunk: {event:?}");
    };
    let [ContentBlock::Text(text)] = blocks.as_slice() else {
        panic!("not one block of text: {blocks:?}");
    };
    text.strip_prefix('c').unwrap().parse().unwrap()
}

/// The follower's next item is the chunk that came after entry `after`.
async fn assert_next_chunk(follower: &mut SessionFollower, after: u64) {
    match next(follower).await.unwrap() {
        FollowItem::Live(event) => assert_eq!(chunk_number(&event), after),
        other => panic!("expected the chunk after entry {after}, got {other:?}"),
    }
}

/// Why opening failed, which must be because the log ended.
fn ended_by(answer: Result<SessionFollower>) -> LogEnded {
    let Err(error) = answer else {
        panic!("a follower opened on a log that ended");
    };
    error
        .downcast_ref::<LogEndedError>()
        .unwrap_or_else(|| panic!("not a typed end of the log: {error:#}"))
        .ended
}

/// Where the only consumer on `stream` delivers.
async fn deliver_subject(js: &jetstream::Context, stream: &str) -> String {
    let stream = js.get_stream(stream).await.unwrap();
    let consumers: Vec<jetstream::consumer::Info> = stream.consumers().try_collect().await.unwrap();
    let [consumer] = consumers.as_slice() else {
        panic!("expected one consumer, found {}", consumers.len());
    };
    consumer.config.deliver_subject.clone().unwrap()
}

/// Make the follower's consumer answer with an error, so the follower has to
/// open its log again: a message that JetStream didn't send.
async fn break_consumer(js: &jetstream::Context, stream: &str) {
    let inbox = deliver_subject(js, stream).await;
    let client = js.client();
    client.publish(inbox, "junk".into()).await.unwrap();
    client.flush().await.unwrap();
}

/// Tell the follower's consumer that 9 messages were delivered to it, as the
/// server's next heartbeat does after some were lost. The client library can't
/// send a message with a status, so this speaks the protocol itself.
async fn report_lost_messages(url: &str, js: &jetstream::Context, stream: &str) {
    let inbox = deliver_subject(js, stream).await;
    let headers = "NATS/1.0 100 Idle Heartbeat\r\nNats-Last-Consumer: 9\r\n\r\n";
    let length = headers.len();
    let address = url.trim_start_matches("nats://");
    let mut connection = BufReader::new(TcpStream::connect(address).await.unwrap());
    let sent = format!(
        "CONNECT {{\"verbose\":false,\"headers\":true}}\r\n\
         HPUB {inbox} {length} {length}\r\n{headers}\r\nPING\r\n"
    );
    connection.write_all(sent.as_bytes()).await.unwrap();
    // The server answers the ping once it has routed the message.
    let mut line = String::new();
    while line != "PONG\r\n" {
        line.clear();
        assert_ne!(connection.read_line(&mut line).await.unwrap(), 0);
        assert!(!line.starts_with("-ERR"), "{line}");
    }
}

#[test]
fn a_position_round_trips_through_json() {
    let position = SessionPosition {
        entry: 7,
        log: Some(FollowedLog::Cohort {
            incarnation: "ab".into(),
        }),
    };
    let json = serde_json::to_value(&position).unwrap();
    assert_eq!(
        json,
        json!({"entry": 7, "log": {"layout": "cohort", "incarnation": "ab"}})
    );
    assert_eq!(
        serde_json::from_value::<SessionPosition>(json).unwrap(),
        position
    );
}

async fn starts_after_the_saved_position(layout: SessionLogLayout) {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _) = session(&js, layout, 3).await;
    let mut follower = open(&log, SessionPosition::default()).await.unwrap();
    let opened = follower.position();
    assert_eq!(opened.entry, 0);
    assert!(opened.log.is_some(), "the log is known once it is open");
    assert_next(&mut follower, 1).await;
    assert_next(&mut follower, 2).await;
    let saved = follower.position();
    assert_eq!(saved.log, opened.log);
    drop(follower);

    let mut follower = open(&log, saved).await.unwrap();
    assert_next(&mut follower, 3).await;
    append(&log, 4).await;
    assert_next(&mut follower, 4).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_starts_after_the_saved_position() {
    starts_after_the_saved_position(SessionLogLayout::Cohort).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_follows_a_session_with_its_own_stream() {
    starts_after_the_saved_position(SessionLogLayout::Legacy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undecodable_entry_is_skipped() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _) = session(&js, SessionLogLayout::Legacy, 1).await;
    js.publish(subject_for_session(log.storage_key()), "not json".into())
        .await
        .unwrap()
        .await
        .unwrap();
    append(&log, 3).await;
    let mut follower = open(&log, SessionPosition::default()).await.unwrap();
    assert_next(&mut follower, 1).await;
    assert_next(&mut follower, 3).await;
}

/// A cohort session of two entries, and the position a follower that read
/// both left behind.
async fn followed_to_the_end(
    js: &jetstream::Context,
) -> (NatsSessionLog, SessionMetadata, SessionPosition) {
    let (log, metadata) = session(js, SessionLogLayout::Cohort, 2).await;
    let mut follower = open(&log, SessionPosition::default()).await.unwrap();
    assert_next(&mut follower, 1).await;
    assert_next(&mut follower, 2).await;
    let saved = follower.position();
    (log, metadata, saved)
}

/// Its entry could be from a log the session no longer has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_position_past_entry_0_without_its_log_is_refused() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _) = session(&js, SessionLogLayout::Cohort, 2).await;
    let from = SessionPosition {
        entry: 1,
        log: None,
    };
    let Err(error) = open(&log, from).await else {
        panic!("it was accepted");
    };
    assert!(format!("{error:#}").contains("doesn't name"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_position_from_a_deleted_incarnation_is_refused() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, saved) = followed_to_the_end(&js).await;
    let new = another_incarnation(&location_in(&metadata));
    re_create_at(&js, &metadata, &new).await;
    store_entries(&js, &new, 1, 3).await;
    assert_eq!(ended_by(open(&log, saved).await), LogEnded::CreatedAgain);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_last_entry_tells_whether_a_position_is_behind() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, saved) = followed_to_the_end(&js).await;
    let followed = saved.log.unwrap();
    let last = async || last_entry(&js, log.storage_key(), &followed).await;
    assert_eq!(last().await.unwrap(), saved.entry);
    append(&log, 3).await;
    assert_eq!(last().await.unwrap(), 3);

    let new = another_incarnation(&location_in(&metadata));
    re_create_at(&js, &metadata, &new).await;
    let error = last().await.unwrap_err();
    assert!(error.is::<LogEndedError>(), "{error:#}");
}

/// Delete the session as the deletion cascade does: close its location, then
/// purge the entries and the record.
async fn delete(js: &jetstream::Context, metadata: &SessionMetadata) {
    let mut closed = location_in(metadata);
    closed.closed = true;
    put_record(js, &with_location(metadata, &closed)).await;
    purge(js, &closed).await;
    purge_record(js, &metadata.storage_key()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_session_is_refused() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, saved) = followed_to_the_end(&js).await;
    delete(&js, &metadata).await;
    assert_eq!(ended_by(open(&log, saved).await), LogEnded::Deleted);
}

/// A cohort session of one entry, and a follower that has returned it and
/// finds its consumer broken when it is next polled.
async fn about_to_reopen(
    js: &jetstream::Context,
) -> (NatsSessionLog, SessionMetadata, SessionFollower) {
    let (log, metadata, follower) = after_entry_1(js, SessionLogLayout::Cohort).await;
    break_consumer(js, &location_in(&metadata).stream).await;
    (log, metadata, follower)
}

/// The follower's next item, for a caller that drops every `next()` after a
/// single poll.
async fn next_by_single_polls(follower: &mut SessionFollower) -> Result<FollowItem> {
    tokio::time::timeout(NEXT_WITHIN, async {
        loop {
            if let Some(item) = follower.next().now_or_never() {
                return item;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the follower answers across dropped calls")
}

/// A caller that gives each `next()` a single poll never lets a request
/// finish inside one call, so it gets past a reopen only when the reopen
/// carries on from call to call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_next_does_not_restart_a_reopen() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _, mut follower) = about_to_reopen(&js).await;
    append(&log, 2).await;

    assert_entry(next_by_single_polls(&mut follower).await.unwrap(), 2);
}

/// A gap in what the consumer delivers makes async-nats create it again, and
/// from the log's first entry when the follower has received none yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaying_consumer_does_not_repeat_entries() {
    let Some((server, js)) = broker().await else {
        return;
    };
    let (log, _) = session(&js, SessionLogLayout::Legacy, 2).await;
    let from = SessionPosition {
        entry: 2,
        log: Some(FollowedLog::Legacy),
    };
    let mut follower = open(&log, from).await.unwrap();
    let stream = stream_name_for_session(log.storage_key());
    report_lost_messages(server.url(), &js, &stream).await;
    append(&log, 3).await;
    assert_next(&mut follower, 3).await;
}

/// A session of one entry, and a follower that has returned it and finds its
/// consumer broken when it is next polled. The session's own stream is gone,
/// so every reopening fails. A worker holds the session, so the idle check
/// doesn't look for the stream.
async fn unable_to_reopen(
    js: &jetstream::Context,
) -> (NatsSessionLog, NatsSessionLease, SessionFollower) {
    let (log, _, follower) = after_entry_1(js, SessionLogLayout::Legacy).await;
    let lease = hold(&log).await;
    let stream = stream_name_for_session(log.storage_key());
    break_consumer(js, &stream).await;
    js.delete_stream(&stream).await.unwrap();
    (log, lease, follower)
}

/// Reopening is retried for a while, then the reason is returned, and a
/// later call tries again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_that_stays_unavailable_is_an_error() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = unable_to_reopen(&js).await;

    let started = tokio::time::Instant::now();
    // All the reopen delays together take 5 s, and each attempt adds to that.
    let error = tokio::time::timeout(Duration::from_secs(60), follower.next())
        .await
        .expect("the follower gives up in time")
        .unwrap_err();
    assert!(!log_ended(&error), "{error:#}");
    assert!(
        format!("{error:#}").contains(log.storage_key()),
        "{error:#}"
    );
    assert!(started.elapsed() >= REOPEN_DELAY * MAX_REOPEN_FAILURES);

    // A stream of its own is the same log to the follower, whoever made it.
    append(&log, 1).await;
    append(&log, 2).await;
    assert_next(&mut follower, 2).await;
}

/// A deleted session is reported at the first reopen, not retried.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reopen_reports_a_deleted_session_at_once() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, mut follower) = about_to_reopen(&js).await;
    // Held, so that only the reopen can notice the deletion.
    let _lease = hold(&log).await;
    delete(&js, &metadata).await;

    let error = next(&mut follower).await.unwrap_err();
    assert!(log_ended(&error), "{error:#}");
    assert_eq!(follower.reopen_failures, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_text_follows_the_entry_it_came_after() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_before_entry_1(&js).await;
    publish_chunk(&log, 1).await;
    assert_next(&mut follower, 1).await;
    assert_next_chunk(&mut follower, 1).await;
    assert_eq!(follower.position().entry, 1);
}

/// Call `next()` until the follower holds an event whose entry it hasn't
/// returned. Nothing may be returned before that.
async fn hold_the_next_event(follower: &mut SessionFollower) {
    tokio::time::timeout(NEXT_WITHIN, async {
        while follower.live.held.is_none() {
            let early = tokio::time::timeout(Duration::from_millis(10), follower.next()).await;
            assert!(early.is_err(), "returned before its entry: {early:?}");
        }
    })
    .await
    .expect("the event arrives");
}

/// Entries that are both in the log by then don't overtake it either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_event_waits_for_its_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_after_entry_1(&js).await;
    publish_chunk(&log, 2).await;
    hold_the_next_event(&mut follower).await;
    append(&log, 2).await;
    append(&log, 3).await;
    assert_next(&mut follower, 2).await;
    assert_next_chunk(&mut follower, 2).await;
    assert_next(&mut follower, 3).await;
}

/// Append `second` to a session whose follower has returned entry 1. Once
/// that is returned too, text from before it is dropped and text from after
/// it is not.
async fn covers_earlier_live_text(second: SessionLogEntry) {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_after_entry_1(&js).await;
    log.append_event_async(&second).await.unwrap();
    match next(&mut follower).await.unwrap() {
        FollowItem::Entry { number: 2, entry } => assert_eq!(*entry, second),
        other => panic!("expected entry 2, got {other:?}"),
    }
    publish_chunk(&log, 1).await;
    publish_chunk(&log, 2).await;
    assert_next_chunk(&mut follower, 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_text_a_later_entry_covers_is_dropped() {
    covers_earlier_live_text(user("e2")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_text_from_before_a_cancel_is_dropped() {
    let cancel = SessionLogEntry::cancel_request("cancel".into(), "test".into());
    covers_earlier_live_text(cancel).await;
}

/// The last chunk [`dropping_next_loses_nothing`] publishes, and its entry.
const LAST: u64 = 20;

/// Append entries 2 to [`LAST`], each followed by a chunk. The pauses outlast
/// the reader's timeout, so it drops calls while it waits.
async fn write_entries_and_chunks(log: NatsSessionLog) {
    for number in 2..=LAST {
        append(&log, number).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        publish_chunk(&log, number).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Read with calls dropped after 5 ms until the last chunk arrives. Returns
/// the entries, the chunks, and how many calls were dropped.
async fn read_dropping_calls(follower: &mut SessionFollower) -> (Vec<u64>, Vec<u64>, usize) {
    let (mut entries, mut chunks, mut dropped) = (Vec::new(), Vec::new(), 0);
    while chunks.last() != Some(&LAST) {
        match tokio::time::timeout(Duration::from_millis(5), follower.next()).await {
            Err(_) => dropped += 1,
            Ok(item) => match item.unwrap() {
                FollowItem::Entry { number, .. } => entries.push(number),
                FollowItem::Live(event) => {
                    let after = chunk_number(&event);
                    assert_eq!(entries.last(), Some(&after), "a chunk out of place");
                    chunks.push(after);
                }
                FollowItem::Idle => panic!("a held session is not idle"),
            },
        }
    }
    (entries, chunks, dropped)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_next_loses_nothing() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_before_entry_1(&js).await;
    let writer = tokio::spawn(write_entries_and_chunks(log));
    let read = tokio::time::timeout(Duration::from_secs(30), read_dropping_calls(&mut follower));
    let (entries, chunks, dropped) = read.await.expect("the last chunk arrives");
    writer.await.unwrap();

    assert_eq!(entries, (1..=LAST).collect::<Vec<_>>());
    assert!(chunks.is_sorted_by(|a, b| a < b), "repeated: {chunks:?}");
    assert!(dropped > 0, "no call was dropped");
}

/// These chunks all follow the entry returned last, so none may be dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_next_loses_no_live_event() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_after_entry_1(&js).await;
    for number in 1..=LAST {
        publish_numbered_chunk(&log, 1, number).await;
    }
    for number in 1..=LAST {
        match next_by_single_polls(&mut follower).await.unwrap() {
            FollowItem::Live(event) => assert_eq!(chunk_number(&event), number),
            other => panic!("expected chunk {number}, got {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_text_arrives_while_the_log_is_reopened() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = unable_to_reopen(&js).await;
    publish_chunk(&log, 1).await;
    assert_next_chunk(&mut follower, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_undecodable_live_event_is_skipped() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_after_entry_1(&js).await;
    publish_live(&log, b"not json".to_vec()).await;
    publish_chunk(&log, 1).await;
    assert_next_chunk(&mut follower, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entries_continue_after_the_live_events_end() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, _lease, mut follower) = held_after_entry_1(&js).await;
    let subscriber = follower.live.subscriber.as_mut().unwrap();
    subscriber.unsubscribe().await.unwrap();
    let waiting = tokio::time::timeout(Duration::from_millis(50), follower.next()).await;
    assert!(waiting.is_err(), "nothing to return yet: {waiting:?}");
    assert!(follower.live.subscriber.is_none(), "an ended one is polled");
    append(&log, 2).await;
    assert_next(&mut follower, 2).await;
}
