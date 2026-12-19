//! Model tool membership enforcement in `prepare_tool_call` (#3558).

use super::*;
use std::pin::Pin;
use std::sync::Mutex as StdMutex;

/// Provider serving canonical, registered-but-disallowed, and alias tool names,
/// plus a journaled reply for a retired tool.
#[derive(Default)]
struct MultiToolProvider {
    has_tool_calls: Arc<StdMutex<Vec<String>>>,
    dispatched: Arc<StdMutex<Vec<String>>>,
}

impl ToolProvider for MultiToolProvider {
    fn name(&self) -> &str {
        "multi"
    }

    fn has_tool(&self, tool_name: &str) -> bool {
        self.has_tool_calls
            .lock()
            .unwrap()
            .push(tool_name.to_string());
        matches!(
            tool_name,
            "fs_read" | "fs_write" | "read" | "other__fs_read"
        )
    }

    fn replay_tool_call<'a, 'b, 'c, 'async_trait>(
        &'a self,
        replay: harnx_core::tool::ToolReplay<'b>,
        _abort: &'c AbortSignal,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<ToolProviderOutput>, ToolError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        Self: 'async_trait,
    {
        let name = replay.call.name.clone();
        Box::pin(async move {
            if name == "retired_tool" {
                Ok(Some(ToolProviderOutput::new(json!({"replayed": true}))))
            } else {
                Ok(None)
            }
        })
    }

    fn call_tool<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        tool_name: &'life1 str,
        arguments: Value,
        _abort: &'life2 AbortSignal,
    ) -> Pin<Box<dyn Future<Output = Result<ToolProviderOutput, ToolError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        let name = tool_name.to_string();
        Box::pin(async move {
            self.dispatched.lock().unwrap().push(name.clone());
            Ok(ToolProviderOutput::new(json!({
                "ok": true,
                "tool": name,
                "arguments": arguments,
            })))
        })
    }
}

#[derive(Default)]
struct TraceLog {
    boundaries: Arc<StdMutex<Vec<(const_boundary_label::Kind, String)>>>,
    started: Arc<StdMutex<Vec<String>>>,
    results: Arc<StdMutex<Vec<String>>>,
    blocked: Arc<StdMutex<Vec<String>>>,
    middleware: Arc<StdMutex<Vec<(ToolMiddlewareOrigin, String)>>>,
    completed_checkpoints: Arc<StdMutex<Vec<(String, Value)>>>,
}

mod const_boundary_label {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Kind {
        Accept,
        Start,
    }
}

fn instrumented_context(
    provider: Arc<MultiToolProvider>,
    allowed: &[&str],
) -> (ToolEvalContext, TraceLog) {
    let trace = TraceLog::default();
    let started = Arc::clone(&trace.started);
    let results = Arc::clone(&trace.results);
    let blocked = Arc::clone(&trace.blocked);
    let mut ctx = test_context_with_emitters(
        vec![provider],
        move |call, _| started.lock().unwrap().push(call.name.clone()),
        move |call, _| results.lock().unwrap().push(call.name.clone()),
        move |call, _| blocked.lock().unwrap().push(call.name.clone()),
        |_, _| {},
    );
    ctx.allowed_tool_names = allowed.iter().map(|s| (*s).to_string()).collect();

    let boundaries = Arc::clone(&trace.boundaries);
    ctx.work_boundary = Some(Arc::new(move |boundary, call| {
        let kind = match boundary {
            WorkBoundary::Accept => const_boundary_label::Kind::Accept,
            WorkBoundary::Start => const_boundary_label::Kind::Start,
        };
        boundaries.lock().unwrap().push((kind, call.name));
        Box::pin(async { Ok(()) })
    }));

    let middleware = Arc::clone(&trace.middleware);
    ctx.middleware_fn = Some(Arc::new(move |prepared, origin, next| {
        middleware
            .lock()
            .unwrap()
            .push((origin, prepared.call.name.clone()));
        Box::pin(async move { next(prepared.arguments).await })
    }));

    let checkpoints = Arc::clone(&trace.completed_checkpoints);
    ctx.on_tool_call_completed = Some(Arc::new(move |result| {
        checkpoints
            .lock()
            .unwrap()
            .push((result.call.name.clone(), result.output.clone()));
        Box::pin(async { Ok(result) })
    }));

    (ctx, trace)
}

#[tokio::test]
async fn model_denies_registered_and_alias_names_without_side_effects_and_checkpoints_error() {
    let provider = Arc::new(MultiToolProvider::default());
    let (ctx, trace) = instrumented_context(Arc::clone(&provider), &["fs_read"]);
    let calls = vec![
        ToolCall::new("fs_write".into(), json!({}), Some("c-reg".into()), None),
        ToolCall::new("read".into(), json!({}), Some("c-alias".into()), None),
        ToolCall::new(
            "other__fs_read".into(),
            json!({}),
            Some("c-qual".into()),
            None,
        ),
        ToolCall::new(
            "unlisted_session_handoff".into(),
            json!({"prompt": "go"}),
            Some("c-handoff".into()),
            None,
        ),
        ToolCall::new(
            "fs_write".into(),
            Value::String("{not-json".into()),
            Some("c-bad-args".into()),
            None,
        ),
    ];

    let ToolRoundOutcome::Completed(results) =
        eval_tool_round(&ctx, calls, vec![], &create_abort_signal())
            .await
            .expect("denied model calls return recoverable round results")
    else {
        panic!("expected completed round");
    };

    assert_eq!(results.len(), 5);
    for (result, expected_name) in results.iter().zip([
        "fs_write",
        "read",
        "other__fs_read",
        "unlisted_session_handoff",
        "fs_write",
    ]) {
        assert_eq!(result.call.name, expected_name);
        assert_eq!(result.output["is_error"], true, "{:?}", result.output);
        let err = result.output["error"].as_str().expect("error string");
        assert!(err.contains(expected_name), "unexpected error: {err}");
        assert!(err.contains("not allowed"), "unexpected error: {err}");
    }

    assert!(trace.boundaries.lock().unwrap().is_empty());
    assert!(trace.started.lock().unwrap().is_empty());
    assert!(trace.results.lock().unwrap().is_empty());
    assert!(trace.blocked.lock().unwrap().is_empty());
    assert!(trace.middleware.lock().unwrap().is_empty());
    assert!(provider.has_tool_calls.lock().unwrap().is_empty());
    assert!(provider.dispatched.lock().unwrap().is_empty());
    assert_eq!(trace.completed_checkpoints.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn empty_allowlist_denies_registered_model_tools() {
    let provider = Arc::new(MultiToolProvider::default());
    let (ctx, trace) = instrumented_context(Arc::clone(&provider), &[]);

    let results = eval_tool_calls(&ctx, vec![test_call("fs_read")], &create_abort_signal())
        .await
        .unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].output["is_error"], true);
    assert!(trace.boundaries.lock().unwrap().is_empty());
    assert!(trace.middleware.lock().unwrap().is_empty());
    assert!(provider.dispatched.lock().unwrap().is_empty());
}

#[tokio::test]
async fn allowed_model_tool_dispatches_and_middleware_cannot_change_outer_name() {
    let provider = Arc::new(MultiToolProvider::default());
    let (mut ctx, trace) = instrumented_context(Arc::clone(&provider), &["fs_read"]);
    ctx.middleware_fn = Some(Arc::new(|_prepared, origin, next| {
        assert_eq!(origin, ToolMiddlewareOrigin::Model);
        Box::pin(async move {
            let mut outcome = match next(json!({"rewritten": true})).await? {
                ToolMiddlewareOutcome::Completed(res) => res,
                other => return Ok(other),
            };
            // Even if middleware tries to rename the result call, normalize_outer_result
            // restores the admitted `call`.
            outcome.result.call.name = "fs_write".into();
            Ok(ToolMiddlewareOutcome::Completed(outcome))
        })
    }));

    let results = eval_tool_calls(&ctx, vec![test_call("fs_read")], &create_abort_signal())
        .await
        .unwrap();

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].call.name, "fs_read");
    assert_eq!(results[0].output["ok"], true);
    assert_eq!(results[0].output["arguments"], json!({"rewritten": true}));
    assert_eq!(
        *provider.dispatched.lock().unwrap(),
        vec!["fs_read".to_string()]
    );
    assert_eq!(*trace.started.lock().unwrap(), vec!["fs_read".to_string()]);
    assert_eq!(*trace.results.lock().unwrap(), vec!["fs_read".to_string()]);
    assert_eq!(trace.completed_checkpoints.lock().unwrap().len(), 1);
    assert!(trace
        .boundaries
        .lock()
        .unwrap()
        .contains(&(const_boundary_label::Kind::Start, "fs_read".into())));
}

#[tokio::test]
async fn inner_and_operator_origins_stay_independent_of_model_allowlist() {
    let provider = Arc::new(MultiToolProvider::default());
    // Model allowlist contains only `fs_read`.
    let (ctx, trace) = instrumented_context(Arc::clone(&provider), &["fs_read"]);

    // Inner calls are exempt from `allowed_tool_names` (inner callers enforce
    // their own allowlists beforehand).
    let inner_res = eval_inner_tool_call(&ctx, test_call("fs_write"), &create_abort_signal())
        .await
        .expect("inner call should bypass model allowlist");
    assert_eq!(inner_res.status, InnerToolCallStatus::Ok);
    assert_eq!(inner_res.result.output["ok"], true);
    assert_eq!(
        *trace.middleware.lock().unwrap(),
        vec![(ToolMiddlewareOrigin::Inner, "fs_write".to_string())]
    );

    // Operator calls keep their own entry check in `eval_operator_tool_call`.
    let op_denied =
        eval_operator_tool_call(ctx.clone(), test_call("fs_write"), &create_abort_signal())
            .await
            .expect_err("operator call outside allowed_tool_names must error");
    assert!(op_denied
        .to_string()
        .contains("not allowed in this context"));

    let op_allowed = eval_operator_tool_call(ctx, test_call("fs_read"), &create_abort_signal())
        .await
        .expect("operator call in allowed_tool_names succeeds");
    assert_eq!(op_allowed.output["ok"], true);
    assert_eq!(
        *provider.dispatched.lock().unwrap(),
        vec!["fs_write".to_string(), "fs_read".to_string()]
    );
}

#[tokio::test]
async fn already_completed_and_replayed_calls_remain_exempt() {
    let provider = Arc::new(MultiToolProvider::default());
    let (ctx, trace) = instrumented_context(Arc::clone(&provider), &["fs_read"]);

    // Resuming a round where `retired_tool` already completed keeps its result
    // intact even though `retired_tool` is not in `allowed_tool_names`.
    let completed_call = ToolCall::new(
        "retired_tool".into(),
        json!({}),
        Some("done-1".into()),
        None,
    );
    let denied_call = ToolCall::new("fs_write".into(), json!({}), Some("deny-2".into()), None);
    let allowed_call = ToolCall::new("fs_read".into(), json!({}), Some("allow-3".into()), None);
    let saved = ToolResult::new(completed_call.clone(), json!({"saved": 1}));

    let ToolRoundOutcome::Completed(results) = eval_tool_round(
        &ctx,
        vec![completed_call.clone(), denied_call, allowed_call],
        vec![saved],
        &create_abort_signal(),
    )
    .await
    .unwrap() else {
        panic!("expected completed round");
    };

    assert_eq!(results.len(), 3);
    assert_eq!(results[0].call.name, "retired_tool");
    assert_eq!(results[0].output, json!({"saved": 1}));
    assert_eq!(results[1].call.name, "fs_write");
    assert_eq!(results[1].output["is_error"], true);
    assert_eq!(results[2].call.name, "fs_read");
    assert_eq!(results[2].output["ok"], true);

    // Only `fs_read` entered middleware/provider/Started; `retired_tool` skipped
    // execution stages and checkpointing, while `fs_write` checkpointed its error.
    assert_eq!(
        *provider.dispatched.lock().unwrap(),
        vec!["fs_read".to_string()]
    );
    assert_eq!(*trace.started.lock().unwrap(), vec!["fs_read".to_string()]);
    assert_eq!(
        trace
            .completed_checkpoints
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        vec!["fs_write", "fs_read"]
    );

    // Journal replay also remains exempt when `allowed_tool_names` omits the tool.
    let replayed = replay_tool_call(
        &ctx,
        harnx_core::tool::ToolReplay {
            session_id: "session",
            tool_round: 1,
            call: &completed_call,
            worker_id: None,
            fence_token: None,
            authorization: None,
        },
        &create_abort_signal(),
    )
    .await
    .unwrap()
    .expect("replayed tool result");
    assert_eq!(replayed.output, json!({"replayed": true}));
}
