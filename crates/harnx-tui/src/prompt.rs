use crate::types::Tui;
use crate::types::{
    ActiveToolConfirmationRoute, PendingMessage, SharedToolConfirmationRoute,
    ToolConfirmationRouteHandle, TranscriptItem, TuiEvent,
};
use anyhow::{Context, Result};
#[cfg(test)]
use harnx_core::event::{AgentEvent, ModelEvent};
#[cfg(test)]
use harnx_core::sink::emit_agent_event;
use harnx_render::pretty_error_string;
#[cfg(test)]
use harnx_runtime::client::CompletionTokenUsage;
use harnx_runtime::config::GlobalConfig;
#[cfg(test)]
use harnx_runtime::config::Input;
use harnx_runtime::utils::AbortSignal;
use harnx_runtime::{NatsSession, NatsSessionConfig};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

use crate::agent_event_sink::TuiAgentEventSink;

mod task;

pub(super) struct PromptTaskContext {
    pub(super) config: GlobalConfig,
    pub(super) abort_signal: AbortSignal,
    pub(super) live_events: harnx_runtime::nats_event_sink::LiveEventState,
    #[cfg(test)]
    pub(super) shared_pending_message: Arc<Mutex<Option<PendingMessage>>>,
    pub(super) local_worker:
        Arc<Mutex<Option<harnx_runtime::local_orchestrator::LocalWorkerSupervisor>>>,
    pub(super) event_tx: mpsc::UnboundedSender<TuiEvent>,
    pub(super) tool_confirmation_route: SharedToolConfirmationRoute,
}

pub(super) fn matching_tool_confirmation_route(
    routes: &SharedToolConfirmationRoute,
    target: &(String, String),
) -> Option<ToolConfirmationRouteHandle> {
    routes
        .lock()
        .as_ref()
        .filter(|route| &route.target == target)
        .map(|route| route.route.clone())
}

pub(super) fn install_tool_confirmation_route(
    routes: &SharedToolConfirmationRoute,
    target: (String, String),
    created: ToolConfirmationRouteHandle,
) -> ToolConfirmationRouteHandle {
    let mut routes = routes.lock();
    if let Some(existing) = routes.as_ref() {
        if existing.target == target {
            created.shutdown();
            return existing.route.clone();
        }
        existing.route.shutdown();
    }
    *routes = Some(ActiveToolConfirmationRoute {
        target,
        route: created.clone(),
    });
    created
}
async fn ensure_tool_confirmation_route(
    session: &NatsSession,
    target: (String, String),
    routes: &SharedToolConfirmationRoute,
    event_tx: mpsc::UnboundedSender<TuiEvent>,
) -> Result<Arc<harnx_runtime::nats_tool_confirmation::ToolConfirmationRoute>> {
    if let Some(route) =
        matching_tool_confirmation_route(routes, &target).and_then(|route| route.nats())
    {
        return Ok(route);
    }

    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler =
        crate::lifecycle::nats_tool_confirmation_handler(event_tx, closed.clone(), target.clone());
    let created = Arc::new(session.tool_confirmation_route(handler).await?);
    install_tool_confirmation_route(
        routes,
        target,
        ToolConfirmationRouteHandle::Nats(Arc::clone(&created), closed),
    )
    .nats()
    .context("tool confirmation slot contained a non-NATS route (TUI-only path removed)")
}

/// Compose the model input for a TUI message. Attachments go through
/// `from_files`, which inlines text documents and loads media, exactly as for
/// a message sent while idle.
async fn pending_message_input(
    config: &GlobalConfig,
    msg: &PendingMessage,
) -> Result<harnx_runtime::config::Input> {
    if msg.attachments.is_empty() {
        return Ok(harnx_runtime::config::input::from_str(
            config, &msg.text, None,
        ));
    }
    let paths = msg
        .attachments
        .iter()
        .map(|attachment| attachment.path.to_string_lossy().to_string())
        .collect();
    harnx_runtime::config::input::from_files(config, &msg.text, paths, None).await
}

/// Remove a delivered message's attachment temp dir off the async runtime.
async fn cleanup_pending_attachment_dir(msg: &PendingMessage) {
    if let Some(dir) = msg.attachment_dir.clone() {
        let _ = tokio::task::spawn_blocking(move || {
            crate::types::cleanup_attachment_dir(&dir);
        })
        .await;
    }
}

/// Durably enqueue confirmation text into its captured origin. This boundary
/// never consults `active_remote_session`, and the caller supplies the stable
/// append id used for retry deduplication.
pub(super) async fn enqueue_text_into_target(
    config: &GlobalConfig,
    local_worker: &Arc<Mutex<Option<harnx_runtime::local_orchestrator::LocalWorkerSupervisor>>>,
    session_id: String,
    cluster: String,
    route: &harnx_runtime::nats_tool_confirmation::ToolConfirmationRoute,
    text: &str,
    submission_id: &str,
) -> Result<harnx_runtime::nats_session::DurableTextEnqueue> {
    let session =
        crate::remote_session::nats_session_for_target(config, local_worker, session_id, cluster)
            .await?;
    session
        .clone()
        .with_external_admission()
        .enqueue_text_with_tool_confirmation_id(text, route, submission_id)
        .await
}
async fn run_nats_turn_with_tui_confirmation(
    session: &NatsSession,
    input: &harnx_runtime::config::Input,
    cluster: &str,
    ctx: &PromptTaskContext,
) -> Result<harnx_runtime::nats_session::NatsTurnResult> {
    let target = (session.storage_key().to_string(), cluster.to_string());
    let route = ensure_tool_confirmation_route(
        session,
        target,
        &ctx.tool_confirmation_route,
        ctx.event_tx.clone(),
    )
    .await?;
    let appended = session
        .clone()
        .with_external_admission()
        .admit_input_with_tool_confirmation_route(input, &route)
        .await?
        .with_live_state(ctx.live_events.clone());
    let sink = Arc::new(TuiAgentEventSink::for_prompt(
        ctx.event_tx.clone(),
        ctx.abort_signal.clone(),
        ctx.live_events.clone(),
    ));
    session
        .follow_admitted_prompt(
            appended,
            sink,
            None,
            Some(route.subject()),
            Default::default(),
        )
        .await
}

#[cfg(test)]
fn test_tool_round_callback(ctx: &PromptTaskContext) -> harnx_runtime::OnToolRoundFn {
    let event_tx = ctx.event_tx.clone();
    let shared_pending = ctx.shared_pending_message.clone();
    Arc::new(move |merged_input, _tool_results| {
        let event_tx = event_tx.clone();
        let shared_pending = shared_pending.clone();
        Box::pin(async move {
            let _ = event_tx.send(TuiEvent::ToolRoundComplete);
            let mut guard = shared_pending.lock().await;
            if let Some(pending) = guard.as_ref() {
                let is_dot_command = pending.text.trim_start().starts_with('.');
                let has_attachments = !pending.attachments.is_empty();
                if !is_dot_command && !has_attachments {
                    let pending = guard.take().unwrap();
                    merged_input.set_injected_user_text(pending.text.clone());
                    let _ = event_tx.send(TuiEvent::PendingMessageConsumed(pending));
                }
            }
            Ok(())
        })
    })
}

#[cfg(test)]
fn test_agent_loop_context(
    ctx: &PromptTaskContext,
    call_fn: harnx_runtime::AgentCallFn,
    on_tool_round: harnx_runtime::OnToolRoundFn,
    on_text_response: harnx_runtime::OnTextResponseFn,
) -> harnx_runtime::AgentLoopContext {
    harnx_runtime::AgentLoopContext {
        instance_id: harnx_core::instance::ServerScope::new(),
        config: ctx.config.clone(),
        abort_signal: ctx.abort_signal.clone(),
        token_budget: None,
        usage_at_start: Default::default(),
        call_fn: Some(call_fn),
        on_tool_round: Some(on_tool_round),
        on_text_response: Some(on_text_response),
        initial_with_embeddings: true,
        initial_resume_count: 0,
        max_resume: None,
        prepare_handoff_fn: None,

        pending_async_context: None,
        surface_notes: None,
        working_dir: None,
        tool_loop_guard: Default::default(),
        pending_input_probe: None,
    }
}

impl Tui {
    #[cfg(test)]
    pub(crate) async fn submit_pending_message(
        &mut self,
        pending: crate::types::PendingMessage,
    ) -> Result<()> {
        self.submit_pending_message_inner(pending).await
    }

    #[cfg(not(test))]
    pub(super) async fn submit_pending_message(
        &mut self,
        pending: crate::types::PendingMessage,
    ) -> Result<()> {
        self.submit_pending_message_inner(pending).await
    }

    pub(super) async fn submit_pending_message_inner(
        &mut self,
        pending: crate::types::PendingMessage,
    ) -> Result<()> {
        self.reset_pending_attachment_view();
        self.app.input = Self::new_input();
        self.push_submitted_message(&pending).await;
        self.note_live_transcript_mutation();
        self.pin_transcript_to_bottom();
        if pending.text.trim_start().starts_with('.') {
            self.app.attachments = pending.attachments;
            self.app.attachment_dir = pending.attachment_dir;
            self.app.paste_count = pending.paste_count;
            // Pending commands run under the already-deep turn-end event chain.
            Box::pin(self.run_command(&pending.text)).await?;
            self.refresh_input_chrome();
        } else {
            // Prompt task cleans the delivered temp dir; drop its live mirror to avoid
            // re-sending deleted attachment files (#1917).
            self.app.attachments.clear();
            self.app.attachment_dir = None;
            self.app.paste_count = 0;
            self.start_prompt(pending).await?;
        }
        Ok(())
    }

    /// Show a submitted message in the transcript: its text, any links in it,
    /// and its attachment list with previews.
    async fn push_submitted_message(&mut self, pending: &PendingMessage) {
        self.app.transcript.push(TranscriptItem::UserText {
            text: pending.text.clone(),
            seq: None,
            timestamp: Some(chrono::Utc::now()),
        });
        crate::lifecycle::append_markdown_links(&mut self.app.transcript, &pending.text);
        self.render_submitted_attachments(&pending.attachments)
            .await;
    }

    pub(super) fn clear_tool_confirmation_route(&self) {
        let route = self.tool_confirmation_route.lock().take();
        if let Some(route) = &route {
            route.route.shutdown();
        }
        drop(route);
    }

    pub(super) fn sync_tool_confirmation_route(&self, target: Option<&(String, String)>) {
        let route = {
            let mut route = self.tool_confirmation_route.lock();
            let keep = route
                .as_ref()
                .is_some_and(|route| target == Some(&route.target));
            (!keep).then(|| route.take()).flatten()
        };
        if let Some(route) = &route {
            route.route.shutdown();
        }
        drop(route);
    }

    /// Queue input submitted while the current turn is busy. Text and
    /// attachments for a durable session can reach the running worker's next
    /// tool-round seam; dot commands, and input with no durable target, keep
    /// the frontend-owned next-turn fallback.
    pub(super) async fn queue_busy_input(&mut self, text: String) {
        let pending = PendingMessage {
            text,
            attachments: self.app.attachments.clone(),
            attachment_dir: self.app.attachment_dir.clone(),
            paste_count: self.app.paste_count,
        };
        self.app.pending_message = Some(pending.clone());

        match self.enqueue_pending_into_active_turn(&pending).await {
            Ok(true) => self.finish_durable_pending_enqueue(pending).await,
            Ok(false) => {
                *self.shared_pending_message.lock().await = Some(pending);
            }
            Err(error) => {
                log::warn!("failed to queue pending message into active turn: {error:#}");
                *self.shared_pending_message.lock().await = Some(pending);
            }
        }
        self.refresh_input_chrome();
    }

    pub(crate) async fn finish_durable_pending_enqueue(&mut self, pending: PendingMessage) {
        // The worker can consume this at its next tool-round seam. Remove the
        // local fallback so turn completion cannot submit it twice.
        self.app.pending_message = None;
        *self.shared_pending_message.lock().await = None;
        self.app.input = Self::new_input();
        // The committed row owns the attachment content now; drop the composer
        // mirror so the next draft starts empty (#3523).
        self.reset_pending_attachment_view();
        self.app.attachments.clear();
        self.app.attachment_dir = None;
        self.app.paste_count = 0;
        // Previews read the temp files, so render before removing them.
        self.push_submitted_message(&pending).await;
        cleanup_pending_attachment_dir(&pending).await;
        self.note_live_transcript_mutation();
        self.pin_transcript_to_bottom();
    }

    async fn nats_session_for_target(
        &self,
        session_id: String,
        cluster: String,
    ) -> Result<NatsSession> {
        crate::remote_session::nats_session_for_target(
            &self.config,
            &self.local_worker,
            session_id,
            cluster,
        )
        .await
    }

    #[cfg(not(test))]
    pub(super) async fn activate_pending_session(
        &self,
        session_id: String,
        cluster: String,
    ) -> Result<()> {
        let target = (session_id.clone(), cluster.clone());
        let session = self.nats_session_for_target(session_id, cluster).await?;
        let route = ensure_tool_confirmation_route(
            &session,
            target,
            &self.tool_confirmation_route,
            self.event_tx.clone(),
        )
        .await?;
        session
            .activate_pending_turn_with_tool_confirmation(&route)
            .await?;
        Ok(())
    }

    /// Queue a follow-up directly into the durable session while its current
    /// turn is still running, so the worker sees it at the next tool-round
    /// seam and opted-in waits stop with `new_message`. Attachments are
    /// composed and externalized like an idle send. Dot commands retain the
    /// next-turn path because the frontend runs them.
    ///
    /// `Ok(true)` means the user row is committed; any later activation
    /// failure is retried without appending again. An error before the commit
    /// leaves the attachment files in place for the local fallback.
    pub(super) async fn enqueue_pending_into_active_turn(
        &mut self,
        pending: &PendingMessage,
    ) -> Result<bool> {
        if pending.text.trim_start().starts_with('.') {
            return Ok(false);
        }
        let Some(target) = self.active_remote_session.clone() else {
            return Ok(false);
        };
        let (session_id, cluster) = target.clone();
        // Loop-orchestration unit tests use the shared pending-message callback
        // instead of a broker-backed local worker.
        #[cfg(test)]
        if cluster == harnx_runtime::config::LOCAL_CLUSTER_KEY {
            return Ok(false);
        }

        let session = self.nats_session_for_target(session_id, cluster).await?;
        let route = ensure_tool_confirmation_route(
            &session,
            target.clone(),
            &self.tool_confirmation_route,
            self.event_tx.clone(),
        )
        .await?;
        let session = session.with_external_admission();
        let enqueued = if pending.attachments.is_empty() {
            session
                .enqueue_text_with_tool_confirmation(&pending.text, &route)
                .await?
        } else {
            let input = pending_message_input(&self.config, pending).await?;
            session
                .enqueue_input_with_tool_confirmation(&input, &route)
                .await?
        };
        if let Some(error) = enqueued.activation_error() {
            log::warn!(
                "queued user message durably at sequence {} but activation failed; retrying at turn completion: {error:#}",
                enqueued.user_msg_seq(),
            );
            self.retain_pending_remote_activation(target);
        }
        Ok(true)
    }

    /// Retain one durable session for a later activation-only retry.
    pub(super) fn retain_pending_remote_activation(&mut self, target: (String, String)) {
        self.pending_remote_activations.insert(target);
    }

    /// Move every retained target into the next retry batch.
    pub(super) fn take_pending_remote_activation_targets(
        &mut self,
    ) -> std::collections::HashSet<(String, String)> {
        std::mem::take(&mut self.pending_remote_activations)
    }

    async fn retry_pending_remote_activations(&mut self) {
        let targets = self.take_pending_remote_activation_targets();
        for (session_id, cluster) in targets {
            #[cfg(not(test))]
            if let Err(error) = self
                .activate_pending_session(session_id.clone(), cluster.clone())
                .await
            {
                log::warn!(
                    "failed to retry activation for pending durable session {session_id}: {error:#}"
                );
                self.retain_pending_remote_activation((session_id, cluster));
            }

            #[cfg(test)]
            let _ = (session_id, cluster);
        }
    }

    pub(super) async fn finish_prompt_task(&mut self, task: AbortSignal, error: Option<String>) {
        let is_current = self
            .current_prompt_abort
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &task));
        if !is_current {
            return;
        }

        if task.aborted() {
            // Set either by a local interrupt (eagerly, at keypress) or by
            // the follower's own turn result reporting one accepted
            // elsewhere. Either way, settle as interrupted: never replay a
            // queued message into a turn that just stopped.
            // `monitor_interrupt` settles the same way, redundantly but
            // harmlessly, once its own durable outcome lands for a local
            // interrupt still in flight.
            self.settle_interrupted_prompt();
            return;
        }
        self.current_prompt_abort = None;
        if let Some(error) = error {
            self.finish_main_prompt_error(error).await;
        }
        // Turn lifecycle advisories are lossy by design. Normally Turn::Ended
        // already completed the UI state; task exit is the local owner's
        // authoritative fallback when that advisory was missed or setup failed
        // before a worker could start the turn.
        self.complete_main_prompt().await;
    }

    pub(super) async fn complete_main_prompt(&mut self) {
        self.close_assistant_stream();
        self.app.main_streamed_text_idx = None;
        self.app.streamed_text_idx = None;
        self.freeze_main_unfinished_tool_timers();
        // Emit terminal status: turn completed.
        // The emitter's sticky-failure rule drops this if Error/Interrupted was already emitted.
        crate::terminal_status::set_status(crate::terminal_status::TerminalStatus::Done);
        self.current_prompt_abort = None;
        self.app.llm_busy = false;
        self.active_remote_session = None;
        *self.shared_pending_message.lock().await = None;
        self.app.last_ui_output_source = None;
        self.refresh_input_chrome();
        self.retry_pending_remote_activations().await;

        if let Some(pending) = self.app.pending_message.take() {
            if let Err(err) = self.submit_pending_message(pending).await {
                self.app
                    .transcript
                    .push(TranscriptItem::ErrorText(pretty_error_string(&err)));
                self.note_live_transcript_mutation();
                self.pin_transcript_to_bottom();
            }
        } else if self.is_history_repair_pending()
            && self.history_rebuild_abort.is_none()
            && self.history_repair_retry_handle.is_none()
        {
            self.schedule_history_repair_retry();
        }
    }

    /// Freeze any running tool timers on the main transcript that lack a final elapsed value.
    /// Called when the main session's turn ends or is interrupted.
    fn freeze_main_unfinished_tool_timers(&mut self) {
        let mut mutated = false;
        for item in self.app.transcript.iter_mut() {
            if let TranscriptItem::ToolCall {
                start_anchor,
                ref mut final_elapsed_ms,
                ..
            } = item
            {
                if final_elapsed_ms.is_none() {
                    *final_elapsed_ms = Some(start_anchor.elapsed().as_millis() as u64);
                    mutated = true;
                }
            }
        }
        if mutated {
            self.note_live_transcript_mutation();
        }
    }

    #[cfg(test)]
    pub(super) async fn run_test_prompt_task(
        msg: PendingMessage,
        ctx: PromptTaskContext,
    ) -> Result<()> {
        let input_res = pending_message_input(&ctx.config, &msg).await;
        cleanup_pending_attachment_dir(&msg).await;
        let input = input_res?;
        Self::run_prompt_inner(ctx, input, 0, true).await
    }

    #[cfg(test)]
    async fn run_prompt_inner(
        ctx: PromptTaskContext,
        input: Input,
        _resume_count: u32,
        _with_embeddings: bool,
    ) -> Result<()> {
        let call_fn: harnx_runtime::AgentCallFn = {
            let config = ctx.config.clone();
            Arc::new(
                move |input: &mut harnx_runtime::config::Input,
                      _config: &harnx_runtime::config::GlobalConfig,
                      abort: harnx_runtime::utils::AbortSignal| {
                    let config = config.clone();
                    Box::pin(async move {
                        harnx_runtime::client::retry::call_with_retry_and_fallback_custom(
                            input,
                            &config,
                            abort,
                            |inp, client, cfg, abort_signal| {
                                Box::pin(async move {
                                    if harnx_runtime::config::input::stream(inp, cfg) {
                                        Tui::call_chat_completions_streaming_tui(
                                            inp,
                                            client,
                                            cfg,
                                            abort_signal,
                                        )
                                        .await
                                    } else {
                                        harnx_runtime::client::call_chat_completions(
                                            inp,
                                            true,
                                            false,
                                            client,
                                            cfg,
                                            abort_signal,
                                        )
                                        .await
                                    }
                                })
                            },
                        )
                        .await
                    })
                },
            )
        };

        let on_tool_round = test_tool_round_callback(&ctx);

        let event_tx = ctx.event_tx.clone();
        let on_text_response: harnx_runtime::OnTextResponseFn =
            Arc::new(
                move |output: String, usage: harnx_runtime::client::CompletionTokenUsage| {
                    let event_tx = event_tx.clone();
                    Box::pin(async move {
                        use harnx_core::event::{AgentEvent, ModelEvent};
                        let _ = event_tx.send(TuiEvent::LocalAgent(AgentEvent::Model(
                            ModelEvent::Final { output, usage },
                        )));
                    })
                },
            );
        let loop_ctx = test_agent_loop_context(&ctx, call_fn, on_tool_round, on_text_response);

        harnx_runtime::run_agent_loop_with_local_handoff(&loop_ctx, input).await
    }

    /// Drive either a local or configured remote agent through NATS.
    pub(super) async fn run_nats_prompt_task(
        msg: PendingMessage,
        ctx: PromptTaskContext,
        agent: String,
        cluster: String,
    ) -> Result<()> {
        let input_res = pending_message_input(&ctx.config, &msg).await;
        cleanup_pending_attachment_dir(&msg).await;
        let input = input_res?;

        let activation_route = harnx_runtime::local_orchestrator::activation_route_for_cluster(
            &cluster,
            &ctx.local_worker,
            ctx.abort_signal.clone(),
        )
        .await?;

        let session_id = ctx
            .config
            .read()
            .session
            .as_ref()
            .map(|session| session.id().to_string());
        let initializer = {
            let config = ctx.config.read();
            harnx_runtime::SessionInitializer::named_from_config(agent, &config)
        };
        let session = NatsSession::from_global_config(
            NatsSessionConfig {
                cluster: cluster.clone(),
                initializer,
                session_id,
                activation_route,
            },
            &ctx.config,
            ctx.abort_signal.clone(),
        )
        .await
        .context("failed to create NATS session")?;

        let result = run_nats_turn_with_tui_confirmation(&session, &input, &cluster, &ctx).await?;
        Self::record_nats_prompt_result(&ctx, input, &result, &cluster);
        Ok(())
    }

    fn record_nats_prompt_result(
        ctx: &PromptTaskContext,
        input: harnx_runtime::config::Input,
        result: &harnx_runtime::NatsTurnResult,
        cluster: &str,
    ) {
        if result.was_cancelled {
            ctx.abort_signal.set_ctrlc();
        }
        if !ctx.abort_signal.aborted() {
            harnx_runtime::commands::update_last_message_after_nats_turn(
                &ctx.config,
                input,
                result,
            );
        }
        log::info!(
            "prompt completed: cluster={} session_id={} cancelled={}",
            cluster,
            result.session_id,
            result.was_cancelled
        );
    }

    #[cfg(test)]
    async fn call_chat_completions_streaming_tui(
        input: &mut Input,
        client: &dyn harnx_runtime::client::Client,
        config: &GlobalConfig,
        abort_signal: AbortSignal,
    ) -> Result<(
        String,
        Option<String>,
        Vec<harnx_core::tool::ToolCall>,
        CompletionTokenUsage,
    )> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut handler = harnx_runtime::client::SseHandler::new(tx, abort_signal.clone());

        // Drain the SseEvent channel in the background so unbounded_send
        // doesn't fill up. No translation to TuiEvent happens here —
        // SseHandler emits AgentEvent::Model::{MessageChunk, ThoughtChunk}
        // via the global sink; TuiAgentEventSink forwards those directly
        // into the TuiEvent::Agent channel for render_agent_event to
        // handle.
        let drainer = tokio::spawn(async move {
            while rx.recv().await.is_some() {
                // discard — chunk flow goes through the sink.
            }
        });

        let (dry_run, user_agent) = {
            let cfg = config.read();
            (cfg.dry_run, cfg.user_agent.clone())
        };
        let call_ctx = harnx_runtime::client::ClientCallContext {
            user_agent: user_agent.as_deref(),
            dry_run,
        };
        let send_ret = harnx_runtime::client::chat_completions_streaming_with_input(
            client,
            input,
            config,
            &mut handler,
            &call_ctx,
        )
        .await;
        let aborted = handler.abort().aborted();
        let (text, thought, tool_calls, usage) = handler.take();
        let _ = drainer.await;

        if aborted {
            return Ok((text, thought, vec![], usage));
        }

        match send_ret {
            Ok(_) => Ok((text, thought, tool_calls, usage)),
            Err(err) => {
                // Like the engine's streaming path, keep the partial reply of
                // a failed stream but not one the output guard stopped: that
                // text is the loop, and the retry layer needs the error.
                if text.trim().is_empty()
                    || harnx_core::loop_guard::find_repetitive_output(&err).is_some()
                {
                    Err(err)
                } else {
                    emit_agent_event(AgentEvent::Model(ModelEvent::Error(pretty_error_string(
                        &err,
                    ))));
                    Ok((text, thought, vec![], usage))
                }
            }
        }
    }
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    use crate::tests::test_config;
    use harnx_runtime::client::TestStateGuard;
    use harnx_runtime::test_utils::{MockClient, MockTurnBuilder};

    #[tokio::test]
    async fn a_stream_the_output_guard_stopped_is_an_error_not_a_partial_reply() {
        let turn = MockTurnBuilder::new().add_text_chunk("again ".repeat(600));
        let mock = Arc::new(MockClient::builder().add_turn(turn.build()).build());
        let _guard = TestStateGuard::new(Some(mock)).await;
        let config = test_config();
        let mut input = harnx_runtime::config::input::from_str(&config, "hello", None);
        let client = harnx_runtime::config::input::create_client(&input, &config).unwrap();
        let err = Tui::call_chat_completions_streaming_tui(
            &mut input,
            client.as_ref(),
            &config,
            harnx_runtime::utils::create_abort_signal(),
        )
        .await
        .map(|(text, ..)| text.len())
        .expect_err("a stopped stream is not a reply");
        assert!(
            harnx_core::loop_guard::find_repetitive_output(&err).is_some(),
            "{err:#}"
        );
    }
}
