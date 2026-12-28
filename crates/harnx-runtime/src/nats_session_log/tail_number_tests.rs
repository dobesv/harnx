use super::cohort_test_support::*;
use super::fenced_tests::user;
use super::location::{resolve, Freshness};
use super::*;
use crate::nats_session_metadata::{metadata_key, SessionMetadata, SessionMetadataStore};
use crate::session_log_layout::SessionLogLayout;

async fn append_texts(log: &NatsSessionLog, count: u64) {
    for i in 1..=count {
        log.append_event_async(&user(&format!("e{i}")))
            .await
            .unwrap();
    }
}

fn assert_deleted(result: Result<u64>) {
    match result {
        Ok(number) => panic!("a deleted transcript answered tail number {number}"),
        Err(error) => assert!(format!("{error:#}").contains("deleted"), "{error:#}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_legacy_tail_number_is_the_stream_s_last_sequence() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = NatsSessionLog::new_with_replicas(js.clone(), new_id(), 1);
    append_texts(&log, 3).await;
    assert_eq!(log.tail_number_async().await.unwrap(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_legacy_stream_is_an_error_and_is_not_created() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let id = new_id();
    let log = NatsSessionLog::new_with_replicas(js.clone(), &id, 1);
    let error = log.tail_number_async().await.unwrap_err();
    assert!(is_stream_not_found(&error), "{error:?}");
    assert!(format!("{error:#}").contains(&id), "{error:#}");
    assert!(js.get_stream(stream_name_for_session(&id)).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cohort_tail_number_counts_only_its_own_session() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (first, second) = two_sessions(&js).await;
    append_texts(&first, 2).await;
    append_texts(&second, 5).await;
    assert_eq!(first.tail_number_async().await.unwrap(), 2);
    assert_eq!(second.tail_number_async().await.unwrap(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_cohort_log_has_tail_number_zero() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let log = cohort_log(&js, AGENT, &new_id()).await;
    assert_eq!(log.tail_number_async().await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_or_removed_cohort_log_has_no_tail_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    // A closed location is a deleted transcript, even with its entries left.
    let id = new_id();
    let metadata = record(AGENT, &id, SessionLogLayout::Cohort);
    create_record(&js, &metadata).await;
    let closing = NatsSessionLog::for_agent(js.clone(), AGENT, &id).with_replicas(1);
    append_texts(&closing, 1).await;
    let mut closed = location_in(&metadata);
    closed.closed = true;
    put_record(&js, &with_location(&metadata, &closed)).await;
    // This process learns of the close, as the deleting one would.
    resolve(&js, closing.storage_key(), Freshness::Fresh)
        .await
        .unwrap();
    assert_deleted(closing.tail_number_async().await);

    // So is a session whose record is gone and whose entries were purged.
    let gone = cohort_log(&js, AGENT, &new_id()).await;
    append_texts(&gone, 1).await;
    let location = location_of(&js, &gone).await;
    purge(&js, &location).await;
    SessionMetadataStore::ensure(&js, 1)
        .await
        .unwrap()
        .kv_store()
        .delete(metadata_key(gone.storage_key()))
        .await
        .unwrap();
    assert_deleted(gone.tail_number_async().await);
}

/// A log of two entries in `layout`, its record, and the log a follower of
/// it would be on.
async fn followed(
    js: &jetstream::Context,
    layout: SessionLogLayout,
) -> (NatsSessionLog, SessionMetadata, FollowedLog) {
    let metadata = record(AGENT, &new_id(), layout);
    create_record(js, &metadata).await;
    let log = NatsSessionLog::new_with_replicas(js.clone(), metadata.storage_key(), 1);
    append_texts(&log, 2).await;
    let follower = log.follow_after(&js.client(), 0, None).await.unwrap();
    (log, metadata, follower.log())
}

fn ended_by(answer: Result<u64>) -> LogEnded {
    let error = answer.unwrap_err();
    let ended = error.downcast_ref::<LogEndedError>();
    ended.unwrap_or_else(|| panic!("{error:#}")).ended
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_log_has_its_own_tail_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    for layout in [SessionLogLayout::Legacy, SessionLogLayout::Cohort] {
        let (log, _, followed) = followed(&js, layout).await;
        assert_eq!(log.tail_number_of(&followed).await.unwrap(), 2);
    }
}

/// This process's cache still names the old location, whose entries are
/// still there, so only the record can tell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_log_that_was_replaced_has_no_tail_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, followed) = followed(&js, SessionLogLayout::Cohort).await;
    created_again_with_an_entry(&js, &metadata, &location_in(&metadata)).await;
    assert_eq!(log.tail_number_async().await.unwrap(), 2, "a stale answer");
    let answer = log.tail_number_of(&followed).await;
    assert_eq!(ended_by(answer), LogEnded::CreatedAgain);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_log_that_was_deleted_has_no_tail_number() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, followed) = followed(&js, SessionLogLayout::Cohort).await;
    purge(&js, &location_in(&metadata)).await;
    purge_record(&js, log.storage_key()).await;
    let answer = log.tail_number_of(&followed).await;
    assert_eq!(ended_by(answer), LogEnded::Deleted);
}

/// Nothing tells a deleted legacy session from one whose stream isn't there
/// yet, so its missing stream stays the error it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_legacy_log_ends_with_its_stream() {
    let Some((_server, js)) = broker().await else {
        return;
    };
    let (log, metadata, followed) = followed(&js, SessionLogLayout::Legacy).await;
    let stream = stream_name_for_session(log.storage_key());
    js.delete_stream(&stream).await.unwrap();
    let error = log.tail_number_of(&followed).await.unwrap_err();
    assert!(is_stream_not_found(&error), "{error:#}");
    assert!(!log_ended(&error), "{error:#}");
    assert!(js.get_stream(&stream).await.is_err(), "it was created");

    let again = record(AGENT, &metadata.session_id, SessionLogLayout::Cohort);
    put_record(&js, &again).await;
    let answer = log.tail_number_of(&followed).await;
    assert_eq!(ended_by(answer), LogEnded::CreatedAgain);
}

/// Such a stream's info can come from a replica that lacks the last entries.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_followed_legacy_log_without_a_leader_has_no_tail_number() {
    let id = new_id();
    let stream = stream_name_for_session(&id);
    let Some((_server, js)) = broker_without_leader_for(&stream).await else {
        return;
    };
    js.create_stream(jetstream::stream::Config {
        name: stream,
        subjects: vec![subject_for_session(&id)],
        ..Default::default()
    })
    .await
    .unwrap();
    let log = NatsSessionLog::new(js, id);
    let error = log.tail_number_of(&FollowedLog::Legacy).await.unwrap_err();
    assert!(format!("{error:#}").contains("has no leader"), "{error:#}");
}
