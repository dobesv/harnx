//! The watch bucket: handle, reads and checked writes.

use super::record::{check_storage_key, decode, encode, unavailable};
use super::{watch_key, PrWatch, StoredPrWatch, WriteError};
use anyhow::{Context, Result};
use async_nats::jetstream::{self, kv};
use harnx_nats_common::{cas, leader_reads};
use tokio::sync::OnceCell;

/// KV bucket holding every watch record.
pub const PR_WATCHES_BUCKET: &str = "harnx_pr_watches";

/// Subject prefix of the bucket's keys.
const SUBJECT_PREFIX: &str = "$KV.harnx_pr_watches.";
const STREAM_NAME: &str = "KV_harnx_pr_watches";

fn stream_missing(kind: &jetstream::context::GetStreamErrorKind) -> bool {
    matches!(
        kind,
        jetstream::context::GetStreamErrorKind::JetStream(error)
            if error.kind() == jetstream::ErrorCode::STREAM_NOT_FOUND
    )
}

/// Handle to the watch bucket.
///
/// Create it with [`PrWatches::new`], which does no I/O. Reads look the bucket
/// up on first use and answer empty while it doesn't exist; a process that
/// owns the watches calls [`PrWatches::ensure`] once to create it.
pub struct PrWatches {
    js: jetstream::Context,
    store: OnceCell<kv::Store>,
}

impl PrWatches {
    pub fn new(js: &jetstream::Context) -> Self {
        Self {
            js: js.clone(),
            store: OnceCell::new(),
        }
    }

    /// Create the bucket, or bring an existing one up to `replicas` and to
    /// per-message TTLs for its deletion markers. Never lowers the replica count.
    pub async fn ensure(js: &jetstream::Context, replicas: usize) -> Result<Self> {
        let store =
            crate::kv_bucket::ensure_marker_bucket(js, PR_WATCHES_BUCKET, "PR watches", replicas)
                .await?;
        let handle = Self::new(js);
        let _ = handle.store.set(store);
        Ok(handle)
    }

    /// The bucket, or `None` while it doesn't exist. Only a definite
    /// `STREAM_NOT_FOUND` means missing; any other failure is an error.
    async fn existing_store(&self) -> Result<Option<&kv::Store>> {
        if let Some(store) = self.store.get() {
            return Ok(Some(store));
        }
        match self.js.get_stream(STREAM_NAME).await {
            Ok(_) => {}
            Err(error) if stream_missing(&error.kind()) => return Ok(None),
            Err(error) => {
                return Err(anyhow::Error::from(error)).context("inspect PR watches bucket");
            }
        }
        let store = self
            .store
            .get_or_try_init(|| async {
                self.js
                    .get_key_value(PR_WATCHES_BUCKET)
                    .await
                    .context("open PR watches bucket")
            })
            .await?;
        Ok(Some(store))
    }

    pub(super) async fn writable_store(&self) -> Result<&kv::Store, WriteError> {
        match self.existing_store().await {
            Ok(Some(store)) => Ok(store),
            Ok(None) => Err(unavailable(anyhow::anyhow!(
                "PR watches bucket {PR_WATCHES_BUCKET} does not exist; call ensure first"
            ))),
            Err(error) => Err(unavailable(error)),
        }
    }

    /// The live record under `key`, with its revision.
    pub(super) async fn read(store: &kv::Store, key: &str) -> Result<Option<StoredPrWatch>> {
        let entry = leader_reads::retry_transient(|| leader_reads::entry(store, key))
            .await
            .with_context(|| format!("read PR watch {key}"))?;
        entry
            .filter(|entry| entry.operation == kv::Operation::Put)
            .map(|entry| decode(key, &entry))
            .transpose()
    }

    /// Write `bytes` under `key`: create it when no `revision` is given,
    /// otherwise replace that revision. A lost race is `Conflict`.
    pub(super) async fn write(
        store: &kv::Store,
        key: &str,
        bytes: Vec<u8>,
        revision: Option<u64>,
    ) -> Result<u64, WriteError> {
        let Some(revision) = revision else {
            return store
                .create(key, bytes.into())
                .await
                .map_err(|error| match error.kind() {
                    kv::CreateErrorKind::AlreadyExists => WriteError::Conflict,
                    _ => unavailable(error),
                });
        };
        cas::update(store, key.to_owned(), bytes.into(), revision)
            .await
            .map_err(|error| match error.kind() {
                kv::UpdateErrorKind::WrongLastRevision => WriteError::Conflict,
                _ => unavailable(error),
            })
    }

    /// One watch, or `None` when it doesn't exist or the bucket doesn't.
    pub async fn get(
        &self,
        storage_key: &str,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<StoredPrWatch>> {
        check_storage_key(storage_key)?;
        let Some(store) = self.existing_store().await? else {
            return Ok(None);
        };
        Self::read(store, &watch_key(storage_key, owner, repo, number)).await
    }

    /// Every watch of one session, whatever its incarnation: callers compare
    /// `session_created_at` against the live session. Another session's
    /// watches never appear, including one whose storage key starts with this
    /// one's. Records that can't be read or decoded are logged and skipped, so
    /// one bad record doesn't hide the rest.
    pub async fn list_for_session(&self, storage_key: &str) -> Result<Vec<StoredPrWatch>> {
        check_storage_key(storage_key)?;
        let filter = format!("{SUBJECT_PREFIX}w.{storage_key}.*");
        let mut watches = self.list_matching(&filter).await?;
        watches.retain(|stored| stored.watch.storage_key == storage_key);
        Ok(watches)
    }

    /// Every watch, for the poller's wake.
    pub async fn list_all(&self) -> Result<Vec<StoredPrWatch>> {
        self.list_matching(&format!("{SUBJECT_PREFIX}w.>")).await
    }

    async fn list_matching(&self, filter: &str) -> Result<Vec<StoredPrWatch>> {
        let Some(store) = self.existing_store().await? else {
            return Ok(Vec::new());
        };
        let subjects = leader_reads::subjects(&self.js, STREAM_NAME, filter)
            .await
            .context("list PR watches")?;
        let keys = subjects
            .keys()
            .filter_map(|subject| subject.strip_prefix(SUBJECT_PREFIX));
        let reads = futures_util::future::join_all(
            keys.map(|key| async move { (key, Self::read(store, key).await) }),
        )
        .await;
        let mut watches: Vec<StoredPrWatch> = reads
            .into_iter()
            .filter_map(|(key, read)| {
                read.map_err(|error| log::warn!("skipped PR watch {key}: {error:#}"))
                    .ok()
                    .flatten()
            })
            .collect();
        watches.sort_by_key(|stored| stored.watch.key());
        Ok(watches)
    }

    /// Replace a record, provided it is still at `revision`. The key comes
    /// from the record itself. Returns the new revision.
    pub async fn update_checked(&self, watch: &PrWatch, revision: u64) -> Result<u64, WriteError> {
        check_storage_key(&watch.storage_key).map_err(unavailable)?;
        let store = self.writable_store().await?;
        let bytes = encode(watch).map_err(unavailable)?;
        Self::write(store, &watch.key(), bytes, Some(revision)).await
    }

    /// Delete a record, provided it is still at `revision`. A record already
    /// deleted or rewritten since is a [`WriteError::Conflict`].
    pub async fn delete_checked(
        &self,
        storage_key: &str,
        owner: &str,
        repo: &str,
        number: u64,
        revision: u64,
    ) -> Result<(), WriteError> {
        check_storage_key(storage_key).map_err(unavailable)?;
        let store = self.writable_store().await?;
        let key = watch_key(storage_key, owner, repo, number);
        harnx_nats_common::markers::purge(store, &key, Some(revision))
            .await
            .map_err(|error| match error.kind() {
                kv::PurgeErrorKind::WrongLastRevision => WriteError::Conflict,
                _ => unavailable(error),
            })
    }
}
