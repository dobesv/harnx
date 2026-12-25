// SPDX-License-Identifier: MIT OR Apache-2.0

//! What [`FileStore`] does beyond the shared contract in `kv_contract.rs`.

use harnx_review::reviews::bucket::{
    files::{FileBucket, FileStore},
    DeleteOutcome, KvBucket, Unavailable, UpdateError,
};
use std::{
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tempfile::TempDir;
use tokio::sync::Semaphore;

const RETENTION: Duration = Duration::from_secs(60);
const BUCKET: &str = "contract";

fn open(root: &Path, retention: Duration) -> (Arc<FileStore>, Arc<FileBucket>) {
    let store = FileStore::open(root, retention).unwrap();
    let bucket = store.bucket(BUCKET, 4096).unwrap();
    (store, bucket)
}

/// The names in the bucket's directory, sorted.
fn files(dir: &TempDir) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir.path().join(BUCKET))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

async fn value(b: &FileBucket, key: &str) -> Option<Vec<u8>> {
    let entry = b.get(key).await.unwrap()?;
    entry.value.map(|value| value.to_vec())
}

#[tokio::test]
async fn deleted_key_reads_absent_and_recreates_from_zero_with_a_higher_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (_, b) = open(dir.path(), RETENTION);
    let r1 = b.update("k", "one".into(), 0, None).await.unwrap();
    assert_eq!(b.delete("k", r1).await.unwrap(), DeleteOutcome::Deleted);
    assert_eq!(b.get("k").await.unwrap(), None);
    let r2 = b.update("k", "two".into(), 0, None).await.unwrap();
    assert!(r2 > r1);
}

#[tokio::test]
async fn expired_record_reads_absent_and_is_replaced_from_zero() {
    let dir = tempfile::tempdir().unwrap();
    let (_, b) = open(dir.path(), Duration::from_millis(200));
    let r1 = b.put("k", "one".into()).await.unwrap();
    b.put("gone", "x".into()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(b.get("k").await.unwrap(), None);
    assert_eq!(
        b.update("k", "x".into(), r1, None).await,
        Err(UpdateError::Conflict)
    );
    let r2 = b.update("k", "two".into(), 0, None).await.unwrap();
    assert!(r2 > r1);
    // Whatever revision the caller names, an expired record is already gone.
    assert_eq!(b.delete("gone", 99).await.unwrap(), DeleteOutcome::Deleted);
    assert!(!files(&dir).contains(&"k-gone.rec".to_owned()));
}

#[tokio::test]
async fn sweep_removes_expired_records_and_old_temp_files_only() {
    let dir = tempfile::tempdir().unwrap();
    let (store, b) = open(dir.path(), RETENTION);
    b.put("fresh", "x".into()).await.unwrap();
    let path = dir.path().join(BUCKET);
    // Written by hand with an old time, so the fresh record can't expire on a slow machine.
    fs::write(
        path.join("k-old.rec"),
        "{\"revision\":1,\"written_at\":\"2020-01-01T00:00:00Z\"}\nx",
    )
    .unwrap();
    fs::write(path.join("t-00000000000000aa.tmp"), "new").unwrap();
    let stale = fs::File::create(path.join("t-00000000000000bb.tmp")).unwrap();
    stale
        .set_modified(SystemTime::now() - Duration::from_secs(600))
        .unwrap();

    store.sweep().await.unwrap();

    assert_eq!(
        files(&dir),
        [
            ".lock",
            ".revision",
            "k-fresh.rec",
            "t-00000000000000aa.tmp"
        ]
    );
}

/// The store directory may be one that something else uses too, lock file and all.
#[tokio::test]
async fn sweep_leaves_a_directory_the_store_did_not_open_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _b) = open(dir.path(), RETENTION);
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    for path in [dir.path().join(BUCKET), other.clone()] {
        fs::write(path.join(".lock"), "").unwrap();
        fs::write(
            path.join("k-old.rec"),
            "{\"revision\":1,\"written_at\":\"2020-01-01T00:00:00Z\"}\nx",
        )
        .unwrap();
        fs::File::create(path.join("t-old.tmp"))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(600))
            .unwrap();
    }

    store.sweep().await.unwrap();

    assert_eq!(files(&dir), [".lock", ".revision"]);
    for name in ["k-old.rec", "t-old.tmp"] {
        assert!(other.join(name).exists(), "{name}");
    }
}

#[tokio::test]
async fn corrupt_record_fails_only_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let (store, b) = open(dir.path(), RETENTION);
    let bad = dir.path().join(BUCKET).join("k-bad.rec");
    fs::write(&bad, "garbage").unwrap();
    assert_eq!(b.get("bad").await, Err(Unavailable));
    b.put("good", "x".into()).await.unwrap();
    assert_eq!(value(&b, "good").await.unwrap(), b"x");
    let mut keys = b.keys("").await.unwrap();
    keys.sort();
    assert_eq!(keys, ["bad", "good"]);
    store.sweep().await.unwrap();
    // Its revision is unknown, so a write that names one can't be checked.
    assert_eq!(
        b.update("bad", "x".into(), 0, None).await,
        Err(UpdateError::Unavailable)
    );
    assert_eq!(b.delete("bad", 1).await, Err(Unavailable));
    assert_eq!(fs::read(&bad).unwrap(), b"garbage");
    // A put doesn't depend on what is there, so it repairs the key.
    let r = b.put("bad", "fixed".into()).await.unwrap();
    assert_eq!(b.get("bad").await.unwrap().unwrap().revision, r);
    assert_eq!(value(&b, "bad").await.unwrap(), b"fixed");
}

/// The header is valid, so only the size makes the record unreadable.
#[tokio::test]
async fn a_record_far_over_the_size_limit_fails_only_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let (store, b) = open(dir.path(), RETENTION);
    let largest = "x".repeat(4096);
    b.put("good", largest.clone().into()).await.unwrap();
    b.put("bad", "x".into()).await.unwrap();
    let bad = dir.path().join(BUCKET).join("k-bad.rec");
    let file = fs::OpenOptions::new().write(true).open(&bad).unwrap();
    file.set_len(64 << 20).unwrap();
    // Not `assert_eq!`, which would print the value.
    assert!(b.get("bad").await.is_err());
    assert_eq!(value(&b, "good").await.unwrap(), largest.as_bytes());
    store.sweep().await.unwrap();
    assert!(bad.exists());
}

#[tokio::test]
async fn sweep_carries_on_past_a_file_it_cannot_handle() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _b) = open(dir.path(), RETENTION);
    let path = dir.path().join(BUCKET);
    // Directory order is arbitrary, so old records on both sides of the bad entry are likely.
    for i in 0..16 {
        fs::write(
            path.join(format!("k-old{i}.rec")),
            "{\"revision\":1,\"written_at\":\"2020-01-01T00:00:00Z\"}\nx",
        )
        .unwrap();
    }
    fs::write(path.join(".revision"), "1").unwrap();
    // A directory can't be read as a record.
    fs::create_dir(path.join("k-dir.rec")).unwrap();
    assert_eq!(store.sweep().await, Err(Unavailable));
    assert_eq!(files(&dir), [".lock", ".revision", "k-dir.rec"]);
}

#[tokio::test]
async fn lost_counter_does_not_reuse_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let (_, b) = open(dir.path(), RETENTION);
    let counter = dir.path().join(BUCKET).join(".revision");
    let mut highest = 0;
    for damage in [None, Some("x")] {
        for key in ["a", "b", "c"] {
            highest = b.put(key, "x".into()).await.unwrap();
        }
        match damage {
            None => fs::remove_file(&counter).unwrap(),
            Some(text) => fs::write(&counter, text).unwrap(),
        }
        let next = b.put("a", "y".into()).await.unwrap();
        assert!(next > highest, "{next} after {highest}, {damage:?}");
    }
}

/// As when the counter alone is restored from a backup.
#[tokio::test]
async fn counter_set_back_does_not_lower_a_keys_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (_, b) = open(dir.path(), RETENTION);
    let counter = dir.path().join(BUCKET).join(".revision");
    let mut last = 0;
    for _ in 0..3 {
        last = b.put("k", "x".into()).await.unwrap();
    }
    fs::write(&counter, "1").unwrap();
    let next = b.put("k", "y".into()).await.unwrap();
    assert!(next > last);
    // Deleting the record must not lose what it says about the revisions given out.
    fs::write(&counter, "1").unwrap();
    assert_eq!(b.delete("k", next).await.unwrap(), DeleteOutcome::Deleted);
    assert!(b.update("k", "z".into(), 0, None).await.unwrap() > next);
}

/// The deleted record may be the only trace of the highest revision.
#[tokio::test]
async fn delete_with_a_lost_counter_does_not_reuse_its_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (_, b) = open(dir.path(), RETENTION);
    b.put("k", "one".into()).await.unwrap();
    let r = b.put("k", "two".into()).await.unwrap();
    fs::remove_file(dir.path().join(BUCKET).join(".revision")).unwrap();
    assert_eq!(b.delete("k", r).await.unwrap(), DeleteOutcome::Deleted);
    assert!(b.update("k", "three".into(), 0, None).await.unwrap() > r);
}

#[tokio::test]
async fn oversized_value_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::open(dir.path(), RETENTION).unwrap();
    let b = store.bucket(BUCKET, 16).unwrap();
    let large = "x".repeat(17);
    assert_eq!(b.put("k", large.clone().into()).await, Err(Unavailable));
    assert_eq!(
        b.update("k", large.into(), 0, None).await,
        Err(UpdateError::Unavailable)
    );
    assert_eq!(files(&dir), [".lock"]);
    b.put("k", "x".repeat(16).into()).await.unwrap();
}

#[tokio::test]
async fn records_survive_reopening_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let (store, b) = open(dir.path(), RETENTION);
    let r1 = b.put("k", "one".into()).await.unwrap();
    drop((store, b));
    let (_, b) = open(dir.path(), RETENTION);
    assert_eq!(value(&b, "k").await.unwrap(), b"one");
    assert!(b.put("k", "two".into()).await.unwrap() > r1);
}

#[cfg(unix)]
#[tokio::test]
async fn store_root_must_be_a_real_writable_directory() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let base = tempfile::tempdir().unwrap();

    let read_only = base.path().join("read-only");
    fs::create_dir(&read_only).unwrap();
    fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500)).unwrap();
    // Permission bits don't stop root.
    if fs::write(read_only.join("probe"), "").is_err() {
        assert!(FileStore::open(&read_only.join("store"), RETENTION).is_err());
        assert!(FileStore::open(&read_only, RETENTION).is_err());
    }

    let file = base.path().join("file");
    fs::write(&file, "x").unwrap();
    assert!(FileStore::open(&file, RETENTION).is_err());

    let link = base.path().join("link");
    symlink(base.path(), &link).unwrap();
    assert!(FileStore::open(&link, RETENTION).is_err());
    assert!(FileStore::open(&link.join(""), RETENTION).is_err());

    let fresh = base.path().join("a/store");
    let (store, b) = open(&fresh, RETENTION);
    b.put("k", "x".into()).await.unwrap();
    assert_eq!(store.root(), fresh);
    let bucket = fresh.join(BUCKET);
    assert_eq!((mode(&fresh), mode(&bucket)), (0o700, 0o700));
    for name in [".lock", ".revision", "k-k.rec"] {
        assert_eq!(mode(&bucket.join(name)), 0o600, "{name}");
    }
}

/// The lock file can still be opened for writing, so it says nothing about the directory.
#[cfg(unix)]
#[tokio::test]
async fn a_read_only_bucket_directory_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (store, _b) = open(dir.path(), RETENTION);
    let path = dir.path().join(BUCKET);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
    // Permission bits don't stop root.
    let enforced = fs::write(path.join("probe"), "").is_err();
    let reopened = store.bucket(BUCKET, 4096);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    if enforced {
        let error = reopened.err().expect("refused").to_string();
        assert!(error.contains("is not writable"), "{error}");
    }
}

#[tokio::test]
async fn watch_sees_a_write_from_another_instance() {
    let dir = tempfile::tempdir().unwrap();
    let (_, reader) = open(dir.path(), RETENTION);
    let (_, writer) = open(dir.path(), RETENTION);
    let permit = Arc::new(Semaphore::new(1)).acquire_owned().await.unwrap();
    let mut watch = reader.watch("k", Arc::new(permit)).await.unwrap();
    writer.put("k", "x".into()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), watch.changed())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(value(&reader, "k").await.unwrap(), b"x");
}

/// A directory without read permission can't be opened to sync it, but files in it can still be
/// replaced and removed.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_directory_sync_does_not_fail_the_change() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (_, b) = open(dir.path(), RETENTION);
    let r1 = b.put("k", "one".into()).await.unwrap();
    let path = dir.path().join(BUCKET);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o300)).unwrap();
    let r2 = b.update("k", "two".into(), r1, None).await;
    let read = value(&b, "k").await;
    let deleted = b.delete("k", r1 + 1).await;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(r2.unwrap(), r1 + 1);
    assert_eq!(read.unwrap(), b"two");
    assert_eq!(deleted.unwrap(), DeleteOutcome::Deleted);
    assert_eq!(b.get("k").await.unwrap(), None);
}
