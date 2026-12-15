//! Deriving each turn's input from reconstructed session state: cancel
//! tombstones, resumable in-flight turns, and queued next-turn messages.

use super::agent_loop::fold_new_user_messages_since;
use super::backend::NatsSessionLogBackend;
use super::daemon::SessionActivate;
use super::session_turn::TurnWorker;
use crate::config::{GlobalConfig, Input};
use crate::nats_lease::NatsSessionLease;
use crate::nats_session::InterruptRequest;
use anyhow::{Context, Result};
use harnx_core::session_reconstruct::TurnStatus;

/// Shared, borrowed context for the `derive_*_turn_input` helpers. Groups the
/// three references they all thread through so each helper stays within the
/// function-argument budget.
#[derive(Clone, Copy)]
pub(super) struct TurnInputCtx<'a> {
    pub(super) activation: &'a SessionActivate,
    pub(super) per_session: &'a GlobalConfig,
    pub(super) backend: &'a NatsSessionLogBackend,
}

struct ResumableTurnState<'a> {
    context: Option<&'a harnx_core::session_reconstruct::ResumableCtx>,
    next_turn_messages: &'a [harnx_core::message::Message],
}

impl TurnWorker {
    /// Reconstruct session state using the canonical algorithm.
    ///
    /// Returns the session's turn status, effective pending message, and
    /// resumable context for driving the agent loop correctly.
    pub(super) async fn reconstruct_session_state(
        &self,
        backend: &NatsSessionLogBackend,
    ) -> harnx_core::session_reconstruct::ReconstructedState {
        match backend.load_events_latest_async().await {
            Ok(entries) => harnx_core::session_reconstruct::reconstruct_state_from_nats(&entries),
            Err(err) => {
                log::warn!(
                    "failed to load session log for reconstruction: session_id={} worker_id={} err={err}",
                    backend.session_id(),
                    self.worker_id,
                );
                harnx_core::session_reconstruct::ReconstructedState {
                    turn_status: harnx_core::session_reconstruct::TurnStatus::Idle,
                    next_turn_messages: Vec::new(),
                    resumable_ctx: None,
                }
            }
        }
    }
    pub(super) async fn derive_continuation_turn_input(
        &self,
        ctx: TurnInputCtx<'_>,
        high_water: Option<u64>,
    ) -> Option<(Input, Option<u64>)> {
        // Continuation turns (high_water set) derive input CURSOR-based, not
        // barrier-based. A user message that arrives DURING a turn is logged at
        // a seq BELOW that turn's assistant barrier, so the barrier-based
        // reconstruct would treat it as already-answered and never fold it. The
        // cursor (high-water mark of messages already fed this activation) is the
        // authoritative "unanswered" boundary and matches the drain decision.
        let hw = high_water?;
        let tail = match ctx.backend.load_events_latest_async().await {
            Ok(entries) => entries,
            Err(err) => {
                log::warn!(
                    "failed to load session log for continuation drain: session_id={} worker_id={} err={err}",
                    ctx.backend.session_id(),
                    self.worker_id,
                );
                Vec::new()
            }
        };
        let (new_messages, latest_seq) = fold_new_user_messages_since(&tail, Some(hw));
        if new_messages.is_empty() {
            return None;
        }
        let (mut input, seed) = self
            .derive_idle_turn_input(ctx.activation, ctx.per_session, new_messages)
            .await;
        input.with_session = true;
        input.skip_user_log_append = true;
        Some((input, seed.or(latest_seq)))
    }

    /// Derive the turn input for an activation from the reconstructed session
    /// state, honoring cancel tombstones, resumable turns, and pending messages.
    pub(super) async fn derive_turn_input(
        &self,
        ctx: TurnInputCtx<'_>,
        lease: &NatsSessionLease,
        high_water: Option<u64>,
    ) -> Result<(Input, Option<u64>)> {
        // Check before either queued-input folding or resumable-input derivation.
        // A marked post-results handoff must not become another model turn.
        if super::agent_loop::parks_recovery(ctx.backend, ctx.per_session).await? {
            return Ok((
                crate::config::input::from_str(ctx.per_session, "", None),
                None,
            ));
        }
        self.derive_unparked_turn_input(ctx, lease, high_water)
            .await
    }

    async fn derive_unparked_turn_input(
        &self,
        ctx: TurnInputCtx<'_>,
        lease: &NatsSessionLease,
        high_water: Option<u64>,
    ) -> Result<(Input, Option<u64>)> {
        if let Some(continuation) = self.derive_continuation_turn_input(ctx, high_water).await {
            return Ok(continuation);
        }
        let TurnInputCtx {
            activation,
            per_session,
            backend,
        } = ctx;

        let reconstructed = self.reconstruct_session_state(backend).await;
        log::debug!(
            "derive_turn_input: session_id={} turn_status={:?} next_turn_count={} resumable_ctx={}",
            activation.session_id,
            reconstructed.turn_status,
            reconstructed.next_turn_messages.len(),
            reconstructed.resumable_ctx.is_some(),
        );
        let (mut input, seed_cursor) = match reconstructed.turn_status {
            // Wind-up is the activation preflight's job; a steering message
            // queued behind the Cancel is the only thing left to run here.
            TurnStatus::InterruptedPendingWindUp { .. } | TurnStatus::Idle => {
                self.derive_idle_turn_input(
                    activation,
                    per_session,
                    reconstructed.next_turn_messages,
                )
                .await
            }
            TurnStatus::InFlightResumable { .. } => {
                match self
                    .refuse_resume_under_interrupted_parent(backend, per_session)
                    .await?
                {
                    true => (crate::config::input::from_str(per_session, "", None), None),
                    false => self.derive_resumable_turn_input(
                        ctx,
                        lease,
                        ResumableTurnState {
                            context: reconstructed.resumable_ctx.as_ref(),
                            next_turn_messages: &reconstructed.next_turn_messages,
                        },
                    )?,
                }
            }
        };
        // The NATS worker ALWAYS operates on a session. The input is derived
        // before `run_agent_loop_with_nats_inner` attaches the session to the
        // per-session config, so `from_str` sees no session and leaves
        // `with_session=false`. That would make `save_message` a no-op and the
        // turn's assistant barrier would never be persisted. Force it true.
        input.with_session = true;
        // The folded user messages are ALREADY durable in the log (clients
        // append them directly) and loaded into `session.messages`. The worker
        // must not re-append them: doing so duplicates the user message and
        // reorders the assistant barrier past concurrently-arrived messages,
        // burying them so they are never folded into a continuation turn.
        input.skip_user_log_append = true;
        Ok((input, seed_cursor))
    }

    /// Refuse delegated work under a cancelled or failed parent invocation.
    /// Detached admissions stop ancestry traversal: they survive parent stops,
    /// but their own interruption still stops synchronous descendants.
    pub(super) async fn refuse_resume_under_interrupted_parent(
        &self,
        backend: &NatsSessionLogBackend,
        config: &GlobalConfig,
    ) -> Result<bool> {
        let current = config
            .read()
            .run_context
            .clone()
            .context("resuming invocation without frozen policy")?;
        if current.parent_invocation.is_none() {
            return Ok(false);
        }
        let mut ancestor = self
            .session_metadata
            .admission(backend.session_id(), current.invocation_id.as_str())
            .await?
            .context("resuming invocation has no admission")?;
        let mut stopped_parent = None;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..32 {
            if ancestor.detached
                || ancestor.edge
                    != Some(crate::nats_session_metadata::InvocationEdgeKind::Delegation)
            {
                break;
            }
            let Some(parent_key) = ancestor.parent_storage_key.as_deref() else {
                break;
            };
            let parent = ancestor
                .parent
                .as_ref()
                .context("child has no parent snapshot")?;
            anyhow::ensure!(
                seen.insert(parent.invocation_id.as_str().to_owned()),
                "cycle in invocation ancestry"
            );
            // Source metadata is absent at a different broker. Its snapshot still
            // bounds local dispatch; original RPC cancellation crosses brokers.
            if self.session_metadata.get(parent_key).await?.is_none() {
                break;
            }
            let parent_entries =
                crate::nats_session_log::NatsSessionLog::new(self.jetstream.clone(), parent_key)
                    .load_events_latest_async()
                    .await?;
            let Some(parent_seq) = self
                .session_metadata
                .invocation_prompt_seq(parent_key, parent.invocation_id.as_str(), &parent_entries)
                .await?
            else {
                break;
            };
            let stopped = crate::nats_session::invocation_terminal_seq(&parent_entries, parent_seq)
                .is_some_and(|seq| {
                    parent_entries.iter().any(|(row, entry)| {
                        *row == seq
                            && matches!(
                                entry,
                                harnx_core::session::SessionLogEntry::Cancel { .. }
                                    | harnx_core::session::SessionLogEntry::Error { .. }
                            )
                    })
                });
            if stopped {
                stopped_parent = Some(parent_key.to_owned());
                break;
            }
            let Some(parent_admission) = self
                .session_metadata
                .admission(parent_key, parent.invocation_id.as_str())
                .await?
            else {
                break;
            };
            ancestor = parent_admission;
        }
        let Some(parent_key) = stopped_parent else {
            return Ok(false);
        };
        let entries = backend.load_events_latest_async().await?;
        let prompt_seq = self
            .session_metadata
            .invocation_prompt_seq(
                backend.session_id(),
                current.invocation_id.as_str(),
                &entries,
            )
            .await?
            .context("child prompt binding missing")?;
        crate::nats_session::interrupt::interrupt_invocation(
            &self.jetstream,
            &self.client,
            &self.activation_route,
            InterruptRequest {
                session_id: backend.session_id().to_owned(),
                cluster: self.cluster.clone(),
                replicas: self.replicas,
                cancellation_id: format!("parent-stop:{}", current.invocation_id.as_str()),
                requested_by: format!("parent:{parent_key}"),
                reason: "parent invocation interrupted".into(),
            },
            prompt_seq,
        )
        .await?;
        Ok(true)
    }

    /// Resumable-turn input: resume from the last user message that kicked
    /// off the still-in-flight turn (orphan repair happens inside
    /// `run_agent_loop_with_nats_inner`).
    fn derive_resumable_turn_input(
        &self,
        ctx: TurnInputCtx<'_>,
        lease: &NatsSessionLease,
        state: ResumableTurnState<'_>,
    ) -> Result<(Input, Option<u64>)> {
        let TurnInputCtx {
            activation,
            per_session,
            ..
        } = ctx;
        log::info!(
            "resume state: session_id={} worker_id={} revision={} mode=resumable",
            activation.session_id,
            lease.worker_id(),
            lease.fence_token()
        );
        let resumable_ctx = state
            .context
            .context("refusing to resume an in-flight tool round without reconstructed context")?;
        // A resumable tool round must retain the user that initiated it. Empty
        // input is otherwise treated as a successful no-op by the shared agent
        // loop, which leaves the same durable tool tail resumable forever.
        let last_user_msg = resumable_ctx
            .last_user
            .as_ref()
            .context("refusing to resume an in-flight tool round without an initiating user")?;
        let mut input =
            crate::config::input::from_str(per_session, &last_user_msg.content.to_text(), None);
        // Re-running an interrupted round brings no new input, so it gets no
        // fresh allowance under `max_compactions_without_input`; messages
        // queued behind the orphan call do count as delivered here.
        input.outside_input = Some(!state.next_turn_messages.is_empty());
        // Replay includes user messages queued behind the orphan tool call in
        // the model history. The completion boundary must therefore cover the
        // latest of those messages, not merely the initiating user.
        let seed_cursor = resumable_seed_cursor(resumable_ctx, state.next_turn_messages)?;
        Ok((input, Some(seed_cursor)))
    }

    /// Idle-state input: fold queued next-turn messages in log order.
    pub(super) async fn derive_idle_turn_input(
        &self,
        activation: &SessionActivate,
        per_session: &GlobalConfig,
        next_turn_messages: Vec<harnx_core::message::Message>,
    ) -> (Input, Option<u64>) {
        log::debug!(
            "derive_turn_input idle: session_id={} messages_count={}",
            activation.session_id,
            next_turn_messages.len(),
        );
        let seed_cursor = next_turn_messages
            .last()
            .and_then(|message| message.log_seq.and_then(|seq| u64::try_from(seq).ok()));
        let folded = next_turn_messages
            .iter()
            .map(|message| message.content.to_text())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let mut input = crate::config::input::from_str(per_session, &folded, None);
        // Queued messages are new outside input: this turn's first round is
        // exempt from the compaction limit even when replay already counted
        // compactions logged after them.
        input.outside_input = Some(!next_turn_messages.is_empty());
        input.durable_user_messages = next_turn_messages;
        (input, seed_cursor)
    }
}

fn durable_user_seq(message: &harnx_core::message::Message) -> Result<u64> {
    let seq = message
        .log_seq
        .context("reconstructed NATS user message has no durable sequence")?;
    u64::try_from(seq).context("reconstructed NATS user sequence does not fit u64")
}

fn resumable_seed_cursor(
    resumable_ctx: &harnx_core::session_reconstruct::ResumableCtx,
    next_turn_messages: &[harnx_core::message::Message],
) -> Result<u64> {
    let last_user = resumable_ctx
        .last_user
        .as_ref()
        .context("resumable tool round has no initiating user")?;
    let mut cursor = durable_user_seq(last_user)?;
    for message in next_turn_messages {
        cursor = cursor.max(durable_user_seq(message)?);
    }
    Ok(cursor)
}

#[cfg(test)]
mod tests {
    use super::resumable_seed_cursor;
    use harnx_core::message::{Message, MessageContent, MessageRole};
    use harnx_core::session_reconstruct::ResumableCtx;

    fn user(text: &str, seq: usize) -> Message {
        Message::new(MessageRole::User, MessageContent::Text(text.to_string())).with_log_seq(seq)
    }

    #[test]
    fn resume_cursor_covers_users_queued_behind_the_tool_call() {
        let context = ResumableCtx {
            last_user: Some(user("original", 3)),
            last_assistant: None,
            pending_tool_results: Vec::new(),
            fence_token: Some(7),
        };

        assert_eq!(
            resumable_seed_cursor(&context, &[user("queued one", 8), user("queued two", 11)])
                .unwrap(),
            11
        );
    }

    #[test]
    fn resume_cursor_rejects_missing_initiating_user() {
        let context = ResumableCtx {
            last_user: None,
            last_assistant: None,
            pending_tool_results: Vec::new(),
            fence_token: Some(7),
        };

        assert!(resumable_seed_cursor(&context, &[]).is_err());
    }
}
