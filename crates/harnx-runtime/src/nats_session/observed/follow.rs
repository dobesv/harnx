//! Serve's follower owns descriptors and one advisory at a time. Successful
//! response text belongs to the HTTP event sink, not a second assembled result.

use super::{
    output::FollowOutput,
    poll::{refresh_frontier, ObservedPoller},
    NatsSession, ObservedPrompt,
};
use crate::{
    nats_event_sink::SessionObserver,
    nats_lease::LeaseBaseline,
    nats_session::{completion::bounded_refresh, NatsTurnResult, RunTurnOptions},
    nats_session_log::DurableObserver,
    observer_replay::{advanced, log_advance_fallback, EntryKind, ReplayPlan},
};
use anyhow::{Context, Result};
use futures_util::{stream, StreamExt};
use harnx_core::{abort::wait_abort_signal, event::AgentEventSink};
use std::sync::Arc;
use tokio::sync::mpsc;

impl NatsSession {
    /// Follow the serve-only receipt without loading or assembling history.
    /// Dropping this future releases the advisory subscription, not the worker.
    // qual:allow(iosp) — Biased interrupt and final receipt recheck surround the follower; moving the branches would change interrupt priority.
    pub async fn follow_observed_prompt(
        &self,
        receipt: ObservedPrompt,
        sink: Arc<dyn super::ObservedEventSink>,
        pending_cancel: Option<mpsc::Receiver<()>>,
        options: RunTurnOptions,
    ) -> Result<NatsTurnResult> {
        let mut observer = receipt
            .observer
            .lock()
            .await
            .take()
            .context("observed prompt subscription already consumed")?;
        anyhow::ensure!(
            observer.cut().identity().storage_key == self.storage_key,
            "observed prompt belongs to another session"
        );
        observer.validate().await?;
        let mut session = self.clone();
        session.observer_admission =
            Some(Arc::new(tokio::sync::Mutex::new(receipt.reader.clone())));
        let live = observer.live_state().clone();
        let mut interrupt_reader = receipt.reader.clone();
        let watched = receipt.user_msg_seq();
        let observed = tokio::select! {
            biased;
            interrupted = Box::pin(Self::wait_observed_interrupt(&mut interrupt_reader, watched)) => {
                let (sequence, error) = interrupted?;
                live.accept_interrupt(sequence);
                return Ok(session.observed_result(&receipt, true, error));
            }
            result = Box::pin(session.follow_observed_inner(&receipt, &mut observer, sink, pending_cancel, options)) => result,
        };
        if observed.as_ref().is_ok_and(|result| result.was_cancelled) {
            return observed;
        }
        // A durable interrupt can win while final advisories or control repair
        // are being emitted. Recheck the same prompt, never the newest turn.
        if let Some((sequence, error)) =
            Self::observed_interrupt_receipt(&mut interrupt_reader, watched).await?
        {
            live.accept_interrupt(sequence);
            return Ok(session.observed_result(&receipt, true, error));
        }
        observed
    }

    // qual:allow(complexity, max_function_lines=105) reason: "One select owns abort, manual cancel, polling and advisory ordering; settlement drains only this subscription."
    async fn follow_observed_inner(
        &self,
        receipt: &ObservedPrompt,
        observer: &mut SessionObserver,
        sink: Arc<dyn super::ObservedEventSink>,
        mut pending_cancel: Option<mpsc::Receiver<()>>,
        options: RunTurnOptions,
    ) -> Result<NatsTurnResult> {
        let agent_sink: Arc<dyn AgentEventSink> = sink.clone();
        let mut reader = receipt.reader.clone();
        let mut plan = bounded_refresh(first_plan(receipt, &mut reader)).await?;
        let prompt = receipt.user_msg_seq();
        let mut output = FollowOutput::default();
        output.sync(&plan, prompt, &agent_sink).await?;
        let mut lease_baseline = LeaseBaseline::default();
        if !follow_complete(&plan, prompt, options.wait_for_interactions).await? {
            lease_baseline = self
                .follower_baseline(&receipt.first_follow.lease_baseline)
                .await;
            self.publish_activation(prompt, None, options.token_budget)
                .await?;
        }
        let poller = ObservedPoller {
            session: self.clone(),
            reader,
            plan: plan.clone(),
            watchdog: self.lease_watchdog(&options, lease_baseline),
        };
        let updates = stream::unfold(poller, |mut poller| async move {
            let result = poller.poll().await;
            Some((result, poller))
        });
        tokio::pin!(updates);
        let mut orphaned = None;
        loop {
            if follow_complete(&plan, prompt, options.wait_for_interactions).await? {
                break;
            }
            tokio::select! {
                biased;
                _ = wait_abort_signal(&self.abort_signal) => {
                    let outcome = self.interrupt_observed_prompt(prompt, "client cancel").await?;
                    if let Some(sequence) = outcome.cancel_seq() { observer.live_state().accept_interrupt(sequence); }
                    return Ok(self.observed_result(receipt, true, None));
                }
                Some(()) = pending_cancel_signal(&mut pending_cancel) => {
                    let outcome = self.interrupt_observed_prompt(prompt, "client cancel").await?;
                    if let Some(sequence) = outcome.cancel_seq() { observer.live_state().accept_interrupt(sequence); }
                    return Ok(self.observed_result(receipt, true, None));
                }
                Some(update) = updates.next() => {
                    let update = update?;
                    if update.plan.cut().upper_sequence() >= plan.cut().upper_sequence() {
                        plan = update.plan;
                    }
                    latch_terminal(&plan, prompt, observer);
                    output.sync(&plan, prompt, &agent_sink).await?;
                    orphaned = update.orphaned;
                    if orphaned.is_some() { break; }
                }
                envelope = observer.next_advisory() => {
                    match envelope? {
                        Some(envelope) => {
                            // A later run can start before the next timer tick.
                            // Validate its advisory frontier before mapping any
                            // output that may lie beyond our prompt's terminal.
                            if envelope.after_seq > plan.cut().upper_sequence() {
                                refresh_frontier(&mut plan).await?;
                                output.sync(&plan, prompt, &agent_sink).await?;
                            }
                            latch_terminal(&plan, prompt, observer);
                            output.advisory(envelope, observer, &plan, &sink);
                        },
                        None => {
                            // Final settlement uses the same pinned reader and
                            // bounded scan, never the legacy history adapter.
                            bounded_refresh(async {
                                let mut reader = plan.cut().durable_observer();
                                plan.advance(reader.capture_cut().await?).await
                            }).await?;
                            break;
                        }
                    }
                }
            }
        }
        latch_terminal(&plan, prompt, observer);
        output.sync(&plan, prompt, &agent_sink).await?;
        // Match the legacy final nonblocking drain; no task or relay survives
        // this owner. Intakes still obey the original attachment lower fence.
        while let Some(envelope) = observer.try_next_advisory() {
            output.advisory(envelope, observer, &plan, &sink);
        }
        let through = plan
            .raw_terminal_for_prompt(prompt)
            .map_or(u64::MAX, |row| row.source.sequence());
        let has_response = plan.effective().iter().any(|row| {
            row.source.sequence() > prompt
                && row.source.sequence() <= through
                && matches!(&row.kind, EntryKind::Message { role, .. } if role.is_assistant())
        });
        let error = observed_turn_error(&plan, prompt)
            .await?
            .or_else(|| (!has_response).then_some(orphaned).flatten());
        if !output.saw_model_error {
            if let Some(error) = &error {
                super::super::render_error_entry(error, &agent_sink);
            }
        }
        Ok(self.observed_result(receipt, self.abort_signal.aborted(), error))
    }

    fn observed_result(
        &self,
        receipt: &ObservedPrompt,
        was_cancelled: bool,
        error: Option<String>,
    ) -> NatsTurnResult {
        NatsTurnResult {
            response: None,
            session_id: self.session_id.clone(),
            was_cancelled,
            error,
            user_msg_seq: receipt.user_msg_seq(),
            user_msg_id: receipt.user_msg_id().into(),
        }
    }
}

fn latch_terminal(plan: &ReplayPlan, prompt: u64, observer: &SessionObserver) {
    if let Some(terminal) = plan.raw_terminal_for_prompt(prompt) {
        observer
            .live_state()
            .accept_terminal(terminal.source.sequence());
        if matches!(terminal.kind, EntryKind::Cancel) {
            observer
                .live_state()
                .accept_interrupt(terminal.source.sequence());
        }
    }
}

async fn follow_complete(
    plan: &ReplayPlan,
    prompt: u64,
    wait_for_interactions: bool,
) -> Result<bool> {
    if super::super::requested_seq_status_metadata(plan.raw(), plan.effective(), prompt)
        == super::super::RequestedSeqStatus::Covered
    {
        return Ok(true);
    }
    let pending = super::approval::pending(plan).await?;
    Ok(pending.into_iter().any(|pending| pending.round > prompt && (!wait_for_interactions || !plan.effective().iter().any(|row| matches!(row.kind,
        EntryKind::ToolCallCompleted { tool_round_seq } | EntryKind::InteractionRequested { tool_round_seq, .. } | EntryKind::SuspensionReady { tool_round_seq, .. } if tool_round_seq == pending.round)))))
}

async fn observed_turn_error(plan: &ReplayPlan, prompt: u64) -> Result<Option<String>> {
    plan.terminal_error_for_prompt(prompt).await
}

async fn pending_cancel_signal(pending: &mut Option<mpsc::Receiver<()>>) -> Option<()> {
    match pending {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// The follower's first plan, through a cut captured now: the receipt's own
/// plan advanced, when admission left one, or a read from the start.
async fn first_plan(receipt: &ObservedPrompt, reader: &mut DurableObserver) -> Result<ReplayPlan> {
    let initial = receipt.first_follow.plan.lock().await.take();
    let cut = reader.capture_cut().await?;
    let Some(initial) = initial else {
        return ReplayPlan::discover(cut).await;
    };
    match advanced(&initial, cut.clone()).await {
        Ok(plan) => Ok(plan),
        Err(error) => {
            drop(initial);
            log_advance_fallback("observed follow", &error);
            ReplayPlan::discover(cut).await
        }
    }
}
