//! A deleted session gets no `SESSION_<hash>` stream, and every call that
//! would write to it or create its log is refused as deleted.
//!
//! Most tests here delete a cohort session while this process knows it as
//! cohort: its prefix purged, then its record. With the record gone a fresh
//! read says "legacy", but the process remembers the session was cohort.
//! A process that never read the record, and a deleted legacy session, are
//! refused from the deletion marker the purge leaves at the record's key,
//! which `ensure_stream` reads before it creates a stream.

use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::{forget, resolve, Freshness, LogLocation};
use super::*;
use crate::session_log_layout::SessionLogLayout;
use async_nats::jetstream::Context;
use harnx_nats_common::recovery::RECOVERY_TIMEOUT;
use tokio::time::Instant;

/// A cohort session holding entries 1 and 2, appended and read through a
/// handle from `new_with_replicas`, so this process caches its location,
/// then deleted as the cascade deletes it: the entries under its prefix
/// purged, then its record. The handle comes back.
async fn deleted_session(js: &Context, id: &str) -> NatsSessionLog {
    let metadata = record(AGENT, id, SessionLogLayout::Cohort);
    create_record(js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    log.append_event_async(&user("1")).await.unwrap();
    log.append_event_async(&user("2")).await.unwrap();
    assert_eq!(log.load_events_async().await.unwrap().len(), 2);
    assert_eq!(
        purge_cohort_log(js, &location_in(&metadata)).await.unwrap(),
        2
    );
    purge_record(js, log.storage_key()).await;
    log
}

/// `error` says the session's transcript was deleted, typed, with the words
/// it always had.
fn assert_deleted(log: &NatsSessionLog, error: &anyhow::Error) {
    let ended = error
        .downcast_ref::<LogEndedError>()
        .unwrap_or_else(|| panic!("not a typed deletion: {error:#}"));
    assert_eq!(ended.ended, LogEnded::Deleted, "{error:#}");
    assert_eq!(ended.storage_key, log.storage_key());
    assert!(format!("{error:#}").contains("was deleted"), "{error:#}");
}

async fn assert_no_stream_of_its_own(log: &NatsSessionLog) {
    assert!(
        !log.own_stream_exists().await.unwrap(),
        "a SESSION_<hash> stream was created for a deleted session"
    );
}

fn fenced_error(answer: Result<FencedAppend>) -> anyhow::Error {
    match answer {
        Err(error) => error,
        Ok(FencedAppend::Appended(number)) => {
            panic!("append to a deleted session landed as {number}")
        }
        Ok(FencedAppend::Conflict { entries }) => {
            panic!("append to a deleted session conflicted: {entries:?}")
        }
    }
}

/// An append's refusal is final: an append that waited out the recovery
/// window for it would be retrying something no retry can change.
fn assert_not_retried(started: Instant) {
    assert!(
        started.elapsed() < RECOVERY_TIMEOUT,
        "the refusal was retried for the recovery window"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loading_a_deleted_session_fails() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    let error = log.load_events_async().await.unwrap_err();
    assert_deleted(&log, &error);
    assert_no_stream_of_its_own(&log).await;
}

/// After the tail the process last saw, and as the first entry: each on a
/// session of its own, so each starts from the cached cohort location.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fenced_append_fails() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for (expected_tail, message_id) in [(2, "m-3"), (0, "m-1")] {
        let log = deleted_session(&js, &new_id()).await;
        let started = Instant::now();
        let error = fenced_error(
            log.append_fenced(&user(message_id), expected_tail, message_id)
                .await,
        );
        assert_not_retried(started);
        assert_deleted(&log, &error);
        assert_no_stream_of_its_own(&log).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unfenced_append_fails() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    let started = Instant::now();
    let error = log.append_event_async(&user("3")).await.unwrap_err();
    assert_not_retried(started);
    assert_deleted(&log, &error);
    assert_no_stream_of_its_own(&log).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensuring_its_log_fails() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    let error = log.ensure_log_async().await.unwrap_err();
    assert_deleted(&log, &error);
    assert_no_stream_of_its_own(&log).await;
}

/// The first refusal leaves the cache holding the absent answer, not the
/// cohort one, and every later call, each reading the record again, still
/// refuses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_later_call_fails_too() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    assert_deleted(&log, &log.ensure_log_async().await.unwrap_err());
    assert_deleted(&log, &log.load_events_async().await.unwrap_err());
    assert_deleted(
        &log,
        &fenced_error(log.append_fenced(&user("3"), 2, "m-3").await),
    );
    assert_deleted(
        &log,
        &fenced_error(log.append_fenced(&user("1"), 0, "m-1").await),
    );
    assert_deleted(&log, &log.append_event_async(&user("u")).await.unwrap_err());
    assert_deleted(&log, &log.ensure_log_async().await.unwrap_err());
    assert_no_stream_of_its_own(&log).await;
}

/// A handle from `NatsSessionLog::new` creates no stream, but it knows the
/// session was cohort as well as any other handle in the process does: an
/// append, the last entry and a required read fail as deleted, the first
/// time from the cached open location and again once the absent answer has
/// replaced it. Reads that load entries answer an empty log, as they do for
/// a missing legacy stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_only_handle_fails_as_deleted_too() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    let open_only = NatsSessionLog::new(js.clone(), log.storage_key().to_owned());
    for _ in 0..2 {
        let started = Instant::now();
        let error = open_only.append_event_async(&user("3")).await.unwrap_err();
        assert_not_retried(started);
        assert_deleted(&open_only, &error);
        assert_deleted(
            &open_only,
            &fenced_error(open_only.append_fenced(&user("3"), 2, "m-3").await),
        );
        assert_deleted(&open_only, &open_only.last_entry_async().await.unwrap_err());
        assert!(open_only.load_events_async().await.unwrap().is_empty());
    }
    assert_no_stream_of_its_own(&log).await;
}

/// A required read through a cached open location, after the record was
/// purged by a deletion this process did not watch, reads the record, finds
/// it gone and answers deleted, not stream-not-found. So does every later
/// one, from the absent answer that read left in the cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_read_after_the_record_is_gone_fails_as_deleted() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    for _ in 0..2 {
        let error = log.load_events_latest_required_async().await.unwrap_err();
        assert_deleted(&log, &error);
    }
    assert_no_stream_of_its_own(&log).await;
}

/// The first question about the tail reads the record and finds it gone,
/// which leaves the absent answer in the cache. Every later question, and a
/// follower opened without a log to stay on, starts from that answer and
/// still sees a deleted transcript, not a stream that was never there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn its_tail_and_a_new_follower_fail_as_deleted() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    assert_deleted(&log, &log.tail_number_async().await.unwrap_err());
    assert_deleted(&log, &log.tail_number_async().await.unwrap_err());
    let error = match log.follow_after(&js.client(), 0, None).await {
        Ok(_) => panic!("a follower opened on a deleted session"),
        Err(error) => error,
    };
    assert_deleted(&log, &error);
    assert_no_stream_of_its_own(&log).await;
}

/// A session created again as a legacy one has a record again, and the
/// process follows it: the record replaces what it remembered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_created_again_as_legacy_is_followed() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = deleted_session(&js, &id).await;
    assert_deleted(&log, &log.ensure_log_async().await.unwrap_err());
    put_record(&js, &record(AGENT, &id, SessionLogLayout::Legacy)).await;

    log.ensure_log_async().await.unwrap();
    assert!(log.own_stream_exists().await.unwrap());
    assert_eq!(log.append_event_async(&user("again")).await.unwrap(), 1);
}

/// A process that never read the record still finds the deletion marker.
/// Every call that would create the session's own stream refuses the
/// session as deleted. The required read never creates a stream, and with
/// nothing in the cache to say the session was cohort it answers as for any
/// legacy session whose stream is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_never_saw_the_record_creates_no_stream_while_the_marker_remains() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_session(&js, &new_id()).await;
    forget(log.storage_key());

    assert_deleted(&log, &log.append_event_async(&user("3")).await.unwrap_err());
    assert_no_stream_of_its_own(&log).await;
    for (expected_tail, message_id) in [(2, "m-3"), (0, "m-1")] {
        let error = fenced_error(
            log.append_fenced(&user(message_id), expected_tail, message_id)
                .await,
        );
        assert_deleted(&log, &error);
        assert_no_stream_of_its_own(&log).await;
    }
    assert_deleted(&log, &log.ensure_log_async().await.unwrap_err());
    assert_no_stream_of_its_own(&log).await;
    assert_deleted(&log, &log.load_events_async().await.unwrap_err());
    assert_no_stream_of_its_own(&log).await;
    // Reads that never create a stream answer as for any legacy session
    // whose stream is missing.
    let error = log.load_events_latest_required_async().await.unwrap_err();
    assert!(is_stream_not_found(&error), "{error:#}");
    assert_no_stream_of_its_own(&log).await;
    let error = log.tail_number_async().await.unwrap_err();
    assert!(is_stream_not_found(&error), "{error:#}");
    assert_no_stream_of_its_own(&log).await;
    let error = match log.follow_after(&js.client(), 0, None).await {
        Ok(_) => panic!("a follower opened on a deleted session"),
        Err(error) => error,
    };
    assert!(is_stream_not_found(&error), "{error:#}");
    assert_no_stream_of_its_own(&log).await;
}

/// A caller's fresh read found no record and answered legacy; before it
/// creates the session's own stream, another process creates the session as
/// a cohort one, and this process never reads that record. The read
/// `ensure_stream` makes before creating finds it: no stream is created, and
/// the error doesn't end the session, so an append's layout retry reads the
/// record again and appends where it points.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_record_found_before_creating_creates_no_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    let key = metadata.storage_key();
    let log = NatsSessionLog::new_with_replicas(js.clone(), key.clone(), 1);
    // The caller's read.
    assert_eq!(
        resolve(&js, &key, Freshness::Fresh).await.unwrap(),
        LogLocation::Legacy
    );
    // Created as a cohort session elsewhere; this process doesn't read it.
    create_record(&js, &metadata).await;

    let error = log.ensure_stream().await.unwrap_err();
    assert!(
        !log_ended(&error) && !is_stream_not_found(&error),
        "an append's layout retry would give up on {error:#}"
    );
    assert_no_stream_of_its_own(&log).await;

    assert_eq!(log.append_event_async(&user("1")).await.unwrap(), 1);
    assert_eq!(location_of(&js, &log).await, location_in(&metadata));
    assert_no_stream_of_its_own(&log).await;
}

/// A legacy session deleted as the cascade deletes it: its own stream,
/// then its record. A process that never read the record refuses a write
/// as deleted instead of starting the stream again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_legacy_session_gets_no_new_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = deleted_legacy_session(&js, &new_id()).await;

    let error = log.append_event_async(&user("2")).await.unwrap_err();
    assert_deleted(&log, &error);
    assert_no_stream_of_its_own(&log).await;
}

/// The marker bars creation only while it is the newest message at the
/// record's key: a session created again writes a record over it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_created_again_over_the_marker_gets_its_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = deleted_legacy_session(&js, &id).await;
    create_record(&js, &record(AGENT, &id, SessionLogLayout::Legacy)).await;

    assert_eq!(log.append_event_async(&user("again")).await.unwrap(), 1);
    assert!(log.own_stream_exists().await.unwrap());
}

/// A log with no record behind it, in a bucket that holds other sessions'
/// records, is a legacy log, and gets its stream as it always has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_with_no_record_at_all_still_gets_its_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    create_record(&js, &record(AGENT, &new_id(), SessionLogLayout::Legacy)).await;
    let key = record(AGENT, &new_id(), SessionLogLayout::Legacy).storage_key();
    let log = NatsSessionLog::new_with_replicas(js.clone(), key, 1);

    assert_eq!(log.append_event_async(&user("1")).await.unwrap(), 1);
    assert!(log.own_stream_exists().await.unwrap());
}

/// A legacy session holding one entry, deleted as the cascade deletes it:
/// its own stream, then its record. This process forgets what it read, as
/// one that never saw the session would. The handle comes back.
async fn deleted_legacy_session(js: &Context, id: &str) -> NatsSessionLog {
    let metadata = record(AGENT, id, SessionLogLayout::Legacy);
    create_record(js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    assert_eq!(log.append_event_async(&user("1")).await.unwrap(), 1);
    js.delete_stream(stream_name_for_session(log.storage_key()))
        .await
        .unwrap();
    purge_record(js, log.storage_key()).await;
    forget(log.storage_key());
    log
}

/// A caller whose fresh read found the deleted session's record gone, and
/// answered legacy, can reach `ensure_stream` after another read in this
/// process has seen the session created again as a cohort one. Its answer
/// is stale: it must not create the session's own stream, nor report the
/// session deleted, so that an append's layout retry reads the record again
/// and appends where it now points.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_answer_made_stale_by_a_cohort_re_creation_creates_nothing() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = deleted_session(&js, &id).await;
    let key = log.storage_key().to_owned();
    // The caller's read.
    assert_eq!(
        resolve(&js, &key, Freshness::Fresh).await.unwrap(),
        LogLocation::Legacy
    );
    // Created again as a cohort session, and seen by another read.
    let again = record(AGENT, &id, SessionLogLayout::Cohort);
    put_record(&js, &again).await;
    let again = location_in(&again);
    assert_eq!(
        resolve(&js, &key, Freshness::Fresh).await.unwrap(),
        LogLocation::Cohort(again.clone())
    );

    // The caller acts on its legacy answer.
    let error = log.ensure_stream().await.unwrap_err();
    assert!(
        !log_ended(&error) && !is_stream_not_found(&error),
        "an append's layout retry would give up on {error:#}"
    );
    assert_no_stream_of_its_own(&log).await;

    // The retry starts again from the legacy answer and reads the record.
    match log.append_target(LogLocation::Legacy).await.unwrap() {
        Target::Cohort(location) => assert_eq!(location, again),
        Target::Legacy => panic!("the retry took the session for legacy"),
    }
    assert_eq!(log.append_event_async(&user("again")).await.unwrap(), 1);
    assert_eq!(location_of(&js, &log).await, again);
    assert_eq!(log.load_events_async().await.unwrap().len(), 1);
    assert_no_stream_of_its_own(&log).await;
}
