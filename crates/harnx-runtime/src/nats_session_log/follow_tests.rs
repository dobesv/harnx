use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::follow::{FollowedLog, Follower};
use super::*;
use crate::nats_session_metadata::SessionMetadata;
use crate::session_log_layout::SessionLogLayout;

/// How long a test waits for the follower's next entry; delivery is usually
/// immediate.
const NEXT_WITHIN: Duration = Duration::from_secs(5);

async fn append_texts(log: &NatsSessionLog, texts: &[&str]) {
    for text in texts {
        log.append_event_async(&user(text)).await.unwrap();
    }
}

/// The follower's next entry, decoded, with its number.
pub(super) async fn next_entry(follower: &mut Follower) -> (u64, SessionLogEntry) {
    let followed = tokio::time::timeout(NEXT_WITHIN, follower.next())
        .await
        .expect("the follower delivers within the timeout")
        .expect("the follower stays open")
        .unwrap();
    (
        followed.number,
        deserialize_entry(&followed.payload).unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_follower_delivers_entries_after_the_cursor() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    append_texts(&log, &["e1", "e2", "e3"]).await;
    let mut follower = log.follow_after(&js.client(), 1, None).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (2, user("e2")));
    assert_eq!(next_entry(&mut follower).await, (3, user("e3")));
    append_texts(&log, &["e4"]).await;
    assert_eq!(next_entry(&mut follower).await, (4, user("e4")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_follower_of_a_missing_stream_is_stream_not_found() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = NatsSessionLog::new_with_replicas(js.clone(), &id, 1);
    let error = match log.follow_after(&js.client(), 0, None).await {
        Ok(_) => panic!("a follower opened on a missing stream"),
        Err(error) => error,
    };
    assert!(is_stream_not_found(&error), "{error:?}");
    assert!(format!("{error:#}").contains(&id), "{error:#}");
    assert!(js.get_stream(stream_name_for_session(&id)).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_sees_only_its_own_session() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (first, second) = two_sessions(&js).await;
    append_texts(&first, &["a1"]).await;
    append_texts(&second, &["b1", "b2"]).await;
    append_texts(&first, &["a2"]).await;
    let mut follower = first.follow_after(&js.client(), 0, None).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (1, user("a1")));
    assert_eq!(next_entry(&mut follower).await, (2, user("a2")));
    // The second session's entry lands in the stream first; the follower
    // must pass over it to the first's.
    append_texts(&second, &["b3"]).await;
    append_texts(&first, &["a3"]).await;
    assert_eq!(next_entry(&mut follower).await, (3, user("a3")));
}

/// The other session's entries put each of the first's entry numbers at a
/// different stream sequence, so a follower that took the cursor for a
/// stream sequence would start in the wrong place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_resumes_after_an_entry_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (first, second) = two_sessions(&js).await;
    append_texts(&second, &["b1", "b2"]).await;
    append_texts(&first, &["e1", "e2"]).await;
    append_texts(&second, &["b3"]).await;
    append_texts(&first, &["e3", "e4"]).await;
    let mut follower = first.follow_after(&js.client(), 2, None).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (3, user("e3")));
    assert_eq!(next_entry(&mut follower).await, (4, user("e4")));
}

/// A broker and a cohort log holding entries 1 and 2.
async fn two_entry_cohort_log() -> Option<(
    crate::nats_test_common::NatsServerHandle,
    async_nats::jetstream::Context,
    NatsSessionLog,
)> {
    let (server, js) = broker().await?;
    let log = cohort_log(&js, AGENT, &new_id()).await;
    append_texts(&log, &["e1", "e2"]).await;
    Some((server, js, log))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_fails_when_its_cursor_entry_is_gone() {
    let Some((_server, js, log)) = two_entry_cohort_log().await else {
        return;
    };
    purge(&js, &location_of(&js, &log).await).await;
    let error = match log.follow_after(&js.client(), 2, None).await {
        Ok(_) => panic!("a follower started after a purged entry"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("is gone"), "{error:#}");
}

/// The follower's next answer, which must be an error, and then nothing.
async fn assert_ends_with(follower: &mut Follower, expected: &str) {
    let next = tokio::time::timeout(NEXT_WITHIN, follower.next())
        .await
        .expect("the follower answers within the timeout");
    match next {
        Some(Err(error)) => assert!(format!("{error:#}").contains(expected), "{error:#}"),
        Some(Ok(followed)) => panic!("the follower delivered entry {}", followed.number),
        None => panic!("the follower closed without an error"),
    }
    assert!(
        follower.next().await.is_none(),
        "an ended follower delivers nothing more"
    );
}

/// A follower of `log` after entry `after`, opened before the log's prefix
/// is purged, and the log's location.
async fn follow_then_purge(
    js: &async_nats::jetstream::Context,
    log: &NatsSessionLog,
    after: u64,
) -> (Follower, CohortLocation) {
    let follower = log.follow_after(&js.client(), after, None).await.unwrap();
    let location = location_of(js, log).await;
    purge(js, &location).await;
    (follower, location)
}

/// An entry numbered no higher than the one delivered before it comes from
/// a log started again or from a consumer replaying the log; it carries no
/// message id here, so nothing tells which.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_ends_at_an_entry_not_above_the_last() {
    let Some((_server, js, log)) = two_entry_cohort_log().await else {
        return;
    };
    let (mut follower, location) = follow_then_purge(&js, &log, 2).await;
    let payload = serialize_entry(&user("again")).unwrap();
    js.publish(location.entry_subject(1), Bytes::from(payload))
        .await
        .unwrap()
        .await
        .unwrap();
    assert_ends_with(&mut follower, "is not above the last one delivered").await;
}

/// How long a test waits to be sure the follower delivers nothing more.
pub(super) const NOTHING_WITHIN: Duration = Duration::from_millis(500);

/// A session created again gets a prefix of its own, so a follower opened
/// before the re-creation keeps following the old prefix and never reaches
/// the new incarnation's entries, even one numbered above the last it
/// delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_does_not_see_a_session_created_again() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    log.ensure_log_async().await.unwrap();
    let mut follower = log.follow_after(&js.client(), 0, None).await.unwrap();

    let old = location_in(&metadata);
    re_create_with(&js, &metadata, &user("created again")).await;
    let message_id = old.message_id(log.storage_key(), "old");
    store_directly(&js, &old, 1, &message_id, &user("old")).await;

    // The new incarnation's entry is earlier in the stream, so a follower
    // that took it would have delivered it first.
    assert_eq!(next_entry(&mut follower).await, (1, user("old")));
    let next = tokio::time::timeout(NOTHING_WITHIN, follower.next()).await;
    assert!(
        next.is_err(),
        "the follower delivered past the old prefix: {:?}",
        next.map(|answer| answer.map(|entry| entry.map(|followed| followed.number)))
    );
}

/// A follower opens the log where the record puts it now, not where this
/// process cached it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_opens_where_the_record_points() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    append_texts(&log, &["old"]).await;
    move_to_another_day(&js, &metadata, &[user("moved")]).await;

    let mut follower = log.follow_after(&js.client(), 0, None).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (1, user("moved")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_of_a_location_closed_behind_the_cache_is_refused() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let log = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    append_texts(&log, &["kept"]).await;
    let mut closed = location_in(&metadata);
    closed.closed = true;
    put_record(&js, &with_location(&metadata, &closed)).await;

    let error = match log.follow_after(&js.client(), 0, None).await {
        Ok(_) => panic!("a follower opened on a closed location"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_follower_reports_the_log_it_is_on() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let legacy = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    append_texts(&legacy, &["e1"]).await;
    let follower = legacy.follow_after(&js.client(), 0, None).await.unwrap();
    assert_eq!(follower.log(), FollowedLog::Legacy);

    let cohort = cohort_log(&js, AGENT, &new_id()).await;
    append_texts(&cohort, &["e1"]).await;
    let follower = cohort.follow_after(&js.client(), 0, None).await.unwrap();
    let incarnation = location_of(&js, &cohort).await.incarnation;
    assert_eq!(follower.log(), FollowedLog::Cohort { incarnation });
}

/// Why opening a follower failed, which must be because its log ended.
fn ended_by(answer: Result<Follower>) -> LogEnded {
    let error = match answer {
        Ok(_) => panic!("a follower opened on a log that ended"),
        Err(error) => error,
    };
    error
        .downcast_ref::<LogEndedError>()
        .unwrap_or_else(|| panic!("not a typed end of the log: {error:#}"))
        .ended
}

/// A cohort session with a record, holding entries 1 and 2, the log an
/// earlier follower of it was on, and its record.
async fn followed_cohort_session(
    js: &async_nats::jetstream::Context,
) -> (NatsSessionLog, FollowedLog, SessionMetadata) {
    let metadata = record(AGENT, &new_id(), SessionLogLayout::Cohort);
    create_record(js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    append_texts(&log, &["e1", "e2"]).await;
    let followed = log.follow_after(&js.client(), 0, None).await.unwrap().log();
    (log, followed, metadata)
}

/// A session deleted and created again is another log, even when it holds
/// the entry the cursor names. Without the log it was on, a follower opened
/// again resumes inside the new log and misses its earlier entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_after_the_session_was_created_again_ends() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let client = js.client();

    // Another incarnation of a cohort session, longer than the cursor.
    let (log, followed, metadata) = followed_cohort_session(&js).await;
    let new = another_incarnation(&location_in(&metadata));
    re_create_at(&js, &metadata, &new).await;
    store_entries(&js, &new, 1, 3).await;
    assert_eq!(
        ended_by(log.follow_after(&client, 2, Some(&followed)).await),
        LogEnded::CreatedAgain
    );
    let mut follower = log.follow_after(&client, 2, None).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (3, user("3")));

    // A cohort session created again as a legacy one, with its own stream.
    let (log, followed, metadata) = followed_cohort_session(&js).await;
    purge(&js, &location_in(&metadata)).await;
    put_record(
        &js,
        &record(AGENT, &metadata.session_id, SessionLogLayout::Legacy),
    )
    .await;
    append_texts(&log, &["again 1", "again 2", "again 3"]).await;
    assert!(log.own_stream_exists().await.unwrap());
    assert_eq!(
        ended_by(log.follow_after(&client, 2, Some(&followed)).await),
        LogEnded::CreatedAgain
    );

    // A legacy session created again as a cohort one.
    let legacy = record(AGENT, &new_id(), SessionLogLayout::Legacy);
    create_record(&js, &legacy).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), legacy.storage_key(), 1);
    append_texts(&log, &["e1", "e2"]).await;
    let followed = log.follow_after(&client, 0, None).await.unwrap().log();
    js.delete_stream(stream_name_for_session(log.storage_key()))
        .await
        .unwrap();
    let again = record(AGENT, &legacy.session_id, SessionLogLayout::Cohort);
    put_record(&js, &again).await;
    store_entries(&js, &location_in(&again), 1, 3).await;
    assert_eq!(
        ended_by(log.follow_after(&client, 2, Some(&followed)).await),
        LogEnded::CreatedAgain
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_after_the_session_was_deleted_ends() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, followed, metadata) = followed_cohort_session(&js).await;
    // The cascade closes the location first, then purges the entries and
    // the record.
    let mut closed = location_in(&metadata);
    closed.closed = true;
    put_record(&js, &with_location(&metadata, &closed)).await;
    assert_eq!(
        ended_by(log.follow_after(&js.client(), 2, Some(&followed)).await),
        LogEnded::Deleted
    );
    purge(&js, &closed).await;
    purge_record(&js, log.storage_key()).await;
    assert_eq!(
        ended_by(log.follow_after(&js.client(), 2, Some(&followed)).await),
        LogEnded::Deleted
    );
}

/// A legacy session's record can't tell a deleted session from one whose
/// stream is not there yet, so its missing stream stays the error it was,
/// and a watcher keeps reopening it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_a_legacy_log_whose_stream_is_gone_is_stream_not_found() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    append_texts(&log, &["e1"]).await;
    let followed = log.follow_after(&js.client(), 0, None).await.unwrap().log();
    js.delete_stream(stream_name_for_session(log.storage_key()))
        .await
        .unwrap();
    let error = match log.follow_after(&js.client(), 1, Some(&followed)).await {
        Ok(_) => panic!("a follower opened on a missing stream"),
        Err(error) => error,
    };
    assert!(is_stream_not_found(&error), "{error:#}");
    assert!(!log_ended(&error), "{error:#}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopening_on_the_same_log_resumes() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let legacy = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    let cohort = cohort_log(&js, AGENT, &new_id()).await;
    for log in [legacy, cohort] {
        append_texts(&log, &["e1", "e2"]).await;
        let followed = log.follow_after(&js.client(), 0, None).await.unwrap().log();
        append_texts(&log, &["e3"]).await;
        let mut follower = log
            .follow_after(&js.client(), 2, Some(&followed))
            .await
            .unwrap();
        assert_eq!(follower.log(), followed);
        assert_eq!(next_entry(&mut follower).await, (3, user("e3")));
    }
}
