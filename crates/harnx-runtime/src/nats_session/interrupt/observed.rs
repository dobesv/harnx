use super::{
    announce, Accepted, InterruptOutcome, InterruptRequest, NatsSession, NatsSessionLog,
    SessionLogEntry, INTERRUPT_APPEND_TIMEOUT, MAX_CAS_ATTEMPTS,
};
use anyhow::{Context, Result};

mod session;

impl NatsSession {
    /// Serve's invocation-scoped stop uses the same admission head and CAS
    /// fence as the legacy stop, but keeps payloads in the durable log.
    // qual:allow(complexity, max_cognitive=22) reason: "CAS retry preserves terminal, parked and timeout precedence before appending cancellation."
    // qual:allow(complexity, max_cyclomatic=14) reason: "Branches mirror legacy interrupt acceptance and lost-ack retry predicates."
    pub(in crate::nats_session) async fn interrupt_observed_prompt(
        &self,
        prompt_seq: u64,
        reason: &str,
    ) -> Result<InterruptOutcome> {
        tokio::time::timeout(INTERRUPT_APPEND_TIMEOUT, async {
            use crate::observer_replay::EntryKind;
            let request = InterruptRequest {
                session_id: self.storage_key.clone(), cluster: self.config.cluster.clone(),
                replicas: self.attachment_replicas, cancellation_id: format!("prompt-stop:{prompt_seq}"),
                requested_by: self.requester_label(), reason: reason.into(),
            };
            let mut plan = Box::pin(self.observer_plan()).await?;
            let prompt_id = plan.raw().iter().find_map(|row| match &row.kind {
                EntryKind::Message { id, role, .. } if row.source.sequence() == prompt_seq && role.is_user() => id.clone(),
                _ => None,
            });
            let owner = match prompt_id {
                Some(id) => self.metadata_store.prompt_admission(&self.storage_key, &id).await?
                    .map(|record| record.invocation_id.as_str().to_owned()),
                None => None,
            };
            let log = NatsSessionLog::new(self.jetstream.clone(), &self.storage_key);
            for _ in 0..MAX_CAS_ATTEMPTS {
                let head = self.metadata_store.admission_head(&self.storage_key).await?;
                let owns = owner.as_deref().is_some_and(|id| head.as_deref() == Some(id));
                if let Some(first) = plan.raw_terminal_for_prompt(prompt_seq) {
                    let steered_live = owns && crate::nats_session::observed::steered_rows_outstanding_metadata(plan.raw(), plan.effective(), prompt_seq);
                    let boundary = if steered_live {
                        crate::nats_session::steered_terminal_metadata(plan.raw(), prompt_seq).unwrap_or(first.source.sequence())
                    } else { first.source.sequence() };
                    let cancelled = plan.raw().iter().any(|row| row.source.sequence() == boundary && matches!(row.kind, EntryKind::Cancel));
                    if !steered_live || cancelled {
                        return Ok(if cancelled { InterruptOutcome::AlreadyInterrupted { cancel_seq: boundary } } else { InterruptOutcome::Idle });
                    }
                }
                let tail = plan.cut().upper_sequence().max(prompt_seq);
                plan.cut().validate().await?;
                let entry = SessionLogEntry::cancel_request(request.cancellation_id.clone(), request.requested_by.clone());
                if let Some(cancel_seq) = plan.cut().try_append(&log, &entry, Some(tail), &request.cancellation_id).await? {
                    announce(&self.jetstream, &self.client, &self.config.activation_route, Accepted::new(&request, cancel_seq), false);
                    return Ok(InterruptOutcome::Accepted { cancel_seq });
                }
                let mut newer = plan;
                let cut = newer.cut().durable_observer().capture_cut().await?;
                Box::pin(newer.advance(cut)).await?;
                let mut reader = newer.reader();
                for row in newer.raw().iter().filter(|row| row.source.sequence() > tail && matches!(row.kind, EntryKind::Cancel)) {
                    if matches!(reader.read_descriptor(row).await?, SessionLogEntry::Cancel { cancellation_id: Some(id), .. } if id == request.cancellation_id) {
                        let cancel_seq = row.source.sequence();
                        announce(&self.jetstream, &self.client, &self.config.activation_route, Accepted::new(&request, cancel_seq), false);
                        return Ok(InterruptOutcome::Accepted { cancel_seq });
                    }
                }
                plan = newer;
            }
            anyhow::bail!("session log tail kept moving; interrupt not appended after {MAX_CAS_ATTEMPTS} attempts")
        }).await.context("invocation cancellation unconfirmed; external cleanup unknown")?
    }
}
