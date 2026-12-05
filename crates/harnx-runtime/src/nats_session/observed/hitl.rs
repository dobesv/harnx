//! Serve control recovery retains identities and fetches one chosen decision.

use super::approval;
use crate::nats_session::{
    ApprovalRef, HitlDecisionOutcome, NatsSession, CONTROL_ACK_ATTEMPT_TIMEOUT,
    CONTROL_ACK_RETRY_DELAY, CONTROL_RECOVERY_TIMEOUT,
};
use crate::nats_session_metadata::AdmissionView;
use crate::nats_worker::{request_control_command, ControlCommand};
use crate::observer_replay::{EntryKind, ReplayPlan};
use anyhow::Result;

impl NatsSession {
    pub(in crate::nats_session) async fn observed_hitl_root(
        &self,
        plan: &ReplayPlan,
        reference: &ApprovalRef,
    ) -> Result<Option<(u64, String)>> {
        let Some(admission) = self
            .metadata_store
            .admission(&self.storage_key, &reference.invocation_id)
            .await?
        else {
            return Ok(None);
        };
        let root = if let Some(ticket) = admission.fixed_ticket {
            if ticket.storage_key() != self.storage_key
                || ticket.invocation_id() != reference.invocation_id
            {
                return Ok(None);
            }
            match ticket.outcome_view(AdmissionView::Observer(plan))? {
                super::super::fixed_admission::FixedAdmissionOutcome::Admitted {
                    prompt_sequence,
                } => Some((prompt_sequence, ticket.prompt_id().to_owned())),
                _ => None,
            }
        } else {
            self.observed_round_root(plan, reference.tool_round_seq)
                .await?
                .filter(|(_, _, id)| id == &reference.invocation_id)
                .map(|(seq, id, _)| (seq, id))
        };
        Ok(root.filter(|(seq, _)| *seq < reference.tool_round_seq))
    }

    async fn observed_round_root(
        &self,
        plan: &ReplayPlan,
        round: u64,
    ) -> Result<Option<(u64, String, String)>> {
        for row in plan
            .raw()
            .iter()
            .rev()
            .filter(|row| row.source.sequence() < round)
        {
            let EntryKind::Message {
                id: Some(id), role, ..
            } = &row.kind
            else {
                continue;
            };
            if !role.is_user() {
                continue;
            }
            if let Some(admission) = self
                .metadata_store
                .prompt_admission(&self.storage_key, id)
                .await?
            {
                return Ok(Some((
                    row.source.sequence(),
                    id.clone(),
                    admission.invocation_id.as_str().into(),
                )));
            }
        }
        Ok(None)
    }

    pub(in crate::nats_session) async fn decide_observed_hitl(
        &self,
        reference: &ApprovalRef,
        approved: bool,
        note: Option<String>,
    ) -> Result<HitlDecisionOutcome> {
        let mut plan = self.observer_plan().await?;
        let Some((prompt, _)) = self.observed_hitl_root(&plan, reference).await? else {
            return Ok(HitlDecisionOutcome::Stale);
        };
        if let Some(outcome) = self
            .observed_hitl_state(&plan, reference, prompt, approved)
            .await?
        {
            if matches!(outcome, HitlDecisionOutcome::AlreadyApplied { .. }) {
                self.publish_activation(prompt, None, None).await?;
            }
            return Ok(outcome);
        }
        self.publish_activation(prompt, None, None).await?;
        let command = ControlCommand::HitlApprovalDecision {
            tool_call_id: reference.tool_call_id.clone(),
            approved,
            note,
            request_seq: Some(reference.request_seq),
        };
        let deadline = tokio::time::Instant::now() + CONTROL_RECOVERY_TIMEOUT;
        loop {
            let _ = request_control_command(
                &self.client,
                &self.storage_key,
                &command,
                CONTROL_ACK_ATTEMPT_TIMEOUT,
            )
            .await;
            self.advance_observer_plan(&mut plan).await?;
            if let Some((decided, _)) = approval::decision(&plan, reference).await? {
                return Ok(if decided == approved {
                    HitlDecisionOutcome::Applied
                } else {
                    HitlDecisionOutcome::Conflicting
                });
            }
            if let Some(outcome) = self
                .observed_hitl_state(&plan, reference, prompt, approved)
                .await?
            {
                return Ok(outcome);
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for worker to apply HITL approval '{}'",
                reference.tool_call_id
            );
            tokio::time::sleep(CONTROL_ACK_RETRY_DELAY).await;
        }
    }

    // qual:allow(complexity, max_cyclomatic=13) reason: "Explicit stale, pending, conflicting and already-applied outcomes preserve exact-request semantics."
    async fn observed_hitl_state(
        &self,
        plan: &ReplayPlan,
        reference: &ApprovalRef,
        prompt: u64,
        approved: bool,
    ) -> Result<Option<HitlDecisionOutcome>> {
        let terminal = AdmissionView::Observer(plan).terminal(prompt).is_some();
        let steered = self.steered_live_head(&reference.invocation_id).await?;
        if terminal
            && !(steered
                && super::steered_rows_outstanding_metadata(plan.raw(), plan.effective(), prompt))
        {
            return Ok(Some(HitlDecisionOutcome::Stale));
        }
        if let Some(pending) = approval::pending(plan)
            .await?
            .into_iter()
            .find(|pending| pending.round > prompt)
        {
            return Ok((pending.interaction.is_some()
                || pending.round != reference.tool_round_seq
                || pending.request != reference.request_seq
                || pending.tool != reference.tool_call_id)
                .then_some(HitlDecisionOutcome::Stale));
        }
        if terminal {
            return Ok(Some(HitlDecisionOutcome::Stale));
        }
        if approval::parked(plan, prompt).await? {
            return Ok(Some(HitlDecisionOutcome::Stale));
        }
        if let Some((request, row)) = approval::last_receipt(plan, prompt, &reference.invocation_id)
        {
            if request == *reference {
                let (decided, note) = approval::read_decision(plan, row).await?;
                return Ok(Some(if decided == approved {
                    HitlDecisionOutcome::AlreadyApplied {
                        approved: decided,
                        note,
                    }
                } else {
                    HitlDecisionOutcome::Conflicting
                }));
            }
        }
        Ok(Some(HitlDecisionOutcome::Stale))
    }

    // qual:allow(complexity, max_cyclomatic=11) reason: "Legacy adapter distinguishes current pending generation from historical same-answer retry."
    pub(in crate::nats_session) async fn decide_observed_hitl_legacy(
        &self,
        tool: &str,
        approved: bool,
        note: Option<String>,
    ) -> Result<bool> {
        let plan = self.observer_plan().await?;
        let pending = approval::pending(&plan)
            .await?
            .into_iter()
            .find(|pending| pending.tool == tool && pending.interaction.is_none());
        let (round, request, was_pending) = if let Some(pending) = pending {
            (pending.round, pending.request, true)
        } else {
            let Some((round, request)) = approval::latest_request(&plan, tool) else {
                return Ok(false);
            };
            (round, request.source.sequence(), false)
        };
        let root = self.observed_round_root(&plan, round).await?;
        let reference = ApprovalRef {
            invocation_id: root
                .as_ref()
                .map_or_else(String::new, |(_, _, id)| id.clone()),
            tool_round_seq: round,
            request_seq: request,
            tool_call_id: tool.into(),
        };
        if !was_pending && !approval::already_decided(&plan, tool, approved).await? {
            return Ok(false);
        }
        if root.is_none() {
            anyhow::ensure!(
                !was_pending,
                "pending HITL approval has no invocation admission"
            );
            return Ok(true);
        }
        let outcome = self
            .decide_observed_hitl(&reference, approved, note)
            .await?;
        if !was_pending
            || matches!(
                outcome,
                HitlDecisionOutcome::Applied | HitlDecisionOutcome::AlreadyApplied { .. }
            )
        {
            return Ok(true);
        }
        let plan = self.observer_plan().await?;
        let pending = approval::pending(&plan).await?.into_iter().any(|pending| {
            pending.round == round && pending.request == request && pending.tool == tool
        });
        Ok(!pending
            && approval::decision(&plan, &reference)
                .await?
                .is_some_and(|(decided, _)| decided == approved))
    }
}
