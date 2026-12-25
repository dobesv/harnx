// SPDX-License-Identifier: MIT OR Apache-2.0

//! One bucket's directory: its lock, its revision counter and the changes the lock guards.
//! Errors stay `io::Error` here; [`Directory::run`] logs them once and hides them from callers.

use super::{
    super::{check_deadline, DeleteOutcome, UpdateError},
    existing, logged,
    record::{self, Record},
};
use crate::{cache::privacy::open_lock_file, policy, reviews::random_id};
use bytes::Bytes;
use chrono::{DateTime, TimeDelta, Utc};
use std::{
    fs::{self, File, TryLockError},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const LOCK: &str = ".lock";
const REVISION: &str = ".revision";
const LOCK_LIMIT: Duration = Duration::from_secs(10);
/// Far longer than a write takes, so a temp file this old has no writer.
const STALE_TEMP: Duration = Duration::from_secs(5 * 60);
/// Windows refuses to replace a file while another process, such as a virus scanner, has it open.
const RENAME_RETRIES: usize = if cfg!(windows) { 5 } else { 0 };
const RENAME_DELAY: Duration = Duration::from_millis(20);
/// From winerror.h.
const ERROR_SHARING_VIOLATION: i32 = 32;

/// A bucket's files, how long its records live and how large their values may be.
#[derive(Clone)]
pub(super) struct Directory {
    pub(super) path: PathBuf,
    pub(super) retention: TimeDelta,
    pub(super) record_bytes: usize,
    /// Refuses every change, and allows the directory to be missing.
    pub(super) read_only: bool,
}

impl Directory {
    /// Runs file work for this bucket off the async threads, logging it if it fails.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        operation: &'static str,
        work: impl FnOnce(&Self) -> io::Result<T> + Send + 'static,
    ) -> Result<T, super::Unavailable> {
        let dir = self.clone();
        logged(operation, self.bucket_name(), move || work(&dir)).await
    }

    fn bucket_name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn record(&self, key: &str) -> PathBuf {
        self.path.join(record::file_name(key))
    }

    /// The record `key` holds, unless it has expired.
    pub(super) fn live_record(&self, key: &str) -> io::Result<Option<Record>> {
        let path = self.record(key);
        let limit = record::HEADER_BYTES.saturating_add(self.record_bytes);
        // The extra byte shows that the file is over the limit without reading the rest of it.
        let Some(bytes) = record::read_at_most(&path, limit.saturating_add(1))? else {
            return Ok(None);
        };
        let record = Some(bytes)
            .filter(|bytes| bytes.len() <= limit)
            .and_then(|bytes| record::decode(&bytes))
            .ok_or_else(|| record::unreadable(&path))?;
        Ok(Some(record).filter(|record| !record::expired(record.written_at, self.retention)))
    }

    /// The revision in `key`'s file, expired or not, or `None` if there is no file.
    pub(super) fn stored_revision(&self, key: &str) -> io::Result<Option<u64>> {
        Ok(record::read_stamp(&self.record(key))?.map(|stamp| stamp.revision))
    }

    /// Names that aren't UTF-8 are left out: nothing here creates one.
    pub(super) fn file_names(&self) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        let entries = match fs::read_dir(&self.path) {
            Err(error) if self.read_only && error.kind() == ErrorKind::NotFound => {
                return Ok(names)
            }
            entries => entries?,
        };
        for entry in entries {
            names.extend(entry?.file_name().into_string().ok());
        }
        Ok(names)
    }

    /// Waits for the bucket's lock, which every change needs. A lock belongs to its open file, so
    /// each call opens the file again: two tasks of one process exclude each other too.
    pub(super) fn exclusive(&self) -> io::Result<Locked<'_>> {
        if self.read_only {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "the store is open for reading only",
            ));
        }
        let started = Instant::now();
        let file = open_lock_file(&self.path.join(LOCK))?;
        let mut delay = Duration::from_millis(policy::LOCK_POLL_MIN_MILLIS);
        loop {
            match file.try_lock() {
                Ok(()) => {
                    return Ok(Locked {
                        dir: self,
                        _lock: file,
                    })
                }
                Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_LIMIT => (),
                Err(TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "timed out waiting for the lock",
                    ))
                }
                Err(TryLockError::Error(error)) => return Err(error),
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(policy::LOCK_POLL_MAX_MILLIS));
        }
    }

    /// The outer error is a failure to log; the inner one is an answer.
    pub(super) fn update(
        &self,
        key: &str,
        value: Bytes,
        expected: u64,
        not_after: Option<DateTime<Utc>>,
    ) -> io::Result<Result<u64, UpdateError>> {
        if let Err(expired) = check_deadline(not_after) {
            return Ok(Err(expired));
        }
        let locked = self.exclusive()?;
        // Waiting for the lock may have taken until the deadline.
        if let Err(expired) = check_deadline(not_after) {
            return Ok(Err(expired));
        }
        if locked.live_revision(key)?.unwrap_or(0) != expected {
            return Ok(Err(UpdateError::Conflict));
        }
        locked.write(key, value).map(Ok)
    }
}

/// A bucket whose lock is held until this is dropped. Every change goes through it.
pub(super) struct Locked<'a> {
    dir: &'a Directory,
    _lock: File,
}

impl Locked<'_> {
    /// The revision `key` holds, or `None` if it has no record or an expired one.
    fn live_revision(&self, key: &str) -> io::Result<Option<u64>> {
        Ok(record::read_stamp(&self.dir.record(key))?
            .filter(|stamp| !record::expired(stamp.written_at, self.dir.retention))
            .map(|stamp| stamp.revision))
    }

    pub(super) fn write(&self, key: &str, value: Bytes) -> io::Result<u64> {
        let path = self.dir.record(key);
        let revision = self
            .last_revision(&path)?
            .checked_add(1)
            .ok_or_else(|| io::Error::other("the bucket has no revisions left"))?;
        // The counter goes first: a crash in between skips a revision instead of reusing one.
        self.store_counter(revision)?;
        let record = Record {
            revision,
            written_at: Utc::now(),
            value,
        };
        self.replace(&path, &record::encode(&record))?;
        self.sync();
        Ok(revision)
    }

    pub(super) fn delete(&self, key: &str, expected: u64) -> io::Result<DeleteOutcome> {
        if self
            .live_revision(key)?
            .is_some_and(|revision| revision != expected)
        {
            return Ok(DeleteOutcome::Conflict);
        }
        self.remove(&self.dir.record(key))?;
        self.sync();
        Ok(DeleteOutcome::Deleted)
    }

    /// Removes a record, which may be the only trace of the highest revision given out if the
    /// counter was lost or set back, so the counter is brought up to date before it goes away.
    fn remove(&self, record: &Path) -> io::Result<()> {
        let last = self.last_revision(record)?;
        if self.counter()? != Some(last) {
            self.store_counter(last)?;
            self.sync();
        }
        existing(fs::remove_file(record)).map(|_| ())
    }

    /// The number in the counter file, or `None` if it is missing or damaged.
    fn counter(&self) -> io::Result<Option<u64>> {
        let bytes = existing(fs::read(self.dir.path.join(REVISION)))?;
        Ok(bytes.and_then(|bytes| std::str::from_utf8(&bytes).ok()?.trim().parse().ok()))
    }

    fn store_counter(&self, revision: u64) -> io::Result<()> {
        self.replace(
            &self.dir.path.join(REVISION),
            revision.to_string().as_bytes(),
        )
    }

    /// The last revision given out, as far as a change to `record` needs to know. The record's
    /// own revision counts too: a counter restored from a backup may be behind it.
    fn last_revision(&self, record: &Path) -> io::Result<u64> {
        let last = match self.counter()? {
            Some(revision) => revision,
            None => self.highest_stored()?,
        };
        Ok(last.max(decodable_revision(record)?))
    }

    fn highest_stored(&self) -> io::Result<u64> {
        let mut highest = 0;
        for name in self.dir.file_names()? {
            if record::key_of(&name).is_some() {
                highest = highest.max(decodable_revision(&self.dir.path.join(name))?);
            }
        }
        Ok(highest)
    }

    /// Replaces `target` in one step, so a reader sees its old content or all of the new.
    fn replace(&self, target: &Path, bytes: &[u8]) -> io::Result<()> {
        let id = random_id().map_err(io::Error::other)?;
        let mut temp = tempfile::Builder::new()
            .prefix(&format!("t-{}", &id[..16]))
            .suffix(".tmp")
            .rand_bytes(0)
            .tempfile_in(&self.dir.path)
            // tempfile puts the path in its message, which must stay out of the log.
            .map_err(|error| io::Error::from(error.kind()))?;
        temp.as_file_mut().write_all(bytes)?;
        temp.as_file().sync_all()?;
        let mut retries = RENAME_RETRIES;
        while let Err(failed) = temp.persist(target) {
            if retries == 0 || !target_in_use(&failed.error) {
                return Err(failed.error);
            }
            retries -= 1;
            temp = failed.file;
            std::thread::sleep(RENAME_DELAY);
        }
        Ok(())
    }

    /// Makes renames and removals so far survive a power loss, where the filesystem can. The
    /// change is already in place and some filesystems refuse this for every directory, so a
    /// failure is only logged.
    fn sync(&self) {
        #[cfg(unix)]
        if let Err(error) = File::open(&self.dir.path).and_then(|dir| dir.sync_all()) {
            super::log_failure("directory sync", &self.dir.bucket_name(), &error);
        }
    }

    /// Goes through every file even if some fail, and returns the first error.
    pub(super) fn sweep(&self) -> io::Result<()> {
        let mut result = Ok(());
        for name in self.dir.file_names()? {
            result = result.and(self.sweep_file(&name));
        }
        result
    }

    fn sweep_file(&self, name: &str) -> io::Result<()> {
        let path = self.dir.path.join(name);
        if record::key_of(name).is_some() {
            self.sweep_record(&path)
        } else if name.starts_with("t-") && name.ends_with(".tmp") {
            sweep_temp(&path)
        } else {
            Ok(())
        }
    }

    fn sweep_record(&self, path: &Path) -> io::Result<()> {
        let Some(start) = record::read_start(path)? else {
            return Ok(());
        };
        match record::decode_stamp(&start) {
            Some(stamp) if record::expired(stamp.written_at, self.dir.retention) => {
                self.remove(path)
            }
            Some(_) => Ok(()),
            None => {
                eprintln!(
                    "harnx-review cleanup in {} skipped an {}",
                    self.dir.bucket_name(),
                    record::unreadable(path)
                );
                Ok(())
            }
        }
    }
}

/// The revision of the record at `path`, or 0 if there is none or it is damaged. A failed read is
/// an error, since it may hide a high revision.
fn decodable_revision(path: &Path) -> io::Result<u64> {
    let start = record::read_start(path)?;
    let stamp = start.and_then(|start| record::decode_stamp(&start));
    Ok(stamp.map_or(0, |stamp| stamp.revision))
}

/// Whether a rename failed because another process may have its target open.
fn target_in_use(error: &io::Error) -> bool {
    // Rust gives a Windows sharing violation no `ErrorKind` of its own.
    let sharing = cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION);
    sharing || error.kind() == ErrorKind::PermissionDenied
}

fn sweep_temp(path: &Path) -> io::Result<()> {
    let Some(metadata) = existing(fs::symlink_metadata(path))? else {
        return Ok(());
    };
    // A modification time in the future counts as recent.
    if metadata
        .modified()?
        .elapsed()
        .is_ok_and(|age| age > STALE_TEMP)
    {
        existing(fs::remove_file(path))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_record_is_named_without_its_directory() {
        let base = tempfile::tempdir().unwrap();
        let dir = Directory {
            path: base.path().to_owned(),
            retention: TimeDelta::seconds(60),
            record_bytes: 64,
            read_only: false,
        };
        fs::write(dir.record("r.1"), "garbage").unwrap();
        for error in [
            dir.live_record("r.1").err().unwrap(),
            dir.stored_revision("r.1").unwrap_err(),
        ] {
            assert_eq!(error.to_string(), "unreadable record k-r.1.rec");
        }
    }

    #[test]
    fn write_errors_do_not_name_the_path() {
        let base = tempfile::tempdir().unwrap();
        let dir = Directory {
            path: base.path().join("bucket"),
            retention: TimeDelta::seconds(60),
            record_bytes: 64,
            read_only: false,
        };
        fs::create_dir(&dir.path).unwrap();
        let locked = dir.exclusive().unwrap();
        let missing = Directory {
            path: base.path().join("missing"),
            ..dir.clone()
        };
        let locked = Locked {
            dir: &missing,
            _lock: locked._lock,
        };
        let error = locked.replace(&missing.record("k"), b"x").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        let root = base.path().to_str().unwrap();
        assert!(!error.to_string().contains(root), "{error}");
    }
}
