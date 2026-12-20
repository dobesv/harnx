use super::LocalObserver;
use crate::session_actor_types::{PendingInterrupt, SessionState, StallReason};
use anyhow::Result;
use chrono::Utc;
use harnx_runtime::observer_replay::EntryKind;
use std::time::Duration;

impl LocalObserver {
    pub async fn state(&self, acquisition_timeout: Duration) -> Result<SessionState> {
        if let Some(cancel_seq) = self.interrupted_sequence() {
            return Ok(SessionState::Interrupted { cancel_seq });
        }
        if let Some(metadata) = self.pending_interrupt().await? {
            return Ok(SessionState::AwaitingApproval {
                pending: Box::new(PendingInterrupt { metadata }),
            });
        }
        let Some(prompt_seq) = self.pending_prompt_seq else {
            return Ok(SessionState::Idle);
        };
        if let Some(reason) = self.stall_reason(prompt_seq, acquisition_timeout) {
            return Ok(SessionState::Stalled { prompt_seq, reason });
        }
        Ok(SessionState::Pending)
    }

    /// The approval or interaction the session waits on, read from the log.
    async fn pending_interrupt(&self) -> Result<Option<serde_json::Value>> {
        let replay = &self.replay;
        let mut reader = replay.reader();
        let mut approvals = Vec::new();
        for source in replay.pending_approval_sources() {
            approvals.push((
                source.sequence(),
                self.controls().read_source(source, &mut reader).await?,
            ));
        }
        let mut read_log = !approvals.is_empty();
        let mut outcome = crate::ag_ui::derive_hitl_interrupt_outcome(&approvals);
        if outcome.is_none() {
            let sources = replay.pending_interaction_sources();
            if let Some(first) = sources.first() {
                let value = self
                    .controls()
                    .pending_interaction_value(*first, sources.len() - 1, &mut reader)
                    .await?;
                read_log = true;
                outcome = Some(serde_json::json!({"type":"interaction", "pending": value}));
            }
        }
        // The entries come from the log unchecked; a state built from them
        // waits for the cut's identity check. One that read none needs none.
        if read_log {
            replay.cut().validate().await?;
        }
        Ok(outcome)
    }

    fn interrupted_sequence(&self) -> Option<u64> {
        if self.pending_prompt_seq.is_some() {
            return None;
        }
        let raw = self.replay.raw();
        let index = raw.iter().rposition(|entry| {
            matches!(
                entry.kind,
                EntryKind::Cancel | EntryKind::TurnEnd { .. } | EntryKind::Error
            )
        })?;
        (matches!(raw[index].kind, EntryKind::Cancel) && raw[index + 1..].iter().all(|entry| matches!(&entry.kind, EntryKind::Message { role, is_context, .. } if role.is_user() && !is_context))).then(|| raw[index].source.sequence())
    }

    fn stall_reason(&self, prompt_seq: u64, acquisition_timeout: Duration) -> Option<StallReason> {
        let replay = &self.replay;
        if !self.worker_active {
            let effective = replay.effective();
            let start = effective
                .iter()
                .rposition(|entry| matches!(entry.kind, EntryKind::Cancel | EntryKind::Error))
                .map_or(0, |index| index + 1);
            let turn = &effective[start..];
            let after_prompt = turn
                .iter()
                .position(|entry| entry.source.sequence() == prompt_seq)
                .map_or(&[][..], |index| &turn[index + 1..]);
            let last_worker = after_prompt.iter().rfind(|entry| entry.worker_written && !replay.raw().iter().any(|raw| matches!(raw.kind, EntryKind::TurnEnd { through_seq, .. } if through_seq >= entry.source.sequence())));
            let (reference, budget, reason) = match last_worker {
                Some(entry) => (
                    entry.timestamp,
                    harnx_runtime::nats_session::WORKER_LOST_GRACE,
                    StallReason::WorkerLost,
                ),
                None => (
                    self.pending_prompt_admitted_at,
                    acquisition_timeout,
                    StallReason::Unclaimed,
                ),
            };
            if reference.is_some_and(|time| {
                Utc::now()
                    .signed_duration_since(time)
                    .to_std()
                    .is_ok_and(|age| age >= budget)
            }) {
                return Some(reason);
            }
        }
        None
    }

    pub async fn last_turn(&self) -> Result<Option<crate::last_turn::LastTurn>> {
        let replay = &self.replay;
        let Some(row) = replay.raw().iter().rev().find(|entry| {
            matches!(
                entry.kind,
                EntryKind::TurnEnd { .. } | EntryKind::Cancel | EntryKind::Error
            )
        }) else {
            return Ok(None);
        };
        let entry = replay.reader().read_descriptor(row).await?;
        Ok(crate::last_turn::last_turn(&[(
            row.source.sequence(),
            entry,
        )]))
    }
}

impl LocalObserver {
    pub async fn pending_event(&self) -> Result<Option<ag_ui_core::event::Event>> {
        let replay = &self.replay;
        if !replay.has_raw_suspension_ready() {
            return Ok(None);
        }
        let sources = replay.pending_interaction_sources();
        let value = match sources.first() {
            Some(first) => {
                self.controls()
                    .pending_interaction_value(*first, sources.len() - 1, &mut replay.reader())
                    .await?
            }
            None => serde_json::Value::Null,
        };
        Ok(Some(ag_ui_core::event::Event::Custom(
            ag_ui_core::event::CustomEvent {
                base: ag_ui_core::event::BaseEvent {
                    timestamp: None,
                    raw_event: None,
                },
                name: "pending_interaction".into(),
                value,
            },
        )))
    }
}
