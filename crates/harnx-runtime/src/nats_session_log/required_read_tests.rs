//! The required read, which admission and recovery use, must never mistake
//! a removed or changing cohort log for a new session. A cohort log exists
//! once its record names an open location, so an existing cohort stream
//! with nothing under the prefix is an empty transcript; a missing stream
//! or a log that keeps changing under the read is an error.

use super::cohort::Latest;
use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::*;
use crate::nats_session_metadata::SessionMetadata;
use crate::session_log_layout::{CohortLocation, SessionLogLayout};
use async_nats::jetstream::Context;

/// A session whose record names a cohort location; nothing made its stream.
async fn cohort_session(js: &Context) -> SessionMetadata {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    create_record(js, &metadata).await;
    metadata
}

fn numbers(latest: &Latest) -> Option<Vec<u64>> {
    match latest {
        Latest::Entries(found) => Some(found.iter().map(|(number, _)| *number).collect()),
        Latest::Empty | Latest::Changed => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_read_of_an_unstarted_cohort_log_is_empty() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let key = cohort_session(&js).await.storage_key();
    NatsSessionLog::new_with_replicas(js.clone(), &key, 1)
        .ensure_log_async()
        .await
        .unwrap();

    let read = NatsSessionLog::new(js.clone(), &key)
        .load_events_latest_required_async()
        .await
        .unwrap();
    assert!(read.is_empty(), "{read:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_read_fails_when_the_cohort_stream_is_missing() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let key = cohort_session(&js).await.storage_key();

    let error = NatsSessionLog::new(js.clone(), &key)
        .load_events_latest_required_async()
        .await
        .expect_err("a log whose stream is missing is not a new session");
    assert!(is_stream_not_found(&error), "{error:?}");
    assert!(
        format!("{error:#}").contains("session log stream missing"),
        "{error:#}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_read_returns_a_cohort_log_s_entries() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = cohort_log(&js, AGENT, &id).await;
    log.append_event_async(&user("1")).await.unwrap();
    log.append_event_async(&user("2")).await.unwrap();

    let read = NatsSessionLog::new(js.clone(), log.storage_key())
        .load_events_latest_required_async()
        .await
        .unwrap();
    assert_eq!(read, vec![(1, user("1")), (2, user("2"))]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn latest_reports_a_log_that_changed_under_the_read() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 4).await;
    let latest = cohort::latest(&js, &location).await.unwrap();
    assert_eq!(numbers(&latest), Some(vec![1, 2, 3, 4]));
    let tail = cohort::tail(&js, &location).await.unwrap().unwrap();

    // The walk is handed the tail read before the log was started again
    // with fewer entries, then before it was purged.
    purge(&js, &location).await;
    store_entries(&js, &location, 1, 2).await;
    let started_again = cohort::latest_through(&js, &location, &tail).await.unwrap();
    assert!(
        matches!(started_again, Latest::Changed),
        "{started_again:?}"
    );
    purge(&js, &location).await;
    let purged = cohort::latest_through(&js, &location, &tail).await.unwrap();
    assert!(matches!(purged, Latest::Changed), "{purged:?}");

    let empty = cohort::latest(&js, &location).await.unwrap();
    assert!(matches!(empty, Latest::Empty), "{empty:?}");
}

/// A log started again that has grown to the old tail's number, or past
/// it, holds an entry with that number, but not the entry the tail read
/// found: the walk must not answer the new log as the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn latest_reports_a_log_started_again_as_long_as_the_old_one() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let location = log_with_entries(&js, 4).await;
    for last in [4, 6] {
        let tail = cohort::tail(&js, &location).await.unwrap().unwrap();
        purge(&js, &location).await;
        store_entries(&js, &location, 1, last).await;
        let started_again = cohort::latest_through(&js, &location, &tail).await.unwrap();
        assert!(
            matches!(started_again, Latest::Changed),
            "a new log of {last} entries: {started_again:?}"
        );
    }
    // The tail as it is now still reads the whole log.
    let tail = cohort::tail(&js, &location).await.unwrap().unwrap();
    let latest = cohort::latest_through(&js, &location, &tail).await.unwrap();
    assert_eq!(numbers(&latest), Some((1..=6).collect()));
}

/// The handle cached the old incarnation's location; the required read
/// answers the new log. The old and new locations share a stream and
/// prefix, so this pins only the outcome;
/// `a_log_that_changed_is_read_again_where_the_record_points` checks that
/// the read goes where the record points.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_read_follows_a_session_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = cohort_session(&js).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    log.append_event_async(&user("old 1")).await.unwrap();
    log.append_event_async(&user("old 2")).await.unwrap();

    re_create_with(&js, &metadata, &user("new 1")).await;

    let read = log.load_events_latest_required_async().await.unwrap();
    assert_eq!(read, vec![(1, user("new 1"))]);
}

/// The locations a stand-in for `cohort::latest` was asked to read, in order.
type Asked = std::sync::Arc<std::sync::Mutex<Vec<CohortLocation>>>;

/// A log that changes under every read is not answered with what the read
/// saw last: the read gives up after a bounded number of tries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_required_read_of_a_log_that_keeps_changing_fails() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = cohort_session(&js).await;
    let log = NatsSessionLog::new(js.clone(), metadata.storage_key());
    let asked = Asked::default();

    let error = log
        .required_cohort_read_by(&location_in(&metadata), |at| {
            asked.lock().unwrap().push(at);
            async { Ok(Latest::Changed) }
        })
        .await
        .expect_err("a log that keeps changing has no transcript to answer");
    assert!(
        format!("{error:#}").contains("kept changing during a required read"),
        "{error:#}"
    );
    assert_eq!(asked.lock().unwrap().len(), 3);
}

/// A log that changed because the session was deleted and created again is
/// read again where the record now points, not where the read began.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_that_changed_is_read_again_where_the_record_points() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = cohort_session(&js).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    log.append_event_async(&user("old 1")).await.unwrap();
    assert_read_where_the_record_points(&js, &log, &metadata, || Latest::Changed).await;
}

/// Run a required read of `log` from the location `metadata` names, with a
/// stand-in reader whose first read deletes the session and creates it again
/// with one entry, then answers `first_answer`; later reads are real. The
/// read must answer the new log, read where the record now points.
async fn assert_read_where_the_record_points(
    js: &Context,
    log: &NatsSessionLog,
    metadata: &SessionMetadata,
    first_answer: fn() -> Latest,
) {
    let old = location_in(metadata);
    let asked = Asked::default();

    let read = log
        .required_cohort_read_by(&old, |at| {
            let first = {
                let mut asked = asked.lock().unwrap();
                asked.push(at.clone());
                asked.len() == 1
            };
            let (js, metadata) = (js.clone(), metadata.clone());
            async move {
                if !first {
                    return cohort::latest(&js, &at).await;
                }
                re_create_with(&js, &metadata, &user("new 1")).await;
                Ok(first_answer())
            }
        })
        .await
        .unwrap();
    assert_eq!(read, vec![(1, user("new 1"))]);

    let new = location_of(js, log).await;
    assert_ne!(new.incarnation, old.incarnation);
    assert_eq!(*asked.lock().unwrap(), vec![old, new]);
}

/// A prefix found empty may have been purged by a deletion that closed the
/// record after the read began: the record is read again before the read
/// answers an empty transcript.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_prefix_of_a_location_closed_meanwhile_is_deleted() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = cohort_session(&js).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    log.ensure_log_async().await.unwrap();
    let open = location_in(&metadata);

    let error = log
        .required_cohort_read_by(&open, |at| {
            let (js, metadata) = (js.clone(), metadata.clone());
            async move {
                let mut closed = at;
                closed.closed = true;
                put_record(&js, &with_location(&metadata, &closed)).await;
                Ok(Latest::Empty)
            }
        })
        .await
        .expect_err("a session closed during the read has no transcript");
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");
}

/// A prefix found empty because the session was deleted and created again
/// meanwhile is read again where the record now points.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_prefix_of_a_session_created_again_is_read_where_the_record_points() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = cohort_session(&js).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    log.ensure_log_async().await.unwrap();
    assert_read_where_the_record_points(&js, &log, &metadata, || Latest::Empty).await;
}

/// A log that changed because the session was deleted and created again as
/// a legacy session is read from the session's own stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_that_changed_into_a_legacy_one_is_read_from_its_own_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let metadata = cohort_session(&js).await;
    let key = metadata.storage_key();
    let log = NatsSessionLog::new(js.clone(), &key);
    let legacy = record(AGENT, &metadata.session_id, SessionLogLayout::Legacy);
    assert_eq!(legacy.storage_key(), key);

    let read = log
        .required_cohort_read_by(&location_in(&metadata), |_| {
            let (js, legacy, key) = (js.clone(), legacy.clone(), key.clone());
            async move {
                put_record(&js, &legacy).await;
                js.get_or_create_stream(async_nats::jetstream::stream::Config {
                    name: stream_name_for_session(&key),
                    subjects: vec![subject_for_session(&key)],
                    ..Default::default()
                })
                .await
                .unwrap();
                let payload = serialize_entry(&user("legacy 1")).unwrap();
                js.publish(subject_for_session(&key), Bytes::from(payload))
                    .await
                    .unwrap()
                    .await
                    .unwrap();
                Ok(Latest::Changed)
            }
        })
        .await
        .unwrap();
    assert_eq!(read, vec![(1, user("legacy 1"))]);
}
