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
    /// The sessions linked to `target`, from every generation. One whose link can't be read is
    /// logged and left out.
    async fn linked(&self, target: &ReviewTarget) -> Result<Vec<Registration>>;

    /// The storage keys of the sessions [`Self::linked`] lists, also of those it can't read.
    async fn linked_keys(&self, target: &ReviewTarget) -> Result<Vec<String>>;

    /// The link of one of those sessions, or `None` if it's gone.
    async fn link(&self, target: &ReviewTarget, storage_key: &str) -> Result<Option<Registration>>;

    /// Appends `text` to the session's log under `admission_id` and wakes its worker.
    async fn deliver_text(
        &self,
        target: &DeliveryTarget,
        admission_id: &str,
        text: &str,
    ) -> anyhow::Result<DeliveryOutcome>;

    /// Logs what became of a delivery.
    fn report(&self, line: &str) {
        eprintln!("harnx-review delivery {line}");
    }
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

    async fn linked_keys(&self, target: &ReviewTarget) -> Result<Vec<String>> {
        self.registrations.sessions_for(target).await
    }

    async fn link(&self, target: &ReviewTarget, storage_key: &str) -> Result<Option<Registration>> {
        self.registrations.get_for(target, storage_key).await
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
