//! Row IDs for materialized history that every read of the same log repeats.

use crate::ag_ui_sync::wire_message_id;
use harnx_core::{
    message::{Message, MessageContent},
    runtime_note::is_runtime_note_message_id,
    session::SessionLogEntry,
};
use harnx_runtime::observer_replay::GeneratedIds;
use std::collections::{HashMap, HashSet};

/// Derives IDs from a message's place in the log: its sequence, and its
/// position among the messages sharing that sequence, which edit replacements
/// do. Neither depends on where the read window starts or on later appends.
pub(crate) struct StableIds {
    /// Runtime-note IDs the log itself holds. `None` when the messages didn't
    /// come from a replay, so every ID they carry is their own.
    logged_notes: Option<HashSet<String>>,
    occurrences: HashMap<usize, usize>,
}

impl StableIds {
    /// For messages replayed from `entries`.
    pub(crate) fn for_replay(entries: &[(u64, SessionLogEntry)]) -> Self {
        let logged_notes = entries
            .iter()
            .filter_map(|(_, entry)| match entry {
                SessionLogEntry::Message { id: Some(id), .. } if is_runtime_note_message_id(id) => {
                    Some(id.clone())
                }
                _ => None,
            })
            .collect();
        Self {
            logged_notes: Some(logged_notes),
            occurrences: HashMap::new(),
        }
    }

    /// For messages held in memory rather than replayed.
    pub(crate) fn for_messages() -> Self {
        Self {
            logged_notes: None,
            occurrences: HashMap::new(),
        }
    }

    /// The IDs to use for whatever `message` doesn't persist. An ID replay
    /// made up is replaced in place; a missing one stays missing. Call once
    /// per message, in transcript order.
    pub(crate) fn assign(&mut self, message: &mut Message) -> GeneratedIds {
        let seq = message.log_seq.unwrap_or(0);
        let occurrence = self.occurrences.entry(seq).or_default();
        let derived = format!("history:{seq}:{occurrence}");
        *occurrence += 1;
        if self.is_made_up(message) {
            message.id = Some(derived.clone());
        }
        let row = wire_message_id(message.id.as_deref().unwrap_or(&derived));
        let results = match &message.content {
            MessageContent::ToolCalls(calls) => calls.tool_results.len(),
            _ => 0,
        };
        GeneratedIds {
            runtime_note: derived.clone(),
            message: derived,
            tool_results: (1..=results)
                .map(|index| format!("history-result:{row}:{index}"))
                .collect(),
        }
    }

    /// Replay gives a tool round with no results, and a note it writes for a
    /// cancel or sub-agent entry, a new random ID each time. The log never
    /// holds an ID for a tool round, but compaction logs kept notes with theirs.
    fn is_made_up(&self, message: &Message) -> bool {
        let (Some(logged_notes), Some(id)) = (&self.logged_notes, message.id.as_deref()) else {
            return false;
        };
        matches!(message.content, MessageContent::ToolCalls(_))
            || (is_runtime_note_message_id(id) && !logged_notes.contains(id))
    }
}
