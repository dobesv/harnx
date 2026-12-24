//! Exact interaction decision client API for NatsSession.

use super::{
    NatsSession, CONTROL_ACK_ATTEMPT_TIMEOUT, CONTROL_ACK_RETRY_DELAY, CONTROL_RECOVERY_TIMEOUT,
};
use crate::interactions::pending::{
    entries_for_round, existing_response, find_request_by_id, round_is_terminal,
};
use crate::interactions::InteractionDecisionOutcome;
use crate::nats_session_log::NatsSessionLog;
use crate::nats_worker::{control_subject, ControlCommand};
use anyhow::Result;
use harnx_core::interaction::InteractionResponse;
use harnx_core::session::SessionLogEntry;
use harnx_core::session_reconstruct::apply_log_mutations_nats;

mod replies;
use replies::DecisionReplies;

/// The decision being submitted, and the log's newest entry before its first
/// send.
struct Submission<'a> {
    interaction_id: &'a str,
    request_seq: u64,
    response: &'a InteractionResponse,
    log_tail: u64,
}

/// The answer found recorded for a request: its log entry and whether it
/// equals the submitted one.
pub(super) struct RecordedAnswer {
    pub seq: u64,
    pub matches: bool,
}

/// What the log says about a submitted decision; `None` while it is still
/// undecided. An answer that was in the log before the first send is someone
/// else's; a later one was recorded by one of this call's sends. This call's
/// own answer counts as applied even if the round has ended since: the worker
/// may finish the round before its reply arrives.
///
/// Another caller's identical answer recorded during this call reads as this
/// call's own. That takes two identical answers at once and a reply that is
/// late or lost: the worker's reply to the first send tells them apart.
pub(super) fn logged_outcome(
    recorded: Option<RecordedAnswer>,
    round_ended: bool,
    log_tail: u64,
) -> Option<InteractionDecisionOutcome> {
    match recorded {
        Some(answer) if answer.matches && answer.seq > log_tail => {
            Some(InteractionDecisionOutcome::Applied)
        }
        _ if round_ended => Some(InteractionDecisionOutcome::AfterComplete),
        Some(answer) if answer.matches => Some(InteractionDecisionOutcome::AlreadyApplied),
        Some(_) => Some(InteractionDecisionOutcome::Conflicting),
        None => None,
    }
}

/// The outcome of a resend, from the worker's reply and what the log says
/// about the recorded answer. The worker's word stands unless the log shows
/// that an earlier send of this call recorded it.
fn resend_outcome(
    replied: InteractionDecisionOutcome,
    recorded: Result<(bool, Option<InteractionDecisionOutcome>)>,
) -> InteractionDecisionOutcome {
    match recorded {
        Ok((_, Some(InteractionDecisionOutcome::Applied))) => InteractionDecisionOutcome::Applied,
        _ => replied,
    }
}

impl NatsSession {
    /// Submit an exact interaction decision over the control subject and await confirmation.
    pub async fn decide_interaction(
        &self,
        interaction_id: &str,
        request_seq: u64,
        response: &InteractionResponse,
    ) -> Result<InteractionDecisionOutcome> {
        self.submit_interaction_decision(interaction_id, request_seq, response)
            .await
    }

    // qual:allow(iosp) — Control retries keep authoritative acknowledgement ahead of storage recovery and stale timeout classification.
    async fn submit_interaction_decision(
        &self,
        interaction_id: &str,
        request_seq: u64,
        response: &InteractionResponse,
    ) -> Result<InteractionDecisionOutcome> {
        let command = ControlCommand::InteractionResponse {
            interaction_id: interaction_id.to_string(),
            request_seq,
            response: response.clone(),
        };

        let payload: bytes::Bytes = command.to_bytes()?.into();
        let subject = control_subject(&self.storage_key);
        let deadline = tokio::time::Instant::now() + CONTROL_RECOVERY_TIMEOUT;
        let mut observer = if self.observer_admission.is_some() {
            Some(self.observer_plan().await?)
        } else {
            None
        };
        let submission = Submission {
            interaction_id,
            request_seq,
            response,
            log_tail: self.tail_before_decision(observer.as_ref()).await,
        };
        let mut replies = DecisionReplies::subscribe(&self.client).await?;
        loop {
            // A fast resumed call can finish before the client reads its receipt.
            // Return the lease holder's decision, not a later terminal projection.
            if let Some(reply) = replies.send(subject.clone(), payload.clone()).await {
                if !reply.may_name_own_answer() {
                    return Ok(reply.outcome);
                }
                let recorded = self
                    .recover_interaction_outcome(&mut observer, &submission)
                    .await;
                return Ok(resend_outcome(reply.outcome, recorded));
            }

            let (found, outcome) = self
                .recover_interaction_outcome(&mut observer, &submission)
                .await?;
            if let Some(outcome) = outcome {
                return Ok(outcome);
            }

            if tokio::time::Instant::now() >= deadline {
                if !found {
                    return Ok(InteractionDecisionOutcome::Stale);
                }
                anyhow::bail!(
                    "timed out waiting for worker to apply interaction response for '{interaction_id}'"
                );
            }
            tokio::time::sleep(CONTROL_ACK_RETRY_DELAY).await;
        }
    }

    /// The newest entry before the first send. If it can't be read, every
    /// matching answer counts as this call's own rather than refusing to
    /// submit the decision.
    async fn tail_before_decision(
        &self,
        observer: Option<&crate::observer_replay::ReplayPlan>,
    ) -> u64 {
        if let Some(plan) = observer {
            return plan.cut().upper_sequence();
        }
        let log = NatsSessionLog::new(self.jetstream.clone(), self.storage_key.clone());
        log.tail_number_async().await.unwrap_or_else(|error| {
            log::debug!("cannot read the log tail before an interaction decision: {error:#}");
            0
        })
    }

    // qual:allow(iosp) — Reader mode selects targeted observer recovery or the standalone materialized compatibility oracle.
    async fn recover_interaction_outcome(
        &self,
        observer: &mut Option<crate::observer_replay::ReplayPlan>,
        submission: &Submission<'_>,
    ) -> Result<(bool, Option<InteractionDecisionOutcome>)> {
        let &Submission {
            interaction_id,
            request_seq,
            response,
            log_tail,
        } = submission;
        let result = if let Some(plan) = observer {
            self.advance_observer_plan(plan).await?;
            Self::observed_interaction_outcome(
                plan,
                interaction_id,
                request_seq,
                response,
                log_tail,
            )
            .await?
        } else {
            let entries = self.load_durable_entries().await?;
            let effective = apply_log_mutations_nats(&entries)?;
            (
                find_request_by_id(&effective, interaction_id).is_some(),
                evaluate_interaction_outcome(
                    &effective,
                    interaction_id,
                    request_seq,
                    response,
                    log_tail,
                ),
            )
        };
        Ok(result)
    }
}

pub(super) fn evaluate_interaction_outcome(
    entries: &[(u64, SessionLogEntry)],
    interaction_id: &str,
    request_seq: u64,
    response: &InteractionResponse,
    log_tail: u64,
) -> Option<InteractionDecisionOutcome> {
    let effective = apply_log_mutations_nats(entries).ok()?;
    let requested = find_request_by_id(&effective, interaction_id)?;
    if requested.request_seq != request_seq {
        return Some(InteractionDecisionOutcome::WrongSequence);
    }
    let round_seq = requested.tool_round_seq;
    let round_entries = entries_for_round(&effective, round_seq);
    let recorded =
        existing_response(round_entries, interaction_id, request_seq).map(|(seq, existing)| {
            RecordedAnswer {
                seq,
                matches: existing == *response,
            }
        });
    logged_outcome(recorded, round_is_terminal(&effective, round_seq), log_tail)
}

#[cfg(test)]
mod reply_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::interaction::InteractionStep;
    use serde_json::json;

    // qual:allow(dry, duplicate) reason: "independent unit vs integration requested sample"
    fn test_req(seq: u64, round_seq: u64, id: &str) -> (u64, SessionLogEntry) {
        (
            seq,
            SessionLogEntry::InteractionRequested {
                tool_round_seq: round_seq,
                tool_call_id: "call-1".into(),
                interaction_id: id.into(),
                producer: "test".into(),
                step_path: vec![InteractionStep {
                    middleware: "test".into(),
                    key: "1".into(),
                }],
                key: "1".into(),
                kind: "confirm".into(),
                payload: json!({}),
                summary: "summary".into(),
                chain_version: "v1".into(),
                checkpoint: "cp".into(),
                fence_token: 10,
            },
        )
    }

    #[test]
    fn test_evaluate_interaction_outcome() {
        let resp = InteractionResponse {
            action: "approve".into(),
            data: serde_json::Map::new(),
            note: None,
        };

        // Unknown interaction -> None (keep polling)
        assert_eq!(
            evaluate_interaction_outcome(&[], "int-1", 2, &resp, 2),
            None
        );

        // Wrong sequence -> WrongSequence immediately
        let entries = vec![test_req(2, 1, "int-1")];
        assert_eq!(
            evaluate_interaction_outcome(&entries, "int-1", 999, &resp, 2),
            Some(InteractionDecisionOutcome::WrongSequence)
        );

        // Round terminal -> AfterComplete immediately
        let term_entries = vec![
            (
                1,
                SessionLogEntry::ToolCalls {
                    text: String::new(),
                    thought: None,
                    calls: vec![],
                    timestamp: None,
                    fence_token: None,
                },
            ),
            test_req(2, 1, "int-1"),
            (
                3,
                SessionLogEntry::ToolResults {
                    results: vec![],
                    handoff_selection: None,
                    timestamp: None,
                },
            ),
        ];
        assert_eq!(
            evaluate_interaction_outcome(&term_entries, "int-1", 2, &resp, 2),
            Some(InteractionDecisionOutcome::AfterComplete)
        );

        // Pending unapplied -> None
        let open_entries = vec![
            (
                1,
                SessionLogEntry::ToolCalls {
                    text: String::new(),
                    thought: None,
                    calls: vec![],
                    timestamp: None,
                    fence_token: None,
                },
            ),
            test_req(2, 1, "int-1"),
        ];
        assert_eq!(
            evaluate_interaction_outcome(&open_entries, "int-1", 2, &resp, 2),
            None
        );

        // Applied response -> Applied
        let applied_entries = vec![
            open_entries[0].clone(),
            open_entries[1].clone(),
            (
                3,
                SessionLogEntry::InteractionResponse {
                    request_seq: 2,
                    interaction_id: "int-1".into(),
                    tool_call_id: "call-1".into(),
                    response: resp.clone(),
                    fence_token: 10,
                },
            ),
        ];
        assert_eq!(
            evaluate_interaction_outcome(&applied_entries, "int-1", 2, &resp, 2),
            Some(InteractionDecisionOutcome::Applied)
        );

        // Recorded before the first send -> someone else's
        assert_eq!(
            evaluate_interaction_outcome(&applied_entries, "int-1", 2, &resp, 3),
            Some(InteractionDecisionOutcome::AlreadyApplied)
        );

        // Conflicting response -> Conflicting
        let diff_resp = InteractionResponse {
            action: "deny".into(),
            data: serde_json::Map::new(),
            note: None,
        };
        assert_eq!(
            evaluate_interaction_outcome(&applied_entries, "int-1", 2, &diff_resp, 2),
            Some(InteractionDecisionOutcome::Conflicting)
        );
    }
}
