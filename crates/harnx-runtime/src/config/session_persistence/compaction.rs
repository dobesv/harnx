use anyhow::{ensure, Result};
use harnx_core::runtime_note::is_executable_user_prompt;
use harnx_core::session::{Session, SessionLogEntry};
use std::collections::HashSet;

/// Durable history covered by the same read guard as the compaction plan.
#[derive(Clone)]
pub struct CompactionFence {
    pub(crate) expected_tail: u64,
    pub(crate) checked_through: u64,
    prompt_ids: HashSet<String>,
    legacy_prompt_sequences: HashSet<u64>,
}

impl CompactionFence {
    pub(crate) fn capture(session: &Session) -> Self {
        let mut fence = Self {
            expected_tail: session.next_seq() as u64,
            checked_through: session.compaction_checked_through as u64,
            prompt_ids: HashSet::new(),
            legacy_prompt_sequences: HashSet::new(),
        };
        for message in &session.messages {
            if !message.role.is_user() {
                continue;
            }
            if let Some(id) = &message.id {
                fence.prompt_ids.insert(id.clone());
            } else if let Some(seq) = message.log_seq {
                fence.legacy_prompt_sequences.insert(seq as u64);
            }
        }
        fence
    }

    /// The keep plan indexes the original window. A local transcript write
    /// can change that window before the plan is used.
    pub(crate) fn matches_session(&self, session: &Session) -> bool {
        self.expected_tail == session.next_seq() as u64
            && self.checked_through == session.compaction_checked_through as u64
    }

    /// Worker appends can jump over an outside writer. Reject an unseen prompt
    /// even when a subsequent worker append brought the snapshot tail up to date.
    pub(crate) fn validate_suffix(&self, entries: &[(u64, SessionLogEntry)]) -> Result<()> {
        let mut checked = self.checked_through;
        for (seq, entry) in entries {
            ensure!(
                *seq == checked.saturating_add(1) && *seq <= self.expected_tail,
                "session log changed while preparing compaction"
            );
            ensure!(
                self.covers(entry, *seq),
                "session snapshot missed a transcript change"
            );
            checked = *seq;
        }
        ensure!(
            checked == self.expected_tail,
            "session log changed while preparing compaction"
        );
        Ok(())
    }

    fn covers(&self, entry: &SessionLogEntry, seq: u64) -> bool {
        match entry {
            SessionLogEntry::Message {
                id, role, content, ..
            } if is_executable_user_prompt(id.as_deref(), role, content) => match id {
                Some(id) => self.prompt_ids.contains(id),
                None => self.legacy_prompt_sequences.contains(&seq),
            },
            SessionLogEntry::Clear
            | SessionLogEntry::Compress { .. }
            | SessionLogEntry::EditEntries { .. }
            | SessionLogEntry::Rewind { .. } => false,
            _ => true,
        }
    }
}
