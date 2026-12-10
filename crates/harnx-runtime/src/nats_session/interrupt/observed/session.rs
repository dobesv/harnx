use super::{
    announce, Accepted, InterruptOutcome, InterruptRequest, NatsSession, NatsSessionLog,
    SessionLogEntry, INTERRUPT_APPEND_TIMEOUT, MAX_CAS_ATTEMPTS,
};
use crate::nats_session_log::{DurableObserver, ObserverCut};
use anyhow::{Context, Result};

impl NatsSession {
    /// Session-wide serve stop. Initial classification reads only the retained
    /// tail; conflicts fold bounded newer windows under the same identity pin.
    pub async fn interrupt_observed_session(
        &self,
        expected: Option<&ObserverCut>,
        reason: &str,
    ) -> Result<InterruptOutcome> {
        self.interrupt_observed_session_within(expected, reason, INTERRUPT_APPEND_TIMEOUT)
            .await
    }

    /// `budget` covers capture, classification and every CAS retry. Production
    /// always passes `INTERRUPT_APPEND_TIMEOUT`; tests whose fault-injection
    /// harness does its own slow work inside the window pass a larger one.
    pub(in crate::nats_session) async fn interrupt_observed_session_within(
        &self,
        expected: Option<&ObserverCut>,
        reason: &str,
        budget: std::time::Duration,
    ) -> Result<InterruptOutcome> {
        tokio::time::timeout(budget, async {
            let mut cut = self.interrupt_cut(expected).await?;
            let tail = cut.retained_tail();
            if tail == 0 {
                return Ok(InterruptOutcome::Idle);
            }
            let mut window = StopWindow::default();
            window.observe(tail, &cut.read_entry(tail).await?);
            let request = InterruptRequest {
                session_id: self.storage_key.clone(),
                cluster: self.config.cluster.clone(),
                replicas: self.attachment_replicas,
                cancellation_id: uuid::Uuid::now_v7().to_string(),
                requested_by: self.requester_label(),
                reason: reason.into(),
            };
            let log = NatsSessionLog::new(self.jetstream.clone(), &self.storage_key);
            for _ in 0..MAX_CAS_ATTEMPTS {
                if let Some(outcome) = window.outcome.clone() {
                    return Ok(outcome);
                }
                // Retention can delete the last row without rewinding the
                // broker's physical CAS tail. Never fence on retained_tail.
                let tail = cut.upper_sequence();
                cut.validate().await?;
                let entry = SessionLogEntry::cancel_request(
                    request.cancellation_id.clone(), request.requested_by.clone(),
                );
                let accepted = match cut.try_append(&log, &entry, Some(tail), &request.cancellation_id).await? {
                    appended @ Some(_) => appended,
                    None => {
                        let newer = cut.durable_observer().capture_cut().await?;
                        let own_receipt = window.advance(&newer, tail, &request.cancellation_id).await?;
                        cut = newer;
                        own_receipt
                    }
                };
                if let Some(cancel_seq) = accepted {
                    announce(&self.jetstream, &self.client, &self.config.activation_route,
                        Accepted::new(&request, cancel_seq), true);
                    return Ok(InterruptOutcome::Accepted { cancel_seq });
                }
            }
            anyhow::bail!("session log tail kept moving; interrupt not appended after {MAX_CAS_ATTEMPTS} attempts")
        }).await.context("timed out appending the interrupt; retry")?
    }

    async fn interrupt_cut(&self, expected: Option<&ObserverCut>) -> Result<ObserverCut> {
        if let Some(expected) = expected {
            anyhow::ensure!(
                expected.identity().storage_key == self.storage_key,
                "observer belongs to another session"
            );
            return expected.durable_observer().capture_cut().await;
        }
        if let Some(observer) = &self.observer_admission {
            return observer.lock().await.capture_cut().await;
        }
        let metadata = self
            .metadata_store
            .get(&self.storage_key)
            .await?
            .context("session metadata missing")?
            .metadata;
        DurableObserver::new(
            NatsSessionLog::new(self.jetstream.clone(), self.storage_key.clone()),
            self.metadata_store.clone(),
            metadata.created_at,
        )
        .capture_cut()
        .await
    }
}

/// Sufficient state for legacy tail-plus-conflicts classification. No decoded
/// prefix or suffix survives a bounded read window.
#[derive(Default)]
struct StopWindow {
    outcome: Option<InterruptOutcome>,
}

impl StopWindow {
    fn observe(&mut self, sequence: u64, entry: &SessionLogEntry) {
        match entry {
            SessionLogEntry::Cancel { .. } => {
                self.outcome = Some(InterruptOutcome::AlreadyInterrupted {
                    cancel_seq: sequence,
                });
            }
            SessionLogEntry::Error { .. } | SessionLogEntry::TurnEnd { .. } => {
                self.outcome = Some(InterruptOutcome::Idle);
            }
            SessionLogEntry::Message { role, .. } if role.is_user() => self.outcome = None,
            _ => {}
        }
    }

    async fn advance(
        &mut self,
        cut: &ObserverCut,
        mut scanned: u64,
        id: &str,
    ) -> Result<Option<u64>> {
        anyhow::ensure!(
            cut.upper_sequence() >= scanned,
            "Observer durable frontier moved backwards"
        );
        while scanned < cut.upper_sequence() {
            let window = cut.read_window(scanned).await?;
            for (sequence, entry) in window.entries {
                if matches!(&entry, SessionLogEntry::Cancel { cancellation_id: Some(found), .. } if found == id)
                {
                    // A lost acknowledgement is acceptance even if later rows
                    // already started another turn. Do not append again.
                    return Ok(Some(sequence));
                }
                self.observe(sequence, &entry);
            }
            let through = window
                .scanned_through
                .context("Interrupt scan made no progress")?;
            anyhow::ensure!(through > scanned, "Interrupt scan made no progress");
            scanned = through;
        }
        Ok(None)
    }
}
