// SPDX-License-Identifier: MIT OR Apache-2.0

//! A store that saves a write and then can't say so.

use async_trait::async_trait;
use bytes::Bytes;
use harnx_review::reviews::bucket::{
    DeleteOutcome, Entry, KeyWatch, KvBucket, Unavailable, UpdateError,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::OwnedSemaphorePermit;

pub struct LostWrites {
    inner: Arc<dyn KvBucket>,
    lose_next: AtomicBool,
}

impl LostWrites {
    pub fn new(inner: Arc<dyn KvBucket>) -> Self {
        Self {
            inner,
            lose_next: AtomicBool::new(false),
        }
    }

    /// The next write is saved, and its writer is told that the store is unavailable.
    pub fn lose_next(&self) {
        self.lose_next.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl KvBucket for LostWrites {
    async fn get(&self, key: &str) -> Result<Option<Entry>, Unavailable> {
        self.inner.get(key).await
    }

    async fn update(
        &self,
        key: &str,
        value: Bytes,
        expected: u64,
        not_after: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<u64, UpdateError> {
        let revision = self.inner.update(key, value, expected, not_after).await?;
        if self.lose_next.swap(false, Ordering::SeqCst) {
            return Err(UpdateError::Unavailable);
        }
        Ok(revision)
    }

    async fn put(&self, key: &str, value: Bytes) -> Result<u64, Unavailable> {
        self.inner.put(key, value).await
    }

    async fn delete(&self, key: &str, expected: u64) -> Result<DeleteOutcome, Unavailable> {
        self.inner.delete(key, expected).await
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Unavailable> {
        self.inner.keys(prefix).await
    }

    async fn watch(
        &self,
        key: &str,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Box<dyn KeyWatch>, Unavailable> {
        self.inner.watch(key, permit).await
    }
}
