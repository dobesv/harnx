//! Admission, reply delivery and server-owned handler cleanup.
use super::*;
use invocation_journal::JournalCheckpointStore;
use progress::ProgressPublisher;

pub(super) async fn invoke_uncached_tool(
    context: &ToolRequestContext,
    request: &ToolRequest,
    parent_cx: OtelContext,
) -> Result<ToolReply, ToolInvokeError> {
    let recovery = recovery::InvocationRecovery::load(context, request).await?;
    if let Some(reply) = recovery.completed_reply().await? {
        return Ok(reply);
    }
    recovery.check_policy(context.toolset.as_ref())?;
    let execution =
        execution::InvocationExecution::claim(request).map_err(recovery::invoke_error)?;
    invoke_claimed(context, request, parent_cx, (recovery, execution)).await
}

async fn invoke_claimed(
    context: &ToolRequestContext,
    request: &ToolRequest,
    parent_cx: OtelContext,
    (recovery, execution): (recovery::InvocationRecovery, execution::InvocationExecution),
) -> Result<ToolReply, ToolInvokeError> {
    let cancel = CancellationToken::new();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    let active = execution.active_call(cancel.clone());
    context
        .in_flight
        .lock()
        .await
        .insert(request.call_id.clone(), active.clone());
    let metric_tool = metric_tool_name(context.toolset.as_ref(), &request.tool);
    let start = Instant::now();
    let guarantee = cancellation_guarantee(context, &request.tool);
    let progress = ProgressPublisher::for_request(
        &context.client,
        context.server_scope.control_subject(),
        request,
    );
    let progress_handle = progress
        .as_ref()
        .map(ProgressPublisher::handle)
        .unwrap_or_default();
    let invocation = invocation(request, &recovery, &active, progress_handle);
    let toolset = context.toolset.clone();
    let in_flight = context.in_flight.clone();
    let call_id = request.call_id.clone();
    let span = tool_exec_span(&request.tool, parent_cx);
    let presentation = crate::listing_presentation::PresentationSlot::default();
    let handler_presentation = presentation.clone();
    context.cleanup.spawn(async move {
        let invocation = Box::pin(
            handler_presentation.scope(
                recovery
                    .invoke(toolset.as_ref(), invocation)
                    .instrument(span),
            ),
        );
        execution
            .invoke(cancel, guarantee, invocation, reply_tx)
            .await;
        let mut in_flight = in_flight.lock().await;
        if in_flight
            .get(&call_id)
            .is_some_and(|current| current.is_same_call(&active))
        {
            in_flight.remove(&call_id);
        }
    });
    let result = complete_outcome(context, request, reply_rx.await, progress, presentation).await;
    let elapsed = start.elapsed();
    let is_ok = result.as_ref().is_ok_and(|reply| reply.result.is_ok());
    harnx_metrics::record_tool_call(metric_tool, is_ok, elapsed);
    result
}

async fn complete_outcome(
    context: &ToolRequestContext,
    request: &ToolRequest,
    outcome: Result<Result<Value, ToolInvokeError>, tokio::sync::oneshot::error::RecvError>,
    progress: Option<ProgressPublisher>,
    presentation: crate::listing_presentation::PresentationSlot,
) -> Result<ToolReply, ToolInvokeError> {
    // Only an accepted successful handler outcome may use its presenter.
    let presenter = if outcome.as_ref().is_ok_and(|outcome| outcome.is_ok()) {
        presentation.take()
    } else {
        None
    };
    let deferred = presenter.is_some();
    let (final_progress, progress) = if deferred {
        (
            progress.as_ref().and_then(ProgressPublisher::snapshot),
            progress,
        )
    } else {
        (
            match progress {
                Some(progress) => progress.finish().await,
                None => None,
            },
            None,
        )
    };
    let result = match outcome {
        Ok(outcome) => record_outcome(context, request, outcome, final_progress, presenter).await,
        // A lost owner task reported no outcome, so there is nothing to record:
        // whether the tool ran at all is exactly what this process cannot say.
        Err(error) => Err(ToolInvokeError::Fatal(format!(
            "tool owner task lost: {error}"
        ))),
    };
    if let Some(progress) = progress {
        // The journal winner outranks this candidate, even after a CAS race.
        if let Ok(reply) = &result {
            if let Some(patch) = &reply.final_progress {
                progress.handle().update(patch.clone());
            }
        }
        progress.finish().await;
    }
    result
}

/// The outcome the owner task reports is the one the caller is about to be
/// given, so record it here, before returning it, and return whatever the
/// journal says won. This is the only place a reply is written: a handler
/// drained after its call was answered as interrupted never reaches it, and
/// neither does a success whose cancellation landed a moment too late.
async fn record_outcome(
    context: &ToolRequestContext,
    request: &ToolRequest,
    outcome: Result<Value, ToolInvokeError>,
    final_progress: Option<harnx_toolset::ToolProgressPatch>,
    presenter: Option<crate::listing_presentation::ListingPresenter>,
) -> Result<ToolReply, ToolInvokeError> {
    let (result, input_required) = match outcome {
        // A challenge is an outcome, not a failure: deliver it beside the
        // compatibility error so older callers fail visibly instead of
        // treating a suspended call as complete.
        Err(ToolInvokeError::InputRequired(input)) => (
            Err(ToolErrorPayload::Recoverable(
                harnx_toolset::INPUT_REQUIRED_COMPAT_ERROR.to_string(),
            )),
            Some(*input),
        ),
        outcome => (outcome.map_err(map_invoke_error), None),
    };
    let reply = ToolReply {
        call_id: request.call_id.clone(),
        result,
        final_progress,
        input_required,
    };
    context
        .journal
        .complete_presented_for_delivery(request, reply, presenter)
        .await
        .map_err(recovery::invoke_error)
}

fn extract_invoking_session(request: &ToolRequest) -> Option<harnx_toolset::SessionRef> {
    request
        .parent_local_session_id
        .as_ref()
        .map(|sid| harnx_toolset::SessionRef {
            agent: request
                .parent_agent
                .as_ref()
                .filter(|agent| !agent.is_empty())
                .cloned(),
            session_id: sid.clone(),
        })
}

fn invocation_context(
    request: &ToolRequest,
    checkpoint: Option<Value>,
    checkpoint_store: JournalCheckpointStore,
    progress: harnx_toolset::ToolProgressHandle,
) -> ToolInvocationContext {
    ToolInvocationContext {
        run_context: request.run_context.clone(),
        call_id: request.call_id.clone(),
        invoking_session_id: request.parent_session_id.clone(),
        invoking_session: extract_invoking_session(request),
        capabilities: request.capabilities.clone(),
        checkpoint,
        checkpoint_store: Some(Arc::new(checkpoint_store)),
        partial_result_store: None,
        progress,
        // Only a live invocation can be signalled; `invocation` wires its
        // call's token in.
        new_message: Default::default(),
        // Runtime-owned challenge answers (MRTR inputResponses) and the
        // tool's requestState, delivered beside the arguments, never in them.
        input_responses: request.input_responses.clone().unwrap_or_default(),
        request_state: request.request_state.clone().unwrap_or(Value::Null),
        // The caller's harnx user identity, stamped by the worker from the
        // trusted session owner (or operator identity); never from args.
        user_id: request.user_id.clone(),
    }
}

fn build_invocation(
    request: &ToolRequest,
    context: ToolInvocationContext,
    cancel: CancellationToken,
) -> ToolInvocation {
    let mut args = request.args.clone();
    add_parent_context_args(
        &request.tool,
        request.parent_session_id.clone(),
        request.tool_call_id.clone(),
        &mut args,
    );
    ToolInvocation {
        tool: request.tool.clone(),
        args,
        context,
        cancel,
    }
}

/// The invocation the handler runs, signalled through `active`'s tokens.
fn invocation(
    request: &ToolRequest,
    recovery: &recovery::InvocationRecovery,
    active: &execution::ActiveCall,
    progress: harnx_toolset::ToolProgressHandle,
) -> ToolInvocation {
    let mut context = invocation_context(
        request,
        recovery.checkpoint(),
        recovery.journal().checkpoint_store(request),
        progress,
    );
    context.partial_result_store = Some(Arc::new(recovery.journal().partial_result_store(request)));
    context.new_message = active.new_message.clone();
    build_invocation(request, context, active.cancel.clone())
}

/// Build the invocation `Toolset::cancel` runs against for a call this
/// process is not running. The journal row is the only source of truth left,
/// so the token starts already cancelled (there is no live handler to signal)
/// and the checkpoint comes from that row instead of a live
/// `InvocationRecovery`.
pub(super) fn orphan_invocation(
    context: &ToolRequestContext,
    request: &ToolRequest,
    checkpoint: Option<Value>,
) -> ToolInvocation {
    let invocation_context = invocation_context(
        request,
        checkpoint,
        context.journal.checkpoint_store(request),
        Default::default(),
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    build_invocation(request, invocation_context, cancel)
}

pub(super) fn tool_exec_span(tool_name: &str, parent_cx: OtelContext) -> tracing::Span {
    let span = tracing::info_span!(
        "tool_exec",
        otel.kind = "server",
        harnx.tool.name = tool_name,
    );
    harnx_telemetry::set_span_parent(&span, parent_cx);
    span
}

pub(super) fn metric_tool_name<'a>(toolset: &dyn Toolset, requested: &'a str) -> &'a str {
    if toolset.tools().iter().any(|tool| tool.name == requested) {
        requested
    } else {
        "unknown"
    }
}

fn cancellation_guarantee(
    context: &ToolRequestContext,
    tool: &str,
) -> harnx_toolset::CancellationGuarantee {
    context
        .toolset
        .tools()
        .iter()
        .find(|spec| spec.name == tool)
        .map(|spec| spec.cancellation_guarantee)
        .unwrap_or_default()
}

pub(super) fn add_parent_context_args(
    tool: &str,
    parent_session_id: Option<String>,
    tool_call_id: Option<String>,
    args: &mut Value,
) {
    let Some(args) = args.as_object_mut() else {
        return;
    };
    // These are transport-owned arguments. Always discard model-supplied
    // values before optionally replacing them with context from ToolRequest.
    args.remove("__harnx_parent_session_id");
    args.remove("__harnx_tool_call_id");
    if let Some(parent_session_id) = parent_session_id.filter(|_| accepts_parent_session_id(tool)) {
        args.insert(
            "__harnx_parent_session_id".to_string(),
            Value::String(parent_session_id),
        );
        if let Some(tool_call_id) = tool_call_id {
            args.insert(
                "__harnx_tool_call_id".to_string(),
                Value::String(tool_call_id),
            );
        }
    }
}

pub(super) fn accepts_parent_session_id(tool: &str) -> bool {
    // Sub-agent toolsets reserve these raw names for calls that can start or
    // observe a child turn. `session_send` needs the transport-owned
    // `__harnx_tool_call_id` to label the child session against the
    // transcript call (cancels and journal replay resolve by that id), even
    // though its storage scope comes from the attested context, never the
    // args. `session_wait` gets the same id so the progress watcher a wait
    // starts (a restarted parent waits on a child it never dispatched)
    // labels its row exactly like the dispatch call did; without it, web and
    // ACP frontends see updates for an unknown/inert tool call id.
    // `session_load` never starts a watcher and gets no hidden args.
    matches!(
        tool,
        SUBAGENT_SESSION_PROMPT_TOOL
            | SUBAGENT_SESSION_NEW_TOOL
            | SUBAGENT_SESSION_SEND_TOOL
            | SUBAGENT_SESSION_WAIT_TOOL
    )
}
