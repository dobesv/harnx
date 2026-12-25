// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`KvBucket`] on a NATS JetStream key-value bucket.

use super::{DeleteOutcome, Entry, KeyWatch, KvBucket, Unavailable, UpdateError};
use crate::reviews::{
    config::{WATCH_INACTIVE, WATCH_TIMEOUT},
    random_id,
};
use async_nats::jetstream::{
    self,
    consumer::{self, push},
    kv,
    stream::Stream,
};
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use harnx_nats_common::{cas, leader_reads};
use std::{sync::Arc, time::Duration};
use tokio::sync::OwnedSemaphorePermit;

const WATCH_HEARTBEAT: Duration = Duration::from_secs(1);
const WATCH_SILENCE: Duration = Duration::from_secs(3);

pub struct NatsBucket {
    kv: kv::Store,
    js: jetstream::Context,
    client: async_nats::Client,
}

/// The limits a bucket is created with. An existing bucket must already have the same ones.
pub struct BucketPolicy {
    pub ttl: Duration,
    pub record_bytes: usize,
    pub bucket_bytes: i64,
    pub replicas: usize,
}

impl NatsBucket {
    /// Creates the bucket, or opens an existing one if its policy matches.
    pub async fn open(
        js: &jetstream::Context,
        name: &str,
        policy: BucketPolicy,
    ) -> anyhow::Result<Self> {
        // The broker stores the record limit as an i32, where a negative value means unlimited.
        anyhow::ensure!(
            policy.record_bytes > 0 && i32::try_from(policy.record_bytes).is_ok(),
            "review bucket record limit must be between 1 and {} bytes",
            i32::MAX
        );
        let kv = crate::kv::open_review_bucket(
            js,
            name,
            crate::kv::ReviewKvPolicy {
                ttl: policy.ttl,
                record_bytes: policy.record_bytes,
                bucket_bytes: policy.bucket_bytes,
                replicas: policy.replicas,
            },
        )
        .await?;
        Ok(Self {
            kv,
            js: js.clone(),
            client: js.client(),
        })
    }
}

#[async_trait]
impl KvBucket for NatsBucket {
    async fn get(&self, key: &str) -> Result<Option<Entry>, Unavailable> {
        let entry = leader_reads::retry_transient(|| leader_reads::entry(&self.kv, key))
            .await
            .map_err(|_| Unavailable)?;
        Ok(entry.map(|entry| Entry {
            revision: entry.revision,
            value: (entry.operation == kv::Operation::Put).then_some(entry.value),
        }))
    }

    async fn update(
        &self,
        key: &str,
        value: Bytes,
        expected: u64,
        not_after: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<u64, UpdateError> {
        cas::update_checked(&self.kv, key.to_owned(), value, expected, || {
            std::future::ready(check_deadline(not_after))
        })
        .await
        .map_err(|error| match error {
            cas::CheckedUpdateError::Check(error) => error,
            cas::CheckedUpdateError::Update(error)
                if error.kind() == kv::UpdateErrorKind::WrongLastRevision =>
            {
                UpdateError::Conflict
            }
            cas::CheckedUpdateError::Update(_) => UpdateError::Unavailable,
        })
    }

    async fn put(&self, key: &str, value: Bytes) -> Result<u64, Unavailable> {
        self.kv.put(key, value).await.map_err(|_| Unavailable)
    }

    /// The expected revision keeps this from removing a concurrent successful edit. Never retry
    /// against a newer revision.
    async fn delete(&self, key: &str, expected: u64) -> Result<DeleteOutcome, Unavailable> {
        if self
            .kv
            .delete_expect_revision(key, Some(expected))
            .await
            .is_ok()
        {
            return Ok(DeleteOutcome::Deleted);
        }
        match self.get(key).await?.filter(Entry::is_live) {
            None => Ok(DeleteOutcome::Deleted),
            Some(current) if current.revision != expected => Ok(DeleteOutcome::Conflict),
            Some(_) => Err(Unavailable),
        }
    }

    async fn keys(&self, prefix: &str) -> Result<Vec<String>, Unavailable> {
        let bucket = &self.kv.name;
        let subject_prefix = format!("$KV.{bucket}.");
        // `>` only matches whole tokens, so list everything under the prefix's last complete
        // token and let `starts_with` narrow a partial one.
        let parent = prefix.rfind('.').map_or("", |dot| &prefix[..=dot]);
        let subjects = leader_reads::subjects(
            &self.js,
            &format!("KV_{bucket}"),
            &format!("{subject_prefix}{parent}>"),
        )
        .await
        .map_err(|_| Unavailable)?;
        Ok(subjects
            .keys()
            .filter_map(|subject| subject.strip_prefix(&subject_prefix))
            .filter(|key| key.starts_with(prefix))
            .map(str::to_owned)
            .collect())
    }

    async fn watch(
        &self,
        key: &str,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Box<dyn KeyWatch>, Unavailable> {
        let watch = NatsWatch::open(&self.kv, key, &self.client, permit).await?;
        Ok(Box::new(watch))
    }
}

/// Header-only exact-key KV watch. One unacked notification bounds broker/client buffering
/// independently of document size and async-nats's connection-wide subscription capacity.
struct NatsWatch {
    messages: async_nats::Subscriber,
    client: async_nats::Client,
    pending_ack: Option<async_nats::Subject>,
    alive_until: tokio::time::Instant,
    _cleanup: WatchCleanup,
}
struct WatchCleanup {
    stream: Stream,
    name: String,
    permit: Option<Arc<OwnedSemaphorePermit>>,
    /// The runtime the watch was opened on. Cleanup is spawned there, so the watch can be
    /// dropped from a thread that isn't inside a runtime.
    runtime: tokio::runtime::Handle,
}
impl NatsWatch {
    async fn open(
        bucket: &kv::Store,
        key: &str,
        client: &async_nats::Client,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Self, Unavailable> {
        let inbox = client.new_inbox();
        let messages = client
            .subscribe(inbox.clone())
            .await
            .map_err(|_| Unavailable)?;
        // Creation uses the same connection, so its round trip also confirms the preceding
        // SUB. Never activate a push consumer before subscribing to its delivery inbox.
        let cleanup = WatchCleanup {
            stream: bucket.stream.clone(),
            name: random_id().map_err(|_| Unavailable)?,
            permit: Some(permit),
            runtime: tokio::runtime::Handle::current(),
        };
        bucket
            .stream
            .create_consumer(push::Config {
                name: Some(cleanup.name.clone()),
                deliver_subject: inbox,
                filter_subject: format!("$KV.{}.{}", bucket.name, key),
                deliver_policy: consumer::DeliverPolicy::New,
                ack_policy: consumer::AckPolicy::Explicit,
                max_ack_pending: 1,
                headers_only: true,
                idle_heartbeat: WATCH_HEARTBEAT,
                inactive_threshold: WATCH_INACTIVE,
                ..Default::default()
            })
            .await
            .map_err(|_| Unavailable)?;
        Ok(Self {
            messages,
            client: client.clone(),
            pending_ack: None,
            alive_until: tokio::time::Instant::now() + WATCH_SILENCE,
            _cleanup: cleanup,
        })
    }
}
#[async_trait]
impl KeyWatch for NatsWatch {
    async fn changed(&mut self) -> Result<(), Unavailable> {
        loop {
            if let Some(reply) = &self.pending_ack {
                // Retain the ack across cancellation by an auth deadline. A duplicate ack is
                // harmless; dropping the notification before invalidation would lose a wakeup.
                self.client
                    .publish(reply.clone(), "+ACK".into())
                    .await
                    .map_err(|_| Unavailable)?;
                self.pending_ack = None;
                return Ok(());
            }
            let message = tokio::time::timeout_at(self.alive_until, self.messages.next())
                .await
                .map_err(|_| Unavailable)?
                .ok_or(Unavailable)?;
            self.alive_until = tokio::time::Instant::now() + WATCH_SILENCE;
            match message.status {
                Some(async_nats::StatusCode::IDLE_HEARTBEAT) => (),
                Some(_) => return Err(Unavailable),
                None => self.pending_ack = Some(message.reply.ok_or(Unavailable)?),
            }
        }
    }
}
impl Drop for WatchCleanup {
    fn drop(&mut self) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        let stream = self.stream.clone();
        let name = self.name.clone();
        // Admission stays held through cleanup; reconnect churn cannot abandon unbounded consumers.
        self.runtime.spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(WATCH_TIMEOUT, stream.delete_consumer(&name)).await;
        });
    }
}

/// Runs before every send, so a write that is retried stops being resent once its deadline passes.
fn check_deadline(not_after: Option<chrono::DateTime<chrono::Utc>>) -> Result<(), UpdateError> {
    if not_after.is_some_and(|not_after| chrono::Utc::now() >= not_after) {
        Err(UpdateError::Expired)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn expired_review_write_deadline_fences_every_cas_resend() {
        use chrono::{Duration, Utc};
        assert!(super::check_deadline(Some(Utc::now() - Duration::seconds(1))).is_err());
        assert!(super::check_deadline(Some(Utc::now() + Duration::seconds(60))).is_ok());
        assert!(super::check_deadline(None).is_ok());
    }
}
