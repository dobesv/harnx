use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::{resolve, Freshness, LogLocation};
use super::*;
use crate::nats_session_metadata::{metadata_key, SessionMetadataStore};
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream::Context;
use harnx_core::message::{MessageContent, MessageRole};

fn assistant(text: &str) -> SessionLogEntry {
    SessionLogEntry::Message {
        id: None,
        role: MessageRole::Assistant,
        content: MessageContent::Text(text.into()),
        timestamp: None,
        fence_token: None,
    }
}

fn numbers(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    entries.iter().map(|(number, _)| *number).collect()
}

/// A log with no metadata record, so it uses its own legacy stream.
fn legacy_log(js: &Context) -> NatsSessionLog {
    NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1)
}

async fn append_all(log: &NatsSessionLog, entries: &[SessionLogEntry]) {
    for entry in entries {
        log.append_event_async(entry).await.unwrap();
    }
}

async fn append_texts(log: &NatsSessionLog, prefix: &str, count: u64) {
    for i in 1..=count {
        log.append_event_async(&user(&format!("{prefix}{i}")))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_return_only_this_sessions_entries() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_sessions(&js).await;
    for i in 1..=3 {
        a.append_event_async(&user(&format!("a{i}"))).await.unwrap();
        b.append_event_async(&user(&format!("b{i}"))).await.unwrap();
    }
    assert_eq!(
        location_of(&js, &a).await.stream,
        location_of(&js, &b).await.stream
    );
    let entries = a.load_events_async().await.unwrap();
    assert_eq!(
        entries,
        [(1, user("a1")), (2, user("a2")), (3, user("a3"))],
        "every entry is a's, numbered from 1"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn load_after_returns_the_suffix() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    append_texts(&log, "e", 5).await;
    assert_eq!(
        log.load_events_after_async(3).await.unwrap(),
        [(4, user("e4")), (5, user("e5"))]
    );
    assert_eq!(
        log.replay_from_async(3).await.unwrap(),
        [user("e4"), user("e5")]
    );
    for after in [5, 99, u64::MAX] {
        assert!(
            log.load_events_after_async(after).await.unwrap().is_empty(),
            "after {after}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn entry_lookup_never_crosses_sessions() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (a, b) = two_sessions(&js).await;
    append_texts(&a, "a", 2).await;
    append_texts(&b, "b", 5).await;
    assert_eq!(a.load_entry_async(4).await.unwrap(), None);
    assert_eq!(a.load_entry_async(0).await.unwrap(), None);
    assert_eq!(a.load_entry_async(2).await.unwrap(), Some(user("a2")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_least_waits_for_a_late_append() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    let writer = log.clone();
    // The read waits up to READ_TIMEOUT (10 s) for the entry, far longer
    // than this delay even on a loaded machine.
    let append = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        writer.append_event_async(&user("late")).await.unwrap()
    });
    let entries = log.load_events_at_least_async(1).await.unwrap();
    assert_eq!(append.await.unwrap(), 1);
    assert_eq!(entries, [(1, user("late"))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn required_read_fails_closed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    // An empty prefix with live metadata is an empty log.
    let empty = cohort_log(&js, AGENT, &new_id()).await;
    assert!(empty
        .load_events_latest_required_async()
        .await
        .unwrap()
        .is_empty());

    // A closed location is a deleted transcript, even with its entries left.
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let closing = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    closing.append_event_async(&user("kept")).await.unwrap();
    let mut closed = location_in(&metadata);
    closed.closed = true;
    put_record(&js, &with_location(&metadata, &closed)).await;
    let error = closing
        .load_events_latest_required_async()
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");

    // So is a session whose metadata record is gone.
    let gone = cohort_log(&js, AGENT, &new_id()).await;
    gone.append_event_async(&user("orphan")).await.unwrap();
    SessionMetadataStore::ensure(&js, 1)
        .await
        .unwrap()
        .kv_store()
        .delete(metadata_key(gone.storage_key()))
        .await
        .unwrap();
    assert!(gone.load_events_latest_required_async().await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn window_scan_matches_legacy_shape() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let legacy = legacy_log(&js);
    let cohort = cohort_log(&js, AGENT, &new_id()).await;
    append_texts(&legacy, "w", 6).await;
    append_texts(&cohort, "w", 6).await;
    for (min, max) in [
        (None, None),
        (Some(2), Some(4)),
        (Some(0), Some(3)),
        (Some(5), Some(100)),
        (Some(7), None),
        (Some(4), Some(2)),
    ] {
        let want = legacy.load_window_async(min, max).await.unwrap();
        let got = cohort.load_window_async(min, max).await.unwrap();
        assert_eq!(
            numbers(&got.entries),
            numbers(&want.entries),
            "{min:?}..{max:?}"
        );
        assert_eq!(got.entries, want.entries, "{min:?}..{max:?}");
        assert_eq!(got.capped, want.capped, "{min:?}..{max:?}");
        assert_eq!(
            got.scanned_through, want.scanned_through,
            "{min:?}..{max:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stale_location_is_refreshed_before_reporting_empty() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    append_texts(&log, "old", 2).await;
    let a = location_in(&metadata);
    let key = log.storage_key().to_owned();

    // Delete the log, then move the session to B and start it there.
    js.get_stream(&a.stream)
        .await
        .unwrap()
        .purge()
        .filter(a.entries_filter())
        .await
        .unwrap();
    move_to_another_day(&js, &metadata, &[user("in b")]).await;
    assert_eq!(
        resolve(&js, &key, Freshness::Cached).await.unwrap(),
        LogLocation::Cohort(a),
        "the cache still answers with the old location"
    );

    assert_eq!(log.load_events_async().await.unwrap(), [(1, user("in b"))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_matches_legacy() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let entries = [user("q1"), assistant("a1"), user("q2"), assistant("a2")];
    let legacy = legacy_log(&js);
    let cohort = cohort_log(&js, AGENT, &new_id()).await;
    append_all(&legacy, &entries).await;
    append_all(&cohort, &entries).await;

    let from_legacy = legacy.load_events_async().await.unwrap();
    let from_cohort = cohort.load_events_async().await.unwrap();
    assert_eq!(from_cohort, from_legacy);
    let replayed = |entries: &[(u64, SessionLogEntry)]| {
        serde_json::to_value(load_session_from_entries(entries, "s").unwrap()).unwrap()
    };
    assert_eq!(replayed(&from_cohort), replayed(&from_legacy));
}

/// A poll past the tail of a log with entries is answered from the cached
/// location alone: a prefix with entries is still the session's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn poll_past_the_tail_does_not_read_the_metadata() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    append_texts(&log, "a", 2).await;
    let a = location_in(&metadata);

    // Were the record read again, the poll would find entry 3 under B.
    let moved = [user("b1"), user("b2"), user("b3")];
    move_to_another_day(&js, &metadata, &moved).await;
    let key = log.storage_key().to_owned();
    assert_eq!(
        resolve(&js, &key, Freshness::Cached).await.unwrap(),
        LogLocation::Cohort(a.clone()),
        "the cache still answers with the old location"
    );

    assert!(log.load_events_after_async(2).await.unwrap().is_empty());
    assert_eq!(
        resolve(&js, &key, Freshness::Cached).await.unwrap(),
        LogLocation::Cohort(a),
        "the poll left the cached location alone"
    );
}

/// A closed location reads the way a missing legacy stream does: empty for
/// the reads that open a stream only if it exists, an error for the rest,
/// and an error for every read of a handle that may create the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closed_location_reads_like_a_missing_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let creating = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    creating.append_event_async(&user("kept")).await.unwrap();
    let mut closed = location_in(&metadata);
    closed.closed = true;
    put_record(&js, &with_location(&metadata, &closed)).await;
    // This process learns of the close, as the deleting one would.
    resolve(&js, creating.storage_key(), Freshness::Fresh)
        .await
        .unwrap();

    let deleted = |result: Result<_>| match result {
        Ok(_) => panic!("a read of a closed location succeeded"),
        Err(error) => assert!(format!("{error:#}").contains("deleted"), "{error:#}"),
    };
    deleted(creating.load_events_async().await.map(|_| ()));
    deleted(creating.load_events_after_async(0).await.map(|_| ()));
    deleted(creating.replay_from_async(0).await.map(|_| ()));
    deleted(creating.load_events_at_least_async(1).await.map(|_| ()));
    deleted(creating.load_events_latest_async().await.map(|_| ()));
    deleted(creating.load_window_async(None, None).await.map(|_| ()));
    deleted(creating.load_entry_async(1).await.map(|_| ()));
    deleted(creating.last_entry_async().await.map(|_| ()));
    deleted(
        creating
            .load_events_latest_required_async()
            .await
            .map(|_| ()),
    );

    let reader = NatsSessionLog::for_agent(js.clone(), AGENT, &id);
    assert!(reader.load_events_async().await.unwrap().is_empty());
    assert!(reader.load_events_after_async(0).await.unwrap().is_empty());
    assert!(reader.replay_from_async(0).await.unwrap().is_empty());
    assert!(reader
        .load_events_at_least_async(1)
        .await
        .unwrap()
        .is_empty());
    assert!(reader.load_events_latest_async().await.unwrap().is_empty());
    let window = reader.load_window_async(None, None).await.unwrap();
    assert!(window.entries.is_empty() && window.scanned_through.is_none() && !window.capped);
    assert_eq!(reader.load_entry_async(1).await.unwrap(), None);
    deleted(reader.last_entry_async().await.map(|_| ()));
    deleted(reader.load_events_latest_required_async().await.map(|_| ()));
}
