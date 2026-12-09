//! Canonical interaction selection using identity metadata, not request payloads.

use super::{EntryDescriptor, EntryKind, EntrySource, ReplayPlan};
use crate::interactions::pending::selection::{self, InteractionEntry, RoundBoundary};

impl InteractionEntry for EntryDescriptor {
    fn seq(&self) -> u64 {
        self.source.sequence()
    }
    fn boundary(&self) -> RoundBoundary {
        match self.kind {
            EntryKind::ToolCalls { .. } => RoundBoundary::Calls,
            EntryKind::ToolResults { .. } => RoundBoundary::Results,
            EntryKind::Cancel | EntryKind::Clear => RoundBoundary::Reset,
            _ => RoundBoundary::None,
        }
    }
    fn ready(&self) -> Option<(u64, &[String])> {
        match &self.kind {
            EntryKind::SuspensionReady {
                tool_round_seq,
                pending,
            } => Some((*tool_round_seq, pending)),
            _ => None,
        }
    }
    fn response(&self) -> Option<&str> {
        match &self.kind {
            EntryKind::InteractionResponse { interaction_id } => Some(interaction_id),
            _ => None,
        }
    }
    fn request(&self) -> Option<(u64, &str)> {
        match &self.kind {
            EntryKind::InteractionRequested {
                tool_round_seq,
                interaction_id,
            } => Some((*tool_round_seq, interaction_id)),
            _ => None,
        }
    }
}

impl ReplayPlan {
    pub fn pending_interaction_sources(&self) -> Vec<EntrySource> {
        selection::pending_indices(self.effective())
            .into_iter()
            .map(|index| self.effective()[index].source)
            .collect()
    }
    pub fn has_raw_suspension_ready(&self) -> bool {
        self.raw()
            .iter()
            .any(|entry| matches!(entry.kind, EntryKind::SuspensionReady { .. }))
    }
}
