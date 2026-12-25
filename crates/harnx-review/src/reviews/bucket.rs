// SPDX-License-Identifier: MIT OR Apache-2.0

//! The key-value operations review state needs, whatever stores it. Every write returns the
//! revision it created, and a later write names the revision it expects to replace, so two
//! writers can't silently overwrite each other.

pub mod files;
pub mod nats;

use async_trait::async_trait;
use bytes::Bytes;
use std::sync::Arc;
use tokio::sync::OwnedSemaphorePermit;

/// The latest revision of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub revision: u64,
    /// `None` when the latest revision is a delete marker. Recreating the key means passing the
    /// marker's revision to [`KvBucket::update`].
    pub value: Option<Bytes>,
}

impl Entry {
    pub fn is_live(&self) -> bool {
        self.value.is_some()
    }
}

/// The store couldn't answer. The outcome of a write that fails this way is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("review store unavailable")]
pub struct Unavailable;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    /// The key's latest revision isn't the expected one.
    #[error("review store revision conflict")]
    Conflict,
    /// `not_after` passed before the write was sent.
    #[error("review store write deadline passed")]
    Expired,
    /// The store couldn't confirm the write; it may have been applied.
    #[error("review store unavailable")]
    Unavailable,
}

impl From<Unavailable> for UpdateError {
    fn from(_: Unavailable) -> Self {
        Self::Unavailable
    }
}

/// Refuses a write whose deadline has passed. Runs right before each attempt to store it, so a
/// write that waited or is retried isn't stored late.
fn check_deadline(not_after: Option<chrono::DateTime<chrono::Utc>>) -> Result<(), UpdateError> {
    if not_after.is_some_and(|not_after| chrono::Utc::now() >= not_after) {
        Err(UpdateError::Expired)
    } else {
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The key is gone, whether this call or an earlier one removed it.
    Deleted,
    /// The key holds a different revision, which was left alone.
    Conflict,
}

/// One bucket of review state.
///
/// Keys are non-empty dot-separated tokens of `[-/_=A-Za-z0-9]`, with no empty token (no
/// leading, trailing or doubled dot); a prefix given to `keys` follows the same rule but may
/// end with a dot or partway through a token. Callers validate them: an implementation may
/// put a key or prefix where other characters have a meaning, as the NATS one does in a subject
/// filter, where they could act as wildcards.
///
/// No method takes a TTL, so the implementation is responsible for expiring each record once
/// its bucket's retention has passed. Nothing else removes viewed state and session links.
#[async_trait]
pub trait KvBucket: Send + Sync {
    /// The latest revision of `key`, or `None` if the store has no record of it. Sees every
    /// acknowledged write.
    ///
    /// A revision is never 0, and each write to a key gets a higher one than any the key had
    /// before, including after the key is deleted or expires and is written again. Callers
    /// delete and overwrite by the revision they read, and submit delivery orders a review's
    /// prompts by it, so a reused or lower one would remove a newer record or drop a prompt.
    async fn get(&self, key: &str) -> Result<Option<Entry>, Unavailable>;

    /// Writes `value` if the latest revision of `key` is `expected`, and returns the new
    /// revision. An `expected` of 0 creates a key that doesn't exist. Once `not_after` has
    /// passed, nothing more is sent to the store.
    async fn update(
        &self,
        key: &str,
        value: Bytes,
        expected: u64,
        not_after: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<u64, UpdateError>;

    /// Writes `value` whatever the key holds, and returns the new revision.
    async fn put(&self, key: &str, value: Bytes) -> Result<u64, Unavailable>;

    /// Deletes `key` if its latest revision is `expected`.
    async fn delete(&self, key: &str, expected: u64) -> Result<DeleteOutcome, Unavailable>;

    /// Every key that starts with `prefix`; an empty prefix lists the whole bucket. The list may
    /// include deleted keys whose markers remain, and may miss a key created while it runs.
    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Unavailable>;

    /// Watches `key` for changes made after this returns. Changes made before the call are not
    /// reported, and ones made while it runs may or may not be, so read the key after opening
    /// the watch. The watch holds `permit` until its
    /// cleanup finishes, so the caller's limit also counts watches still being torn down.
    async fn watch(
        &self,
        key: &str,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Box<dyn KeyWatch>, Unavailable>;
}

/// A live watch on one key. Dropping it ends the watch.
#[async_trait]
pub trait KeyWatch: Send + Sync {
    /// Resolves after one or more changes to the key since it last returned. Changes may be
    /// merged into one notification or reported more than once, so reread the key each time.
    /// Cancelling a call must not lose a change: the next call reports it. After an error the
    /// watch may have missed changes and must not be relied on again: the caller opens a new
    /// one and rereads, or closes its stream.
    async fn changed(&mut self) -> Result<(), Unavailable>;
}

#[cfg(test)]
mod tests {
    use super::check_deadline;
    use chrono::{Duration, Utc};

    #[test]
    fn expired_review_write_deadline_is_refused() {
        assert!(check_deadline(Some(Utc::now() - Duration::seconds(1))).is_err());
        assert!(check_deadline(Some(Utc::now() + Duration::seconds(60))).is_ok());
        assert!(check_deadline(None).is_ok());
    }
}
