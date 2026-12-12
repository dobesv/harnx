//! Bound completed synchronous results without changing child control metadata.
use super::response_fit::{response_prefix, RESULT_MAX_BYTES};
use harnx_core::event::{SubAgentProgress, SubAgentProgressStatus};
use harnx_toolset::ToolInvokeError;
use serde_json::{json, Value};

pub(super) const HELP: &str = "Completed replies fit a 131072-byte serialized result. response_truncated: true means the response was shortened. For normal replies, use session_load with the returned session_id, then history paging/navigation; do not invent a prompt_id from progress. Synthetic termination text is not recoverable verbatim. A completed-turn metadata-overflow error requires history inspection before retrying, not rerunning the turn.";

const HISTORY_HINT: &str = "Read omitted child response with session_load(session_id=<returned session_id>), then follow history paging/navigation. No prompt_id is required.";
const SYNTHETIC_HINT: &str = "Synthetic termination response shortened. The exact generated text is not stored in history; inspect child history and the unchanged termination metadata.";
const METADATA_OVERFLOW: &str = "Child turn has completed but result metadata exceeded the output limit. Inspect child history before retrying; do not rerun the turn.";
const IDENTITY_OVERFLOW: &str = "Child session identity exceeds the output limit. Rejected before dispatch; no child turn was started.";

fn serialized_size(value: &Value) -> usize {
    serde_json::to_vec(value)
        .expect("completed result JSON")
        .len()
}

fn diagnostic_size(message: &str) -> usize {
    // Reserve the engine's error projection plus its optional journaled child
    // partial_result. That value is independently capped at 4 KiB; a diagnostic
    // that barely fits alone must not overflow when the engine attaches it.
    serialized_size(&json!({"is_error": true, "error": message}))
        + ",\"partial_result\":".len()
        + harnx_toolset::PARTIAL_RESULT_MAX_BYTES
}

/// Identity is repeated by source and progress. Check only the known minimum,
/// not optional title/termination metadata that can change while the child runs.
pub(super) fn preflight(
    session_id: &str,
    source: Value,
    agent: &str,
    invocation_id: &str,
) -> Result<(), ToolInvokeError> {
    let progress = SubAgentProgress {
        pending_interaction: None,
        invocation_id: invocation_id.into(),
        agent: agent.into(),
        session_id: session_id.into(),
        status: SubAgentProgressStatus::Done,
        elapsed_ms: 0,
        usage: Default::default(),
        tool_call_count: 0,
        title: None,
        tool_call_id: None,
    };
    let minimum = json!({
        "session_id": session_id,
        "response": "",
        "sub_agent": source,
        "sub_agent_progress": progress,
        "response_truncated": true,
        "response_truncation_hint": HISTORY_HINT,
    });
    if serialized_size(&minimum) > RESULT_MAX_BYTES {
        return Err(ToolInvokeError::Recoverable(IDENTITY_OVERFLOW.into()));
    }
    Ok(())
}

pub(super) fn fit(
    mut value: Value,
    response: &str,
    session_id: &str,
    synthetic: bool,
) -> Result<Value, ToolInvokeError> {
    if serialized_size(&value) <= RESULT_MAX_BYTES {
        return Ok(value);
    }
    value["response_truncated"] = json!(true);
    value["response_truncation_hint"] = json!(if synthetic {
        SYNTHETIC_HINT
    } else {
        HISTORY_HINT
    });
    let prefix = response_prefix(response, RESULT_MAX_BYTES, |prefix| {
        value["response"] = json!(prefix);
        serialized_size(&value)
    });
    let Some(prefix) = prefix else {
        return Err(metadata_overflow(session_id));
    };
    value["response"] = json!(prefix);
    Ok(value)
}

fn metadata_overflow(session_id: &str) -> ToolInvokeError {
    let identified = format!(
        "{METADATA_OVERFLOW} session_id: {session_id}. Use session_load(session_id={}).",
        json!(session_id)
    );
    let message = if diagnostic_size(&identified) <= RESULT_MAX_BYTES {
        identified
    } else {
        METADATA_OVERFLOW.into()
    };
    ToolInvokeError::Recoverable(message)
}

#[cfg(test)]
mod tests;
