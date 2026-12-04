//! Payload-independent default-view and archive selection.

use crate::session::{CompactOutcome, SessionLogEntry};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

/// Only classifications used by canonical compaction selection. Implementations
/// may be lightweight descriptors; summaries are fetched only when rendered.
pub trait ViewEntry {
    fn sequence(&self) -> u64;
    fn is_compaction(&self) -> bool;
    fn proves_zero_kept(&self) -> bool;
}

impl ViewEntry for (u64, SessionLogEntry) {
    fn sequence(&self) -> u64 {
        self.0
    }
    fn is_compaction(&self) -> bool {
        matches!(self.1, SessionLogEntry::Compress { .. })
    }
    fn proves_zero_kept(&self) -> bool {
        matches!(
            self.1,
            SessionLogEntry::TurnEnd { .. }
                | SessionLogEntry::CompactResult {
                    outcome: CompactOutcome::Compacted,
                    ..
                }
        )
    }
}

/// Archive coordinates without the summary payload. Edited-only boundaries
/// never receive one of these markers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionLayout {
    pub compaction_seq: u64,
    pub from_seq: u64,
    pub to_seq: u64,
    pub kept_count: Option<usize>,
    pub earlier_compaction: Option<u64>,
}

pub fn validate_sequences<T: ViewEntry>(raw: &[T]) -> Result<()> {
    ensure!(
        !raw.first().is_some_and(|entry| entry.sequence() == 0)
            && raw
                .windows(2)
                .all(|pair| pair[0].sequence() < pair[1].sequence()),
        "session log sequences must be nonzero and strictly increasing"
    );
    Ok(())
}

/// The last effective Compress, without sorting physical sequences or applying
/// Clear early. Clear belongs to message replay, not default-view selection.
pub fn default_view_boundary<T: ViewEntry>(effective: &[T]) -> Option<usize> {
    effective.iter().rposition(ViewEntry::is_compaction)
}

pub fn raw_compaction_seq<T: ViewEntry>(raw: &[T], seq: u64) -> Option<u64> {
    let index = raw.binary_search_by_key(&seq, ViewEntry::sequence).ok()?;
    raw[index].is_compaction().then_some(seq)
}

/// `archived` must be canonical mutation resolution of the raw prefix strictly
/// before `compaction_seq`. Later edits must not rewrite archive ancestry.
pub fn compaction_layout<T: ViewEntry>(
    raw: &[T],
    archived: &[T],
    compaction_seq: u64,
) -> Result<CompactionLayout> {
    let index = raw
        .binary_search_by_key(&compaction_seq, ViewEntry::sequence)
        .map_err(|_| anyhow::anyhow!("unknown compaction sequence {compaction_seq}"))?;
    ensure!(
        raw[index].is_compaction(),
        "sequence {compaction_seq} is not a compaction"
    );
    let (from_seq, earlier_compaction) = archive_bounds(raw, archived, compaction_seq);
    Ok(CompactionLayout {
        compaction_seq,
        from_seq,
        to_seq: compaction_seq - 1,
        kept_count: super::kept_count::proven_count(compaction_seq, &raw[index + 1..]),
        earlier_compaction,
    })
}

fn archive_bounds<T: ViewEntry>(
    raw: &[T],
    archived: &[T],
    compaction_seq: u64,
) -> (u64, Option<u64>) {
    let Some(index) = default_view_boundary(archived) else {
        return (raw[0].sequence(), None);
    };
    if let Some(seq) = raw_compaction_seq(raw, archived[index].sequence()) {
        return (seq + 1, Some(seq));
    }
    let from = archived[index + 1..].iter().map(ViewEntry::sequence).min();
    (from.unwrap_or(compaction_seq), None)
}
