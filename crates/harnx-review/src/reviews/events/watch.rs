// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{
    error::Result,
    reviews::{
        config::{WATCH_INACTIVE, WATCH_TIMEOUT},
        random_id,
        storage::ReviewBucket,
        unavailable,
    },
};
use async_nats::jetstream::{
    consumer::{self, push},
    stream::Stream,
};
use futures_util::StreamExt;
use std::{sync::Arc, time::Duration};
use tokio::sync::OwnedSemaphorePermit;

const WATCH_HEARTBEAT: Duration = Duration::from_secs(1);
const WATCH_SILENCE: Duration = Duration::from_secs(3);

/// Header-only exact-key KV watch. One unacked notification bounds broker/client buffering
/// independently of document size and async-nats's connection-wide subscription capacity.
pub(super) struct InvalidationWatch {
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
}
impl InvalidationWatch {
    pub async fn open(
        bucket: &ReviewBucket,
        key: &str,
        client: &async_nats::Client,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<Self> {
        let inbox = client.new_inbox();
        let messages = client
            .subscribe(inbox.clone())
            .await
            .map_err(|_| unavailable())?;
        // Creation uses the same connection, so its round trip also confirms the preceding
        // SUB. Never activate a push consumer before subscribing to its delivery inbox.
        let cleanup = WatchCleanup {
            stream: bucket.kv.stream.clone(),
            name: random_id()?,
            permit: Some(permit),
        };
        bucket
            .kv
            .stream
            .create_consumer(push::Config {
                name: Some(cleanup.name.clone()),
                deliver_subject: inbox,
                filter_subject: format!("$KV.{}.{}", bucket.kv.name, key),
                deliver_policy: consumer::DeliverPolicy::New,
                ack_policy: consumer::AckPolicy::Explicit,
                max_ack_pending: 1,
                headers_only: true,
                idle_heartbeat: WATCH_HEARTBEAT,
                inactive_threshold: WATCH_INACTIVE,
                ..Default::default()
            })
            .await
            .map_err(|_| unavailable())?;
        Ok(Self {
            messages,
            client: client.clone(),
            pending_ack: None,
            alive_until: tokio::time::Instant::now() + WATCH_SILENCE,
            _cleanup: cleanup,
        })
    }
    pub async fn changed(&mut self) -> Result<()> {
        loop {
            if let Some(reply) = &self.pending_ack {
                // Retain the ack across cancellation by an auth deadline. A duplicate ack is
                // harmless; dropping the notification before invalidation would lose a wakeup.
                self.client
                    .publish(reply.clone(), "+ACK".into())
                    .await
                    .map_err(|_| unavailable())?;
                self.pending_ack = None;
                return Ok(());
            }
            let message = tokio::time::timeout_at(self.alive_until, self.messages.next())
                .await
                .map_err(|_| unavailable())?
                .ok_or_else(unavailable)?;
            self.alive_until = tokio::time::Instant::now() + WATCH_SILENCE;
            match message.status {
                Some(async_nats::StatusCode::IDLE_HEARTBEAT) => (),
                Some(_) => return Err(unavailable()),
                None => self.pending_ack = Some(message.reply.ok_or_else(unavailable)?),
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
        tokio::spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(WATCH_TIMEOUT, stream.delete_consumer(&name)).await;
        });
    }
}
