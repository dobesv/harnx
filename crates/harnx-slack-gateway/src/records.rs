// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the gateway keeps about threads, in a bucket that every replica uses.
//!
//! A write can reach NATS late, when its replica lost the connection and the thread. So each write
//! names what it replaces, and is refused when that has changed.

mod recent;
mod types;

pub use types::{OpenMessage, ShownRow, Start, SyncRecord, ThreadRecord};

use crate::slack::ThreadRef;
use anyhow::{ensure, Context, Result};
use async_nats::jetstream::{self, kv};
use harnx_nats_common::{cas, leader_reads, markers, recovery, registry};
use serde::{de::DeserializeOwned, Serialize};
use std::time::{Duration, SystemTime};

pub const BUCKET: &str = "harnx_slack";
/// How long a record is kept after it was last written.
const EXPIRY: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// From which age on [`Records::add_sync`] writes a record again. A replica that follows the session
/// usually writes it far more often, so the two rarely meet.
const RENEWAL_AGE: Duration = Duration::from_secs(60 * 60);

fn thread_key(thread: &ThreadRef) -> Result<String> {
    Ok(format!("threads.{}", thread.subject_tokens()?))
}

/// A replica of the next version may have written the record. So it isn't the same as none: it must
/// stay, and a replica that can read it has to do the work.
#[derive(Debug, thiserror::Error)]
#[error("the record {0} can't be read")]
struct Unreadable(String);

/// The records of a session's threads.
#[derive(Debug, Default)]
pub struct SyncThreads {
    pub records: Vec<SyncRecord>,
    /// Whether there are others that can't be read.
    pub has_unreadable: bool,
}

impl SyncThreads {
    pub fn is_empty(&self) -> bool {
        self.records.is_empty() && !self.has_unreadable
    }
}

/// What is stored under a key.
struct Stored<T> {
    record: Option<T>,
    /// What a write has to name to replace it, 0 for nothing.
    revision: u64,
}

#[derive(Clone)]
pub struct Records {
    js: jetstream::Context,
    store: kv::Store,
    renewal_age: Duration,
}

impl Records {
    /// Open the bucket, creating it with `replicas` copies when it is missing.
    pub async fn open(js: &jetstream::Context, replicas: usize) -> Result<Self> {
        let store = registry::ensure_bucket_with_ttl(js, BUCKET, EXPIRY, replicas).await?;
        Ok(Self {
            js: js.clone(),
            store,
            renewal_age: RENEWAL_AGE,
        })
    }

    // qual:test_helper
    pub fn with_renewal_age(mut self, renewal_age: Duration) -> Self {
        self.renewal_age = renewal_age;
        self
    }

    pub async fn thread(&self, thread: &ThreadRef) -> Result<Option<ThreadRecord>> {
        Ok(self.read(&thread_key(thread)?).await?.record)
    }

    /// Replace the thread's record, which has to be `old`. Writing the same one again keeps it for
    /// another 90 days.
    pub async fn put_thread(
        &self,
        thread: &ThreadRef,
        old: Option<&ThreadRecord>,
        new: &ThreadRecord,
    ) -> Result<()> {
        self.replace(thread_key(thread)?, old, new).await
    }

    /// The records of all threads that follow the session.
    pub async fn sync_threads(&self, storage_key: &str) -> Result<SyncThreads> {
        let is_token = storage_key.bytes().all(|byte| byte.is_ascii_alphanumeric());
        // Anything else could match other sessions' records.
        ensure!(
            is_token && !storage_key.is_empty(),
            "not a session's storage key: {storage_key}"
        );
        let filter = format!("{}sync.{storage_key}.>", self.store.prefix);
        let list = || leader_reads::subjects(&self.js, &self.store.stream_name, &filter);
        let mut threads = SyncThreads::default();
        for subject in recovery::read(list).await?.into_keys() {
            let key = subject.strip_prefix(&self.store.prefix);
            match self.read(key.unwrap_or(&subject)).await {
                Ok(stored) => threads.records.extend(stored.record),
                Err(error) if error.is::<Unreadable>() => {
                    log::warn!("{error}");
                    threads.has_unreadable = true;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(threads)
    }

    /// The record as it is now of the thread and session that `record` names.
    pub async fn sync(&self, record: &SyncRecord) -> Result<Option<SyncRecord>> {
        Ok(self.read(&record.key()?).await?.record)
    }

    /// Store the record unless the thread has one for this session. An old one is written again as
    /// it is, so that the sweep, which looks only at what was written lately, finds the session.
    pub async fn add_sync(&self, record: &SyncRecord) -> Result<()> {
        let key = record.key()?;
        loop {
            let entry = self.entry(&key).await?;
            let revision = entry.as_ref().map_or(0, |entry| entry.revision);
            let value = match entry.filter(is_there) {
                Some(entry) if age(&entry) < self.renewal_age => return Ok(()),
                // Not decoded, because a replica of the next version may have written it.
                Some(entry) => entry.value,
                None => json(record).into(),
            };
            match cas::update(&self.store, key.clone(), value, revision).await {
                // Someone was faster. They may have stored a record or removed one.
                Err(error) if error.kind() == kv::UpdateErrorKind::WrongLastRevision => {}
                written => return Ok(written.map(|_| ())?),
            }
        }
    }

    /// Replace the record `old` with one for the same thread and session.
    pub async fn put_sync(&self, old: &SyncRecord, new: &SyncRecord) -> Result<()> {
        self.replace(new.key()?, Some(old), new).await
    }

    /// Remove the record, which has to be `record` if it is still there.
    pub async fn forget_sync(&self, record: &SyncRecord) -> Result<()> {
        let key = record.key()?;
        let stored = self.read::<SyncRecord>(&key).await?;
        let Some(found) = stored.record else {
            return Ok(());
        };
        ensure!(found == *record, "the record {key} has changed meanwhile");
        let purged = markers::purge(&self.store, &key, Some(stored.revision)).await;
        purged.with_context(|| format!("remove the record {key}"))
    }

    /// Fails with [`Unreadable`] when there is a record that this version can't read.
    async fn read<T: DeserializeOwned>(&self, key: &str) -> Result<Stored<T>> {
        let entry = self.entry(key).await?;
        let revision = entry.as_ref().map_or(0, |entry| entry.revision);
        let record = entry
            .filter(is_there)
            .map(|entry| serde_json::from_slice(&entry.value));
        // Without the cause, because it can quote the record, which has text of the session.
        let record = record.transpose().map_err(|_| Unreadable(key.into()))?;
        Ok(Stored { record, revision })
    }

    async fn entry(&self, key: &str) -> Result<Option<kv::Entry>> {
        leader_reads::retry_transient(|| leader_reads::entry(&self.store, key)).await
    }

    async fn replace<T: DeserializeOwned + Serialize + PartialEq>(
        &self,
        key: String,
        old: Option<&T>,
        new: &T,
    ) -> Result<()> {
        let stored = self.read::<T>(&key).await?;
        ensure!(
            stored.record.as_ref() == old,
            "the record {key} has changed meanwhile"
        );
        let written =
            cas::update(&self.store, key.clone(), json(new).into(), stored.revision).await;
        written.with_context(|| format!("store the record {key}"))?;
        Ok(())
    }
}

fn json(record: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(record).expect("a record can be written as JSON")
}

/// Whether the entry holds a record, and not that one was removed.
fn is_there(entry: &kv::Entry) -> bool {
    entry.operation == kv::Operation::Put
}

/// How long ago the entry was written. The broker's clock can be ahead.
fn age(entry: &kv::Entry) -> Duration {
    let written = SystemTime::from(entry.created);
    SystemTime::now()
        .duration_since(written)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::session_identity::session_key;

    #[test]
    fn keys_name_the_session_and_the_thread() {
        let thread = ThreadRef {
            channel: "D1".into(),
            ts: "1700000000.000100".into(),
        };
        assert_eq!(thread_key(&thread).unwrap(), "threads.D1.1700000000-000100");
        let mut record = SyncRecord {
            thread: Some(thread),
            agent: "dev/coder".into(),
            session_id: "s1".into(),
            ..Default::default()
        };
        let session = session_key(Some("dev/coder"), "s1");
        assert_eq!(
            record.key().unwrap(),
            format!("sync.{session}.D1.1700000000-000100")
        );
        record.thread = None;
        assert!(record.key().is_err());
    }
}
