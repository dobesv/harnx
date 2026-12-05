//! Payload-independent prompt identity and durable terminal selection.

use crate::session::SessionLogEntry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalKind {
    Finished { through_seq: u64 },
    Error,
    Cancel,
}

pub struct PromptIdentity<'a> {
    pub id: Option<&'a str>,
    pub is_user: bool,
    pub is_context: bool,
}

pub trait TurnEntry {
    fn sequence(&self) -> u64;
    fn prompt_identity(&self) -> Option<PromptIdentity<'_>>;
    fn terminal_kind(&self) -> Option<TerminalKind>;
}

impl TurnEntry for (u64, SessionLogEntry) {
    fn sequence(&self) -> u64 {
        self.0
    }
    fn prompt_identity(&self) -> Option<PromptIdentity<'_>> {
        let SessionLogEntry::Message {
            id, role, content, ..
        } = &self.1
        else {
            return None;
        };
        Some(PromptIdentity {
            id: id.as_deref(),
            is_user: role.is_user(),
            is_context: crate::runtime_note::is_runtime_context_id(id.as_deref())
                || crate::timing_identity::is_timing_notice(&content.to_text()),
        })
    }
    fn terminal_kind(&self) -> Option<TerminalKind> {
        match self.1 {
            SessionLogEntry::TurnEnd { through_seq, .. } => {
                Some(TerminalKind::Finished { through_seq })
            }
            SessionLogEntry::Error { .. } => Some(TerminalKind::Error),
            SessionLogEntry::Cancel { .. } => Some(TerminalKind::Cancel),
            _ => None,
        }
    }
}

/// First effective occurrence of a persisted ID wins, even when that first
/// occurrence is not user-role. ID-less messages never deduplicate.
pub fn latest_prompt<T: TurnEntry>(entries: &[T]) -> Option<u64> {
    let mut seen = std::collections::HashSet::new();
    let mut latest = None;
    for entry in entries {
        let Some(identity) = entry.prompt_identity() else {
            continue;
        };
        if identity.is_context {
            continue;
        }
        let is_copy = identity.id.is_some_and(|id| !seen.insert(id));
        if identity.is_user && !is_copy {
            latest = Some(entry.sequence());
        }
    }
    latest
}

pub fn covering_terminal<T: TurnEntry>(entries: &[T], prompt_seq: u64) -> Option<&T> {
    entries.iter().find(|entry| match entry.terminal_kind() {
        Some(TerminalKind::Finished { through_seq }) => through_seq >= prompt_seq,
        Some(TerminalKind::Error | TerminalKind::Cancel) => entry.sequence() > prompt_seq,
        None => false,
    })
}

/// Classifications needed to ask whether replay still owes queued input or a
/// resumable tool round, without constructing its message bodies.
pub trait ExecutionEntry: TurnEntry {
    fn is_assistant_message(&self) -> bool;
    fn is_tool_calls(&self) -> bool;
}

impl ExecutionEntry for (u64, SessionLogEntry) {
    fn is_assistant_message(&self) -> bool {
        matches!(&self.1, SessionLogEntry::Message { role, .. } if role.is_assistant())
    }
    fn is_tool_calls(&self) -> bool {
        matches!(self.1, SessionLogEntry::ToolCalls { .. })
    }
}

/// The payload-free part of `reconstruct_state_with_seq`: whether its result
/// has `next_turn_messages` or `resumable_ctx`. Input is already mutation-resolved.
/// Cancellation wind-up alone is deliberately not pending input.
pub fn has_pending_execution<T: ExecutionEntry>(effective: &[T]) -> bool {
    let split = effective
        .iter()
        .rposition(|row| {
            row.is_assistant_message() || row.terminal_kind() == Some(TerminalKind::Error)
        })
        .map_or(0, |index| index + 1);
    let mut seen = std::collections::HashSet::new();
    for id in effective[..split].iter().filter_map(|row| {
        row.prompt_identity()
            .filter(|identity| identity.is_user)
            .and_then(|identity| identity.id)
    }) {
        seen.insert(id);
    }
    let mut queued = false;
    let mut resumable = false;
    let mut interrupted = false;
    for row in &effective[split..] {
        if row.terminal_kind() == Some(TerminalKind::Cancel) {
            queued = false;
            resumable = false;
            interrupted = true;
            continue;
        }
        if row.is_tool_calls() && !interrupted {
            queued = false;
            resumable = true;
            continue;
        }
        if let Some(identity) = row
            .prompt_identity()
            .filter(|identity| identity.is_user && !identity.is_context)
        {
            queued |= identity.id.is_none_or(|id| seen.insert(id));
        }
    }
    queued || resumable
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{MessageContent, MessageRole};

    #[test]
    fn pending_execution_metadata_matches_reconstruction() {
        let user = |id: Option<&str>| SessionLogEntry::Message {
            id: id.map(str::to_owned),
            role: MessageRole::User,
            content: MessageContent::Text("input".into()),
            timestamp: None,
            fence_token: None,
        };
        let choices = [
            user(Some("same")),
            user(None),
            user(Some("runtime-note-v1-context")),
            SessionLogEntry::Message {
                id: None,
                role: MessageRole::Assistant,
                content: MessageContent::Text("answer".into()),
                timestamp: None,
                fence_token: Some(7),
            },
            SessionLogEntry::ToolCalls {
                text: "args".into(),
                thought: None,
                calls: vec![],
                timestamp: None,
                fence_token: Some(7),
            },
            SessionLogEntry::ToolResults {
                handoff_selection: None,
                results: vec![],
                timestamp: None,
            },
            SessionLogEntry::cancel_request("stop".into(), "test".into()),
            SessionLogEntry::Error {
                message: "failed".into(),
                fence_token: 7,
                timestamp: None,
            },
            SessionLogEntry::Clear,
        ];
        for mut encoded in 0..choices.len().pow(5) {
            let mut entries = Vec::new();
            for seq in 1..=5 {
                entries.push((seq, choices[encoded % choices.len()].clone()));
                encoded /= choices.len();
            }
            let state = crate::session_reconstruct::reconstruct_state_from_nats(&entries);
            let pending = !state.next_turn_messages.is_empty() || state.resumable_ctx.is_some();
            assert_eq!(has_pending_execution(&entries), pending, "{entries:?}");
        }
    }
}
