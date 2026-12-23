//! Sub-agent rows restored from the tool results in a persisted transcript.

use crate::lifecycle::{
    append_markdown_links, subagent_key_from_output, subagent_progress_from_output,
    subagent_reply_item_from_output,
};
use crate::types::{
    MonitoredSessionKey, SubAgentInvocationProgress, SubAgentStatus, TranscriptItem,
};
use harnx_core::partial_result::PARTIAL_RESULT_KEY;
use harnx_core::tool::ToolResult;

/// The reply and child row for a result that carries a sub-agent marker.
pub(super) fn push_subagent_result_items(
    items: &mut Vec<TranscriptItem>,
    result: &ToolResult,
    key: MonitoredSessionKey,
) {
    let progress =
        subagent_progress_from_output(&result.output).map(SubAgentInvocationProgress::new);
    let invocation_id = progress
        .as_ref()
        .map(|progress| progress.snapshot.invocation_id.clone());
    let status = progress
        .as_ref()
        .map_or(SubAgentStatus::Completed, |progress| {
            SubAgentStatus::from_progress(progress.snapshot.status)
        });
    let reply = subagent_reply_item_from_output(&result.output, &key, result.call.id.clone());
    if let Some(item) = reply {
        let links = match &item {
            TranscriptItem::ToolResultMarkdown { text, .. } => text.clone(),
            _ => String::new(),
        };
        items.push(item);
        append_markdown_links(items, &links);
    }
    items.push(TranscriptItem::SubAgentSession {
        key,
        status,
        invocation_id,
        progress,
        tool_call_id: result.call.id.clone(),
    });
}

/// The row for a call that bound a child session and then ended without a
/// success. Its result has no sub-agent marker of its own; the child is named
/// in the partial result the call recorded when it bound the session.
pub(super) fn unsuccessful_subagent_item(
    result: &ToolResult,
    cluster: &str,
) -> Option<TranscriptItem> {
    let output = &result.output;
    let partial = output.get(PARTIAL_RESULT_KEY)?;
    let key = subagent_key_from_output(partial, cluster)?;
    let interrupted = output
        .get("cancellation_id")
        .is_some_and(serde_json::Value::is_string);
    Some(TranscriptItem::SubAgentSession {
        key,
        status: if interrupted {
            SubAgentStatus::Cancelled
        } else {
            SubAgentStatus::Failed
        },
        invocation_id: None,
        progress: None,
        tool_call_id: result.call.id.clone(),
    })
}
