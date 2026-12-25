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
    /// The buckets opened so far, by name.
    opened: Mutex<BTreeMap<String, Directory>>,
}

impl FileStore {
    /// Creates `root` (0700) if missing. Fails if it is not a real directory or can't be written.
    pub fn open(root: &Path, retention: Duration) -> anyhow::Result<Arc<Self>> {
        let retention = TimeDelta::from_std(retention).context("review retention is too long")?;
        // Collecting the components drops a trailing slash, which would follow a link.
        let root: PathBuf = std::path::absolute(root)?.components().collect();
        private_directory(&root)?;
        tempfile::tempfile_in(&root)
            .with_context(|| format!("review store {} is not writable", root.display()))?;
        Ok(Arc::new(Self {
            root,
            retention,
            opened: Mutex::default(),
        }))
    }

    /// `name` is `[a-z_]+`. Creates `<root>/<name>/` (0700).
    pub fn bucket(&self, name: &str, record_bytes: usize) -> anyhow::Result<Arc<FileBucket>> {
        anyhow::ensure!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "invalid review bucket name {name:?}"
        );
        let path = self.root.join(name);
        private_directory(&path)?;
        // An existing lock file can be writable in a directory that isn't.
        open_lock_file(&path.join(LOCK))
            .and_then(|_| tempfile::tempfile_in(&path))
            .with_context(|| format!("review bucket {} is not writable", path.display()))?;
        let dir = Directory {
            path,
            retention: self.retention,
            record_bytes,
        };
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
        for dir in opened.values() {
            let swept = dir.run("sweep", |dir| dir.exclusive()?.sweep()).await;
            result = result.and(swept);
        }
        result
    }

    pub fn root(&self) -> &Path {
        &self.root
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
