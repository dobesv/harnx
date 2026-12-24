//! Exact interaction recovery reads only the matching response payload.

use crate::nats_session::{interaction_decision::matching_answer, NatsSession};
use crate::observer_replay::{EntryKind, ReplayPlan};
use crate::{
    interactions::{pending::selection, InteractionDecisionOutcome},
    observer_replay::EntryDescriptor,
};
use anyhow::Result;
use harnx_core::interaction::InteractionResponse;
use harnx_core::session::SessionLogEntry;

impl NatsSession {
    pub(in crate::nats_session) async fn observed_interaction_outcome(
        plan: &ReplayPlan,
        interaction_id: &str,
        request_seq: u64,
        response: &InteractionResponse,
        log_tail: u64,
    ) -> Result<(bool, Option<InteractionDecisionOutcome>)> {
        let found = plan.effective().iter().any(|row| {
            matches!(&row.kind,
            EntryKind::InteractionRequested { interaction_id: id, .. } if id == interaction_id)
        });
        // decide_interaction passes effective history to a helper that applies
        // mutations once more. Preserve that second pass, not the default view.
        let effective = crate::observer_replay::mutation_pass(plan, plan.effective()).await?;
        let requested = effective.iter().rev().find(|row| {
            matches!(
                &row.kind, EntryKind::InteractionRequested { interaction_id: id, .. }
                    if id == interaction_id
            )
        });
        let Some(requested) = requested else {
            return Ok((found, None));
        };
        let EntryKind::InteractionRequested { tool_round_seq, .. } = requested.kind else {
            anyhow::bail!("interaction descriptor changed")
        };
        if requested.source.sequence() != request_seq {
            return Ok((found, Some(InteractionDecisionOutcome::WrongSequence)));
        }
        if effective
            .iter()
            .any(|row| round_terminal(row, tool_round_seq))
        {
            return Ok((found, Some(InteractionDecisionOutcome::AfterComplete)));
        }
        let range = selection::round_range(&effective, tool_round_seq);
        let mut reader = plan.reader();
        for row in &effective[range] {
            if !matches!(&row.kind, EntryKind::InteractionResponse { interaction_id: id } if id == interaction_id)
            {
                continue;
            }
            if let SessionLogEntry::InteractionResponse {
                request_seq: seq,
                response: existing,
                ..
            } = reader.read_descriptor(row).await?
            {
                if seq == request_seq {
                    return Ok((
                        found,
                        Some(if existing == *response {
                            matching_answer(row.source.sequence(), log_tail)
                        } else {
                            InteractionDecisionOutcome::Conflicting
                        }),
                    ));
                }
            }
        }
        Ok((found, None))
    }
}

fn round_terminal(row: &EntryDescriptor, round: u64) -> bool {
    row.source.sequence() > round
        && matches!(
            row.kind,
            EntryKind::ToolResults { .. }
                | EntryKind::Cancel
                | EntryKind::Clear
                | EntryKind::TurnEnd { .. }
        )
}
