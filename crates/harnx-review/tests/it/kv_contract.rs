// SPDX-License-Identifier: MIT OR Apache-2.0

//! What every [`KvBucket`] implementation must do. Each behavior is a function over
//! `Arc<dyn KvBucket>`, given an empty bucket, so any implementation can run the same checks.

use crate::nats_reviews::fixture::ReviewFixture;
use harnx_review::{
    model::ReviewTarget,
    reviews::{
        bucket::{
            files::FileStore,
            nats::{BucketPolicy, NatsBucket},
            DeleteOutcome, Entry, KvBucket, UpdateError,
        },
        registrations::{Registration, Registrations, Route},
    },
};
use ring::rand::{SecureRandom, SystemRandom};
use std::{sync::Arc, task::Poll, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub async fn absent_key_reads_none(b: Arc<dyn KvBucket>) {
    assert_eq!(b.get("a.b").await.unwrap(), None);
}
pub async fn create_then_update_checks_the_revision(b: Arc<dyn KvBucket>) {
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    assert!(r1 > 0);
    assert!(matches!(
        b.update("k", "x".into(), 0, None).await,
        Err(UpdateError::Conflict)
    ));
    assert!(matches!(
        b.update("k", "x".into(), r1 + 99, None).await,
        Err(UpdateError::Conflict)
    ));
    let r2 = b.update("k", "two".into(), r1, None).await.unwrap();
    assert!(r2 > r1);
    let e = b.get("k").await.unwrap().unwrap();
    assert_eq!((e.revision, e.value.as_deref()), (r2, Some(&b"two"[..])));
}
pub async fn update_past_its_deadline_is_refused(b: Arc<dyn KvBucket>) {
    let past = chrono::Utc::now() - chrono::Duration::seconds(1);
    assert!(matches!(
        b.update("k", "v".into(), 0, Some(past)).await,
        Err(UpdateError::Expired)
    ));
    assert_eq!(b.get("k").await.unwrap(), None);
}
pub async fn delete_only_at_the_expected_revision(b: Arc<dyn KvBucket>) {
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    let r2 = b.update("k", "two".into(), r1, None).await.unwrap();
    assert_eq!(b.delete("k", r1).await.unwrap(), DeleteOutcome::Conflict);
    assert_eq!(b.delete("k", r2).await.unwrap(), DeleteOutcome::Deleted);
    assert_eq!(b.delete("k", r2).await.unwrap(), DeleteOutcome::Deleted); // already gone
    assert!(!b.get("k").await.unwrap().is_some_and(|e| e.is_live()));
}
pub async fn recreate_after_delete_uses_the_marker_revision(b: Arc<dyn KvBucket>) {
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    b.delete("k", r1).await.unwrap();
    let expected = b.get("k").await.unwrap().map_or(0, |e| e.revision);
    let r2 = b.update("k", "again".into(), expected, None).await.unwrap();
    assert!(r2 > r1);
}
pub async fn put_overwrites_and_keys_lists_by_prefix(b: Arc<dyn KvBucket>) {
    b.put("r.1.s.a", "1".into()).await.unwrap();
    b.put("r.1.s.a", "2".into()).await.unwrap();
    b.put("r.1.s.b", "3".into()).await.unwrap();
    b.put("r.2.s.a", "4".into()).await.unwrap();
    b.put("r.10.s.a", "5".into()).await.unwrap();
    let mut keys = b.keys("r.1.s.").await.unwrap();
    keys.sort();
    assert_eq!(keys, ["r.1.s.a", "r.1.s.b"]);
    // A prefix is plain text: it may end partway through a token.
    let mut keys = b.keys("r.1").await.unwrap();
    keys.sort();
    assert_eq!(keys, ["r.1.s.a", "r.1.s.b", "r.10.s.a"]);
    let mut keys = b.keys("r.1.").await.unwrap();
    keys.sort();
    assert_eq!(keys, ["r.1.s.a", "r.1.s.b"]);
    assert_eq!(
        b.get("r.1.s.a").await.unwrap().unwrap().value.as_deref(),
        Some(&b"2"[..])
    );
    assert_eq!(b.keys("").await.unwrap().len(), 4);
}
pub async fn watch_reports_each_change_to_its_key_only(b: Arc<dyn KvBucket>) {
    let permit = Arc::new(
        Arc::new(tokio::sync::Semaphore::new(1))
            .acquire_owned()
            .await
            .unwrap(),
    );
    let mut w = b.watch("k", permit).await.unwrap();
    b.put("other", "x".into()).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), w.changed())
            .await
            .is_err()
    );
    b.put("k", "1".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.changed())
        .await
        .unwrap()
        .unwrap();
}
/// Spawned rather than joined, so that a store that blocks its thread still sees real contention.
pub async fn concurrent_updates_have_exactly_one_winner(b: Arc<dyn KvBucket>) {
    let expected = b.update("k", "start".into(), 0, None).await.unwrap();
    let writers: Vec<_> = (0..8)
        .map(|i| {
            let b = b.clone();
            tokio::spawn(async move {
                let value = format!("v{i}");
                let result = b.update("k", value.clone().into(), expected, None).await;
                (value, result)
            })
        })
        .collect();
    let mut winners = Vec::new();
    for writer in writers {
        match writer.await.unwrap() {
            (value, Ok(revision)) => winners.push((revision, value)),
            (_, Err(UpdateError::Conflict)) => (),
            (value, Err(error)) => panic!("{value}: {error:?}"),
        }
    }
    assert_eq!(winners.len(), 1, "{winners:?}");
    let (revision, value) = winners.remove(0);
    let e = b.get("k").await.unwrap().unwrap();
    assert_eq!(
        (e.revision, e.value.as_deref()),
        (revision, Some(value.as_bytes()))
    );
}
pub async fn delete_racing_update_has_one_winner(b: Arc<dyn KvBucket>) {
    for round in 0..8 {
        let key = format!("k.{round}");
        let r = b.update(&key, "start".into(), 0, None).await.unwrap();
        let delete = tokio::spawn({
            let (b, key) = (b.clone(), key.clone());
            async move { b.delete(&key, r).await }
        });
        let update = tokio::spawn({
            let (b, key) = (b.clone(), key.clone());
            async move { b.update(&key, "v".into(), r, None).await }
        });
        let (deleted, updated) = (delete.await.unwrap(), update.await.unwrap());
        let live = b.get(&key).await.unwrap().filter(Entry::is_live);
        match (deleted, updated) {
            (Ok(DeleteOutcome::Conflict), Ok(revision)) => {
                let e = live.expect("the update won, so the key is live");
                assert_eq!(
                    (e.revision, e.value.as_deref()),
                    (revision, Some(&b"v"[..]))
                );
            }
            (Ok(DeleteOutcome::Deleted), Err(UpdateError::Conflict)) => assert_eq!(live, None),
            outcome => panic!("expected exactly one winner, got {outcome:?}"),
        }
    }
}
pub async fn absent_key_edges(b: Arc<dyn KvBucket>) {
    assert!(matches!(
        b.update("k", "v".into(), 7, None).await,
        Err(UpdateError::Conflict)
    ));
    assert_eq!(b.delete("k", 7).await.unwrap(), DeleteOutcome::Deleted);
}
pub async fn watch_reports_update_and_delete(b: Arc<dyn KvBucket>) {
    let (_, permit) = watch_permit().await;
    let mut w = b.watch("k", permit).await.unwrap();
    let r = b.update("k", "v".into(), 0, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.changed())
        .await
        .unwrap()
        .unwrap();
    // The update may be reported again, so only a watch opened after it isolates the delete.
    let (_, permit) = watch_permit().await;
    let mut w = b.watch("k", permit).await.unwrap();
    assert_eq!(b.delete("k", r).await.unwrap(), DeleteOutcome::Deleted);
    tokio::time::timeout(Duration::from_secs(5), w.changed())
        .await
        .unwrap()
        .unwrap();
}
pub async fn cancelled_wait_does_not_lose_a_change(b: Arc<dyn KvBucket>) {
    let (_, permit) = watch_permit().await;
    let mut w = b.watch("k", permit).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), w.changed())
            .await
            .is_err()
    );
    b.put("k", "v".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), w.changed())
        .await
        .unwrap()
        .unwrap();

    // Cancel a wait that is already in flight while its change is on the way. The first watch may
    // report the earlier change again, so only a fresh one isolates this change.
    let (_, permit) = watch_permit().await;
    let mut w = b.watch("k", permit).await.unwrap();
    b.put("k", "2".into()).await.unwrap();
    let pending = {
        let mut wait = std::pin::pin!(w.changed());
        match futures_util::poll!(wait.as_mut()) {
            Poll::Ready(result) => {
                result.unwrap();
                false
            }
            Poll::Pending => true,
        }
    };
    if pending {
        tokio::time::timeout(Duration::from_secs(5), w.changed())
            .await
            .unwrap()
            .unwrap();
    }
}
pub async fn watch_holds_its_permit_until_dropped(b: Arc<dyn KvBucket>) {
    let (permits, permit) = watch_permit().await;
    let w = b.watch("k", permit).await.unwrap();
    assert_eq!(permits.available_permits(), 0);
    drop(w);
    tokio::time::timeout(Duration::from_secs(5), async {
        while permits.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("dropping the watch releases its permit");
}

/// The only permit of a semaphore, and the semaphore to watch it being released.
async fn watch_permit() -> (Arc<Semaphore>, Arc<OwnedSemaphorePermit>) {
    let permits = Arc::new(Semaphore::new(1));
    let permit = permits.clone().acquire_owned().await.unwrap();
    (permits, Arc::new(permit))
}

/// Opens an empty bucket. The caller keeps the fixture, which owns the broker, until it's done.
async fn nats_bucket(f: &ReviewFixture) -> Arc<dyn KvBucket> {
    let mut random = [0u8; 8];
    SystemRandom::new().fill(&mut random).unwrap();
    let name = format!("kv_contract_{:016x}", u64::from_be_bytes(random));
    let bucket = NatsBucket::open(
        &f.auth.js,
        &name,
        BucketPolicy {
            ttl: Duration::from_secs(60),
            record_bytes: 4096,
            bucket_bytes: 1024 * 1024,
            replicas: 1,
        },
    )
    .await
    .unwrap();
    Arc::new(bucket)
}

#[tokio::test]
async fn nats_absent_key_reads_none() {
    let f = ReviewFixture::new().await;
    absent_key_reads_none(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_create_then_update_checks_the_revision() {
    let f = ReviewFixture::new().await;
    create_then_update_checks_the_revision(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_update_past_its_deadline_is_refused() {
    let f = ReviewFixture::new().await;
    update_past_its_deadline_is_refused(nats_bucket(&f).await).await;
}

/// `ReviewBucket` leaves room for this header under the record limit.
#[tokio::test]
async fn nats_counts_the_revision_header_towards_the_record_limit() {
    let f = ReviewFixture::new().await;
    let kv = f
        .auth
        .js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "header_size".into(),
            max_value_size: 4096,
            ..Default::default()
        });
    let kv = kv.await.unwrap();
    // No header, so all of the limit is for the value.
    let revision = kv.put("k", vec![b'x'; 4096].into()).await.unwrap();
    let header = |revision: u64| {
        format!("NATS/1.0\r\nNats-Expected-Last-Subject-Sequence: {revision}\r\n\r\n").len()
    };
    let room = 4096 - header(revision);
    let refused = kv.update("k", vec![b'x'; room + 1].into(), revision);
    let refused = refused.await.unwrap_err().to_string();
    assert!(refused.contains("maximum"), "{refused}");
    let fits = kv.update("k", vec![b'x'; room].into(), revision);
    fits.await.unwrap();
    assert_eq!(header(u64::MAX), 71);
}

#[tokio::test]
async fn nats_delete_only_at_the_expected_revision() {
    let f = ReviewFixture::new().await;
    delete_only_at_the_expected_revision(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_recreate_after_delete_uses_the_marker_revision() {
    let f = ReviewFixture::new().await;
    recreate_after_delete_uses_the_marker_revision(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_put_overwrites_and_keys_lists_by_prefix() {
    let f = ReviewFixture::new().await;
    put_overwrites_and_keys_lists_by_prefix(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_watch_reports_each_change_to_its_key_only() {
    let f = ReviewFixture::new().await;
    watch_reports_each_change_to_its_key_only(nats_bucket(&f).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_concurrent_updates_have_exactly_one_winner() {
    let f = ReviewFixture::new().await;
    concurrent_updates_have_exactly_one_winner(nats_bucket(&f).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nats_delete_racing_update_has_one_winner() {
    let f = ReviewFixture::new().await;
    delete_racing_update_has_one_winner(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_absent_key_edges() {
    let f = ReviewFixture::new().await;
    absent_key_edges(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_watch_reports_update_and_delete() {
    let f = ReviewFixture::new().await;
    watch_reports_update_and_delete(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_cancelled_wait_does_not_lose_a_change() {
    let f = ReviewFixture::new().await;
    cancelled_wait_does_not_lose_a_change(nats_bucket(&f).await).await;
}

#[tokio::test]
async fn nats_watch_holds_its_permit_until_dropped() {
    let f = ReviewFixture::new().await;
    watch_holds_its_permit_until_dropped(nats_bucket(&f).await).await;
}

/// Opens an empty bucket. The caller keeps the directory until it's done.
async fn file_bucket(dir: &tempfile::TempDir) -> Arc<dyn KvBucket> {
    FileStore::open(dir.path(), Duration::from_secs(60))
        .unwrap()
        .bucket("contract", 4096)
        .unwrap()
}

#[tokio::test]
async fn files_absent_key_reads_none() {
    let dir = tempfile::tempdir().unwrap();
    absent_key_reads_none(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_create_then_update_checks_the_revision() {
    let dir = tempfile::tempdir().unwrap();
    create_then_update_checks_the_revision(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_update_past_its_deadline_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    update_past_its_deadline_is_refused(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_delete_only_at_the_expected_revision() {
    let dir = tempfile::tempdir().unwrap();
    delete_only_at_the_expected_revision(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_recreate_after_delete_uses_the_marker_revision() {
    let dir = tempfile::tempdir().unwrap();
    recreate_after_delete_uses_the_marker_revision(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_put_overwrites_and_keys_lists_by_prefix() {
    let dir = tempfile::tempdir().unwrap();
    put_overwrites_and_keys_lists_by_prefix(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_watch_reports_each_change_to_its_key_only() {
    let dir = tempfile::tempdir().unwrap();
    watch_reports_each_change_to_its_key_only(file_bucket(&dir).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_concurrent_updates_have_exactly_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    concurrent_updates_have_exactly_one_winner(file_bucket(&dir).await).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_delete_racing_update_has_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    delete_racing_update_has_one_winner(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_absent_key_edges() {
    let dir = tempfile::tempdir().unwrap();
    absent_key_edges(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_watch_reports_update_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    watch_reports_update_and_delete(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_cancelled_wait_does_not_lose_a_change() {
    let dir = tempfile::tempdir().unwrap();
    cancelled_wait_does_not_lose_a_change(file_bucket(&dir).await).await;
}

#[tokio::test]
async fn files_watch_holds_its_permit_until_dropped() {
    let dir = tempfile::tempdir().unwrap();
    watch_holds_its_permit_until_dropped(file_bucket(&dir).await).await;
}

/// Two stores on one directory, which share nothing in memory, as two processes would.
#[tokio::test(flavor = "multi_thread")]
async fn files_two_instances_concurrent_updates_have_exactly_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let buckets = [file_bucket(&dir).await, file_bucket(&dir).await];
    let expected = buckets[0]
        .update("k", "start".into(), 0, None)
        .await
        .unwrap();
    let mut writers = tokio::task::JoinSet::new();
    for i in 0..8 {
        let b = buckets[i % 2].clone();
        writers.spawn(async move {
            let value = format!("v{i}");
            let result = b.update("k", value.clone().into(), expected, None).await;
            (result, value)
        });
    }
    let (mut winners, losers): (Vec<_>, Vec<_>) = writers
        .join_all()
        .await
        .into_iter()
        .partition(|(result, _)| result.is_ok());
    assert_eq!(winners.len(), 1, "{winners:?}");
    for (result, _) in losers {
        assert_eq!(result, Err(UpdateError::Conflict));
    }
    let (revision, value) = winners.remove(0);
    let revision = revision.unwrap();
    for b in buckets {
        let e = b.get("k").await.unwrap().unwrap();
        assert_eq!(
            (e.revision, e.value.as_deref()),
            (revision, Some(value.as_bytes()))
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_two_instances_delete_racing_update_has_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let (deleter, updater) = (file_bucket(&dir).await, file_bucket(&dir).await);
    for round in 0..8 {
        let key = format!("k.{round}");
        let r = updater.update(&key, "start".into(), 0, None).await.unwrap();
        let delete = tokio::spawn({
            let (b, key) = (deleter.clone(), key.clone());
            async move { b.delete(&key, r).await }
        });
        let update = tokio::spawn({
            let (b, key) = (updater.clone(), key.clone());
            async move { b.update(&key, "v".into(), r, None).await }
        });
        let (deleted, updated) = (delete.await.unwrap(), update.await.unwrap());
        let live = deleter.get(&key).await.unwrap();
        match (deleted, updated) {
            (Ok(DeleteOutcome::Conflict), Ok(revision)) => {
                let e = live.expect("the update won, so the key is live");
                assert_eq!(
                    (e.revision, e.value.as_deref()),
                    (revision, Some(&b"v"[..]))
                );
            }
            (Ok(DeleteOutcome::Deleted), Err(UpdateError::Conflict)) => assert_eq!(live, None),
            outcome => panic!("expected exactly one winner, got {outcome:?}"),
        }
    }
}

/// Not part of the shared contract: another store may report a deleted key as absent.
#[tokio::test]
async fn nats_deleted_key_reads_as_a_newer_marker() {
    let f = ReviewFixture::new().await;
    let b = nats_bucket(&f).await;
    let deleted = b.update("k", "one".into(), 0, None).await.unwrap();
    b.delete("k", deleted).await.unwrap();
    let marker = b.get("k").await.unwrap();
    assert!(
        matches!(marker, Some(Entry { value: None, revision }) if revision > deleted),
        "{marker:?}"
    );
}

#[tokio::test]
async fn oversized_session_link_is_refused_before_it_is_stored() {
    let f = ReviewFixture::new().await;
    let registrations = Registrations::with_bucket(nats_bucket(&f).await);
    let target = ReviewTarget::Commit {
        repo_id: 1,
        head_sha: "a".repeat(40),
    };
    let row = Registration {
        v: 1,
        storage_key: "b".repeat(64),
        session_id: "session".into(),
        agent: Some("a".repeat(5_000)),
        cluster: "__local__".into(),
        route: Route::Cluster,
        generation: "generation".into(),
        session_created_at: chrono::Utc::now(),
        registered_at: chrono::Utc::now().to_rfc3339(),
    };
    let error = registrations.put_for(&target, &row).await.unwrap_err();
    assert_eq!(error.code, "resource_limit");
    assert_eq!(error.message, "record exceeds the review storage limit");
    assert_eq!(registrations.list_for(&target).await.unwrap(), []);
}
