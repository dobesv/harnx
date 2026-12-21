use super::child_metadata;
use super::{CompletedSubagentTurn, ProgressReporterStart, SubagentToolset};
use crate::nats_session::{NatsSession, NatsTurnResult};
use crate::{
    parse_worker_terminal, synthesize_terminated_result, InvocationBufferingSink, RunTurnOptions,
    SynthesizedResult, TerminationInputs, TerminationKind,
};
use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus};
use harnx_core::message::MessageContent;
use harnx_core::text::strip_think_tag;
use harnx_toolset::ToolInvokeError;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// qual:allow(srp, max_independent_clusters=3) reason: "The synchronous prompt pipeline has three cohesive phases that meet only in run_prompt: guarded session construction (checkpointed_session), turn await (await_prompt_turn) and terminal reporting (finish_completed_turn). The F02 move of shared lineage validation into child_metadata/context.rs made the phase split visible; merging the phases would hide the ordering the metadata guards depend on."

#[cfg(test)]
#[path = "expired_replay_tests.rs"]
mod expired_replay_tests;

#[cfg(test)]
pub(in crate::nats_worker::subagent_toolset) mod busy_join_tests;

#[cfg(test)]
mod historical_terminal_tests;

#[cfg(test)]
mod progress_selection_tests;

pub(super) fn subagent_error_message(prefix: impl std::fmt::Display, session_id: &str) -> String {
    format!("{prefix} (session_id: {session_id})")
}

pub(super) struct PromptParams {
    pub content: MessageContent,
    pub session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub timeout_secs: Option<u64>,
    pub cancel: CancellationToken,
    pub context: harnx_toolset::ToolInvocationContext,
    /// The child-session metadata update this call carries, if any.
    pub metadata: PromptMetadata,
}

/// What a sync call's `metadata` argument resolved to.
pub enum PromptMetadata {
    /// No patch requested; existing behavior unchanged.
    None,
    /// Durable admission proof was established before composition: the
    /// patch was applied by an earlier attempt of this invocation and must
    /// never be reapplied over later child edits.
    Admitted,
    /// Fresh or candidate-only: establish the guard and apply before the
    /// executable append.
    Apply(crate::nats_session_metadata::ChildSessionMetadataPatch),
}

/// Publish terminal progress and hand a finished turn back to the parent:
/// a completed turn streams its buffered events, a failed or aborted one
/// surfaces the error after a best-effort failure publication.
async fn finish_turn(
    toolset: &SubagentToolset,
    child_session_id: String,
    reporter: super::SubagentProgressReporter,
    buffering_sink: Arc<InvocationBufferingSink>,
    turn: PromptTurn,
) -> Result<CompletedSubagentTurn, ToolInvokeError> {
    match turn {
        PromptTurn::Completed(Ok(result)) => {
            finish_completed_turn(CompletedTurnParams {
                toolset,
                child_session_id,
                reporter,
                buffering_sink,
                result,
            })
            .await
        }
        PromptTurn::Completed(Err(error)) | PromptTurn::Aborted(error) => {
            if let Err(report_error) = reporter.finish(SubAgentProgressStatus::Failed).await {
                log::debug!("failed to publish terminal sub-agent progress: {report_error:#}");
            }
            Err(error)
        }
    }
}

pub(super) async fn run_prompt(
    toolset: &SubagentToolset,
    params: PromptParams,
) -> Result<CompletedSubagentTurn, ToolInvokeError> {
    if params.cancel.is_cancelled() {
        return Err(ToolInvokeError::Fatal("sub-agent tool call aborted".into()));
    }
    let cancel = params.cancel.clone();
    // Trusted context is validated BEFORE the metadata gate can pin a guard
    // or mutate: a direct/MCP client can carry a real durable journal while
    // its inherited run context is missing or malformed, and such a call
    // must fail without touching the child (review F02). Admitted replay
    // keeps its precedence over patch reapplication; it does not skip
    // context validation. The saved-checkpoint scope check runs inside
    // `prepare_sync` (review F03).
    let inherited = preflight_prompt(toolset, &params)?;
    let plan = match &params.metadata {
        PromptMetadata::None | PromptMetadata::Admitted => child_metadata::MetadataPlan::Settled,
        PromptMetadata::Apply(patch) => {
            let target = child_metadata::checkpoint_session_id(&params.context)
                .or_else(|| params.session_id.clone());
            child_metadata::prepare_sync(toolset, &params.context, target.as_deref(), patch.clone())
                .await?
        }
    };
    let session = inherited_prompt_session(toolset, &params, plan.creation(), inherited).await?;
    record_child(toolset, &params.context, session.session_id()).await;
    // Replay of an already-answered invocation keys off
    // `NatsSession::invocation_id`, so every child needs one bound here. The
    // parent session id rides along only to label who requested an interrupt
    // the child appends; it carries no authority of its own.
    let session = match params.context.invoking_session_id.clone() {
        Some(parent) => session.with_execution_parent(parent, params.context.call_id.clone()),
        None => session,
    };
    let session = Arc::new(session);
    let child_session_id = session.session_id().to_string();
    let reporter = toolset
        .start_progress_reporter(ProgressReporterStart {
            child_session_id: child_session_id.clone(),
            parent_session_id: params.parent_session_id,
            invocation_id: params.context.call_id.clone(),
            tool_call_id: params.tool_call_id,
        })
        .await;
    let buffering_sink = Arc::new(InvocationBufferingSink::new(reporter.sink()));
    let turn = await_prompt_turn(
        &session,
        &buffering_sink,
        AwaitTurnParams {
            content: params.content,
            cancel: params.cancel,
        },
    )
    .await;

    // A late child completion cannot resume the stopped parent.
    if cancel.is_cancelled() {
        let _ = reporter.finish(SubAgentProgressStatus::Cancelled).await;
        return Err(ToolInvokeError::Fatal("sub-agent tool call aborted".into()));
    }
    finish_turn(toolset, child_session_id, reporter, buffering_sink, turn).await
}

fn preflight_prompt(
    toolset: &SubagentToolset,
    params: &PromptParams,
) -> Result<child_metadata::InheritedPrompt, ToolInvokeError> {
    let inherited = child_metadata::InheritedPrompt::validate(&params.context)?;
    let target = child_metadata::checkpoint_session_id(&params.context)
        .or_else(|| params.session_id.clone());
    // An unallocated child has no session identity yet. `reserve_child_id`
    // will write a timestamp ID, and the completed result repeats it, so
    // measure that ID's fixed serialized size together with the caller's
    // invocation identity before reservation can write.
    let session_id =
        target.unwrap_or_else(crate::utils::session_name::generated_session_id_size_bound);
    super::completed_output::preflight(
        &session_id,
        serde_json::json!(child_source(toolset, &session_id)),
        &toolset.agent,
        &params.context.call_id,
    )?;
    Ok(inherited)
}

async fn inherited_prompt_session(
    toolset: &SubagentToolset,
    params: &PromptParams,
    creation: Option<&child_metadata::ChildCreation>,
    inherited: child_metadata::InheritedPrompt,
) -> Result<NatsSession, ToolInvokeError> {
    let session = checkpointed_session(toolset, params, creation).await?;
    let session = session.with_inherited_admission(
        inherited.parent,
        params.context.call_id.clone(),
        inherited.admitted_at,
        crate::nats_session_metadata::InvocationEdgeKind::Delegation,
        params.timeout_secs,
    );
    // session_prompt is interactive from the parent's viewpoint: a busy child
    // is joined mid-turn like TUI/web steering, not refused with "session
    // busy". Only this builder opts in (issue #2672); handoff, macro
    // continuation and web handoff keep the reserve-only path.
    Ok(session.with_steering_admission())
}

/// Reserve a generated child id through the invocation's atomic
/// reservation. A patch-bearing create folds its metadata into the
/// reservation initializer, so the `creation_invocation` stamp the
/// reservation writes is the creation guard: no second protocol.
async fn reserve_child_id(
    toolset: &SubagentToolset,
    params: &PromptParams,
    creation: Option<&child_metadata::ChildCreation>,
) -> Result<String, ToolInvokeError> {
    let context = params.context.run_context.as_ref().ok_or_else(|| {
        ToolInvokeError::Fatal("child allocation requires inherited context".into())
    })?;
    let parent = params.parent_session_id.as_deref();
    toolset
        .reserve_child_session_id(
            parent,
            params.tool_call_id.as_deref(),
            creation,
            &params.context.call_id,
            context.started_at_ms,
        )
        .await
}

async fn checkpointed_session(
    toolset: &SubagentToolset,
    params: &PromptParams,
    creation: Option<&child_metadata::ChildCreation>,
) -> Result<NatsSession, ToolInvokeError> {
    let parent = params.parent_session_id.as_deref();
    let mut session_id = params
        .context
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint["session_id"].as_str())
        .map(str::to_string)
        .or_else(|| params.session_id.clone());
    if session_id.is_none() {
        session_id = Some(reserve_child_id(toolset, params, creation).await?);
    }
    let session = toolset
        .create_session_with_claim(session_id, parent, params.tool_call_id.as_deref(), creation)
        .await?
        .0;
    let Some(parent) = parent else {
        return Ok(session);
    };
    let Some(store) = params.context.checkpoint_store.as_ref() else {
        return Ok(session);
    };
    // First writer wins: a concurrent or replayed attempt converges on
    // whichever child id landed first, instead of running a second one.
    let stored = store
        .checkpoint(serde_json::json!({"session_id": session.session_id(), "storage_key": session.storage_key(), "cluster": toolset.route.cluster()}))
        .await
        .map_err(|error| {
            ToolInvokeError::Fatal(format!("persist sub-agent checkpoint: {error:#}"))
        })?;
    let id = stored["session_id"]
        .as_str()
        .ok_or_else(|| ToolInvokeError::Fatal("invalid sub-agent checkpoint".into()))?;
    if id == session.session_id() {
        return Ok(session);
    }
    toolset
        .create_session_with_claim(
            Some(id.into()),
            Some(parent),
            params.tool_call_id.as_deref(),
            creation,
        )
        .await
        .map(|(session, _)| session)
}

/// Name the child as the call's partial result, so a call that fails, times
/// out or is interrupted from here on still tells the parent which session
/// ran. Losing the record costs the parent that name, not the call.
async fn record_child(
    toolset: &SubagentToolset,
    context: &harnx_toolset::ToolInvocationContext,
    session_id: &str,
) {
    let partial_result = serde_json::json!({
        "session_id": session_id,
        "sub_agent": child_source(toolset, session_id),
    });
    if let Err(error) = context.record_partial_result(partial_result).await {
        log::warn!("record sub-agent session {session_id} as the call's partial result: {error:#}");
    }
}

fn child_source(toolset: &SubagentToolset, session_id: &str) -> harnx_core::event::AgentSource {
    harnx_core::event::AgentSource {
        agent: toolset.agent.clone(),
        session_id: Some(session_id.to_string()),
        model: None,
    }
}

struct AwaitTurnParams {
    content: MessageContent,
    cancel: CancellationToken,
}

struct AwaitCompletionParams {
    cancel: CancellationToken,
}

async fn await_prompt_turn(
    session: &NatsSession,
    buffering_sink: &Arc<InvocationBufferingSink>,
    params: AwaitTurnParams,
) -> PromptTurn {
    // The child can finish before its tool-server reply reaches the journal.
    // Read that durable result before an already-expired replay can cancel it.
    match session.completed_invocation_turn().await {
        Ok(Some(result)) => return PromptTurn::Completed(Ok(result)),
        Ok(None) => {}
        Err(error) => {
            return PromptTurn::Completed(Err(ToolInvokeError::Recoverable(
                subagent_error_message(
                    format_args!("read completed sub-agent turn: {error:#}"),
                    session.session_id(),
                ),
            )))
        }
    }
    let AwaitTurnParams { content, cancel } = params;
    let (cancel_tx, cancel_rx) = mpsc::channel(1);
    let child = session.clone();
    let sink = buffering_sink.clone();
    // Worker owns the frozen deadline, including target defaults and inheritance.
    // A second caller timer could misclassify the winning deadline scope.
    // See `AGENTS.md` under "Run-deadline cancellation is invocation-fenced".
    let options = RunTurnOptions::default();
    let run_turn = tokio::spawn(async move {
        child
            .run_turn_content_with_options(content, sink, Some(cancel_rx), options)
            .await
    });
    await_owned_turn(
        session,
        run_turn,
        cancel_tx,
        AwaitCompletionParams { cancel },
    )
    .await
}

async fn await_owned_turn(
    session: &NatsSession,
    mut run_turn: tokio::task::JoinHandle<anyhow::Result<NatsTurnResult>>,
    cancel_tx: mpsc::Sender<()>,
    params: AwaitCompletionParams,
) -> PromptTurn {
    let turn = tokio::select! {
        result = &mut run_turn => PromptTurn::Completed(result.unwrap_or_else(|error| Err(error.into())).map_err(|error| {
            ToolInvokeError::Recoverable(subagent_error_message(
                format_args!("run sub-agent turn: {error:#}"),
                session.session_id(),
            ))
        })),
        _ = params.cancel.cancelled() => {
            let _ = cancel_tx.try_send(());
            supervise_turn(run_turn);
            let _ = ensure_parent_cancellation(session).await;
            PromptTurn::Aborted(ToolInvokeError::Fatal(
                "sub-agent tool call aborted".to_string(),
            ))
        }

    };

    turn
}

/// Let an abandoned turn's follower run itself out. The tool call has already
/// returned a timeout or abort result, so nothing is waiting on this one; the
/// follower only reads the child session's log and its own event stream, which
/// is why leaving it detached cannot corrupt anything behind our back.
fn supervise_turn(turn: tokio::task::JoinHandle<anyhow::Result<NatsTurnResult>>) {
    tokio::spawn(async move {
        let _ = turn.await;
    });
}

async fn ensure_parent_cancellation(session: &NatsSession) -> Result<(), ToolInvokeError> {
    let session_id = session.session_id();
    session
        .interrupt_admitted_invocation("parent interrupted")
        .await
        .map_err(|error| {
            parent_cancellation_error(
                session_id,
                format!("cancellation request failed: {error:#}"),
            )
        })?;
    Ok(())
}

fn parent_cancellation_error(session_id: &str, reason: impl std::fmt::Display) -> ToolInvokeError {
    ToolInvokeError::Recoverable(format!(
        "sub-agent abort: durable cancellation could not be confirmed for session '{session_id}'; not safe to retry: {reason}"
    ))
}

struct CompletedTurnParams<'a> {
    toolset: &'a SubagentToolset,
    child_session_id: String,
    reporter: super::SubagentProgressReporter,
    buffering_sink: Arc<InvocationBufferingSink>,
    result: NatsTurnResult,
}

async fn finish_completed_turn(
    params: CompletedTurnParams<'_>,
) -> Result<CompletedSubagentTurn, ToolInvokeError> {
    let cancelled =
        params.result.was_cancelled || params.toolset.turn_has_cancel(&params.result).await;
    let spec = completed_termination_spec(&params.result);
    let pending = if !cancelled && spec.is_none() && params.result.error.is_none() {
        pending_summary(params.toolset, &params.result).await?
    } else {
        None
    };
    let status = if pending.is_some() {
        SubAgentProgressStatus::Running
    } else {
        completed_progress_status(&params.result, cancelled, spec.as_ref())
    };
    params.reporter.set_pending_interaction(pending);
    let progress = finish_progress(&params.reporter, status).await?;
    if cancelled
        && spec
            .as_ref()
            .is_none_or(|s| s.kind != TerminationKind::Timeout)
    {
        return Err(ToolInvokeError::Recoverable(subagent_error_message(
            "sub-agent turn was cancelled",
            &params.child_session_id,
        )));
    }
    let durable_progress = if spec.is_some() {
        load_public_progress(params.toolset, &params.result).await
    } else {
        None
    };
    let termination = spec.map(|spec| {
        synthesize_termination(
            spec,
            &params.child_session_id,
            &progress,
            &params.buffering_sink,
            durable_progress.as_ref(),
        )
    });
    Ok(CompletedSubagentTurn {
        session_id: params.child_session_id,
        result: Some(params.result),
        progress,
        termination,
    })
}

async fn pending_summary(
    toolset: &SubagentToolset,
    result: &NatsTurnResult,
) -> Result<Option<harnx_core::pending_interaction::PendingInteractionSummary>, ToolInvokeError> {
    let storage =
        harnx_core::session_identity::session_key(Some(&toolset.agent), &result.session_id);
    let read = async {
        let log = crate::nats_session_log::NatsSessionLog::new(toolset.jetstream.clone(), &storage);
        let entries = log.load_events_after_async(result.user_msg_seq).await?;
        let admission = toolset
            .session_metadata
            .prompt_admission(&storage, &result.user_msg_id)
            .await?;
        let Some(admission) = admission else {
            return Ok(None);
        };
        crate::interactions::derive_pending_interaction_summary(
            &entries,
            &toolset.agent,
            toolset.route.cluster(),
            &result.session_id,
            admission.invocation_id.as_str(),
        )
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), read)
        .await
        .map_err(|_| ToolInvokeError::Recoverable("read blocked child summary timed out".into()))?
        .map_err(|error: anyhow::Error| {
            ToolInvokeError::Recoverable(format!("read blocked child summary: {error:#}"))
        })
}

/// The termination a completed child turn reports, if its error is a
/// worker-side stop rather than an ordinary failure.
fn completed_termination_spec(result: &NatsTurnResult) -> Option<TerminationSpec> {
    result
        .error
        .as_deref()
        .and_then(parse_worker_terminal)
        .map(|terminal| TerminationSpec {
            kind: terminal.kind(),
            budget: terminal.budget(),
            repetition: terminal.repetition(),
            timeout: terminal.timeout(),
            compaction_limit: terminal.compaction_limit(),
        })
}

fn completed_progress_status(
    result: &NatsTurnResult,
    cancelled: bool,
    spec: Option<&TerminationSpec>,
) -> SubAgentProgressStatus {
    // Budget and compaction-limit stops are resumable pauses, not crashes.
    let resumable_pause = spec.is_some_and(|spec| {
        matches!(
            spec.kind,
            TerminationKind::BudgetExceeded | TerminationKind::CompactionLimit
        )
    });
    if cancelled {
        SubAgentProgressStatus::Cancelled
    } else if resumable_pause {
        SubAgentProgressStatus::Done
    } else if super::subagent_turn_failed(result, cancelled) {
        SubAgentProgressStatus::Failed
    } else {
        SubAgentProgressStatus::Done
    }
}

async fn finish_progress(
    reporter: &super::SubagentProgressReporter,
    status: SubAgentProgressStatus,
) -> Result<SubAgentProgress, ToolInvokeError> {
    reporter.finish(status).await.map_err(|error| {
        ToolInvokeError::Recoverable(format!("publish terminal sub-agent progress: {error:#}"))
    })
}

async fn load_public_progress(
    toolset: &SubagentToolset,
    result: &NatsTurnResult,
) -> Option<crate::PublicProgress> {
    let storage =
        harnx_core::session_identity::session_key(Some(&toolset.agent), &result.session_id);
    let log = crate::nats_session_log::NatsSessionLog::new(toolset.jetstream.clone(), storage);
    // Timeout receipt must not wait for optional progress reads or old conversation history.
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        log.load_events_after_async(result.user_msg_seq),
    )
    .await
    {
        Ok(Ok(entries)) => Some(crate::PublicProgress::from_entries(
            &entries,
            result.user_msg_seq,
        )),
        Ok(Err(error)) => {
            log::warn!("public progress unavailable: {error:#}");
            None
        }
        Err(_) => {
            log::warn!("public progress read exceeded 2s; progress unavailable");
            None
        }
    }
}

struct TerminationSpec {
    timeout: Option<crate::TimeoutTerminal>,
    kind: TerminationKind,
    budget: Option<u64>,
    repetition: Option<harnx_core::loop_guard::RepetitionTerminal>,
    compaction_limit: Option<crate::CompactionLimitTerminal>,
}

fn synthesize_termination(
    spec: TerminationSpec,
    session_id: &str,
    progress: &SubAgentProgress,
    buffering_sink: &InvocationBufferingSink,
    durable_progress: Option<&crate::PublicProgress>,
) -> SynthesizedResult {
    // A successful read may be empty after stripping thinking. Don't replace it
    // with raw live text; only a failed or timed-out durable read needs fallback.
    let public_progress = durable_progress
        .cloned()
        .unwrap_or_else(|| buffering_sink.public_progress());
    synthesize_terminated_result(TerminationInputs {
        timeout: spec.timeout,
        public_progress: Some(&public_progress),
        kind: spec.kind,
        session_id,
        usage: &progress.usage,
        // Child reasoning stays in its own session, including on bounded stops.
        thinking_excerpt: None,
        budget: spec.budget,
        repetition: spec.repetition,
        compaction_limit: spec.compaction_limit,
    })
}

pub(super) fn result_value(
    toolset: &SubagentToolset,
    completed: &CompletedSubagentTurn,
) -> Result<serde_json::Value, ToolInvokeError> {
    if let Some(pending) = &completed.progress.pending_interaction {
        let progress = SubAgentProgress {
            tool_call_id: None,
            ..completed.progress.clone()
        };
        return Ok(serde_json::json!({
            "session_id": completed.session_id,
            "prompt_id": completed.result.as_ref().expect("blocked turn result").user_msg_id,
            "status": "blocked", "terminal": false,
            "pending_interaction": pending,
            "sub_agent": child_source(toolset, &completed.session_id),
            "sub_agent_progress": progress,
        }));
    }
    let response = match &completed.termination {
        Some(termination) => termination.response.as_str(),
        None => super::require_response(
            completed
                .result
                .as_ref()
                .expect("completed sub-agent turn without result or termination"),
        )?,
    };
    // Strip only at the delegation boundary; raw turn results and logs keep thinking.
    let response = strip_think_tag(response);
    let source = child_source(toolset, &completed.session_id);
    // The parent knows which of its calls this answers; the summary the model
    // reads keeps to the invocation's own facts.
    let progress = SubAgentProgress {
        tool_call_id: None,
        ..completed.progress.clone()
    };
    let mut value = serde_json::json!({
        "session_id": completed.session_id,
        "response": response,
        "sub_agent": source,
        "sub_agent_progress": progress,
    });
    if let Some(termination) = &completed.termination {
        value["termination"] = termination.termination_json();
    }
    super::completed_output::fit(
        value,
        &response,
        &completed.session_id,
        completed.termination.is_some(),
    )
}

enum PromptTurn {
    Completed(Result<NatsTurnResult, ToolInvokeError>),
    Aborted(ToolInvokeError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_delegation_omits_thinking_even_without_durable_progress() {
        use harnx_core::event::{AgentEvent, AgentEventSink, ContentBlock, ModelEvent, NullSink};

        let sink = InvocationBufferingSink::new(Arc::new(NullSink));
        sink.emit(AgentEvent::Model(ModelEvent::ThoughtChunk {
            blocks: vec![ContentBlock::Text("private child reasoning".into())],
        }));
        sink.emit(AgentEvent::Model(ModelEvent::MessageChunk {
            blocks: vec![ContentBlock::Text("public partial answer".into())],
        }));
        let progress = SubAgentProgress {
            pending_interaction: None,
            invocation_id: "invocation".into(),
            agent: "helper".into(),
            session_id: "child".into(),
            status: SubAgentProgressStatus::Failed,
            elapsed_ms: 10,
            usage: Default::default(),
            tool_call_count: 1,
            title: None,
            tool_call_id: Some("parent-call".into()),
        };
        for kind in [
            TerminationKind::Timeout,
            TerminationKind::BudgetExceeded,
            TerminationKind::Repetition,
            TerminationKind::CompactionLimit,
        ] {
            let result = synthesize_termination(
                TerminationSpec {
                    timeout: None,
                    kind,
                    budget: (kind == TerminationKind::BudgetExceeded).then_some(20),
                    repetition: (kind == TerminationKind::Repetition).then(|| {
                        harnx_core::loop_guard::RepetitionTerminal::tool_calls("fs_read", 4)
                    }),
                    compaction_limit: (kind == TerminationKind::CompactionLimit).then_some(
                        crate::CompactionLimitTerminal {
                            limit: 2,
                            compactions: 2,
                        },
                    ),
                },
                "child",
                &progress,
                &sink,
                None,
            );
            assert_eq!(result.termination.kind, kind);
            assert_eq!(result.termination.session_id, "child");
            assert!(result.termination.thinking_excerpt.is_none());
            assert!(!result.response.contains("private child reasoning"));
            assert!(result.response.contains("public partial answer"));
            assert!(result.response.contains(&result.termination.retry_hint));
        }
        assert_eq!(sink.thinking_tail(), "private child reasoning");
    }

    #[test]
    fn recoverable_subagent_errors_include_session_id_without_tool_guidance() {
        let child_session_id = "child-error-session";
        assert_eq!(
            subagent_error_message("sub-agent turn was cancelled", child_session_id),
            "sub-agent turn was cancelled (session_id: child-error-session)"
        );

        for (worker_error, expected_prefix) in [
            (
                Some("worker failed"),
                "sub-agent turn failed: worker failed",
            ),
            (None, "sub-agent turn returned no final response"),
        ] {
            let result = NatsTurnResult {
                response: None,
                session_id: child_session_id.to_string(),
                was_cancelled: false,
                error: worker_error.map(str::to_string),
                user_msg_seq: 1,
                user_msg_id: "user-message".to_string(),
            };
            let error = super::super::require_response(&result).unwrap_err();
            let ToolInvokeError::Recoverable(message) = error else {
                panic!("expected recoverable tool error");
            };

            assert!(message.contains(expected_prefix));
            assert!(message.contains(child_session_id));
            assert!(!message.contains("session_prompt"));
            assert!(!message.contains("session_load"));
        }
    }

    fn turn_with_error(error: &str) -> NatsTurnResult {
        NatsTurnResult {
            response: None,
            session_id: "child".to_string(),
            was_cancelled: false,
            error: Some(error.to_string()),
            user_msg_seq: 1,
            user_msg_id: "user-message".to_string(),
        }
    }

    #[test]
    fn repetition_stop_becomes_a_failed_repetition_termination() {
        let stop = harnx_core::loop_guard::RepetitionStop(
            harnx_core::loop_guard::RepetitionTerminal::tool_calls("fs_read", 4),
        );
        let result = turn_with_error(&format!("worker turn: {stop}"));
        let spec = completed_termination_spec(&result).expect("repetition spec");
        assert_eq!(spec.kind, TerminationKind::Repetition);
        assert_eq!(spec.budget, None);
        assert_eq!(
            spec.repetition.as_ref().and_then(|t| t.tool.as_deref()),
            Some("fs_read")
        );
        assert_eq!(
            completed_progress_status(&result, false, Some(&spec)),
            SubAgentProgressStatus::Failed
        );
    }

    #[test]
    fn budget_and_plain_errors_keep_their_behaviour() {
        let budget =
            completed_termination_spec(&turn_with_error(&crate::budget_terminal_message(21, 20)))
                .expect("budget spec");
        assert_eq!(budget.kind, TerminationKind::BudgetExceeded);
        assert_eq!(budget.budget, Some(20));
        assert!(budget.repetition.is_none());
        let budget_turn = turn_with_error(&crate::budget_terminal_message(21, 20));
        assert_eq!(
            completed_progress_status(&budget_turn, false, Some(&budget)),
            SubAgentProgressStatus::Done
        );
        assert!(completed_termination_spec(&turn_with_error("boom")).is_none());
    }

    #[test]
    fn compaction_limit_stop_is_a_done_compaction_limit_termination() {
        // The rendered error as recorded by the worker, including overflow wrapping.
        let error = crate::terminated_result::compaction_limit_error(3, 3)
            .context("Context overflow: compaction was tried but failed (original error: x)");
        let result = turn_with_error(&format!("{error:#}"));
        let spec = completed_termination_spec(&result).expect("compaction-limit spec");
        assert_eq!(spec.kind, TerminationKind::CompactionLimit);
        assert_eq!(spec.budget, None);
        assert!(spec.repetition.is_none());
        let details = spec
            .compaction_limit
            .as_ref()
            .expect("compaction-limit details");
        assert_eq!((details.limit, details.compactions), (3, 3));
        // A resumable pause: the child reports Done, not Failed.
        assert_eq!(
            completed_progress_status(&result, false, Some(&spec)),
            SubAgentProgressStatus::Done
        );
        assert_eq!(
            completed_progress_status(&result, false, None),
            SubAgentProgressStatus::Failed,
            "without the stop's spec the same error is an ordinary failure"
        );

        let sink = InvocationBufferingSink::new(Arc::new(harnx_core::event::NullSink));
        let progress = SubAgentProgress {
            pending_interaction: None,
            invocation_id: "invocation".into(),
            agent: "helper".into(),
            session_id: "child".into(),
            status: SubAgentProgressStatus::Done,
            elapsed_ms: 10,
            usage: Default::default(),
            tool_call_count: 1,
            title: None,
            tool_call_id: Some("parent-call".into()),
        };
        let synthesized = synthesize_termination(spec, "child", &progress, &sink, None);
        assert_eq!(synthesized.termination_json()["kind"], "compaction_limit");
        assert!(synthesized
            .termination
            .retry_hint
            .contains("Send another message to session id `child`"));
    }
}
