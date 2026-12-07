use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::follow::Follower;
use super::*;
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
async fn next_entry(follower: &mut Follower) -> (u64, SessionLogEntry) {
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
    let mut follower = log.follow_after(&js.client(), 1).await.unwrap();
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
    let error = match log.follow_after(&js.client(), 0).await {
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
    let mut follower = first.follow_after(&js.client(), 0).await.unwrap();
    assert_eq!(next_entry(&mut follower).await, (1, user("a1")));
    assert_eq!(next_entry(&mut follower).await, (2, user("a2")));
    // The second session's entry lands in the stream first; the follower
    // must pass over it to the first's.
    append_texts(&second, &["b3"]).await;
    append_texts(&first, &["a3"]).await;
    assert_eq!(next_entry(&mut follower).await, (3, user("a3")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_resumes_after_an_entry_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    append_texts(&log, &["e1", "e2", "e3", "e4"]).await;
    let mut follower = log.follow_after(&js.client(), 2).await.unwrap();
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
    let error = match log.follow_after(&js.client(), 2).await {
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
    let follower = log.follow_after(&js.client(), after).await.unwrap();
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

/// A new session's follower starts on an empty log, so the first entry of a
/// log started again is numbered above the last one delivered; its message
/// id still names another incarnation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_follower_ends_at_an_entry_of_another_incarnation() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    log.ensure_log_async().await.unwrap();
    let (mut follower, old) = follow_then_purge(&js, &log, 0).await;
    let new = another_incarnation(&old);
    let message_id = new.message_id(log.storage_key(), "restart");
    store_directly(&js, &new, 1, &message_id, &user("again")).await;
    assert_ends_with(&mut follower, "another incarnation").await;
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

    let mut follower = log.follow_after(&js.client(), 0).await.unwrap();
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

    let error = match log.follow_after(&js.client(), 0).await {
        Ok(_) => panic!("a follower opened on a closed location"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("deleted"), "{error:#}");
}
