// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`KvBucket`] on a directory of files, which any number of processes on a host may share.
//!
//! A bucket directory holds one `k-*.rec` file per key, plus:
//!
//! - `.lock`: held exclusively for every change. Never deleted, so every process locks the same
//!   file. Readers don't take it: a record is replaced by a rename, so they see the old record
//!   or the new one.
//! - `.revision`: the last revision given out. It belongs to the bucket and not to a key, so a
//!   deleted or expired key that is written again still gets a higher revision.
//! - `t-*.tmp`: a file being written. One left behind by a crash is swept later.
//!
//! A record file is synced before it replaces the old one, so a power loss never leaves a partial
//! record. Syncing the directory is best effort on Unix and not done elsewhere, so a power loss
//! can lose the last write or a newly created bucket.

mod directory;
mod record;

use super::{DeleteOutcome, Entry, KeyWatch, KvBucket, Unavailable, UpdateError};
use crate::cache::privacy::open_lock_file;
use anyhow::Context;
use async_trait::async_trait;
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use directory::{Directory, LOCK};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::sync::OwnedSemaphorePermit;

const WATCH_POLL: Duration = Duration::from_millis(500);

#[cfg(unix)]
const PRIVATE_DIRECTORY: u32 = 0o700;

/// A directory of buckets. Every process that opens the same directory shares its records.
pub struct FileStore {
    root: PathBuf,
    retention: TimeDelta,
    read_only: bool,
    /// Gets a bucket's directory ready for use, or says why it can't be used.
    prepare_bucket: fn(&Path) -> anyhow::Result<()>,
    /// The buckets opened so far, by name.
    opened: Mutex<BTreeMap<String, Directory>>,
}

impl FileStore {
    /// Creates `root` (0700) if missing. Fails if it is not a real directory or can't be written.
    pub fn open(root: &Path, retention: Duration) -> anyhow::Result<Arc<Self>> {
        let retention = TimeDelta::from_std(retention).context("review retention is too long")?;
        let root = absolute(root)?;
        private_directory(&root)?;
        tempfile::tempfile_in(&root)
            .with_context(|| format!("review store {} is not writable", root.display()))?;
        Ok(Arc::new(Self {
            root,
            retention,
            read_only: false,
            prepare_bucket: writable_bucket,
            opened: Mutex::default(),
        }))
    }

    /// An existing store directory, for reading only. Creates nothing. Buckets opened from it take
    /// no lock, refuse every write as unavailable, and read a missing bucket directory as empty.
    /// `sweep` does nothing.
    pub fn open_read_only(root: &Path, retention: Duration) -> anyhow::Result<Arc<Self>> {
        let retention = TimeDelta::from_std(retention).context("review retention is too long")?;
        let root = absolute(root)?;
        fs::read_dir(&root)?;
        Ok(Arc::new(Self {
            root,
            retention,
            read_only: true,
            prepare_bucket: readable_bucket,
            opened: Mutex::default(),
        }))
    }

    /// `name` is `[a-z_]+`. Creates `<root>/<name>/` (0700), unless the store is read-only.
    pub fn bucket(&self, name: &str, record_bytes: usize) -> anyhow::Result<Arc<FileBucket>> {
        anyhow::ensure!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "invalid review bucket name {name:?}"
        );
        let dir = Directory {
            path: self.root.join(name),
            retention: self.retention,
            record_bytes,
            read_only: self.read_only,
        };
        (self.prepare_bucket)(&dir.path)?;
        self.opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), dir.clone());
        Ok(Arc::new(FileBucket {
            dir,
            poll: WATCH_POLL,
        }))
    }

    /// Removes expired records and stale temp files from the buckets this instance has opened.
    /// Anything else under the root may belong to another program, so it is left alone. A bucket
    /// that can't be swept doesn't keep the others from being swept.
    pub async fn sweep(&self) -> Result<(), Unavailable> {
        let opened = self
            .opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut result = Ok(());
        for dir in opened.values().filter(|dir| !dir.read_only) {
            let swept = dir.run("sweep", |dir| dir.exclusive()?.sweep()).await;
            result = result.and(swept);
        }
        result
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// How long a record is kept after it was last written.
    pub fn retention(&self) -> TimeDelta {
        self.retention
    }
}

/// One bucket of a [`FileStore`].
pub struct FileBucket {
    dir: Directory,
    poll: Duration,
}

impl FileBucket {
    /// Refuses a value the bucket's NATS counterpart would refuse too. Callers check first, to
    /// give a better error.
    fn check_size(&self, value: &Bytes) -> Result<(), Unavailable> {
        (value.len() <= self.dir.record_bytes)
            .then_some(())
            .ok_or(Unavailable)
    }
}

#[async_trait]
impl KvBucket for FileBucket {
    async fn get(&self, key: &str) -> Result<Option<Entry>, Unavailable> {
        let key = key.to_owned();
        let record = self
            .dir
            .run("get", move |dir| dir.live_record(&key))
            .await?;
        Ok(record.map(|record| Entry {
            revision: record.revision,
            value: Some(record.value),
        }))
    }

    async fn update(
        &self,
        key: &str,
        value: Bytes,
        expected: u64,
        not_after: Option<DateTime<Utc>>,
    ) -> Result<u64, UpdateError> {
        self.check_size(&value)?;
        let key = key.to_owned();
        self.dir
            .run("update", move |dir| {
                dir.update(&key, value, expected, not_after)
            })
            .await?
    }

    async fn put(&self, key: &str, value: Bytes) -> Result<u64, Unavailable> {
        self.check_size(&value)?;
        let key = key.to_owned();
        self.dir
            .run("put", move |dir| dir.exclusive()?.write(&key, value))
            .await
    }

    async fn delete(&self, key: &str, expected: u64) -> Result<DeleteOutcome, Unavailable> {
        let key = key.to_owned();
        self.dir
            .run("delete", move |dir| dir.exclusive()?.delete(&key, expected))
            .await
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Unavailable> {
        let names = self.dir.run("list", Directory::file_names).await?;
        Ok(names
            .iter()
            .filter_map(|name| record::key_of(name))
            .filter(|key| key.starts_with(prefix))
            .collect())
    }

    async fn watch(
        &self,
        key: &str,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Box<dyn KeyWatch>, Unavailable> {
        Ok(Box::new(FileWatch {
            seen: stored_revision(&self.dir, key).await?,
            dir: self.dir.clone(),
            key: key.to_owned(),
            poll: self.poll,
            _permit: permit,
        }))
    }
}

/// Polls a record's revision, which works on every filesystem and across processes.
struct FileWatch {
    dir: Directory,
    key: String,
    /// The revision last reported, or `None` if there was no file.
    seen: Option<u64>,
    poll: Duration,
    _permit: Arc<OwnedSemaphorePermit>,
}

#[async_trait]
impl KeyWatch for FileWatch {
    /// `seen` only moves when a change is returned, so a cancelled call loses nothing.
    async fn changed(&mut self) -> Result<(), Unavailable> {
        loop {
            let current = stored_revision(&self.dir, &self.key).await?;
            if current != self.seen {
                self.seen = current;
                return Ok(());
            }
            tokio::time::sleep(self.poll).await;
        }
    }
}

async fn stored_revision(dir: &Directory, key: &str) -> Result<Option<u64>, Unavailable> {
    let key = key.to_owned();
    dir.run("watch", move |dir| dir.stored_revision(&key)).await
}

/// `root` as an absolute path. Collecting the components drops a trailing slash, which would
/// follow a link.
fn absolute(root: &Path) -> io::Result<PathBuf> {
    Ok(std::path::absolute(root)?.components().collect())
}

/// Checks that a bucket's directory can be listed or is missing. Later reads only log why they
/// fail, so this is where a caller learns the reason.
fn readable_bucket(path: &Path) -> anyhow::Result<()> {
    existing(fs::read_dir(path))
        .map(drop)
        .with_context(|| format!("list review bucket {}", path.display()))
}

/// Creates a bucket's directory and lock file if missing, and checks that it can be written.
fn writable_bucket(path: &Path) -> anyhow::Result<()> {
    private_directory(path)?;
    // An existing lock file can be writable in a directory that isn't.
    open_lock_file(&path.join(LOCK))
        .and_then(|_| tempfile::tempfile_in(path))
        .with_context(|| format!("review bucket {} is not writable", path.display()))?;
    Ok(())
}

/// Creates `path` (0700) and any missing parents, and requires a real directory there.
fn private_directory(path: &Path) -> anyhow::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(PRIVATE_DIRECTORY);
    }
    builder
        .create(path)
        .with_context(|| format!("can't create review store directory {}", path.display()))?;
    anyhow::ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "review store {} must be a directory, not a link",
        path.display()
    );
    Ok(())
}

/// Turns the error for a missing file into `None`.
fn existing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Runs file work off the async threads. Callers only learn that the store is unavailable, so the
/// log is where the reason goes. Once started the work finishes even if the caller goes away.
async fn logged<T: Send + 'static>(
    operation: &'static str,
    bucket: String,
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, Unavailable> {
    let result = tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)));
    result.map_err(|error| {
        log_failure(operation, &bucket, &error);
        Unavailable
    })
}

fn log_failure(operation: &str, bucket: &str, error: &io::Error) {
    eprintln!("harnx-review file store: {operation} in {bucket} failed: {error}");
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETENTION: Duration = Duration::from_secs(60);
    const BYTES: usize = 64;

    /// The names in `path`, sorted.
    fn listing(path: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_read_only_store_reads_what_a_writer_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let writer = FileStore::open(dir.path(), RETENTION).unwrap();
        let written = writer.bucket("docs", BYTES).unwrap();
        let reader = FileStore::open_read_only(dir.path(), RETENTION).unwrap();
        let read = reader.bucket("docs", BYTES).unwrap();
        for value in ["one", "two"] {
            let revision = written.put("k", value.into()).await.unwrap();
            let entry = Entry {
                revision,
                value: Some(value.into()),
            };
            assert_eq!(read.get("k").await, Ok(Some(entry)));
        }
        assert_eq!(read.keys("").await.unwrap(), ["k"]);
    }

    #[tokio::test]
    async fn a_read_only_store_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert!(FileStore::open_read_only(&missing, RETENTION).is_err());
        assert!(!missing.exists());

        let store = FileStore::open_read_only(dir.path(), RETENTION).unwrap();
        let bucket = store.bucket("docs", BYTES).unwrap();
        assert_eq!(bucket.get("k").await, Ok(None));
        assert_eq!(bucket.keys("").await, Ok(Vec::new()));
        store.sweep().await.unwrap();
        assert!(listing(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn a_read_only_bucket_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        let writer = FileStore::open(dir.path(), RETENTION).unwrap();
        let written = writer.bucket("docs", BYTES).unwrap();
        let revision = written.put("k", "kept".into()).await.unwrap();
        let path = dir.path().join("docs");
        let before = listing(&path);

        let reader = FileStore::open_read_only(dir.path(), RETENTION).unwrap();
        let bucket = reader.bucket("docs", BYTES).unwrap();
        assert_eq!(
            bucket.update("k", "x".into(), revision, None).await,
            Err(UpdateError::Unavailable)
        );
        assert_eq!(bucket.put("new", "x".into()).await, Err(Unavailable));
        assert_eq!(bucket.delete("k", revision).await, Err(Unavailable));
        assert_eq!(listing(&path), before);
        let kept = written.get("k").await.unwrap().unwrap();
        assert_eq!(kept.value.unwrap(), "kept");
    }

    /// A shorter retention makes the record expired for the reader only.
    #[tokio::test]
    async fn a_read_only_store_does_not_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let writer = FileStore::open(dir.path(), RETENTION).unwrap();
        let written = writer.bucket("docs", BYTES).unwrap();
        written.put("k", "old".into()).await.unwrap();
        let reader = FileStore::open_read_only(dir.path(), Duration::ZERO).unwrap();
        let bucket = reader.bucket("docs", BYTES).unwrap();
        assert_eq!(bucket.get("k").await, Ok(None));
        reader.sweep().await.unwrap();
        assert!(written.get("k").await.unwrap().is_some());
    }
}
