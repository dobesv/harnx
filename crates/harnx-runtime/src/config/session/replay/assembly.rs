//! Payload assembly shared by materialized replay and observer groups.

use super::{
    assemble_tool_message, ordering::RowKind, preserve_pending_tool_calls,
    repair_orphan_tool_calls, runtime_note::RuntimeNote, PendingToolCalls,
};
use anyhow::Result;
use harnx_core::{
    message::{Message, MessageRole},
    session::SessionLogEntry,
};

pub(crate) fn classify(entry: &SessionLogEntry, name: &str, allow_legacy: bool) -> Result<RowKind> {
    Ok(match entry {
        SessionLogEntry::Message { role: MessageRole::Tool, .. } => anyhow::bail!(
            "Invalid log entry in session {name}: Tool-role Message entries are                          no longer supported; use tool_calls/tool_results entries"
        ),
        SessionLogEntry::Message { role, .. } => RowKind::Message(*role),
        SessionLogEntry::Cancel { .. } | SessionLogEntry::SubAgentStarted { .. } => RowKind::Note,
        SessionLogEntry::ToolCalls { calls, .. } => RowKind::Calls(calls.iter().map(|call| call.id.clone()).collect()),
        SessionLogEntry::ToolResults { results, .. } => RowKind::Results(results.iter().map(|result| result.id.clone()).collect()),
        SessionLogEntry::Compress { .. } => RowKind::Compress,
        SessionLogEntry::Clear => RowKind::Clear,
        SessionLogEntry::DataUrls { .. } => RowKind::DataUrls,
        SessionLogEntry::Unknown if !allow_legacy => anyhow::bail!("unsupported or legacy entry found in canonical NATS transcript '{name}'"),
        _ => RowKind::Ignore,
    })
}

// qual:allow(iosp) — Runtime notes and ordinary rows share one validated message conversion.
pub(crate) fn message(seq: usize, entry: SessionLogEntry) -> Result<Message> {
    if let Some(note) = RuntimeNote::from_entry(&entry) {
        return Ok(note.into_message(seq));
    }
    let SessionLogEntry::Message {
        id,
        role,
        content,
        timestamp,
        ..
    } = entry
    else {
        anyhow::bail!("Expected message source at sequence {seq}");
    };
    Ok(Message {
        role,
        content,
        id,
        log_seq: Some(seq),
        log_timestamp: timestamp,
    })
}

pub(crate) fn round(
    seq: usize,
    entry: SessionLogEntry,
    results: Option<SessionLogEntry>,
    pending: bool,
) -> Result<Message> {
    let SessionLogEntry::ToolCalls {
        text,
        thought,
        calls,
        timestamp,
        ..
    } = entry
    else {
        anyhow::bail!("Expected tool calls source at sequence {seq}");
    };
    let calls = PendingToolCalls {
        seq,
        text,
        thought,
        calls,
        timestamp,
    };
    let Some(results) = results else {
        return if pending {
            Ok(preserve_pending_tool_calls(calls))
        } else {
            repair_orphan_tool_calls(calls, "")
        };
    };
    let SessionLogEntry::ToolResults { results, .. } = results else {
        anyhow::bail!("Expected tool results source for sequence {seq}");
    };
    let mut message =
        assemble_tool_message(calls.text, calls.thought, calls.calls, results).with_log_seq(seq);
    if let Some(timestamp) = calls.timestamp {
        message = message.with_log_timestamp(timestamp);
    }
    Ok(message)
}

pub(crate) fn orphan_warning(seq: usize, name: &str) -> String {
    format!("Ignored orphan tool results at log entry {seq} in session {name}; the corresponding tool call was missing or interrupted")
}
