// SPDX-License-Identifier: MIT OR Apache-2.0

use super::{
    config::{AUTH_BUCKET_BYTES, AUTH_RECORD_BYTES, FLOW_SECONDS, SESSION_SECONDS},
    login_required, unavailable,
};
use crate::error::{Error, Result};
use async_nats::jetstream::{self, kv};
use chrono::{DateTime, Utc};
use harnx_credentials::{envelope, Keyring};
use harnx_nats_common::{
    cas::{self, CheckedUpdateError},
    leader_reads,
};
use serde::{de::DeserializeOwned, Serialize};
use std::{sync::Arc, time::Duration};

pub(super) struct AuthBucket {
    kv: kv::Store,
    keys: Arc<Keyring>,
}
pub(super) struct AuthVersion<T> {
    pub revision: u64,
    pub value: T,
}
impl AuthBucket {
    pub async fn open(
        js: &jetstream::Context,
        name: &str,
        ttl: u64,
        replicas: usize,
        keys: Arc<Keyring>,
    ) -> anyhow::Result<Self> {
        let kv = crate::kv::open_review_bucket(
            js,
            name,
            crate::kv::ReviewKvPolicy {
                ttl: Duration::from_secs(ttl),
                record_bytes: AUTH_RECORD_BYTES,
                bucket_bytes: AUTH_BUCKET_BYTES,
                replicas,
            },
        )
        .await?;
        Ok(Self { kv, keys })
    }
    pub async fn read<T: DeserializeOwned>(&self, key: &str) -> Result<Option<AuthVersion<T>>> {
        let entry = leader_reads::retry_transient(|| leader_reads::entry(&self.kv, key))
            .await
            .map_err(|_| unavailable())?;
        let Some(entry) = entry.filter(|e| e.operation == kv::Operation::Put) else {
            return Ok(None);
        };
        let value = envelope::open(&self.keys, &self.kv.name, key, &entry.value)
            .map_err(|_| unavailable())?;
        Ok(Some(AuthVersion {
            revision: entry.revision,
            value,
        }))
    }
    pub async fn write<T: Serialize>(&self, key: &str, value: &T, revision: u64) -> Result<u64> {
        self.write_before(key, value, revision, None).await
    }
    pub async fn write_before<T: Serialize>(
        &self,
        key: &str,
        value: &T,
        revision: u64,
        deadline: Option<DateTime<Utc>>,
    ) -> Result<u64> {
        let bytes =
            envelope::seal(&self.keys, &self.kv.name, key, value).map_err(|_| unavailable())?;
        check_record_size(bytes.len())?;
        cas::update_checked(&self.kv, key.to_owned(), bytes.into(), revision, || {
            std::future::ready(check_deadline(deadline))
        })
        .await
        .map_err(write_error)
    }
}
fn check_record_size(bytes: usize) -> Result<()> {
    if bytes > AUTH_RECORD_BYTES {
        Err(Error::limit("auth record exceeds storage limit"))
    } else {
        Ok(())
    }
}
fn check_deadline(deadline: Option<DateTime<Utc>>) -> Result<()> {
    if deadline.is_some_and(|d| Utc::now() >= d) {
        Err(login_required())
    } else {
        Ok(())
    }
}
fn write_error(error: CheckedUpdateError<Error>) -> Error {
    match error {
        CheckedUpdateError::Check(error) => error,
        CheckedUpdateError::Update(error)
            if error.kind() == kv::UpdateErrorKind::WrongLastRevision =>
        {
            conflict()
        }
        CheckedUpdateError::Update(_) => unavailable(),
    }
}
pub(super) struct AuthStorage {
    pub flows: AuthBucket,
    pub sessions: AuthBucket,
}
impl AuthStorage {
    pub async fn open(
        js: &jetstream::Context,
        replicas: usize,
        keys: Arc<Keyring>,
    ) -> anyhow::Result<Self> {
        let flows = AuthBucket::open(
            js,
            "harnx_review_oauth_flows",
            FLOW_SECONDS,
            replicas,
            keys.clone(),
        )
        .await?;
        let sessions = AuthBucket::open(
            js,
            "harnx_review_browser_sessions",
            SESSION_SECONDS,
            replicas,
            keys,
        )
        .await?;
        Ok(Self { flows, sessions })
    }
}
pub(super) fn conflict() -> Error {
    Error::new(
        axum::http::StatusCode::CONFLICT,
        "auth_conflict",
        "authentication changed; retry request",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expired_lease_and_oversized_record_are_rejected_before_publish() {
        assert!(check_deadline(Some(Utc::now() - chrono::Duration::seconds(1))).is_err());
        assert!(check_deadline(Some(Utc::now() + chrono::Duration::seconds(60))).is_ok());
        assert!(check_record_size(AUTH_RECORD_BYTES + 1).is_err());
    }
}
