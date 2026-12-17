// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a delivery goes: the sessions linked to a review, and the prompt each one gets.
//! A trait so delivery ordering can be tested without NATS.

use crate::{
    error::Result,
    model::ReviewTarget,
    reviews::registrations::{Registration, Registrations},
};
use async_trait::async_trait;
use harnx_session_delivery::{DeliveryOutcome, DeliveryTarget, SessionDelivery};
use std::sync::Arc;

#[async_trait]
pub(super) trait Outbox: Send + Sync {
    /// The sessions linked to `target`, from every generation.
    async fn linked(&self, target: &ReviewTarget) -> Result<Vec<Registration>>;

    /// Appends `text` to the session's log under `admission_id` and wakes its worker.
    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome>;
}

/// The real outbox: session links in the registrations bucket, prompts into session logs.
pub(super) struct Sessions {
    pub(super) registrations: Arc<Registrations>,
    pub(super) sessions: SessionDelivery,
}

#[async_trait]
impl Outbox for Sessions {
    async fn linked(&self, target: &ReviewTarget) -> Result<Vec<Registration>> {
        self.registrations.list_for(target).await
    }

    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome> {
        self.sessions.deliver_text(target, admission_id, text).await
    }
}
