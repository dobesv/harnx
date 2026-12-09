//! The last steps for a `--mcp-stdio` tool result: the result patch, then
//! the output policy. Stdio has no session, so originals are never retained.

pub(super) use harnx_toolset_server::result_limits::ResultLimits;
use rmcp::model::{CallToolResult, ContentBlock, ErrorData};

use super::patch_failure;
use crate::message_patches::MessagePatches;

/// Apply the result patch, then the output policy, to a stdio proxy result.
/// As in the NATS modes the policy runs last, on the patched (and, with
/// client credentials, scrubbed) result. There is no session, so nothing is
/// retained; `isError` passes through unchanged.
pub(super) async fn finish_result(
    patches: &MessagePatches,
    limits: &ResultLimits,
    tool: &str,
    outcome: Result<CallToolResult, ErrorData>,
) -> Result<CallToolResult, ErrorData> {
    let result = outcome?;
    let result = patches
        .tool_result(result)
        .unwrap_or_else(|error| patch_failure("upstream tool result rejected", error));
    Ok(bound_stdio_result(limits, tool, result).await)
}

async fn bound_stdio_result(
    limits: &ResultLimits,
    tool: &str,
    result: CallToolResult,
) -> CallToolResult {
    let bounded = match serde_json::to_value(result) {
        Ok(value) => limits.normalize_tool(tool, value, None).await.ok(),
        Err(_) => None,
    };
    bounded
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_else(|| CallToolResult::error(vec![ContentBlock::text(UNBOUNDABLE_RESULT)]))
}

/// Shown if a result cannot pass through the output policy, which only a
/// non-serializable upstream result could cause.
const UNBOUNDABLE_RESULT: &str = "remote MCP tool result could not be bounded";
