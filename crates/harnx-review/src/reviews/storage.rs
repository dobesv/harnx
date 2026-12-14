// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{conflict, unavailable};
use crate::error::{Error, Result};
use async_nats::jetstream::{self, kv};
use harnx_nats_common::{cas, leader_reads};
use serde::{de::DeserializeOwned, Serialize};
use std::time::Duration;

pub(super) const REVIEW_BYTES: usize = 512 * 1024;
pub(super) const VIEWED_BYTES: usize = 128 * 1024;
const BUCKET_BYTES: i64 = 128 * 1024 * 1024;

pub(super) struct ReviewBucket {
    pub kv: kv::Store,
    max_bytes: usize,
}
impl ReviewBucket {
    pub async fn open(
        js: &jetstream::Context,
        name: &str,
        ttl: Duration,
        bytes: usize,
        replicas: usize,
    ) -> anyhow::Result<Self> {
        let kv = crate::kv::open_review_bucket(
            js,
            name,
            crate::kv::ReviewKvPolicy {
                ttl,
                record_bytes: bytes,
                bucket_bytes: BUCKET_BYTES,
                replicas,
            },
        )
        .await?;
        Ok(Self {
            kv,
            max_bytes: bytes,
        })
    }
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }
    pub async fn entry(&self, key: &str) -> Result<Option<kv::Entry>> {
        leader_reads::retry_transient(|| leader_reads::entry(&self.kv, key))
            .await
            .map_err(|_| unavailable())
    }
    pub fn decode<T: DeserializeOwned>(&self, entry: &kv::Entry) -> Result<T> {
        if entry.value.len() > self.max_bytes {
            return Err(unavailable());
        }
        serde_json::from_slice(&entry.value).map_err(|_| unavailable())
    }
    pub async fn write<T: Serialize>(&self, key: &str, value: &T, revision: u64) -> Result<u64> {
        self.write_before(key, value, revision, None).await
    }
    pub async fn write_before<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        revision: u64,
        expires: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<u64> {
        let bytes = serde_json::to_vec(value).map_err(|_| Error::internal())?;
        if bytes.len() > self.max_bytes {
            return Err(Error::limit("review storage limit exceeded; shorten/remove feedback or viewed entries before retrying"));
        }
        cas::update_checked(&self.kv, key.to_owned(), bytes.into(), revision, || {
            std::future::ready(review_write_deadline(expires))
        })
        .await
        .map_err(|error| match error {
            cas::CheckedUpdateError::Check(error) => error,
            cas::CheckedUpdateError::Update(error)
                if error.kind() == kv::UpdateErrorKind::WrongLastRevision =>
            {
                conflict()
            }
            cas::CheckedUpdateError::Update(_) => unavailable(),
        })
    }
    /// CAS deletion cannot remove a concurrent successful edit. Never retry against a newer revision.
    pub async fn delete(&self, key: &str, revision: u64) -> Result<bool> {
        match self.kv.delete_expect_revision(key, Some(revision)).await {
            Ok(()) => Ok(true),
            Err(_) => {
                let current = self.entry(key).await?;
                if current
                    .as_ref()
                    .is_none_or(|e| e.operation != kv::Operation::Put)
                {
                    return Ok(true);
                }
                if current.is_some_and(|e| e.revision != revision) {
                    return Ok(false);
                }
                Err(unavailable())
            }
        }
    }
}

fn review_write_deadline(expires: Option<chrono::DateTime<chrono::Utc>>) -> Result<()> {
    if expires.is_some_and(|expires| chrono::Utc::now() >= expires) {
        Err(super::gone())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn expired_review_write_deadline_fences_every_cas_resend() {
        use chrono::{Duration, Utc};
        assert!(super::review_write_deadline(Some(Utc::now() - Duration::seconds(1))).is_err());
        assert!(super::review_write_deadline(Some(Utc::now() + Duration::seconds(60))).is_ok());
        assert!(super::review_write_deadline(None).is_ok());
    }
}
