//! Identity-only selection shared by canonical controls and observer refetch.

use harnx_core::session::SessionLogEntry;

#[derive(Clone, Copy)]
pub(crate) enum RoundBoundary {
    Calls,
    Results,
    Reset,
    None,
}

pub(crate) trait InteractionEntry {
    fn seq(&self) -> u64;
    fn boundary(&self) -> RoundBoundary;
    fn ready(&self) -> Option<(u64, &[String])>;
    fn response(&self) -> Option<&str>;
    fn request(&self) -> Option<(u64, &str)>;
}

impl InteractionEntry for (u64, SessionLogEntry) {
    fn seq(&self) -> u64 {
        self.0
    }
    fn boundary(&self) -> RoundBoundary {
        match self.1 {
            SessionLogEntry::ToolCalls { .. } => RoundBoundary::Calls,
            SessionLogEntry::ToolResults { .. } => RoundBoundary::Results,
            SessionLogEntry::Cancel { .. } | SessionLogEntry::Clear => RoundBoundary::Reset,
            _ => RoundBoundary::None,
        }
    }
    fn ready(&self) -> Option<(u64, &[String])> {
        match &self.1 {
            SessionLogEntry::SuspensionReady {
                tool_round_seq,
                pending,
                ..
            } => Some((*tool_round_seq, pending)),
            _ => None,
        }
    }
    fn response(&self) -> Option<&str> {
        match &self.1 {
            SessionLogEntry::InteractionResponse { interaction_id, .. } => Some(interaction_id),
            _ => None,
        }
    }
    fn request(&self) -> Option<(u64, &str)> {
        match &self.1 {
            SessionLogEntry::InteractionRequested {
                tool_round_seq,
                interaction_id,
                ..
            } => Some((*tool_round_seq, interaction_id)),
            _ => None,
        }
    }
}

pub(crate) fn open_rounds<T: InteractionEntry>(entries: &[T]) -> Vec<u64> {
    let mut open = Vec::new();
    let mut current = None;
    for entry in entries {
        match entry.boundary() {
            RoundBoundary::Calls => {
                if let Some(prev) = current.replace(entry.seq()) {
                    open.push(prev);
                }
            }
            RoundBoundary::Results => current = None,
            RoundBoundary::Reset => {
                open.clear();
                current = None;
            }
            RoundBoundary::None => {}
        }
    }
    open.extend(current);
    open
}

pub(crate) fn round_range<T: InteractionEntry>(entries: &[T], seq: u64) -> std::ops::Range<usize> {
    // Preserve canonical sequence-based selection even for nonmonotonic edited
    // logical order; changing it here would change existing interaction readers.
    let start = entries.partition_point(|entry| entry.seq() <= seq);
    let end = entries[start..]
        .iter()
        .position(|entry| !matches!(entry.boundary(), RoundBoundary::None))
        .map_or(entries.len(), |offset| start + offset);
    start..end
}

pub(crate) fn pending_indices<T: InteractionEntry>(entries: &[T]) -> Vec<usize> {
    let mut pending = Vec::new();
    for round in open_rounds(entries) {
        let range = round_range(entries, round);
        let rows = &entries[range.clone()];
        let Some(manifest) = rows.iter().rev().find_map(|entry| {
            entry
                .ready()
                .filter(|(seq, _)| *seq == round)
                .map(|(_, pending)| pending)
        }) else {
            continue;
        };
        for id in manifest {
            if rows.iter().any(|entry| entry.response() == Some(id)) {
                continue;
            }
            if let Some(index) = rows
                .iter()
                .position(|entry| entry.request() == Some((round, id)))
            {
                pending.push(range.start + index);
            }
        }
    }
    pending
}
