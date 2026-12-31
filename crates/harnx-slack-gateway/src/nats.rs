// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the consumers of Slack's messages and of harnx's notices have in common.

use anyhow::Result;
use async_nats::jetstream::{
    self,
    consumer::{pull, Consumer},
    AckKind,
};
use harnx_runtime::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};
use std::{convert::Infallible, time::Duration};

/// How many signs of life a replica gives in the time after which it counts as dead.
pub const SIGNS_OF_LIFE: u32 = 3;

/// Leases that keep replicas from doing the same thing at the same time.
#[derive(Clone)]
pub struct Leases {
    js: jetstream::Context,
    replicas: usize,
    /// How long a lease outlives a replica that gives no sign of life.
    time: Duration,
    /// Names this replica in its leases.
    holder: String,
}

impl Leases {
    pub fn new(js: jetstream::Context, replicas: usize, time: Duration) -> Self {
        let holder = uuid::Uuid::new_v4().to_string();
        Self {
            js,
            replicas,
            time,
            holder,
        }
    }

    /// Take the lease for `scope` of `name`, or `None` while someone has it.
    pub async fn acquire(&self, name: &str, scope: &str) -> Result<Option<NatsSessionLease>> {
        let params = NatsLeaseAcquireParams {
            jetstream: self.js.clone(),
            session_id: name,
            worker_id: self.holder.clone(),
            generation: 0,
            config: NatsLeaseConfig {
                ttl: self.time,
                renew_interval: self.time / SIGNS_OF_LIFE,
                replicas: self.replicas,
                ..Default::default()
            },
            session_metadata: None,
        };
        NatsSessionLease::acquire_scoped(params, scope).await
    }
}

/// Resolve once the lease is lost.
pub async fn lost(lease: &NatsSessionLease) {
    let mut held = lease.lost_watch();
    if lease.is_held() {
        // An error means that nobody renews the lease any more.
        let _ = held.wait_for(|held| !held).await;
    }
}

/// Tell NATS again and again that the delivery is still being worked on.
pub async fn keep_alive(delivery: &jetstream::Message, interval: Duration) -> Infallible {
    loop {
        tokio::time::sleep(interval).await;
        if let Err(error) = delivery.ack_with(AckKind::Progress).await {
            log::debug!("no sign of life sent for {}: {error}", delivery.subject);
        }
    }
}

/// When a cluster recovers it can start the stream over while the consumer keeps its old
/// position. NATS then takes requests and never answers them.
///
/// A wrong answer does no harm: a new consumer only makes the replicas look at threads again.
pub async fn is_past_the_end(
    js: &jetstream::Context,
    consumer: &Consumer<pull::Config>,
    stream: &str,
) -> Result<bool> {
    let consumer = consumer.get_info().await?;
    // Read second, because it only grows.
    let stream = js.get_stream(stream).await?;
    Ok(consumer.delivered.stream_sequence > stream.cached_info().state.last_sequence)
}
