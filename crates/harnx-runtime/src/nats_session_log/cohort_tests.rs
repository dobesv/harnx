use super::cohort_test_support::*;
use super::fenced_tests::{cancel_after_the_tail_conflicts, user};
use super::follow_tests::{next_entry, NOTHING_WITHIN};
use super::location::{resolve, Freshness, LogLocation};
use super::*;
use crate::cohort_stream_orphans::{mapped_stream, Unmapped};
use crate::nats_session_metadata::{metadata_key, SessionMetadataStore};
use crate::session_log_layout::{CohortLocation, CohortStream, SessionLogLayout};
use async_nats::jetstream::context::CreateStreamErrorKind;
use async_nats::jetstream::stream::DeleteMessageErrorKind;
use async_nats::jetstream::{Context, ErrorCode};
use futures_util::TryStreamExt;

/// The newest message under the location's prefix, read straight from the
/// broker; `None` when the prefix or the stream is empty or missing.
async fn raw_tail(js: &Context, location: &CohortLocation) -> Option<StreamMessage> {
    let stream = js.get_stream(&location.stream).await.ok()?;
    match stream
        .get_last_raw_message_by_subject(&location.entries_filter())
        .await
    {
        Ok(message) => Some(message),
        Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => None,
        Err(error) => panic!("tail read failed: {error:?}"),
    }
}

async fn stream_messages(js: &Context, location: &CohortLocation) -> u64 {
    let mut stream = js.get_stream(&location.stream).await.unwrap();
    stream.info().await.unwrap().state.messages
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entries_number_from_one() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    for (expected, text) in [(1, "one"), (2, "two"), (3, "three")] {
        assert_eq!(log.append_event_async(&user(text)).await.unwrap(), expected);
    }
    let (number, last) = log.last_entry_async().await.unwrap().unwrap();
    assert_eq!((number, last), (3, user("three")));

    let date = metadata.created_at.format("%Y%m%d");
    js.get_stream(format!("SESSIONS_{date}_agent__a"))
        .await
        .expect("the cohort stream holds the log");
    let legacy = js
        .get_stream(stream_name_for_session(log.storage_key()))
        .await;
    assert!(
        legacy.is_err(),
        "a cohort session must not get its own stream"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fenced_append_reports_the_cancel_that_moved_the_tail() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    cancel_after_the_tail_conflicts(&log).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sessions_sharing_a_stream_do_not_conflict() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_sessions(&js).await;
    assert_eq!(a.append_event_async(&user("a1")).await.unwrap(), 1);
    assert_eq!(b.append_event_async(&user("b1")).await.unwrap(), 1);
    assert_eq!(b.append_event_async(&user("b2")).await.unwrap(), 2);
    assert_eq!(
        location_of(&js, &a).await.stream,
        location_of(&js, &b).await.stream
    );

    match a.append_fenced(&user("a2"), 1, "a-2").await.unwrap() {
        FencedAppend::Appended(number) => assert_eq!(number, 2),
        FencedAppend::Conflict { entries } => {
            panic!("another session's entries moved this tail: {entries:?}")
        }
    }
    assert_eq!(a.last_entry_async().await.unwrap().unwrap().0, 2);
    assert_eq!(b.last_entry_async().await.unwrap().unwrap().0, 2);
    let shared = location_of(&js, &a).await;
    assert_eq!(stream_messages(&js, &shared).await, 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_writers_to_one_session_produce_dense_numbers() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    let writers: Vec<_> = (0..8)
        .map(|writer| {
            let log = log.clone();
            tokio::spawn(async move {
                let mut numbers = Vec::new();
                for i in 0..5 {
                    let entry = user(&format!("{writer}-{i}"));
                    numbers.push(log.append_event_async(&entry).await.unwrap());
                }
                numbers
            })
        })
        .collect();
    let mut numbers = Vec::new();
    for writer in writers {
        numbers.extend(writer.await.unwrap());
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=40).collect::<Vec<u64>>());
    let location = location_of(&js, &log).await;
    let tail = raw_tail(&js, &location).await.expect("the log has a tail");
    assert_eq!(tail.subject.as_str(), location.entry_subject(40));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_expected_tail_ahead_of_the_log_conflicts() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    match log.append_fenced(&user("x"), 5, "m-5").await.unwrap() {
        FencedAppend::Conflict { entries } => assert!(entries.is_empty(), "{entries:?}"),
        FencedAppend::Appended(number) => panic!("append past a missing tail landed as {number}"),
    }
    let location = location_of(&js, &log).await;
    assert!(raw_tail(&js, &location).await.is_none());
}

/// A handle holding entry 1's position publishes without reading the tail.
/// Its prefix was emptied behind a record that still names it, so the
/// refused publish re-reads the record, finds the same location and answers
/// a conflict.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_position_on_a_purged_prefix_conflicts() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    assert_eq!(log.append_event_async(&user("1")).await.unwrap(), 1);
    let location = location_of(&js, &log).await;
    purge(&js, &location).await;
    match log.append_fenced(&user("2"), 1, "m-2").await.unwrap() {
        FencedAppend::Conflict { entries } => assert!(entries.is_empty(), "{entries:?}"),
        FencedAppend::Appended(number) => panic!("append after a purged entry landed as {number}"),
    }
    assert!(raw_tail(&js, &location).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expected_sequence_append_errors_with_a_sequence_conflict() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    log.append_event_async(&user("one")).await.unwrap();
    log.append_event_async(&user("two")).await.unwrap();
    let error = log
        .append_event_with_expected_last_sequence_async(&user("late"), 1)
        .await
        .unwrap_err();
    assert!(is_sequence_conflict(&error), "{error:?}");
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retrying_with_the_same_id_stores_one_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    let first = log
        .append_event_with_message_id_async(&user("e"), "m")
        .await
        .unwrap();
    let second = log
        .append_event_with_message_id_async(&user("e"), "m")
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(log.last_entry_async().await.unwrap().unwrap().0, first);
    assert_eq!(stream_messages(&js, &location_of(&js, &log).await).await, 1);
}

/// A writer that lost the ack of a fenced append repeats it with the same
/// expected tail and id. A single-replica stream refuses the repeat, so the
/// writer has to recognise the entry it already stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repeating_a_fenced_append_with_the_same_id_returns_the_stored_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = cohort_log(&js, AGENT, &id).await;
    let tail = log.append_event_async(&user("go")).await.unwrap();
    // A second writer has read the tail, so it holds entry 1's stream
    // sequence and publishes without reading the tail again.
    let retrying = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(retrying.last_entry_async().await.unwrap().unwrap().0, tail);

    let mut answers = Vec::new();
    for writer in [&log, &log, &retrying] {
        match writer.append_fenced(&user("x"), tail, "m").await.unwrap() {
            FencedAppend::Appended(number) => answers.push(number),
            FencedAppend::Conflict { entries } => panic!("repeat conflicted: {entries:?}"),
        }
    }
    assert_eq!(answers, [2, 2, 2]);
    assert_eq!(stream_messages(&js, &location_of(&js, &log).await).await, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recreated_session_restarts_at_one_and_is_not_deduplicated() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = cohort_log(&js, AGENT, &id).await;
    assert_eq!(
        log.append_event_with_message_id_async(&user("before"), "prompt-stop:1")
            .await
            .unwrap(),
        1
    );
    let deleted = location_of(&js, &log).await;

    // Delete the session the way the cascade does, then create it again.
    purge(&js, &deleted).await;
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    store
        .kv_store()
        .delete(metadata_key(log.storage_key()))
        .await
        .unwrap();
    create_record(&js, &record(AGENT, &id, SessionLogLayout::Cohort)).await;

    let again = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(
        again
            .append_event_with_message_id_async(&user("after"), "prompt-stop:1")
            .await
            .unwrap(),
        1
    );
    let recreated = location_of(&js, &again).await;
    assert_ne!(recreated.incarnation, deleted.incarnation);
    let stored = raw_tail(&js, &recreated)
        .await
        .expect("the entry is stored");
    assert_eq!(stored.subject.as_str(), recreated.entry_subject(1));
    assert_eq!(deserialize_entry(&stored.payload).unwrap(), user("after"));
}

/// A cohort log exists once its record names an open location, so a handle
/// that only opens logs writes its first entry; it needs only the shared
/// stream, which here another session of the agent made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_existing_handle_writes_a_first_entry_into_an_existing_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (first, other) = two_sessions(&js).await;
    let log = NatsSessionLog::new(js.clone(), first.storage_key());
    let error = log.append_event_async(&user("x")).await.unwrap_err();
    assert!(is_stream_not_found(&error), "{error:?}");
    assert!(raw_tail(&js, &location_of(&js, &log).await).await.is_none());

    other.append_event_async(&user("other")).await.unwrap();
    assert_eq!(log.append_event_async(&user("x")).await.unwrap(), 1);
}

/// A session deleted without being created again: its prefix is purged and
/// its record removed. A handle that only opens logs, appending after an
/// entry the cached location no longer holds, re-reads the record and finds
/// none. This process knew the session as cohort, so the append fails as
/// deleted, and no stream is made for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fenced_append_to_a_deleted_session_fails_as_deleted() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let writer = cohort_log(&js, AGENT, &new_id()).await;
    assert_eq!(writer.append_event_async(&user("1")).await.unwrap(), 1);
    let key = writer.storage_key().to_owned();
    purge(&js, &location_of(&js, &writer).await).await;
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    store.kv_store().delete(metadata_key(&key)).await.unwrap();

    let log = NatsSessionLog::new(js.clone(), &key);
    let error = match log.append_fenced(&user("2"), 1, "m-2").await {
        Ok(FencedAppend::Appended(number)) => {
            panic!("append to a deleted session landed as {number}")
        }
        Ok(FencedAppend::Conflict { entries }) => {
            panic!("append to a deleted session conflicted: {entries:?}")
        }
        Err(error) => error,
    };
    assert!(log_ended(&error), "{error:?}");
    assert!(js.get_stream(stream_name_for_session(&key)).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_location_refuses_appends() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let mut location = location_in(&metadata);
    location.closed = true;
    put_record(&js, &with_location(&metadata, &location)).await;

    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    let error = log.append_event_async(&user("x")).await.unwrap_err();
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");
    assert!(log.append_fenced(&user("x"), 0, "m").await.is_err());
    assert!(raw_tail(&js, &location).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_location_is_refreshed_before_a_first_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let key = metadata.storage_key();
    let a = location_in(&metadata);
    assert_eq!(
        resolve(&js, &key, Freshness::Fresh).await.unwrap(),
        LogLocation::Cohort(a.clone())
    );

    let b = CohortLocation::mint(
        Some(AGENT),
        &key,
        metadata.created_at - chrono::Duration::days(1),
    )
    .unwrap();
    put_record(&js, &with_location(&metadata, &b)).await;
    assert_eq!(
        resolve(&js, &key, Freshness::Cached).await.unwrap(),
        LogLocation::Cohort(a.clone()),
        "the cache still answers with the old location"
    );

    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(log.append_event_async(&user("first")).await.unwrap(), 1);
    let stored = raw_tail(&js, &b).await.expect("the entry is under B");
    assert_eq!(stored.subject.as_str(), b.entry_subject(1));
    assert!(raw_tail(&js, &a).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_session_is_untouched() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    create_record(&js, &record(AGENT, &id, SessionLogLayout::Legacy)).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(log.append_event_async(&user("x")).await.unwrap(), 1);
    js.get_stream(stream_name_for_session(log.storage_key()))
        .await
        .expect("a legacy session keeps its own stream");
    let names: Vec<String> = js.stream_names().try_collect().await.unwrap();
    assert!(
        !names.iter().any(|name| name.starts_with("SESSIONS_")),
        "{names:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fenced_append_after_zero_on_a_non_empty_log_conflicts() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let writer = cohort_log(&js, AGENT, &id).await;
    assert_eq!(writer.append_event_async(&user("first")).await.unwrap(), 1);
    // An open-existing handle must see the conflict too, not "no transcript".
    let reader = NatsSessionLog::for_agent(js.clone(), AGENT, &id);
    for log in [&reader, &writer] {
        match log.append_fenced(&user("late"), 0, "m-0").await.unwrap() {
            FencedAppend::Conflict { entries } => {
                assert_eq!(entries, [(1, user("first"))]);
            }
            FencedAppend::Appended(number) => panic!("append after 0 landed as {number}"),
        }
    }
    assert_eq!(
        stream_messages(&js, &location_of(&js, &writer).await).await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cached_closed_location_is_refreshed_before_refusing() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let deleted = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &deleted).await;
    let key = deleted.storage_key();
    let mut closed = location_in(&deleted);
    closed.closed = true;
    put_record(&js, &with_location(&deleted, &closed)).await;
    assert_eq!(
        resolve(&js, &key, Freshness::Fresh).await.unwrap(),
        LogLocation::Cohort(closed)
    );

    // The session is created again; this process still caches the closed record.
    let recreated = record(AGENT, &id, SessionLogLayout::Cohort);
    put_record(&js, &recreated).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(log.append_event_async(&user("after")).await.unwrap(), 1);
    let open = location_in(&recreated);
    let stored = raw_tail(&js, &open).await.expect("the entry is stored");
    assert_eq!(stored.subject.as_str(), open.entry_subject(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_location_is_refreshed_before_reporting_an_empty_tail() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let key = metadata.storage_key();
    let a = location_in(&metadata);
    assert_eq!(
        resolve(&js, &key, Freshness::Fresh).await.unwrap(),
        LogLocation::Cohort(a.clone())
    );

    // Move the session to B and give it an entry there, without touching
    // this process's cached answer.
    move_to_another_day(&js, &metadata, &[user("in b")]).await;
    assert_eq!(
        resolve(&js, &key, Freshness::Cached).await.unwrap(),
        LogLocation::Cohort(a),
        "the cache still answers with the old location"
    );

    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id);
    assert_eq!(
        log.last_entry_async().await.unwrap(),
        Some((1, user("in b")))
    );
}

/// A session deleted and created again on the same day writes under a new
/// prefix. Its old prefix is not purged here, as when a deletion stopped
/// short of the purge, so its entries share the stream with the new log's,
/// and a read, a tail number and a history page of the new log see none of
/// them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_incarnations_of_a_session_do_not_see_each_other() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let first = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    for text in ["old 1", "old 2", "old 3"] {
        first.append_event_async(&user(text)).await.unwrap();
    }
    let old = location_in(&metadata);
    let new = another_incarnation(&old);
    put_record(&js, &with_location(&metadata, &new)).await;
    super::location::forget(&metadata.storage_key());

    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    assert_eq!(log.append_event_async(&user("new 1")).await.unwrap(), 1);
    assert_eq!(location_of(&js, &log).await, new);
    assert_eq!(
        log.load_events_async().await.unwrap(),
        vec![(1, user("new 1"))]
    );
    assert_eq!(log.tail_number_async().await.unwrap(), 1);
    let page = log.load_window_async(None, None).await.unwrap();
    assert_eq!(page.entries, vec![(1, user("new 1"))]);
    assert_eq!(log.load_entry_async(2).await.unwrap(), None);
    let mut follower = log.follow_after(&js.client(), 0, None).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (1, user("new 1")));
    let next = tokio::time::timeout(NOTHING_WITHIN, follower.next()).await;
    assert!(
        next.is_err(),
        "the follower delivered past the new log's entry: {:?}",
        next.map(|answer| answer.map(|entry| entry.map(|followed| followed.number)))
    );

    let old_tail = raw_tail(&js, &old)
        .await
        .expect("the old prefix keeps its entries");
    assert_eq!(old_tail.subject.as_str(), old.entry_subject(3));
    assert_eq!(stream_messages(&js, &old).await, 4);
}

/// The stream's subject filter has a token for the incarnation, so a
/// publish to a subject of the shape the prefix had before it carried one
/// finds no stream and stores nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subject_of_the_old_shape_matches_no_cohort_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 1).await;
    let before = stream_messages(&js, &location).await;

    let session = location
        .prefix
        .strip_suffix(&format!(".{}", location.incarnation))
        .expect("the prefix ends in the incarnation");
    let error = js
        .publish(format!("{session}.1"), Bytes::from_static(b"x"))
        .await
        .unwrap()
        .await
        .expect_err("no stream covers a subject of the old shape");
    assert_eq!(
        error.kind(),
        async_nats::jetstream::context::PublishErrorKind::StreamNotFound,
        "{error:?}"
    );
    assert_eq!(stream_messages(&js, &location).await, before);
}

/// On a replicated stream a writer that loses a race can be refused with
/// either "wrong last sequence" code. Neither may reach the caller: an
/// unfenced append retries until it lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writers_on_a_replicated_stream_produce_dense_numbers() {
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await.unwrap() else {
        return;
    };
    let js = jetstream::new(async_nats::connect(cluster[0].url()).await.unwrap());
    let id = new_id();
    create_record(&js, &record(AGENT, &id, SessionLogLayout::Cohort)).await;
    // Entry 1 creates the stream. Until every server has learned of a new
    // stream, a publish through one that hasn't finds no stream; this test is
    // about the races after that.
    let first = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(cluster.len());
    assert_eq!(first.append_event_async(&user("first")).await.unwrap(), 1);
    const WRITERS: usize = 8;
    const APPENDS: u64 = 10;
    let mut writers = Vec::with_capacity(WRITERS);
    for (writer, server) in cluster.iter().cycle().take(WRITERS).enumerate() {
        let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
        let log = NatsSessionLog::for_agent(js, AGENT, &id).with_replicas(cluster.len());
        writers.push(tokio::spawn(async move {
            let mut numbers = Vec::new();
            for i in 0..APPENDS {
                let entry = user(&format!("{writer}-{i}"));
                numbers.push(log.append_event_async(&entry).await.unwrap());
            }
            numbers
        }));
    }
    let mut numbers = Vec::new();
    for writer in writers {
        numbers.extend(writer.await.unwrap());
    }
    numbers.sort_unstable();
    let total = WRITERS as u64 * APPENDS + 1;
    assert_eq!(numbers, (2..=total).collect::<Vec<u64>>());
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id);
    assert_eq!(log.load_events_async().await.unwrap().len() as u64, total);
}

/// The first sessions of a cohort starting together, through different
/// servers. One of them creates the cohort's stream; the others publish
/// their entry 1 through servers that may not have learned of it yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_entries_of_a_new_cohort_through_every_server_all_land() {
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await.unwrap() else {
        return;
    };
    const PER_SERVER: usize = 3;
    let sessions = cluster.len() * PER_SERVER;
    let js = jetstream::new(async_nats::connect(cluster[0].url()).await.unwrap());
    let mut keys = Vec::with_capacity(sessions);
    for _ in 0..sessions {
        let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
        create_record(&js, &metadata).await;
        keys.push(metadata.storage_key());
    }
    let start = std::sync::Arc::new(tokio::sync::Barrier::new(sessions));
    let mut writers = Vec::with_capacity(sessions);
    for (key, server) in keys.iter().zip(cluster.iter().cycle()) {
        let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
        let log = NatsSessionLog::new_with_replicas(js, key.clone(), cluster.len());
        let start = start.clone();
        writers.push(tokio::spawn(async move {
            start.wait().await;
            log.append_event_async(&user("first")).await
        }));
    }
    for writer in writers {
        assert_eq!(writer.await.unwrap().unwrap(), 1);
    }
    // Each log holds its entry 1 and nothing else. A retried entry 1 stored
    // twice is a second message on the same subject, which a load reads as
    // one entry, so the streams' message counts are checked too.
    let mut per_stream = std::collections::HashMap::<String, u64>::new();
    for key in keys {
        let log = NatsSessionLog::new(js.clone(), key);
        assert_eq!(
            log.load_events_async().await.unwrap(),
            vec![(1, user("first"))]
        );
        *per_stream
            .entry(location_of(&js, &log).await.stream)
            .or_default() += 1;
    }
    for (name, entries) in per_stream {
        let mut stream = js.get_stream(&name).await.unwrap();
        let stored = stream.info().await.unwrap().state.messages;
        assert_eq!(stored, entries, "{name} holds {stored} messages");
    }
}

/// Several handles creating one new cohort stream through different
/// servers. The server drops a lookup that arrives while the stream is
/// being assigned; none of the creators may wait out a full request timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn creators_of_a_new_cohort_stream_do_not_wait_out_a_dropped_lookup() {
    let Some(cluster) = harnx_test_bins::spawn_nats_cluster().await.unwrap() else {
        return;
    };
    const ROUNDS: usize = 8;
    const PER_SERVER: usize = 3;
    // Below the connection's 10-second default request timeout, above a
    // dropped 2-second first attempt followed by a dropped 4-second second.
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(8);
    let creators = cluster.len() * PER_SERVER;
    let mut connections = Vec::with_capacity(creators);
    for server in cluster.iter().cycle().take(creators) {
        connections.push(jetstream::new(
            async_nats::connect(server.url()).await.unwrap(),
        ));
    }
    for round in 0..ROUNDS {
        // A stream of its own per round: only a stream being created has
        // the gap in which the server drops a lookup.
        let agent = format!("agent/creators-{round}");
        let loc = location_in(&record(&agent, &new_id(), SessionLogLayout::Cohort));
        let start = std::sync::Arc::new(tokio::sync::Barrier::new(creators));
        let mut tasks = Vec::with_capacity(creators);
        for js in &connections {
            let (js, loc, start) = (js.clone(), loc.clone(), start.clone());
            let replicas = cluster.len();
            tasks.push(tokio::spawn(async move {
                start.wait().await;
                let began = std::time::Instant::now();
                let created = cohort::open_or_create_stream(&js, &loc, replicas).await;
                (created, began.elapsed())
            }));
        }
        for task in tasks {
            let (created, took) = task.await.unwrap();
            created.unwrap();
            assert!(
                took < LIMIT,
                "round {round}: creating '{}' took {took:?}",
                loc.stream
            );
        }
    }
}

/// Deleting one session's log removes only the entries under its prefix:
/// another session's in the same stream and another incarnation of the same
/// session stay, and so does the stream they share.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purging_a_log_removes_only_its_prefix() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_sessions(&js).await;
    for text in ["1", "2", "3"] {
        a.append_event_async(&user(text)).await.unwrap();
        b.append_event_async(&user(text)).await.unwrap();
    }
    let purged = location_of(&js, &a).await;
    let again = another_incarnation(&purged);
    store_entries(&js, &again, 1, 3).await;

    assert_eq!(purge_cohort_log(&js, &purged).await.unwrap(), 3);

    assert!(raw_tail(&js, &purged).await.is_none());
    assert_eq!(b.load_events_async().await.unwrap().len(), 3);
    let kept = cohort::entries_after(&js, &again, 0)
        .await
        .unwrap()
        .expect("the other incarnation keeps its entries");
    assert_eq!(kept.len(), 3);
    assert_eq!(stream_messages(&js, &purged).await, 6);
}

/// A purge is safe to repeat, and a log whose stream was never created has
/// nothing to remove: the stream is not created for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn purging_a_log_twice_or_in_a_missing_stream_removes_nothing() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 3).await;
    assert_eq!(purge_cohort_log(&js, &location).await.unwrap(), 3);
    assert_eq!(purge_cohort_log(&js, &location).await.unwrap(), 0);

    let never_created =
        CohortLocation::mint(Some("never/created"), &new_id(), chrono::Utc::now()).unwrap();
    assert_eq!(purge_cohort_log(&js, &never_created).await.unwrap(), 0);
    let error = js
        .get_stream(&never_created.stream)
        .await
        .expect_err("a purge creates no stream");
    assert!(
        crate::nats_admin::stream_missing(&error.kind()),
        "{error:?}"
    );
}

/// A cohort log's numbers are dense, so the server must refuse to delete one
/// entry; deleting the session purges its prefix, which it still allows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_refuses_to_delete_one_entry_and_still_purges_a_session() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    for text in ["1", "2", "3"] {
        log.append_event_async(&user(text)).await.unwrap();
    }
    let location = location_of(&js, &log).await;
    let stream = js.get_stream(&location.stream).await.unwrap();
    let second = stream
        .get_last_raw_message_by_subject(&location.entry_subject(2))
        .await
        .unwrap();

    let refused = stream.delete_message(second.sequence).await;

    match refused.as_ref().map_err(|error| error.kind()) {
        Err(DeleteMessageErrorKind::JetStream(error)) => assert_eq!(
            error.error_code(),
            ErrorCode::STREAM_MESSAGE_DELETE_FAILED,
            "{error:?}"
        ),
        _ => panic!("entry 2 was not refused by the server: {refused:?}"),
    }
    assert_eq!(log.load_events_async().await.unwrap().len(), 3);
    purge(&js, &location).await;
    assert!(raw_tail(&js, &location).await.is_none());
}

/// A `SESSIONS_` stream that allows single-message deletion, as builds from
/// before cohort streams denied it created them, still holds working
/// sessions, but is not listed as a cohort stream until the setting is
/// turned on. The server lets it be turned on for an existing stream and
/// refuses to turn it off again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_stream_that_allows_deletion_works_and_is_listed_once_it_denies_it() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, _b) = two_sessions(&js).await;
    let location = location_of(&js, &a).await;
    let mut config = location.stream_config(1).unwrap();
    config.deny_delete = false;
    js.create_stream(config.clone()).await.unwrap();

    for text in ["1", "2"] {
        a.append_event_async(&user(text)).await.unwrap();
    }
    assert_eq!(a.load_events_async().await.unwrap().len(), 2);
    assert_eq!(purge_cohort_log(&js, &location).await.unwrap(), 2);
    assert!(raw_tail(&js, &location).await.is_none());
    let reported = js.get_stream(&location.stream).await.unwrap();
    assert_eq!(
        mapped_stream(&reported.cached_info().config),
        Err(Unmapped::Settings(
            "it allows single messages to be deleted".to_string()
        ))
    );

    config.deny_delete = true;
    let updated = js.update_stream(config.clone()).await.unwrap();
    assert_eq!(
        mapped_stream(&updated.config),
        Ok(CohortStream::parse(&location.stream).unwrap())
    );
    config.deny_delete = false;
    let refused = js.update_stream(config).await.unwrap_err();
    assert!(
        matches!(
            refused.kind(),
            CreateStreamErrorKind::JetStream(error)
                if error.error_code() == ErrorCode::STREAM_INVALID_CONFIG
        ),
        "{refused:?}"
    );
}
