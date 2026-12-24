//! Serve's payload-light admission and execution observation. Worker and legacy
//! frontend replay keep their materialized APIs.

use crate::nats_session::NatsSession;
use crate::nats_session_log::NatsSessionLog;
use anyhow::{Context, Result};
use std::sync::Arc;

mod admission;
mod append;
mod approval;
mod recovery;
pub(super) use append::steered_rows_outstanding_metadata;
pub use recovery::observed_activation_may_be_pending;
mod follow;
mod hitl;
mod interaction;
mod interrupt;
mod output;
mod poll;
mod surface;

/// Mapped serve output retains its advisory fence until the HTTP writer starts
/// the event. Ordinary durable repairs still use `AgentEventSink::emit`.
pub trait ObservedEventSink: harnx_core::event::AgentEventSink {
    fn emit_observed(
        &self,
        envelope: crate::nats_event_sink::AdvisoryEnvelope,
        live: crate::nats_event_sink::LiveEventState,
    );
}

/// Serve-only receipt. The queued receipt owns a single advisory subscription
/// and a pinned durable reader, never an event stream's materialized history.
#[derive(Clone)]
pub struct ObservedPrompt {
    user_msg_id: String,
    user_msg_seq: u64,
    execution_id: Option<String>,
    observer: Arc<tokio::sync::Mutex<Option<crate::nats_event_sink::SessionObserver>>>,
    reader: crate::nats_session_log::DurableObserver,
    initial_cut: crate::nats_session_log::ObserverCut,
    first_follow: Arc<FirstFollow>,
}

/// What admission read that the prompt's first follower takes over.
struct FirstFollow {
    /// The plan through `initial_cut` the receipt was decided from, when
    /// admission had one. The follower takes it and advances it rather than
    /// reading the log from the start again.
    plan: tokio::sync::Mutex<Option<crate::observer_replay::ReplayPlan>>,
    /// The lease key as admission found it, for the follower's watchdog.
    lease_baseline: crate::nats_lease::AdmissionBaseline,
}

impl std::fmt::Debug for ObservedPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObservedPrompt")
            .field("user_msg_id", &self.user_msg_id)
            .field("user_msg_seq", &self.user_msg_seq)
            .field("execution_id", &self.execution_id)
            .finish_non_exhaustive()
    }
}

impl ObservedPrompt {
    // qual:allow(dry, boilerplate) reason: "Receipt identity and cut must remain immutable to downstream serve callers."
    pub fn initial_cut(&self) -> &crate::nats_session_log::ObserverCut {
        &self.initial_cut
    }

    // qual:allow(dry, boilerplate) reason: "Receipt prompt identity cannot be mutated after append."
    pub fn user_msg_id(&self) -> &str {
        &self.user_msg_id
    }
    // qual:allow(dry, boilerplate) reason: "Receipt physical prompt sequence cannot be changed after admission."
    pub fn user_msg_seq(&self) -> u64 {
        self.user_msg_seq
    }
    pub fn execution_id(&self) -> Option<&str> {
        self.execution_id.as_deref()
    }
}

impl PartialEq for ObservedPrompt {
    fn eq(&self, other: &Self) -> bool {
        self.user_msg_id == other.user_msg_id
            && self.user_msg_seq == other.user_msg_seq
            && self.execution_id == other.execution_id
    }
}
impl Eq for ObservedPrompt {}

#[cfg(test)]
mod tests;

impl NatsSession {
    /// Opt frontend control queries into bounded reads under one authorized identity.
    /// Does not subscribe, append, activate, or load transcript payloads.
    // qual:allow(iosp) — Authorization checks bracket reader construction; a new reader is permitted only without an existing identity pin.
    pub async fn with_observer_reads_pinned(
        mut self,
        pinned: Option<&crate::nats_session_log::ObserverCut>,
    ) -> Result<Self> {
        use crate::nats_session_log::DurableObserver;
        let reader = if let Some(cut) = pinned {
            cut.validate().await?;
            anyhow::ensure!(
                cut.identity().storage_key == self.storage_key,
                "observer cut belongs to another session"
            );
            cut.durable_observer()
        } else {
            let metadata = self
                .metadata_store
                .get(&self.storage_key)
                .await?
                .context("session metadata missing")?
                .metadata;
            DurableObserver::new(
                NatsSessionLog::new_with_replicas(
                    self.jetstream.clone(),
                    self.storage_key.clone(),
                    self.attachment_replicas,
                ),
                self.metadata_store.clone(),
                metadata.created_at,
            )
        };
        self.observer_admission = Some(Arc::new(tokio::sync::Mutex::new(reader)));
        Ok(self)
    }
}
