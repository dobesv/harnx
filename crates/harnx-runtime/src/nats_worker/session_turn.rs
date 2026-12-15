//! Turn-local state. No session dispatcher, active-map or lease-release authority.
use super::agent_loop::{
    build_mid_turn_injection_callback, build_pending_input_probe, has_orphan_tool_calls,
    run_agent_loop_with_nats_outcome, NatsAgentLoopOutcome, RunAgentLoopArgs,
};
use super::backend::NatsSessionLogBackend;
use super::control::AppliedHitlDecision;
use super::daemon::SessionActivate;
use super::daemon_runtime::WorkerRuntime;
use super::daemon_session_exec::{build_durable_tool_round_callback, ToolRoundAttachmentSync};
use super::daemon_turn_input::TurnInputCtx;
use crate::config::session::SessionAppendSink;
use crate::config::{GlobalConfig, Input};
use crate::nats_event_sink::NatsEventSink;
use crate::nats_lease::NatsSessionLease;
use crate::nats_tool_provider::NatsInFlightCalls;
use anyhow::{Context, Result};
use harnx_core::event::AgentEventSink;
use parking_lot::Mutex;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};

#[derive(Clone)]
pub(super) struct TurnWorker {
    pub cluster: String,
    pub instance_id: harnx_core::instance::ServerScope,
    pub activation_route: super::SessionActivationRoute,
    pub call_fn: Option<crate::agent_loop::AgentCallFn>,
    pub session_metadata: crate::nats_session_metadata::SessionMetadataStore,
    pub jetstream: async_nats::jetstream::Context,
    /// Core NATS handle, used to publish the interrupt this worker appends
    /// when it refuses to resume under an interrupted parent.
    pub client: async_nats::Client,
    pub replicas: usize,
    pub worker_id: String,
}

impl From<&WorkerRuntime> for TurnWorker {
    fn from(worker: &WorkerRuntime) -> Self {
        Self {
            cluster: worker.cluster.clone(),
            instance_id: worker.instance_id.clone(),
            activation_route: worker.activation_route.clone(),
            call_fn: worker.call_fn.clone(),
            session_metadata: worker.session_metadata.clone(),
            jetstream: worker.jetstream.clone(),
            client: worker.client.clone(),
            replicas: worker.lease.replicas,
            worker_id: worker.worker_id.clone(),
        }
    }
}

pub(super) struct SessionTurn {
    pub worker: TurnWorker,
    pub activation: SessionActivate,
    pub lease: Arc<NatsSessionLease>,
    pub abort_signal: crate::utils::AbortSignal,
    pub hitl_decision_rx: tokio::sync::mpsc::UnboundedReceiver<AppliedHitlDecision>,
    /// Control-handler/loop share: mid-turn surface notes and the running flag.
    pub surface_actions: crate::surfaces::SurfaceActionQueue,
    pub per_session: GlobalConfig,
    pub backend: NatsSessionLogBackend,
    pub event_sink: Arc<NatsEventSink>,
    pub after_seq_observer: Arc<AtomicU64>,
    /// Set by the session watcher the moment a user message lands. The turn
    /// boundary consumes it so queued input runs without a new activation.
    pub pending_input: Arc<AtomicBool>,
    /// Pending manual compaction request detected on activation or mid-turn.
    /// Stores the compaction_id from the CompactRequest that needs resolution.
    pub pending_compaction: Arc<Mutex<Option<String>>>,
    /// Cached entries from prepare_turn() for reuse in execute_manual_compaction().
    pub(super) prepare_turn_entries: Option<Vec<(u64, harnx_core::session::SessionLogEntry)>>,
    pub agent_setup: Result<()>,
}

impl SessionTurn {
    /// Runs this activation's turns and reports whether it is settled: whether
    /// everything the activation was published for has now happened, so it may
    /// be acknowledged instead of redelivered.
    pub async fn run(mut self) -> Result<bool> {
        let event_sink = Arc::clone(&self.event_sink);
        harnx_core::sink::with_agent_event_sink(event_sink, async {
            self.remove_unterminated_failed_assistant().await?;
            // A half-installed agent cannot render its prompt. Let the caller
            // record the setup failure rather than failing deeper in the turn.
            match self.agent_setup {
                Ok(()) => self.run_turns().await,
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// Remove the empty assistant placeholder left when a prior turn failed
    /// before its durable Error could be appended. Successful Error appends are
    /// terminal and leave that Error at the tail, so normal turn failures never
    /// reach this recovery path.
    async fn remove_unterminated_failed_assistant(&self) -> Result<()> {
        remove_unterminated_failed_assistant(&self.backend, &self.lease).await
    }
}

/// Admission ids of executable user rows that still need a turn, deduplicated
/// to each id's first effective occurrence. Compaction re-logs kept messages
/// after the Compress marker under their original ids, so a copy of an
/// already-validated prompt (from an older invocation, crash-before-TurnEnd)
/// must not be re-checked — it was validated where the prompt actually asked
/// for its turn. Bails when an id-less executable row is still pending: it
/// has no admission identity to check (the fail-closed case of issue #2493).
fn pending_prompt_admission_checks(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
    effective: &[(u64, harnx_core::session::SessionLogEntry)],
) -> Result<Vec<String>> {
    let mut seen_ids = std::collections::HashSet::new();
    let mut checks = Vec::new();
    for (seq, entry) in effective {
        let Some(prompt) = super::agent_loop::executable_user_message_id(entry) else {
            continue;
        };
        let Some(prompt) = prompt else {
            // Id-less executable rows have no admission to check; their
            // pending state decides whether that fails the turn. Carry the
            // seq so an operator can find the row, like the mid-turn
            // diagnostic does (issue #2493).
            if crate::nats_session::requested_seq_status_with_effective(entries, effective, *seq)
                == crate::nats_session::RequestedSeqStatus::Pending
            {
                anyhow::bail!("unmapped executable user row has no admission identity (seq={seq})");
            }
            continue;
        };
        if !seen_ids.insert(prompt) {
            continue;
        }
        if crate::nats_session::requested_seq_status_with_effective(entries, effective, *seq)
            != crate::nats_session::RequestedSeqStatus::Pending
        {
            continue;
        }
        checks.push(prompt.to_owned());
    }
    Ok(checks)
}

async fn remove_unterminated_failed_assistant(
    backend: &NatsSessionLogBackend,
    lease: &NatsSessionLease,
) -> Result<()> {
    let entries = backend.load_events_latest_async().await?;
    let Some((tail_seq, tail)) = entries.last() else {
        return Ok(());
    };
    let failed_assistant = matches!(
        tail,
        harnx_core::session::SessionLogEntry::Message { role, content, .. }
            if role.is_assistant() && content.to_text().is_empty()
    );
    if !failed_assistant {
        return Ok(());
    }
    let edit_seq = usize::try_from(*tail_seq).context("session sequence exceeds usize")?;
    backend
        .append_event_fenced_with_lease(
            &harnx_core::session::SessionLogEntry::EditEntries {
                from: edit_seq,
                to: edit_seq,
                replacements: Vec::new(),
            },
            lease,
            *tail_seq,
        )
        .await?;
    Ok(())
}

impl SessionTurn {
    async fn run_turns(&mut self) -> Result<bool> {
        // Includes both folded input and mid-round injections. Drain checks only
        // detect new messages; only consumed messages advance this cursor.
        let mut activation_high_water = None;
        loop {
            // Return unsettled, not an empty successful turn. No maintenance,
            // model input or terminal record may consume this parked invocation.
            if let Some(settled) = self.recover_before_turn().await? {
                return Ok(settled);
            }
            // First hydrate and prepare turn - this may set pending_compaction
            // via prepare_turn -> derive_pending_compaction.
            let Some((input, seed_cursor)) = self.next_turn_input(activation_high_water).await?
            else {
                // No user turn to run. Check for pending maintenance (manual compaction)
                // before exiting - idle sessions must still execute compaction.
                self.maybe_execute_pending_compaction().await?;
                break;
            };
            // Check for pending maintenance that arrived mid-turn or during prepare.
            self.maybe_execute_pending_compaction().await?;
            log::info!(
                "execute_session turn: session_id={} seed_cursor={:?}",
                self.activation.session_id,
                Some(seed_cursor),
            );
            let turn_cursor = Arc::new(AtomicU64::new(seed_cursor));
            advance_high_water(&mut activation_high_water, seed_cursor);
            let outcome = self.run_agent_turn(input, Arc::clone(&turn_cursor)).await?;
            // The unmatched request keeps the tool round pending: only the
            // activation that follows the decision can run it.
            if matches!(
                outcome,
                NatsAgentLoopOutcome::AwaitingHitlApproval | NatsAgentLoopOutcome::Parked
            ) {
                return Ok(false);
            }
            let turn_cursor = turn_cursor.load(Ordering::SeqCst);
            advance_high_water(&mut activation_high_water, turn_cursor);
            self.record_turn_end(turn_cursor).await?;
            log::info!(
                "execute_session turn complete: session_id={} turn_cursor={} activation_high_water={:?}",
                self.activation.session_id,
                turn_cursor,
                activation_high_water,
            );
            // The handoff target is already activated. Reconstructing the source
            // tool result as an in-flight round would dispatch it a second time.
            if !self.is_running() || outcome == NatsAgentLoopOutcome::HandoffDispatched {
                return Ok(true);
            }
            // Retain the frontend-scoped activation route while draining queued
            // continuations. Requests to a detached frontend still fail closed.
            if self.finish_if_drained(activation_high_water).await? {
                return Ok(true);
            }
        }
        Ok(true)
    }

    fn is_running(&self) -> bool {
        self.lease.is_held() && !self.abort_signal.aborted()
    }

    async fn next_turn_input(&mut self, high_water: Option<u64>) -> Result<Option<(Input, u64)>> {
        if !self.is_running() || !self.prepare_turn().await? {
            return Ok(None);
        }
        if self
            .worker
            .refuse_resume_under_interrupted_parent(&self.backend, &self.per_session)
            .await?
        {
            return Ok(None);
        }
        let next = self.derive_input(high_water).await?;
        if let Some((_, seed)) = &next {
            if !self.validate_input_admissions(*seed).await? {
                return Ok(None);
            }
        }
        Ok(next)
    }

    async fn validate_input_admissions(&self, seed: u64) -> Result<bool> {
        let entries = self.backend.load_events_latest_async().await?;
        let prompt_id = entries
            .iter()
            .rev()
            .find_map(|(seq, entry)| {
                if *seq > seed {
                    return None;
                }
                super::agent_loop::executable_user_message_id(entry).flatten()
            })
            .context("worker input has no admitted prompt")?;
        let admission = self
            .worker
            .session_metadata
            .prompt_admission(&self.activation.session_id, prompt_id)
            .await?
            .context("worker input has no durable admission")?;
        let current = self
            .per_session
            .read()
            .run_context
            .clone()
            .context("worker run policy is not finalized")?;
        if admission.invocation_id != current.invocation_id {
            // A later run has its own activation and frozen execution policy.
            return Ok(false);
        }
        self.validate_pending_input_admissions(&entries, &current.invocation_id)
            .await?;
        Ok(true)
    }

    async fn validate_pending_input_admissions(
        &self,
        entries: &[(u64, harnx_core::session::SessionLogEntry)],
        invocation_id: &crate::nats_session_metadata::InvocationIdentity,
    ) -> Result<()> {
        let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(entries)?;
        for prompt in pending_prompt_admission_checks(entries, &effective)? {
            let bound = self
                .worker
                .session_metadata
                .prompt_admission(&self.activation.session_id, &prompt)
                .await?
                .context("unmapped executable user row has no durable admission")?;
            anyhow::ensure!(
                bound.invocation_id == *invocation_id,
                "cannot coalesce different execution admissions"
            );
        }
        Ok(())
    }

    async fn prepare_turn(&mut self) -> Result<bool> {
        // Store entries for reuse in execute_manual_compaction() to avoid duplicate leader read.
        self.prepare_turn_entries = Some(self.backend.load_events_latest_async().await?);
        let entries = self
            .prepare_turn_entries
            .as_ref()
            .expect("entries just stored");
        // Repair attention bumps lost after their durable transcript append.
        self.backend.reconcile_attention_from_log(entries).await?;

        // Check for pending manual compaction and record it for execution.
        if let Some(compaction_id) = super::agent_loop::derive_pending_compaction(entries) {
            log::info!(
                "prepare_turn detected pending compaction: session_id={} compaction_id={compaction_id}",
                self.activation.session_id
            );
            *self.pending_compaction.lock() = Some(compaction_id);
        }

        let pending_hitl = super::agent_loop::derive_pending_hitl_approvals(entries)?;
        if pending_hitl.is_empty() {
            return Ok(true);
        }
        Ok(self.wait_for_hitl_decision().await)
    }

    async fn wait_for_hitl_decision(&mut self) -> bool {
        match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            self.hitl_decision_rx.recv(),
        )
        .await
        {
            Ok(Some(decision)) => {
                log::debug!(
                    "received durable HITL decision: session_id={} tool_call_id={} approved={}",
                    self.activation.session_id,
                    decision.tool_call_id,
                    decision.approved
                );
                true
            }
            Ok(None) | Err(_) => {
                log::debug!(
                    "ending activation while HITL approval remains pending: session_id={}",
                    self.activation.session_id
                );
                false
            }
        }
    }

    async fn derive_input(&self, high_water: Option<u64>) -> Result<Option<(Input, u64)>> {
        let (input, seed_cursor) = self
            .worker
            .derive_turn_input(
                TurnInputCtx {
                    activation: &self.activation,
                    per_session: &self.per_session,
                    backend: &self.backend,
                },
                &self.lease,
                high_water,
            )
            .await?;
        match (input.is_empty(), seed_cursor) {
            (true, None) => {
                log::info!(
                    "execute_session has no durable turn to run: session_id={}",
                    self.activation.session_id,
                );
                Ok(None)
            }
            (true, Some(_)) => {
                anyhow::bail!("refusing to complete a durable worker turn with empty input")
            }
            (false, None) => {
                anyhow::bail!("refusing to run a worker turn without a durable user cursor")
            }
            (false, Some(cursor)) => Ok(Some((input, cursor))),
        }
    }

    /// The durable tool-round callback (mid-turn steering fold plus
    /// attachment sync) and the pending-input probe for one worker turn.
    fn turn_callbacks(
        &self,
        turn_cursor: Arc<AtomicU64>,
    ) -> Result<(crate::OnToolRoundFn, crate::agent_loop::PendingInputProbeFn)> {
        let invocation_id = self
            .per_session
            .read()
            .run_context
            .as_ref()
            .context("worker turn has no frozen run context")?
            .invocation_id
            .as_str()
            .to_owned();
        let in_flight = self.in_flight_for_turn(turn_cursor.load(Ordering::SeqCst));
        let pending_input_probe =
            build_pending_input_probe(self.backend.clone(), Arc::clone(&turn_cursor));
        let injection = build_mid_turn_injection_callback(
            self.backend.clone(),
            turn_cursor,
            invocation_id,
            in_flight,
        );
        let attachment_sync = ToolRoundAttachmentSync {
            jetstream: self.worker.jetstream.clone(),
            config: self.per_session.clone(),
            replicas: self.worker.replicas,
        };
        Ok((
            build_durable_tool_round_callback(injection, attachment_sync),
            pending_input_probe,
        ))
    }

    async fn run_agent_turn(
        &self,
        input: Input,
        turn_cursor: Arc<AtomicU64>,
    ) -> Result<NatsAgentLoopOutcome> {
        let (on_tool_round, pending_input_probe) = self.turn_callbacks(turn_cursor)?;
        // Surface `note` actions push into the live loop's pending-context
        // queue only while a turn is running; between turns the next turn's
        // durable fold delivers them, so nothing is delivered twice.
        self.surface_actions.set_turn_running(true);
        // Recovery and model/tool dispatch make this future large. Inline
        // construction and polling can exhaust a Tokio worker's debug stack.
        let outcome = Box::pin(run_agent_loop_with_nats_outcome(
            RunAgentLoopArgs {
                surface_notes: Some(self.surface_actions.pending_context()),
                cluster_key: &self.worker.cluster,
                session_id: &self.activation.session_id,
                config: self.per_session.clone(),
                instance_id: self.worker.instance_id.clone(),
                initial_input: input,
                abort_signal: self.abort_signal.clone(),
                token_budget: self.activation.token_budget,
                call_fn: self.worker.call_fn.clone(),
                lease: None,
                activation_route: self.worker.activation_route.clone(),
                event_sink: Some(Arc::clone(&self.event_sink)),
                after_seq_observer: None,
                session_metadata: Some(&self.worker.session_metadata),
                on_tool_round: Some(on_tool_round),
                pending_input_probe: Some(pending_input_probe),
                working_dir: None,
            }
            .with_lease(Arc::clone(&self.lease))
            .with_after_seq_observer(Arc::clone(&self.after_seq_observer)),
        ))
        .await?;
        // Beyond this point no round is running; late surface notes rely on
        // the next turn's durable fold instead of the live queue.
        self.surface_actions.set_turn_running(false);
        // Compaction/title tasks can still append through the lease-fenced sink.
        // Wait before publishing TurnEnd or allowing ownership to be released.
        WorkerRuntime::wait_for_post_turn_maintenance(&self.per_session, &self.lease).await;
        Ok(outcome)
    }

    /// The worker's in-flight registry, told that the turn's input already
    /// holds every message through `seed_cursor`: none of them should stop a
    /// wait the turn dispatches.
    fn in_flight_for_turn(&self, seed_cursor: u64) -> NatsInFlightCalls {
        let in_flight = NatsInFlightCalls::for_instance(&self.worker.instance_id);
        in_flight.note_messages_consumed(self.backend.session_id(), seed_cursor);
        in_flight
    }

    async fn record_turn_end(&self, turn_cursor: u64) -> Result<()> {
        if self.abort_signal.aborted() {
            return Ok(());
        }
        let accounting = self
            .per_session
            .read()
            .session
            .as_ref()
            .map(|session| {
                (
                    session.completion_usage().clone(),
                    session.context_tokens.clone(),
                )
            })
            .unwrap_or_default();
        WorkerRuntime::record_session_turn_end(
            &self.backend,
            &self.lease,
            Some(&*self.event_sink),
            turn_cursor,
            accounting,
        )
        .await
    }

    async fn finish_if_drained(&self, high_water: Option<u64>) -> Result<bool> {
        // The watcher sees a user message the moment it lands, including one
        // that arrives while the tail read below is in flight. Consuming that
        // flag here costs at most one extra (empty) pass of the turn loop and
        // closes the window where queued input would wait for a new activation.
        if self.pending_input.swap(false, Ordering::Relaxed) {
            return Ok(false);
        }
        // Pending compaction maintenance must block drain.
        if self.has_pending_compaction() {
            return Ok(false);
        }
        // A fresh leader-authoritative read sees our completion boundary and
        // concurrent edits/retractions. Reconstruction preserves NATS sequences.
        let tail = self.backend.load_events_latest_async().await?;
        let reconstructed = harnx_core::session_reconstruct::reconstruct_state_from_nats(&tail);
        let has_resumable = reconstructed.resumable_ctx.is_some();
        let (new_messages, latest_new_seq) =
            super::agent_loop::fold_new_user_messages_since(&tail, high_water);
        log::info!(
            "execute_session drain check: session_id={} new_messages_count={} has_resumable={} latest_new_seq={:?}",
            self.activation.session_id,
            new_messages.len(),
            has_resumable,
            latest_new_seq,
        );
        // Do not advance high-water here: the next turn must still consume these
        // messages. Advancing on detection would derive empty continuation input.
        Ok(new_messages.is_empty() && !has_resumable)
    }

    /// Check whether there's a pending manual compaction request.
    fn has_pending_compaction(&self) -> bool {
        self.pending_compaction.lock().is_some()
    }

    async fn maybe_execute_pending_compaction(&self) -> Result<()> {
        if self.has_pending_compaction() {
            // SAFETY CHECK: Do not compact while there are orphan tool calls or pending HITL.
            // This prevents compaction from dropping pending tool round state or feeding
            // placeholder tool results to the model. Reload entries to get authoritative state.
            let entries = self.backend.load_events_latest_async().await?;
            let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&entries)?;

            if should_defer_compaction(&effective, &entries)? {
                log::info!(
                    "defer manual compaction: session has pending tool round: session_id={}",
                    self.activation.session_id
                );
                // Keep pending_compaction set for next safe boundary
                return Ok(());
            }

            self.execute_manual_compaction().await?;
        }
        Ok(())
    }
}

/// Check whether compaction should be deferred due to pending tool round state.
/// Returns true if there are orphan tool calls or pending HITL approvals.
///
/// This is extracted as a pure function to allow unit testing of the deferral decision.
pub(crate) fn should_defer_compaction(
    effective_entries: &[(u64, harnx_core::session::SessionLogEntry)],
    raw_entries: &[(u64, harnx_core::session::SessionLogEntry)],
) -> Result<bool> {
    // Check for orphan tool calls (unmatched ToolCalls awaiting ToolResults)
    let has_orphans = has_orphan_tool_calls(effective_entries);

    // Check for pending HITL approvals
    let pending_hitl = super::agent_loop::derive_pending_hitl_approvals(raw_entries)?;
    let has_pending_hitl = !pending_hitl.is_empty();

    Ok(has_orphans || has_pending_hitl)
}

impl SessionTurn {
    /// Execute pending manual compaction at a safe boundary.
    ///
    /// This runs the existing `compact_session` code but with compaction_id tracking:
    /// - Emits `CompactingStarted { compaction_id: Some(id) }`
    /// - Runs compaction
    /// - Emits `CompactingCompleted/CompactingFailed` with outcome
    /// - Appends `CompactResult` via the fenced log sink
    ///
    /// SAFETY: This is only called after `record_turn_end` completes (turn boundary)
    /// or when `next_turn_input` returns None (idle session with no orphan tool calls
    /// or pending HITL approvals). Both cases guarantee no pending tool round state.
    async fn execute_manual_compaction(&self) -> Result<()> {
        let compaction_id = match self.pending_compaction.lock().take() {
            Some(id) => id,
            None => return Ok(()),
        };

        if !self.lease.is_held() {
            log::warn!(
                "manual compaction skipped: lease lost: session_id={} compaction_id={compaction_id}",
                self.activation.session_id
            );
            return Ok(());
        }

        log::info!(
            "manual compaction starting: session_id={} compaction_id={compaction_id}",
            self.activation.session_id
        );

        if let Some(outcome) = self.cached_compaction_outcome(&compaction_id) {
            self.emit_and_record_result(&compaction_id, outcome).await?;
            return Ok(());
        }

        let entries = match &self.prepare_turn_entries {
            Some(entries) => entries.clone(),
            None => self.backend.load_events_latest_async().await?,
        };
        self.hydrate_session_from_entries(&entries).await?;

        if self.session_is_compacting() {
            return self.resolve_coalesced_compaction(&compaction_id).await;
        }

        self.run_compaction_with_id(&compaction_id, entries).await?;
        log::info!(
            "manual compaction complete: session_id={} compaction_id={compaction_id}",
            self.activation.session_id
        );
        Ok(())
    }

    fn cached_compaction_outcome(
        &self,
        compaction_id: &str,
    ) -> Option<harnx_core::session::CompactOutcome> {
        self.prepare_turn_entries
            .as_deref()
            .and_then(|entries| detect_already_compacted(entries, compaction_id))
    }

    fn session_is_compacting(&self) -> bool {
        self.per_session
            .read()
            .session
            .as_ref()
            .is_some_and(|session| session.compressing())
    }

    async fn resolve_coalesced_compaction(&self, compaction_id: &str) -> Result<()> {
        log::info!(
            "manual compaction coalesced with in-progress automatic: session_id={} compaction_id={compaction_id}",
            self.activation.session_id
        );
        WorkerRuntime::wait_for_post_turn_maintenance(&self.per_session, &self.lease).await;

        let entries = self.backend.load_events_latest_async().await?;
        if let Some(outcome) = detect_already_compacted(&entries, compaction_id) {
            self.emit_and_record_result(compaction_id, outcome).await?;
            return Ok(());
        }

        log::info!(
            "manual compaction: auto compaction finished but no Compress found, running manually: session_id={}",
            self.activation.session_id
        );
        self.run_compaction_with_id(compaction_id, entries).await
    }

    async fn prepare_compaction_run(
        &self,
        compaction_id: &str,
        entries: &[(u64, harnx_core::session::SessionLogEntry)],
    ) -> Result<()> {
        self.hydrate_session_from_entries(entries).await?;
        if let Some(session) = self.per_session.write().session.as_mut() {
            session.set_compressing(true);
        }
        harnx_core::sink::emit_agent_event(harnx_core::event::AgentEvent::Session(
            harnx_core::event::SessionEvent::CompactingStarted {
                compaction_id: Some(compaction_id.to_string()),
            },
        ));
        Ok(())
    }

    fn clear_compacting(&self) {
        if let Some(session) = self.per_session.write().session.as_mut() {
            session.set_compressing(false);
        }
    }

    async fn run_compaction_with_id(
        &self,
        compaction_id: &str,
        entries: Vec<(u64, harnx_core::session::SessionLogEntry)>,
    ) -> Result<()> {
        self.prepare_compaction_run(compaction_id, &entries).await?;
        let result = crate::config::Config::compact_session(&self.per_session).await;
        self.clear_compacting();

        let outcome = self.compaction_outcome_from_result(&result);
        self.emit_and_record_result(compaction_id, outcome).await
    }
}

#[derive(Default)]
struct CompactionScanState {
    found_request: bool,
    found_compress: bool,
    found_any_compact_result_after_compress: bool,
    found_turn_end_after_compress: bool,
    has_new_user_content: bool,
}

impl CompactionScanState {
    fn update(&mut self, entry: &harnx_core::session::SessionLogEntry, compaction_id: &str) {
        use harnx_core::session::SessionLogEntry;
        match entry {
            SessionLogEntry::CompactRequest {
                compaction_id: id, ..
            } => {
                self.found_request |= id == compaction_id;
            }
            SessionLogEntry::Compress { .. } => {
                self.found_compress |= self.found_request;
            }
            SessionLogEntry::CompactResult { .. } => {
                self.found_any_compact_result_after_compress |= self.found_compress;
            }
            SessionLogEntry::TurnEnd { .. } => {
                self.found_turn_end_after_compress |= self.found_compress;
            }
            SessionLogEntry::Message {
                id, role, content, ..
            } => self.note_user_content(id.as_deref(), role, content),
            _ => {}
        }
    }

    /// Only a real prompt after the compaction makes it stale; runtime
    /// context (timing and context-size notes) appended meanwhile doesn't.
    fn note_user_content(
        &mut self,
        id: Option<&str>,
        role: &harnx_core::message::MessageRole,
        content: &harnx_core::message::MessageContent,
    ) {
        let post_compaction =
            self.found_any_compact_result_after_compress || self.found_turn_end_after_compress;
        if !post_compaction {
            return;
        }
        self.has_new_user_content |=
            harnx_core::runtime_note::is_executable_user_prompt(id, role, content);
    }

    fn is_already_compacted(&self) -> bool {
        self.found_request && self.found_compress && !self.has_new_user_content
    }
}

/// Check if a Compress marker already landed after the CompactRequest.
/// Returns Some(outcome) if we should skip running compaction.
///
/// `derive_pending_compaction` only returns a request ID if there's NO matching
/// `CompactResult` for that ID in the log. So we check: did a `Compress` marker
/// appear after our request? If so, compaction may have already run (e.g., automatic
/// compaction coalesced with our request). Any user message that appears after
/// ANY `CompactResult` (or after a `TurnEnd` following `Compress`) is new user content.
pub(crate) fn detect_already_compacted(
    entries: &[(u64, harnx_core::session::SessionLogEntry)],
    compaction_id: &str,
) -> Option<harnx_core::session::CompactOutcome> {
    let mut state = CompactionScanState::default();
    for (_, entry) in entries {
        state.update(entry, compaction_id);
    }
    if state.is_already_compacted() {
        Some(harnx_core::session::CompactOutcome::Unchanged(
            harnx_core::session::UnchangedReason::AlreadyCompacted,
        ))
    } else {
        None
    }
}

impl SessionTurn {
    /// Hydrate per_session.session from log entries if not already set.
    async fn hydrate_session_from_entries(
        &self,
        entries: &[(u64, harnx_core::session::SessionLogEntry)],
    ) -> Result<()> {
        // Check if session is already hydrated
        {
            let guard = self.per_session.read();
            if guard.session.is_some() {
                return Ok(());
            }
        }

        // Get metadata store from backend - use public accessor
        let store = self
            .backend
            .metadata_store_opt()
            .context("No metadata store on backend")?;
        let metadata = store
            .get(&self.activation.session_id)
            .await?
            .context("Session metadata not found")?;

        // Build base session from metadata
        let mut session = crate::config::session::new(
            &self.per_session.read(),
            &metadata.metadata.session_id,
            None,
        )?;
        session.id = metadata.metadata.session_id.clone();
        session.session_id = Some(metadata.metadata.session_id.clone());
        session.working_dir = None;
        session.git_branch = None;
        session.git_remote = None;
        session.terminal_session_id = None;
        session.agent_variables = metadata.metadata.variables.clone();
        session.title = metadata.metadata.title.value.clone();
        session.title_last_updated_tokens = if metadata.metadata.title.manual {
            usize::MAX
        } else {
            metadata.metadata.title.last_updated_tokens
        };

        // Replay entries into session - entries are already (u64, SessionLogEntry)
        let entries_vec: Vec<(u64, harnx_core::session::SessionLogEntry)> = entries.to_vec();

        let session =
            crate::nats_session_log::load_session_from_entries_with_metadata_preserving_pending(
                &entries_vec,
                &self.activation.session_id,
                session,
            )?;

        // Set the hydrated session with a persistence sink for compaction.
        // Without session.runtime, the Compress marker and re-logged suffix messages
        // would be dropped ("no persistence sink attached").
        {
            let mut guard = self.per_session.write();
            guard.session = Some(session);
            // Attach a fenced sink for compaction's Compress + suffix re-logging.
            if let Some(session) = guard.session.as_mut() {
                let sink: Arc<dyn crate::config::session::SessionAppendSink> =
                    Arc::new(super::backend::FencedSessionLogSink::new(
                        self.backend.clone(),
                        Arc::clone(&self.lease),
                    ));
                session.runtime = Some(Arc::new(sink));
            }
        }

        Ok(())
    }

    /// Convert compaction result to outcome.
    fn compaction_outcome_from_result(
        &self,
        result: &anyhow::Result<()>,
    ) -> harnx_core::session::CompactOutcome {
        match result {
            Ok(()) => harnx_core::session::CompactOutcome::Compacted,
            Err(error) => crate::config::session_ops_compaction::classify_compaction_error(error),
        }
    }

    /// Emit the completion event and append CompactResult.
    async fn emit_and_record_result(
        &self,
        compaction_id: &str,
        outcome: harnx_core::session::CompactOutcome,
    ) -> Result<()> {
        match &outcome {
            harnx_core::session::CompactOutcome::Compacted => {
                self.event_sink.emit(harnx_core::event::AgentEvent::Session(
                    harnx_core::event::SessionEvent::CompactingCompleted {
                        compaction_id: Some(compaction_id.to_string()),
                        outcome: harnx_core::session::CompactOutcome::Compacted,
                    },
                ));
            }
            harnx_core::session::CompactOutcome::Unchanged(reason) => {
                harnx_core::sink::emit_agent_event(harnx_core::event::AgentEvent::Session(
                    harnx_core::event::SessionEvent::CompactingCompleted {
                        compaction_id: Some(compaction_id.to_string()),
                        outcome: harnx_core::session::CompactOutcome::Unchanged(reason.clone()),
                    },
                ));
            }
            harnx_core::session::CompactOutcome::Failed(error) => {
                harnx_core::sink::emit_agent_event(harnx_core::event::AgentEvent::Session(
                    harnx_core::event::SessionEvent::CompactingFailed {
                        compaction_id: Some(compaction_id.to_string()),
                        error: error.clone(),
                    },
                ));
            }
        }
        self.append_compact_result(compaction_id, outcome).await
    }

    /// Append CompactResult entry to the log via the fenced sink.
    async fn append_compact_result(
        &self,
        compaction_id: &str,
        outcome: harnx_core::session::CompactOutcome,
    ) -> Result<()> {
        let sink = super::backend::FencedSessionLogSink::new(
            self.backend.clone(),
            Arc::clone(&self.lease),
        );

        let entry = harnx_core::session::SessionLogEntry::compact_result(
            compaction_id.to_string(),
            outcome,
        );

        sink.append(&entry)?;
        Ok(())
    }
}

fn advance_high_water(high_water: &mut Option<u64>, consumed: u64) {
    *high_water = Some(high_water.map_or(consumed, |previous| previous.max(consumed)));
}

impl SessionTurn {
    async fn recover_before_turn(&self) -> Result<Option<bool>> {
        if super::agent_loop::parks_recovery(&self.backend, &self.per_session).await? {
            return Ok(Some(false));
        }
        let args = super::agent_loop::HandoffDispatchArgs {
            config: &self.per_session,
            source_session_id: &self.activation.session_id,
            cluster_key: &self.worker.cluster,
            jetstream_ctx: &self.worker.jetstream,
            activation_route: &self.worker.activation_route,
            replicas: self.worker.replicas,
            abort_signal: &self.abort_signal,
            lease: Some(&self.lease),
            event_sink: Some(&self.event_sink),
        };
        if let Some(recovered) =
            Box::pin(super::agent_loop::reconcile_pending_handoff(&args)).await?
        {
            if let super::agent_loop::HandoffRecovery::FinishTurn(cursor) = recovered {
                self.record_turn_end(cursor).await?;
            }
            return Ok(Some(true));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod failed_assistant_recovery_tests {
    use super::*;
    use crate::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig};
    use harnx_core::message::{MessageContent, MessageRole};
    use harnx_core::session::SessionLogEntry;
    use std::time::Duration;

    fn message(role: MessageRole, text: &str) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role,
            content: MessageContent::Text(text.to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    async fn acquire_lease(
        jetstream: &async_nats::jetstream::Context,
        session_id: &str,
    ) -> Arc<NatsSessionLease> {
        Arc::new(
            NatsSessionLease::acquire(NatsLeaseAcquireParams {
                jetstream: jetstream.clone(),
                session_id,
                worker_id: format!("recovery-worker-{session_id}"),
                generation: 1,
                config: NatsLeaseConfig {
                    ttl: Duration::from_secs(5),
                    renew_interval: Duration::from_millis(500),
                    replicas: 1,
                    ..Default::default()
                },
                session_metadata: None,
            })
            .await
            .expect("acquire recovery lease")
            .expect("recovery lease must be available"),
        )
    }

    async fn append_entries(backend: &NatsSessionLogBackend, entries: &[SessionLogEntry]) {
        for entry in entries {
            backend.append_event(entry).await.expect("seed session log");
        }
    }

    async fn load_raw(backend: &NatsSessionLogBackend) -> Vec<(u64, SessionLogEntry)> {
        crate::nats_session_log::NatsSessionLog::new_with_replicas(
            backend.jetstream(),
            backend.session_id(),
            1,
        )
        .load_events_async()
        .await
        .expect("load session log")
    }

    async fn test_context() -> Option<(
        async_nats::jetstream::Context,
        crate::nats_worker::tests::TestNatsServer,
        tempfile::TempDir,
    )> {
        let (url, child, store_dir) = crate::nats_worker::tests::spawn_test_nats().await?;
        let client = async_nats::connect(&url).await.expect("connect test NATS");
        Some((async_nats::jetstream::new(client), child, store_dir))
    }

    async fn assert_untouched(
        jetstream: &async_nats::jetstream::Context,
        session_id: &str,
        entries: Vec<SessionLogEntry>,
    ) {
        let backend = NatsSessionLogBackend::new(jetstream.clone(), session_id, 1);
        append_entries(&backend, &entries).await;
        let lease = acquire_lease(jetstream, session_id).await;
        remove_unterminated_failed_assistant(&backend, &lease)
            .await
            .expect("leave assistant intact");
        assert_eq!(load_raw(&backend).await.len(), entries.len());
        lease.release().await.expect("release lease");
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn trailing_empty_assistant_is_removed_with_fenced_edit() {
        harnx_core::require_nextest();
        let Some((jetstream, _child, _store_dir)) = test_context().await else {
            return;
        };
        let session_id = "failed-assistant-trailing";
        let backend = NatsSessionLogBackend::new(jetstream.clone(), session_id, 1);
        append_entries(
            &backend,
            &[
                message(MessageRole::User, "retry this prompt"),
                message(MessageRole::Assistant, ""),
            ],
        )
        .await;
        let lease = acquire_lease(&jetstream, session_id).await;
        remove_unterminated_failed_assistant(&backend, &lease)
            .await
            .expect("remove failed assistant");
        let raw = load_raw(&backend).await;
        assert!(matches!(
            raw.last(),
            Some((
                _,
                SessionLogEntry::EditEntries {
                    from: 2,
                    to: 2,
                    replacements,
                },
            )) if replacements.is_empty()
        ));
        let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&raw)
            .expect("apply recovery edit");
        assert!(matches!(
            effective.as_slice(),
            [( _, SessionLogEntry::Message { role, content, .. })]
                if role.is_user() && content.to_text() == "retry this prompt"
        ));
        lease.release().await.expect("release lease");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nonmatching_assistants_are_untouched() {
        harnx_core::require_nextest();
        let Some((jetstream, _child, _store_dir)) = test_context().await else {
            return;
        };
        assert_untouched(
            &jetstream,
            "failed-assistant-nonempty",
            vec![
                message(MessageRole::User, "already answered"),
                message(MessageRole::Assistant, "answer"),
            ],
        )
        .await;
        assert_untouched(
            &jetstream,
            "failed-assistant-nontrailing",
            vec![
                message(MessageRole::User, "first prompt"),
                message(MessageRole::Assistant, ""),
                message(MessageRole::User, "later prompt"),
            ],
        )
        .await;
    }
}

#[cfg(test)]
mod compaction_deferral_tests {
    use super::*;
    use harnx_core::session::SessionLogEntry;

    fn assert_compaction_deferred(entries: Vec<(u64, SessionLogEntry)>, expected: bool) {
        let effective =
            harnx_core::session_reconstruct::apply_log_mutations_nats(&entries).unwrap();
        assert_eq!(
            should_defer_compaction(&effective, &entries).unwrap(),
            expected
        );
    }

    fn tool_calls() -> SessionLogEntry {
        SessionLogEntry::ToolCalls {
            text: "calling tools".to_string(),
            thought: None,
            calls: vec![],
            timestamp: None,
            fence_token: None,
        }
    }

    fn tool_results() -> SessionLogEntry {
        SessionLogEntry::ToolResults {
            handoff_selection: None,
            results: vec![],
            timestamp: None,
        }
    }

    fn approval_request() -> SessionLogEntry {
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id: "call-1".to_string(),
            summary: "Approve this tool".to_string(),
            fence_token: 0,
        }
    }

    fn approval_decision() -> SessionLogEntry {
        SessionLogEntry::HitlApprovalDecision {
            tool_call_id: "call-1".to_string(),
            approved: true,
            note: None,
            fence_token: 0,
        }
    }

    #[test]
    fn compaction_deferral_tracks_unsettled_tool_and_approval_rounds() {
        assert_compaction_deferred(vec![(1, tool_calls())], true);
        assert_compaction_deferred(vec![(1, tool_calls()), (2, tool_results())], false);
        assert_compaction_deferred(vec![(1, tool_calls()), (2, approval_request())], true);
        assert_compaction_deferred(
            vec![
                (1, tool_calls()),
                (2, approval_request()),
                (3, approval_decision()),
                (4, tool_results()),
            ],
            false,
        );
    }
}

/// Issue #2493 regression tests for the admission-validation branches of
/// `pending_prompt_admission_checks`: compaction-copy dedup, the id-less
/// pending bail, and id-less answered rows passing through.
#[cfg(test)]
mod pending_input_admission_tests {
    use super::*;
    use harnx_core::message::{MessageContent, MessageRole};
    use harnx_core::session::SessionLogEntry;

    fn user(id: Option<&str>) -> SessionLogEntry {
        SessionLogEntry::Message {
            id: id.map(str::to_string),
            role: MessageRole::User,
            content: MessageContent::Text("run this".to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn assistant() -> SessionLogEntry {
        SessionLogEntry::Message {
            id: None,
            role: MessageRole::Assistant,
            content: MessageContent::Text("done".to_string()),
            timestamp: None,
            fence_token: None,
        }
    }

    fn turn_end(through_seq: u64) -> SessionLogEntry {
        SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq,
            fence_token: 0,
            timestamp: None,
            usage: None,
        }
    }

    fn compress() -> SessionLogEntry {
        SessionLogEntry::Compress {
            prompt: "summary".to_string(),
        }
    }

    fn checks(entries: Vec<SessionLogEntry>) -> anyhow::Result<Vec<String>> {
        let entries: Vec<(u64, SessionLogEntry)> = entries
            .into_iter()
            .enumerate()
            .map(|(i, entry)| ((i + 1) as u64, entry))
            .collect();
        let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&entries)?;
        pending_prompt_admission_checks(&entries, &effective)
    }

    #[test]
    fn compaction_copy_of_validated_prompt_is_skipped() {
        // The keep plan retained "p1" without its reply; the copy sits past
        // the barrier at a fresh pending sequence. Dedup must validate "p1"
        // once, at its first occurrence, and not return the copy as a new
        // check — otherwise the turn is refused ("cannot coalesce") or, with
        // a stale admission, silently re-executed.
        let result = checks(vec![
            user(Some("p1")),
            assistant(),
            turn_end(1),
            compress(),
            user(Some("p1")),
            user(Some("p2")),
        ])
        .expect("deduped copy must not fail validation");
        assert_eq!(result, vec!["p2".to_string()]);
    }

    #[test]
    fn pending_row_without_admission_identity_fails_closed() {
        // The pre-fix shape of issue #2493: an executable user row with no
        // admission id is still pending, so the turn must fail closed instead
        // of executing it.
        let err = checks(vec![user(None)]).expect_err("id-less pending row must bail");
        assert_eq!(
            err.to_string(),
            "unmapped executable user row has no admission identity (seq=1)"
        );
    }

    #[test]
    fn id_less_answered_row_passes_through() {
        // Historical id-less rows that already have their answer carry no
        // pending work; they must not trip the id-less bail once covered.
        let result = checks(vec![user(None), assistant(), turn_end(1), user(Some("p2"))])
            .expect("answered id-less row must not fail validation");
        assert_eq!(result, vec!["p2".to_string()]);
    }

    #[test]
    fn distinct_pending_ids_are_all_checked() {
        // Sanity against over-dedup: two different ids are two checks.
        let result = checks(vec![user(Some("a")), user(Some("b"))])
            .expect("distinct ids must not fail validation");
        assert_eq!(result, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn duplicate_id_is_checked_once_even_when_first_copy_is_pending() {
        // The first occurrence decides: if both the original and the copy are
        // pending (crash before TurnEnd, compaction, then redelivery), the id
        // is validated once at the original sequence.
        let result = checks(vec![
            user(Some("a")),
            compress(),
            user(Some("a")),
            user(Some("b")),
        ])
        .expect("pending duplicate must not fail validation");
        assert_eq!(result, vec!["a".to_string(), "b".to_string()]);
    }

    /// The dedup must rely on `RequestedSeqStatus`, so a covered row is not
    /// pending even without dedup — guards the helper against losing the
    /// pending-status filter entirely.
    #[test]
    fn covered_prompt_is_not_a_pending_check() {
        let result = checks(vec![
            user(Some("p1")),
            assistant(),
            turn_end(1),
            user(Some("p2")),
        ])
        .expect("covered prompt must not be a check");
        assert_eq!(result, vec!["p2".to_string()]);
    }
}
