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
