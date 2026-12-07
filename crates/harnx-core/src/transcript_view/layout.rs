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

/// Archive start and ancestry for one raw compaction. Both depend only on the
/// raw prefix strictly before `compaction_seq`, so a forward scan can record
/// them once when it reaches the marker instead of resolving the prefix again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveBounds {
    pub compaction_seq: u64,
    pub from_seq: u64,
    pub earlier_compaction: Option<u64>,
}

/// `archived` must be canonical mutation resolution of the raw prefix strictly
/// before `compaction_seq`. Later edits must not rewrite archive ancestry.
pub fn compaction_layout<T: ViewEntry>(
    raw: &[T],
    archived: &[T],
    compaction_seq: u64,
) -> Result<CompactionLayout> {
    compaction_layout_from_bounds(raw, archive_bounds(raw, archived, compaction_seq))
}

/// Layout from bounds recorded by [`archive_bounds`]. Only `kept_count` reads
/// rows after the marker, so it is recomputed as the log grows.
pub fn compaction_layout_from_bounds<T: ViewEntry>(
    raw: &[T],
    bounds: ArchiveBounds,
) -> Result<CompactionLayout> {
    let compaction_seq = bounds.compaction_seq;
    let index = raw
        .binary_search_by_key(&compaction_seq, ViewEntry::sequence)
        .map_err(|_| anyhow::anyhow!("unknown compaction sequence {compaction_seq}"))?;
    ensure!(
        raw[index].is_compaction(),
        "sequence {compaction_seq} is not a compaction"
    );
    Ok(CompactionLayout {
        compaction_seq,
        from_seq: bounds.from_seq,
        to_seq: compaction_seq - 1,
        kept_count: super::kept_count::proven_count(compaction_seq, &raw[index + 1..]),
        earlier_compaction: bounds.earlier_compaction,
    })
}

/// `raw` needs to cover at least the prefix before `compaction_seq`; `archived`
/// is that prefix's effective order. Single forward pass over `archived`, so
/// callers can feed it from scan state without collecting a slice.
pub fn archive_bounds<'a, R: ViewEntry, A: ViewEntry + 'a>(
    raw: &[R],
    archived: impl IntoIterator<Item = &'a A>,
    compaction_seq: u64,
) -> ArchiveBounds {
    // Last effective compaction and the smallest sequence that follows it.
    let mut boundary = None;
    let mut after_min: Option<u64> = None;
    for entry in archived {
        if entry.is_compaction() {
            boundary = Some(entry.sequence());
            after_min = None;
        } else {
            let seq = entry.sequence();
            after_min = Some(after_min.map_or(seq, |min| min.min(seq)));
        }
    }
    let (from_seq, earlier_compaction) = match boundary {
        None => (
            raw.first().map_or(compaction_seq, ViewEntry::sequence),
            None,
        ),
        Some(seq) => match raw_compaction_seq(raw, seq) {
            Some(seq) => (seq + 1, Some(seq)),
            None => (after_min.unwrap_or(compaction_seq), None),
        },
    };
    ArchiveBounds {
        compaction_seq,
        from_seq,
        earlier_compaction,
    }
}
