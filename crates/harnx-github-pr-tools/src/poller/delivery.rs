// SPDX-License-Identifier: MIT OR Apache-2.0

//! The poller's view of session delivery, so a broken delivery path can be put in its place.

use async_trait::async_trait;
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget, SessionDelivery};

/// Appends batches to sessions.
#[async_trait]
pub trait BatchDelivery: Send + Sync {
    /// The JetStream context session records are read through.
    fn jetstream(&self) -> &async_nats::jetstream::Context;

    /// Append `text` to the session as a user prompt with `admission_id` and publish
    /// its activation. Delivering an id that is already in the log must replay that
    /// row (no second prompt) and publish the activation again.
    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome>;
}

#[async_trait]
impl BatchDelivery for SessionDelivery {
    fn jetstream(&self) -> &async_nats::jetstream::Context {
        SessionDelivery::jetstream(self)
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        SessionDelivery::deliver_text(self, target, admission_id, text).await
    }
}
