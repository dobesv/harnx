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
    // qual:api -- metadata-only query for subsequent serve observer migrations.
    pub fn pending_prompt_sequence(&self) -> Option<u64> {
        let seq = self.latest_prompt_sequence()?;
        let covered = turn_metadata::covering_terminal(self.effective(), seq).is_some()
            || self.raw().iter().any(|entry| matches!(entry.kind, EntryKind::TurnEnd { through_seq, .. } if through_seq >= seq));
        (!covered).then_some(seq)
    }

    /// Physical terminal receipt, not its through_seq coverage or newest tail.
    // qual:api -- metadata-only query for subsequent serve observer migrations.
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
    // qual:api -- metadata-only query for subsequent serve observer migrations.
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
    // qual:api -- metadata-only query for subsequent serve observer migrations.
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
