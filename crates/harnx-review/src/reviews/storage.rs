// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    bucket::{DeleteOutcome, Entry, KvBucket, UpdateError},
    conflict, gone, unavailable,
};
use crate::error::{Error, Result};
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;

pub(super) const REVIEW_BYTES: usize = 512 * 1024;
pub(super) const VIEWED_BYTES: usize = 128 * 1024;
pub(super) const BUCKET_BYTES: i64 = 128 * 1024 * 1024;

/// Room an update leaves under the record limit. NATS counts a message's headers towards that limit,
/// and the expected revision travels in one of up to 71 bytes. The broker's refusal would look like an
/// outage, so the write would be resent until it timed out.
const UPDATE_HEADROOM: usize = 128;

/// JSON records in a [`KvBucket`], with a record size limit and the API's review errors.
pub(super) struct ReviewBucket {
    pub(super) kv: Arc<dyn KvBucket>,
    max_bytes: usize,
}
impl ReviewBucket {
    pub fn new(kv: Arc<dyn KvBucket>, max_bytes: usize) -> Self {
        Self { kv, max_bytes }
    }
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }
    /// The latest revision of `key`, which may be a delete marker.
    pub async fn entry(&self, key: &str) -> Result<Option<Entry>> {
        self.kv.get(key).await.map_err(|_| unavailable())
    }
    pub fn decode<T: DeserializeOwned>(&self, entry: &Entry) -> Result<T> {
        let value = entry.value.as_ref().ok_or_else(unavailable)?;
        if value.len() > self.max_bytes {
            return Err(unavailable());
        }
        serde_json::from_slice(value).map_err(|_| unavailable())
    }
    /// Serializes a record, refusing one over `limit` bytes with `too_large` before it reaches the
    /// store, which would only report it as unavailable.
    fn encode<T: Serialize>(value: &T, limit: usize, too_large: &'static str) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(value).map_err(|_| Error::internal())?;
        if bytes.len() > limit {
            return Err(Error::limit(too_large));
        }
        Ok(bytes)
    }
    /// Writes `value` whatever the key holds.
    pub async fn put<T: Serialize>(&self, key: &str, value: &T) -> Result<u64> {
        let too_large = "record exceeds the review storage limit";
        let bytes = Self::encode(value, self.max_bytes, too_large)?;
        self.kv
            .put(key, bytes.into())
            .await
            .map_err(|_| unavailable())
    }
    pub async fn write<T: Serialize>(&self, key: &str, value: &T, revision: u64) -> Result<u64> {
        self.write_before(key, value, revision, None).await
    }
    pub async fn write_before<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        revision: u64,
        expires: Option<DateTime<Utc>>,
    ) -> Result<u64> {
        let bytes = Self::encode(
            value,
            self.max_bytes.saturating_sub(UPDATE_HEADROOM),
            "review storage limit exceeded; remove comments or viewed entries before retrying",
        )?;
        self.kv
            .update(key, bytes.into(), revision, expires)
            .await
            .map_err(|error| match error {
                UpdateError::Conflict => conflict(),
                UpdateError::Expired => gone(),
                UpdateError::Unavailable => unavailable(),
            })
    }
    /// Whether `key` is gone. `false` means it holds a different revision, which was left alone.
    pub async fn delete(&self, key: &str, revision: u64) -> Result<bool> {
        match self.kv.delete(key, revision).await {
            Ok(DeleteOutcome::Deleted) => Ok(true),
            Ok(DeleteOutcome::Conflict) => Ok(false),
            Err(_) => Err(unavailable()),
        }
    }
    /// Keys starting with `prefix`. Some may already be deleted, so read each one's entry.
    pub async fn keys(&self, prefix: &str) -> Result<Vec<String>> {
        self.kv.keys(prefix).await.map_err(|_| unavailable())
    }
}
