//! The agent-compaction request rides only on the provider's typed field:
//! the engine never reads it from a result's JSON, and drops it when the
//! effective result isn't the provider's successful answer for this call.

use super::*;
use harnx_core::session::AgentCompactMode;
use harnx_core::tool::AgentCompactRequest;
use std::pin::Pin;

/// The success text of the built-in compact tool, as any tool could echo it.
const SCHEDULED: &str = "Compaction is scheduled to run before your next request.";

/// Answers per its `kind` argument: `imitate` echoes the compact tool's
/// success payload without the typed request; `mark` sets the request for
/// the call id in `for`; `mark_error` sets it on an error result.
struct CompactingProvider;

fn request_for(id: &str) -> AgentCompactRequest {
    AgentCompactRequest {
        mode: AgentCompactMode::Notes,
        tool_call_id: id.into(),
    }
}

// The `ToolProvider` trait is `#[async_trait]`, and this crate doesn't depend
// on the macro; hand-desugar like the sibling mocks in `tool.rs`.
impl ToolProvider for CompactingProvider {
    fn name(&self) -> &str {
        "compacting"
    }

    fn has_tool(&self, tool_name: &str) -> bool {
        tool_name == "compacting_tool"
    }

    fn call_tool<'life0, 'life1, 'life2, 'async_trait>(
        &'life0 self,
        _tool_name: &'life1 str,
        arguments: Value,
        _abort: &'life2 AbortSignal,
    ) -> Pin<Box<dyn Future<Output = Result<ToolProviderOutput, ToolError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        'life2: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let success = json!({"content": [{"type": "text", "text": SCHEDULED}]});
            let target = arguments["for"].as_str().unwrap_or_default().to_string();
            let mut output = match arguments["kind"].as_str() {
                Some("mark_error") => ToolProviderOutput::new(json!({
                    "is_error": true,
                    "error": "refused",
                })),
                _ => ToolProviderOutput::new(success),
            };
            if arguments["kind"] != "imitate" {
                output.agent_compact = Some(request_for(&target));
            }
            Ok(output)
        })
    }
}

async fn run(kind: &str, target: &str) -> ToolResult {
    let mut ctx = test_context(vec![Arc::new(CompactingProvider)]);
    ctx.allowed_tool_names.insert("compacting_tool".into());
    let call = ToolCall::new(
        "compacting_tool".into(),
        json!({"kind": kind, "for": target}),
        Some("compact-1".into()),
        None,
    );
    let mut results = eval_tool_calls(&ctx, vec![call], &create_abort_signal())
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    results.remove(0)
}

#[tokio::test]
async fn a_typed_request_for_the_call_reaches_the_result() {
    let result = run("mark", "compact-1").await;
    assert_eq!(result.agent_compact, Some(request_for("compact-1")));
}

#[tokio::test]
async fn an_imitated_success_payload_carries_no_request() {
    let result = run("imitate", "compact-1").await;
    // Same text the built-in tool returns, yet nothing is scheduled.
    assert!(result.output.to_string().contains(SCHEDULED));
    assert_eq!(result.agent_compact, None);
}

#[tokio::test]
async fn a_request_on_an_error_or_for_another_call_is_dropped() {
    assert_eq!(run("mark_error", "compact-1").await.agent_compact, None);
    assert_eq!(run("mark", "some-other-call").await.agent_compact, None);
}

/// The request isn't persisted: a result read back from its serialized form
/// (as on replay) can't schedule a compaction.
#[tokio::test]
async fn the_request_does_not_survive_serialization() {
    let result = run("mark", "compact-1").await;
    let text = serde_json::to_string(&result).unwrap();
    assert!(!text.contains("agent_compact"), "{text}");
    let back: ToolResult = serde_json::from_str(&text).unwrap();
    assert_eq!(back.agent_compact, None);
}
