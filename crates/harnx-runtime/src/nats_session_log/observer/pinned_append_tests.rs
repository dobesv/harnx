//! `ObserverCut::try_append` appends only while the log the cut pinned is
//! the session's. A session deleted and created again, or closed, refuses it
//! whatever this process's location cache names; the raw stream reads after
//! each refusal show nothing was stored in the session's new log.

use super::pinned_append::first_stream_refusal;
use super::{DurableObserver, ObserverCut, ObserverIdentityLost};
use crate::nats_session_log::cohort;
use crate::nats_session_log::cohort_test_support::*;
use crate::nats_session_log::fenced_tests::user;
use crate::nats_session_log::location::{self, resolve, Freshness};
use crate::nats_session_log::{stream_name_for_session, NatsSessionLog};
use crate::nats_session_metadata::{SessionMetadata, SessionMetadataStore};
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::jetstream::Context;
use futures_util::TryStreamExt;

/// What this process's location cache names when the append runs.
#[derive(Debug, Clone, Copy)]
enum Cache {
    /// Nothing: forgotten after the session was created again.
    Cold,
    /// The incarnation the cut pinned, read through the handle beforehand.
    NamesOld,
    /// The new incarnation, read fresh after the session was created again.
    NamesNew,
}

const CACHE_STATES: [Cache; 3] = [Cache::Cold, Cache::NamesOld, Cache::NamesNew];

/// A handle on `metadata`'s session that may create a missing log.
fn handle(js: &Context, metadata: &SessionMetadata) -> NatsSessionLog {
    NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1)
}

async fn cut_of(js: &Context, log: &NatsSessionLog, metadata: &SessionMetadata) -> ObserverCut {
    let store = SessionMetadataStore::ensure(js, 1).await.unwrap();
    DurableObserver::new(log.clone(), store, metadata.created_at)
        .capture_cut()
        .await
        .unwrap()
}

/// A session, a handle on it that may create a missing log, and a cut
/// captured through that handle.
struct Pinned {
    metadata: SessionMetadata,
    log: NatsSessionLog,
    cut: ObserverCut,
}

/// A cohort session holding two entries, pinned by a cut, and its location.
async fn pinned_cohort(js: &Context) -> (Pinned, CohortLocation) {
    let (metadata, location) = session_with_entries(js, 2).await;
    let log = handle(js, &metadata);
    let cut = cut_of(js, &log, &metadata).await;
    (Pinned { metadata, log, cut }, location)
}

/// How many entries the stream holds under `location`'s prefix, counted at
/// the stream rather than read through a log handle.
async fn entries_under(js: &Context, location: &CohortLocation) -> usize {
    js.get_stream(&location.stream)
        .await
        .unwrap()
        .info_with_subjects(location.entries_filter())
        .await
        .unwrap()
        .try_fold(0, |total, (_, count)| async move { Ok(total + count) })
        .await
        .unwrap()
}

/// How many messages the session's own `SESSION_<hash>` stream holds,
/// `None` when it doesn't exist.
async fn legacy_messages(js: &Context, storage_key: &str) -> Option<u64> {
    let stream = js.get_stream(stream_name_for_session(storage_key)).await;
    stream
        .ok()
        .map(|stream| stream.cached_info().state.messages)
}

#[track_caller]
fn assert_stream_changed(result: anyhow::Result<Option<u64>>, case: &str) {
    match result {
        Err(error) => assert!(
            matches!(
                error.downcast_ref::<ObserverIdentityLost>(),
                Some(ObserverIdentityLost::StreamChanged)
            ),
            "{case}: refused for another reason: {error:#}"
        ),
        Ok(answer) => panic!("{case}: appended into another log: {answer:?}"),
    }
}

/// Refused because the session is not the incarnation the cut pinned, or
/// its log is not the one the cut pinned, whichever the check saw first.
#[track_caller]
fn assert_identity_lost(result: anyhow::Result<Option<u64>>, case: &str) {
    match result {
        Err(error) => assert!(
            error.is::<ObserverIdentityLost>(),
            "{case}: refused for another reason: {error:#}"
        ),
        Ok(answer) => panic!("{case}: appended to a session the cut never saw: {answer:?}"),
    }
}

/// Capture a cut over `tail` entries, delete and re-create the session at a
/// new incarnation holding `tail` entries of its own, set the cache, then
/// append through the cut expecting `expected`: refused, and the new prefix
/// still holds only its own entries.
async fn refused_after_re_creation(js: &Context, cache: Cache, tail: u64, expected: Option<u64>) {
    let (metadata, old) = session_with_entries(js, tail).await;
    let key = metadata.storage_key();
    let log = handle(js, &metadata);
    if let Cache::NamesOld = cache {
        log.load_events_async().await.unwrap();
    }
    let cut = cut_of(js, &log, &metadata).await;
    let new = another_incarnation(&old);
    re_create_at(js, &metadata, &new).await;
    store_entries(js, &new, 1, tail).await;
    match cache {
        Cache::Cold => location::forget(&key),
        Cache::NamesOld => {}
        Cache::NamesNew => {
            resolve(js, &key, Freshness::Fresh).await.unwrap();
        }
    }

    let result = cut.try_append(&log, &user("mine"), expected, "m1").await;
    let case = format!("{cache:?}, tail {tail}, expecting {expected:?}");
    assert_stream_changed(result, &case);
    assert_eq!(entries_under(js, &new).await as u64, tail, "{case}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_refuses_a_session_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for cache in CACHE_STATES {
        for tail in [0, 2] {
            refused_after_re_creation(&js, cache, tail, Some(tail)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_unfenced_pinned_append_refuses_a_session_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for cache in CACHE_STATES {
        refused_after_re_creation(&js, cache, 2, None).await;
    }
}

/// A handle holding the position of the entry it wrote publishes on it
/// without reading the tail, so the refusal is its first sight of the new
/// incarnation. The handle's own fenced append leaves it holding entry 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_with_a_held_tail_refuses_a_session_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (Pinned { metadata, log, cut }, old) = pinned_cohort(&js).await;
    let third = user("3");
    let held = log.append_event_with_expected_last_sequence_async(&third, 2);
    assert_eq!(held.await.unwrap(), 3);

    let new = another_incarnation(&old);
    re_create_at(&js, &metadata, &new).await;
    store_entries(&js, &new, 1, 3).await;

    let result = cut.try_append(&log, &user("4"), Some(3), "m4").await;
    assert_stream_changed(result, "held tail");
    assert_eq!(entries_under(&js, &new).await, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_refuses_a_closed_session() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (Pinned { metadata, log, cut }, old) = pinned_cohort(&js).await;
    purge(&js, &old).await;
    close(&js, &metadata, &old).await;

    let result = cut.try_append(&log, &user("3"), Some(2), "m1").await;
    assert_stream_changed(result, "closed");
    assert_eq!(entries_under(&js, &old).await, 0);
}

/// Point the session's record at `location` closed, as deleting the session
/// does before it purges the prefix.
async fn close(js: &Context, metadata: &SessionMetadata, location: &CohortLocation) {
    let closed = CohortLocation {
        closed: true,
        ..location.clone()
    };
    put_record(js, &with_location(metadata, &closed)).await;
}

/// The session is closed after the cut but its prefix not purged yet, so
/// the append itself lands under the prefix; the check after it reports a
/// refusal, so no writer acts on an entry in a log about to be purged.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_refuses_an_entry_stored_in_a_closed_log() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (Pinned { metadata, log, cut }, old) = pinned_cohort(&js).await;
    close(&js, &metadata, &old).await;

    assert_stream_changed(
        cut.try_append(&log, &user("3"), Some(2), "m1").await,
        "closed, not purged",
    );
    assert_eq!(entries_under(&js, &old).await, 3, "the entry was stored");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_stores_the_next_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (Pinned { metadata, log, cut }, pinned) = pinned_cohort(&js).await;

    let appended = cut.try_append(&log, &user("3"), Some(2), "m1").await;
    assert_eq!(appended.unwrap(), Some(3));
    assert_eq!(entries_under(&js, &pinned).await, 3);
    assert_eq!(
        tail_message_id(&js, &pinned).await,
        pinned.message_id(&metadata.storage_key(), "m1")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_answers_a_tail_conflict() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (Pinned { log, cut, .. }, pinned) = pinned_cohort(&js).await;
    store_entries(&js, &pinned, 3, 3).await;

    let appended = cut.try_append(&log, &user("mine"), Some(2), "m1").await;
    assert_eq!(appended.unwrap(), None);
    assert_eq!(entries_under(&js, &pinned).await, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_pinned_append_retry_answers_the_stored_entry() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (Pinned { log, cut, .. }, pinned) = pinned_cohort(&js).await;

    for attempt in ["first", "retry"] {
        let appended = cut.try_append(&log, &user("3"), Some(2), "m1").await;
        assert_eq!(appended.unwrap(), Some(3), "{attempt}");
    }
    assert_eq!(entries_under(&js, &pinned).await, 3);
}

/// A legacy session holding `entries` entries, appended through a handle
/// on it, and a cut captured after them: one that saw no stream for `0`.
async fn pinned_legacy(js: &Context, entries: u64) -> Pinned {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Legacy);
    create_record(js, &metadata).await;
    let log = handle(js, &metadata);
    append_entries(&log, entries).await;
    let cut = cut_of(js, &log, &metadata).await;
    Pinned { metadata, log, cut }
}

/// [`pinned_legacy`] with two entries, its stream deleted after the cut.
async fn legacy_deleted_after_cut(js: &Context) -> Pinned {
    let pinned = pinned_legacy(js, 2).await;
    js.delete_stream(stream_name_for_session(&pinned.metadata.storage_key()))
        .await
        .unwrap();
    pinned
}

/// Append after entry 2 through the cut, which must be refused because its
/// pinned stream is gone; what the session's own stream holds afterwards.
async fn refused_on_legacy(js: &Context, pinned: &Pinned, case: &str) -> Option<u64> {
    let result = pinned
        .cut
        .try_append(&pinned.log, &user("3"), Some(2), "m1")
        .await;
    assert_stream_changed(result, case);
    legacy_messages(js, &pinned.metadata.storage_key()).await
}

async fn append_entries(log: &NatsSessionLog, count: u64) {
    for number in 1..=count {
        log.append_event_async(&user(&number.to_string()))
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_pinned_append_refuses_a_stream_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let pinned = legacy_deleted_after_cut(&js).await;
    append_entries(&handle(&js, &pinned.metadata), 2).await;

    let messages = refused_on_legacy(&js, &pinned, "stream created again").await;
    assert_eq!(messages, Some(2));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_pinned_append_never_creates_a_missing_pinned_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let pinned = legacy_deleted_after_cut(&js).await;

    let messages = refused_on_legacy(&js, &pinned, "stream deleted").await;
    assert_eq!(messages, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_unpinned_cut_creates_the_first_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let Pinned { metadata, log, cut } = pinned_legacy(&js, 0).await;
    assert_eq!(cut.identity().log, None);

    let appended = cut.try_append(&log, &user("1"), Some(0), "m1").await;
    assert_eq!(appended.unwrap(), Some(1));
    assert_eq!(legacy_messages(&js, &metadata.storage_key()).await, Some(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_unpinned_cut_answers_a_tail_conflict() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let Pinned { metadata, log, cut } = pinned_legacy(&js, 0).await;
    append_entries(&handle(&js, &metadata), 1).await;

    let appended = cut.try_append(&log, &user("mine"), Some(0), "m1").await;
    assert_eq!(appended.unwrap(), None);
    assert_eq!(legacy_messages(&js, &metadata.storage_key()).await, Some(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_unpinned_cut_refuses_a_session_created_again_as_cohort() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let Pinned { metadata, log, cut } = pinned_legacy(&js, 0).await;
    let key = metadata.storage_key();
    let cohort = record(AGENT, &metadata.session_id, SessionLogLayout::Cohort);
    put_record(&js, &cohort).await;
    let created_again = location_in(&cohort);
    js.get_or_create_stream(created_again.stream_config(1).unwrap())
        .await
        .unwrap();

    let result = cut.try_append(&log, &user("1"), Some(0), "m1").await;
    assert_identity_lost(result, "created again as cohort");
    assert_eq!(legacy_messages(&js, &key).await, None);
    assert_eq!(entries_under(&js, &created_again).await, 0);
}

/// This process read the session as a cohort one before it was created
/// again as legacy, so its location cache names the old cohort location.
/// The cut over the new incarnation still creates the first stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_unpinned_cut_creates_the_first_stream_after_a_cohort_incarnation() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (cohort, _) = session_with_entries(&js, 0).await;
    let key = cohort.storage_key();
    resolve(&js, &key, Freshness::Fresh).await.unwrap();
    let legacy = record(AGENT, &cohort.session_id, SessionLogLayout::Legacy);
    put_record(&js, &legacy).await;
    let log = handle(&js, &legacy);
    let cut = cut_of(&js, &log, &legacy).await;
    assert_eq!(cut.identity().log, None);

    let appended = cut.try_append(&log, &user("1"), Some(0), "m1").await;
    assert_eq!(appended.unwrap(), Some(1));
    assert_eq!(legacy_messages(&js, &key).await, Some(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_unpinned_cut_refuses_a_deleted_session() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let Pinned { metadata, log, cut } = pinned_legacy(&js, 0).await;
    purge_record(&js, &metadata.storage_key()).await;

    let result = cut.try_append(&log, &user("1"), Some(0), "m1").await;
    assert_identity_lost(result, "deleted");
    assert_eq!(legacy_messages(&js, &metadata.storage_key()).await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nats_legacy_unpinned_cut_refuses_a_session_created_again_as_legacy() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let Pinned { metadata, log, cut } = pinned_legacy(&js, 0).await;
    let mut created_again = metadata.clone();
    created_again.created_at += chrono::Duration::seconds(1);
    put_record(&js, &created_again).await;
    handle(&js, &created_again).ensure_stream().await.unwrap();

    let result = cut.try_append(&log, &user("1"), Some(0), "m1").await;
    assert_identity_lost(result, "created again as legacy");
    assert_eq!(legacy_messages(&js, &metadata.storage_key()).await, Some(0));
}

#[test]
fn a_first_stream_refused_as_deleted_is_a_missing_session() {
    let refused = first_stream_refusal(cohort::deleted("k"));
    assert!(
        matches!(
            refused.downcast_ref::<ObserverIdentityLost>(),
            Some(ObserverIdentityLost::SessionMissing)
        ),
        "{refused:#}"
    );
    let other = first_stream_refusal(anyhow::anyhow!("other"));
    assert!(!other.is::<ObserverIdentityLost>(), "{other:#}");
    assert_eq!(format!("{other:#}"), "other");
}
