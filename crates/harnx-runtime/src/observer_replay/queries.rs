//! Queries use metadata without fetching or reconstructing historical bodies.

use super::{EntryDescriptor, EntryKind, EntrySource, ReplayPlan};
use harnx_core::session_reconstruct::turn_metadata::{
    self, PromptIdentity, TerminalKind, TurnEntry,
};

impl TurnEntry for EntryDescriptor {
    fn sequence(&self) -> u64 {
        self.source.sequence()
    }
    fn prompt_identity(&self) -> Option<PromptIdentity<'_>> {
        let EntryKind::Message {
            id,
            role,
            is_context,
            ..
        } = &self.kind
        else {
            return None;
        };
        Some(PromptIdentity {
            id: id.as_deref(),
            is_user: role.is_user(),
            is_context: *is_context,
        })
    }
    fn terminal_kind(&self) -> Option<TerminalKind> {
        match self.kind {
            EntryKind::TurnEnd { through_seq, .. } => Some(TerminalKind::Finished { through_seq }),
            EntryKind::Error => Some(TerminalKind::Error),
            EntryKind::Cancel => Some(TerminalKind::Cancel),
            _ => None,
        }
    }
}

impl ReplayPlan {
    pub fn latest_prompt_sequence(&self) -> Option<u64> {
        turn_metadata::latest_prompt(self.effective())
    }

    /// Error/Cancel remain editable; raw TurnEnd coverage survives mutations.
    pub fn pending_prompt_sequence(&self) -> Option<u64> {
        let seq = self.latest_prompt_sequence()?;
        let covered = turn_metadata::covering_terminal(self.effective(), seq).is_some()
            || self.raw().iter().any(|entry| matches!(entry.kind, EntryKind::TurnEnd { through_seq, .. } if through_seq >= seq));
        (!covered).then_some(seq)
    }

    /// Physical terminal receipt, not its through_seq coverage or newest tail.
    pub fn raw_terminal_for_prompt(&self, seq: u64) -> Option<&EntryDescriptor> {
        turn_metadata::covering_terminal(self.raw(), seq)
    }

    /// All effective occurrences, in logical order, including compaction copies.
    /// Admission callers apply their existing first-ID-wins policy separately.
    // qual:api -- effective prompt membership without internal full-history RPCs.
    pub fn prompt_sources<'a>(
        &'a self,
        prompt_id: &'a str,
    ) -> impl Iterator<Item = EntrySource> + 'a {
        self.effective()
            .iter()
            .filter_map(move |entry| match &entry.kind {
                EntryKind::Message {
                    id: Some(id), role, ..
                } if role.is_user() && id == prompt_id => Some(entry.source),
                EntryKind::CompactRequest { compaction_id } if compaction_id == prompt_id => {
                    Some(entry.source)
                }
                _ => None,
            })
    }

    /// Only raw rows used by existing control hydration. Details are refetched
    /// at emission, not retained in a second JSON transcript inside this plan.
    // qual:test_helper — raw control classifier retained for differential fixtures.
    pub fn control_sources(&self) -> impl Iterator<Item = EntrySource> + '_ {
        self.raw()
            .iter()
            .filter(|entry| {
                matches!(
                    entry.kind,
                    EntryKind::ToolResults {
                        has_surfaces: true,
                        ..
                    } | EntryKind::SurfaceAction
                        | EntryKind::HandoffCommitted
                        | EntryKind::TurnEnd {
                            has_usage: true,
                            ..
                        }
                        | EntryKind::HitlApprovalRequested { .. }
                        | EntryKind::HitlApprovalDecision { .. }
                        | EntryKind::SuspensionReady { .. }
                )
            })
            .map(|entry| entry.source)
    }

    /// Existing raw legacy approval semantics: Cancel clears pending requests.
    pub fn pending_approval_sources(&self) -> Vec<EntrySource> {
        let mut pending = Vec::<(&str, EntrySource)>::new();
        for entry in self.raw() {
            match &entry.kind {
                EntryKind::HitlApprovalRequested { tool_call_id } => {
                    pending.push((tool_call_id, entry.source))
                }
                EntryKind::HitlApprovalDecision { tool_call_id } => {
                    if let Some(index) = pending.iter().rposition(|(id, _)| *id == tool_call_id) {
                        pending.remove(index);
                    }
                }
                EntryKind::Cancel => pending.clear(),
                _ => {}
            }
        }
        pending.into_iter().map(|(_, source)| source).collect()
    }
}

impl harnx_core::session_reconstruct::turn_metadata::ExecutionEntry for EntryDescriptor {
    fn is_assistant_message(&self) -> bool {
        matches!(&self.kind, EntryKind::Message { role, .. } if role.is_assistant())
    }
    fn is_tool_calls(&self) -> bool {
        matches!(self.kind, EntryKind::ToolCalls { .. })
    }
}

impl ReplayPlan {
    /// Only the activation decision from worker replay: interrupted orphan
    /// wind-up wins over a resumable round. No call arguments are needed.
    pub(crate) fn activation_state(&self) -> (Option<u64>, bool) {
        let rows = self.effective();
        let split = rows
            .iter()
            .rposition(|row| {
                matches!(&row.kind,
            EntryKind::Message { role, .. } if role.is_assistant())
                    || matches!(row.kind, EntryKind::Error)
            })
            .map_or(0, |index| index + 1);
        let mut open = Vec::<Vec<Option<&str>>>::new();
        let mut interrupted = None::<(u64, Vec<Vec<Option<&str>>>)>;
        let mut resumable = false;
        for row in &rows[split..] {
            match &row.kind {
                EntryKind::ToolCalls { call_ids } => {
                    open.push(call_ids.iter().map(|id| id.as_deref()).collect());
                    if interrupted.is_none() {
                        resumable = true;
                    }
                }
                EntryKind::ToolResults { result_ids, .. } => {
                    let answered: std::collections::HashSet<_> =
                        result_ids.iter().filter_map(|id| id.as_deref()).collect();
                    let close = |batches: &mut Vec<Vec<Option<&str>>>| {
                        for calls in batches.iter_mut() {
                            calls.retain(|id| !id.is_some_and(|id| answered.contains(id)));
                        }
                        batches.retain(|calls| !calls.is_empty());
                    };
                    close(&mut open);
                    if let Some((_, pending)) = &mut interrupted {
                        close(pending);
                    }
                }
                EntryKind::Cancel => {
                    let mut pending = interrupted.take().map_or_else(Vec::new, |(_, calls)| calls);
                    pending.append(&mut open);
                    interrupted = Some((row.source.sequence(), pending));
                    resumable = false;
                }
                _ => {}
            }
        }
        (
            interrupted.and_then(|(seq, calls)| (!calls.is_empty()).then_some(seq)),
            resumable,
        )
    }
}

impl ReplayPlan {
    /// Error classification for one watched prompt, never a later session turn.
    pub async fn terminal_error_for_prompt(&self, prompt: u64) -> anyhow::Result<Option<String>> {
        let Some(terminal) = self.raw_terminal_for_prompt(prompt) else {
            return Ok(None);
        };
        let end = terminal.source.sequence();
        let mut reader = self.reader();
        for row in self
            .raw()
            .iter()
            .rev()
            .filter(|row| row.source.sequence() > prompt && row.source.sequence() <= end)
        {
            if matches!(row.kind, EntryKind::Error | EntryKind::Cancel) {
                match reader.read_descriptor(row).await? {
                    harnx_core::session::SessionLogEntry::Error { message, .. } => {
                        return Ok(Some(message))
                    }
                    harnx_core::session::SessionLogEntry::Cancel {
                        requested_by: Some(reason),
                        ..
                    } if crate::parse_timeout_terminal(&reason).is_some() => {
                        return Ok(Some(reason))
                    }
                    _ => {}
                }
            }
        }
        Ok(None)
    }
}
