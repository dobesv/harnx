//! The `harnx_agent_session_history_read` built-in tool: lets an agent search
//! its own NATS session log (including pre-compaction entries) so detail
//! dropped by compaction stays recoverable. Reads go through the bounded
//! reader `session_load` uses for a child session, so no call loads the whole
//! log or returns more than `max_output_bytes`. This module holds what that
//! reader matches entries on; `read` holds the request, and `provider` the
//! `ToolProvider` wiring that reads the active session's NATS stream.

use harnx_core::session::SessionLogEntry;

pub(crate) mod body;
mod budget;
mod navigation;
mod provider;
mod read;
pub use provider::{tool_declaration, SessionHistoryProvider};

/// The tool name exposed to agents.
pub const TOOL_NAME: &str = harnx_core::loop_guard::HISTORY_TOOL;

/// The log-entry `type` discriminant string (matches the YAML `type:` tag).
pub fn entry_type(entry: &SessionLogEntry) -> &'static str {
    match entry {
        SessionLogEntry::Message { .. } => "message",
        SessionLogEntry::ToolCalls { .. } => "tool_calls",
        SessionLogEntry::ToolResults { .. } => "tool_results",
        SessionLogEntry::DataUrls { .. } => "data_urls",
        SessionLogEntry::Compress { .. } => "compress",
        SessionLogEntry::Clear => "clear",
        SessionLogEntry::Cancel { .. } => "cancel",
        SessionLogEntry::Error { .. } => "error",
        SessionLogEntry::TurnEnd { .. } => "turn_end",
        SessionLogEntry::SubAgentStarted { .. } => "sub_agent_started",
        SessionLogEntry::HandoffCommitted { .. } => "handoff_committed",
        SessionLogEntry::HitlApprovalRequested { .. } => "hitl_approval_requested",
        SessionLogEntry::HitlApprovalDecision { .. } => "hitl_approval_decision",
        SessionLogEntry::ToolCallCompleted { .. } => "tool_call_completed",
        SessionLogEntry::InteractionRequested { .. } => "interaction_requested",
        SessionLogEntry::SuspensionReady { .. } => "suspension_ready",
        SessionLogEntry::InteractionResponse { .. } => "interaction_response",
        SessionLogEntry::SurfaceAction { .. } => "surface_action",
        SessionLogEntry::EditEntries { .. } => "edit_entries",
        SessionLogEntry::Rewind { .. } => "rewind",
        SessionLogEntry::CompactRequest { .. } => "compact_request",
        SessionLogEntry::CompactResult { .. } => "compact_result",
        SessionLogEntry::AdmissionClosed { .. } => "admission_closed",
        SessionLogEntry::Unknown => "unknown",
    }
}

/// Best-effort plain-text rendering of an entry, for `text_regex` matching.
/// Image `cid:` refs are included as attachment markers.
pub(crate) fn entry_searchable_text(entry: &SessionLogEntry) -> String {
    match entry {
        SessionLogEntry::Message { content, .. } => content.to_transcript_text(),
        SessionLogEntry::ToolCalls { text, calls, .. } => tool_calls_text(text, calls),
        SessionLogEntry::ToolResults { results, .. } => tool_results_text(results),
        SessionLogEntry::Compress { prompt } => prompt.clone(),
        SessionLogEntry::Cancel {
            fence_token,
            requested_by,
            ..
        } => match requested_by {
            Some(by) => format!("cancel (fence {fence_token}, by {by})"),
            None => format!("cancel (fence {fence_token})"),
        },
        SessionLogEntry::Error { message, .. } => message.clone(),
        SessionLogEntry::SubAgentStarted {
            agent,
            session_id,
            invocation_id,
            tool_call_id,
            started_at,
        } => sub_agent_started_text(
            agent,
            session_id,
            invocation_id.as_deref(),
            tool_call_id.as_deref(),
            *started_at,
        ),
        SessionLogEntry::HandoffCommitted {
            target_agent,
            target_session_id,
            handoff_tool_call_id,
        } => handoff_committed_text(
            target_agent,
            target_session_id,
            handoff_tool_call_id.as_deref(),
        ),
        SessionLogEntry::HitlApprovalRequested {
            tool_call_id,
            summary,
            ..
        } => format!("{tool_call_id}\n{summary}"),
        SessionLogEntry::HitlApprovalDecision {
            tool_call_id,
            approved,
            note,
            ..
        } => format!(
            "{tool_call_id}\n{approved}\n{}",
            note.as_deref().unwrap_or_default()
        ),
        SessionLogEntry::SurfaceAction {
            surface_id,
            action,
            note_text,
            ..
        } => format!(
            "{surface_id}\n{action}\n{}",
            note_text.as_deref().unwrap_or_default()
        ),
        _ => String::new(),
    }
}

fn tool_calls_text(text: &str, calls: &[harnx_core::tool::ToolCall]) -> String {
    let calls_text: Vec<String> = calls
        .iter()
        .map(|c| format!("{}({})", c.name, c.arguments))
        .collect();
    format!("{text}\n{}", calls_text.join("\n"))
}

fn tool_results_text(results: &[harnx_core::session::ToolOutput]) -> String {
    results
        .iter()
        .map(|r| format!("{}: {}", r.name, r.output))
        .collect::<Vec<_>>()
        .join("\n")
}

fn sub_agent_started_text(
    agent: &str,
    session_id: &str,
    invocation_id: Option<&str>,
    tool_call_id: Option<&str>,
    started_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    format!(
        "{agent}\n{session_id}\n{}\n{}\n{}",
        invocation_id.unwrap_or_default(),
        tool_call_id.unwrap_or_default(),
        started_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_default()
    )
}

fn handoff_committed_text(
    target_agent: &str,
    target_session_id: &str,
    handoff_tool_call_id: Option<&str>,
) -> String {
    match handoff_tool_call_id {
        Some(tool_call_id) => format!("{target_agent}\n{target_session_id}\n{tool_call_id}"),
        None => format!("{target_agent}\n{target_session_id}"),
    }
}

/// Tool names referenced by an entry (for `tool_name` filtering).
pub(crate) fn entry_tool_names(entry: &SessionLogEntry) -> Vec<String> {
    match entry {
        SessionLogEntry::ToolCalls { calls, .. } => calls.iter().map(|c| c.name.clone()).collect(),
        SessionLogEntry::ToolResults { results, .. } => {
            results.iter().map(|r| r.name.clone()).collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::message::{ImageUrl, MessageContent, MessageContentPart, MessageRole};

    #[test]
    fn entry_type_maps_variants() {
        assert_eq!(
            entry_type(&SessionLogEntry::Message {
                id: None,
                role: MessageRole::User,
                content: MessageContent::Text("hi".into()),
                timestamp: None,
                fence_token: None,
            }),
            "message"
        );
        assert_eq!(
            entry_type(&SessionLogEntry::Compress { prompt: "s".into() }),
            "compress"
        );
    }

    #[test]
    fn message_attachment_markers_are_searchable() {
        let entries = [
            (
                1,
                SessionLogEntry::Message {
                    id: Some("image-only".to_string()),
                    role: MessageRole::User,
                    content: MessageContent::Array(vec![MessageContentPart::ImageUrl {
                        image_url: ImageUrl {
                            url: "cid:image-only".to_string(),
                        },
                    }]),
                    timestamp: None,
                    fence_token: None,
                },
            ),
            (
                2,
                SessionLogEntry::Message {
                    id: Some("text-and-image".to_string()),
                    role: MessageRole::Assistant,
                    content: MessageContent::Array(vec![
                        MessageContentPart::Text {
                            text: "caption".to_string(),
                        },
                        MessageContentPart::ImageUrl {
                            image_url: ImageUrl {
                                url: "cid:text-and-image".to_string(),
                            },
                        },
                    ]),
                    timestamp: None,
                    fence_token: None,
                },
            ),
        ];

        assert_eq!(
            entry_searchable_text(&entries[0].1),
            "[image attachment: cid:image-only]"
        );
        assert_eq!(
            entry_searchable_text(&entries[1].1),
            "caption\n\n[image attachment: cid:text-and-image]"
        );
    }

    #[test]
    fn sub_agent_started_is_typed_and_searchable() {
        let entry = SessionLogEntry::SubAgentStarted {
            agent: "pantheon/plato".into(),
            session_id: "child-123".into(),
            invocation_id: Some("invocation-456".into()),
            tool_call_id: Some("call-789".into()),
            started_at: None,
        };

        assert_eq!(entry_type(&entry), "sub_agent_started");
        let text = entry_searchable_text(&entry);
        assert!(text.contains("pantheon/plato"));
        assert!(text.contains("child-123"));
        assert!(text.contains("invocation-456"));
    }

    #[test]
    fn durable_control_entries_are_typed_and_searchable() {
        let entries = [
            SessionLogEntry::HandoffCommitted {
                target_agent: "pantheon/plato".into(),
                target_session_id: "target-123".into(),
                handoff_tool_call_id: Some("handoff-call".into()),
            },
            SessionLogEntry::HitlApprovalRequested {
                tool_call_id: "call-request".into(),
                summary: "Approve write".into(),
                fence_token: 1,
            },
            SessionLogEntry::HitlApprovalDecision {
                tool_call_id: "call-decision".into(),
                approved: false,
                note: Some("Narrow the path".into()),
                fence_token: 1,
            },
        ];

        let expected = [
            ("handoff_committed", "handoff-call"),
            ("hitl_approval_requested", "Approve write"),
            ("hitl_approval_decision", "Narrow the path"),
        ];
        for (entry, (expected_type, expected_text)) in entries.iter().zip(expected) {
            assert_eq!(entry_type(entry), expected_type);
            assert!(entry_searchable_text(entry).contains(expected_text));
        }
    }
}
