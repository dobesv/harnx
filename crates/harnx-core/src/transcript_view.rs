//! Compaction-aware transcript windows shared by frontend adapters.
//!
//! Pass a complete, ordered log from `NatsSessionLog::load_events_async`, not a
//! pre-filtered page. Mutation resolution uses the canonical session resolver.
//! Render `compaction` first, then `entries` using the existing message/tool
//! adapters. Entries retain physical sequences and control annotations; this
//! module doesn't convert them to model messages or change any UI behavior.
//!
//! Only raw `Compress` entries have browse-back markers. `Compress` rows inside
//! `EditEntries` replacements still cut the effective window, but share their
//! mutation's sequence, so no marker or ancestry link is synthesized for them.

use crate::compaction_summary::display_summary;
use crate::session::SessionLogEntry;
use crate::session_reconstruct::apply_log_mutations_nats;
mod layout;
use anyhow::{bail, ensure, Result};
pub use layout::{
    archive_bounds, compaction_layout, compaction_layout_from_bounds, default_view_boundary,
    raw_compaction_seq, validate_sequences, ArchiveBounds, CompactionLayout, ViewEntry,
};
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

mod kept_count;

/// A summary and the physical log range available through browse-back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionMarker {
    /// Pass this sequence to [`before_compaction`] to open this marker's archive.
    pub compaction_seq: u64,
    /// Display text with the exact trailing runtime recovery note removed.
    /// The unmodified text remains in the source `Compress.prompt` entry.
    pub summary: String,
    /// Inclusive archived range, excluding both this and the earlier marker.
    /// After an edited-only boundary, starts at the smallest remaining sequence.
    /// These are log bounds, not the bounds of C2's non-contiguous dropped set.
    /// `from_seq > to_seq` denotes an empty archive.
    pub from_seq: u64,
    pub to_seq: u64,
    /// Only `Some(0)` or `None` is produced today; nonzero retention is always
    /// unknown. Never use this to select rows or render a nonzero kept count.
    pub kept_count: Option<usize>,
    /// Follow this sequence with [`before_compaction`] to walk back again.
    pub earlier_compaction: Option<u64>,
}

impl CompactionMarker {
    /// Inclusive archived log bounds, or `None` when the archive is empty.
    pub fn archive_range(&self) -> Option<RangeInclusive<u64>> {
        (self.from_seq <= self.to_seq).then_some(self.from_seq..=self.to_seq)
    }
}

/// Render the optional marker followed by the effective entries in replay order.
///
/// A tool round remains separate `ToolCalls` and `ToolResults` entries. Cancel,
/// error, attachment and other control entries remain available to adapters.
/// The canonical resolver removes mutation records and non-transcript metadata
/// such as `TurnEnd`; their physical sequence numbers are not renumbered.
/// Edited rows share their mutation's sequence and can precede lower sequences
/// in replay order. Sequence-range filtering never reorders those rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranscriptView {
    pub compaction: Option<CompactionMarker>,
    pub entries: Vec<(u64, SessionLogEntry)>,
}

/// The latest marker, re-logged kept copies, then later activity. Without a
/// compaction, returns the plain effective transcript. Edited-only compaction
/// boundaries trim entries but have no marker. No content/ID-based deduplication
/// is performed: originals belong to the preceding window.
///
/// Input sequences must be nonzero and strictly increasing (as in the NATS
/// reader). The whole log is required to resolve mutations and archive links.
pub fn default_view(entries: &[(u64, SessionLogEntry)]) -> Result<TranscriptView> {
    validate_log(entries)?;
    build_view(entries)
}

/// The view immediately before the raw `Compress` at `compaction_seq`.
///
/// Later edits/rewinds cannot change this historical view. It includes the
/// previous marker, if any, plus that window's original messages, including
/// originals that were subsequently kept. Even a since-rewound compaction can
/// be addressed explicitly while it remains in the raw log.
///
/// `seq_range` is inclusive and filters the marker by its own sequence as well
/// as the entries. `None` returns the whole window. Bounds may fall in sequence
/// gaps; a disjoint range returns an empty page. Reversed bounds and unknown or
/// non-`Compress` sequences are errors. Marker archive bounds never change when
/// paging. Pages are entry-level: join pages before assembling tool rounds if a
/// range cuts between `ToolCalls` and `ToolResults`.
pub fn before_compaction(
    entries: &[(u64, SessionLogEntry)],
    compaction_seq: u64,
    seq_range: Option<RangeInclusive<u64>>,
) -> Result<TranscriptView> {
    validate_log(entries)?;
    let index = compaction_index(entries, compaction_seq)?;
    let view = build_view(&entries[..index])?;
    page_view(view, seq_range)
}

fn validate_log(entries: &[(u64, SessionLogEntry)]) -> Result<()> {
    validate_sequences(entries)
}

fn compaction_index(entries: &[(u64, SessionLogEntry)], seq: u64) -> Result<usize> {
    let Ok(index) = entries.binary_search_by_key(&seq, |(seq, _)| *seq) else {
        bail!("unknown compaction sequence {seq}");
    };
    ensure!(
        matches!(entries[index].1, SessionLogEntry::Compress { .. }),
        "sequence {seq} is not a compaction"
    );
    Ok(index)
}

fn build_view(raw: &[(u64, SessionLogEntry)]) -> Result<TranscriptView> {
    let effective = apply_log_mutations_nats(raw)?;
    let boundary = default_view_boundary(&effective);
    let compaction = boundary
        .and_then(|index| raw_compaction_seq(raw, effective[index].0))
        .map(|seq| build_marker(raw, seq))
        .transpose()?;
    let start = boundary.map_or(0, |index| index + 1);
    Ok(TranscriptView {
        compaction,
        entries: effective.into_iter().skip(start).collect(),
    })
}

fn build_marker(raw: &[(u64, SessionLogEntry)], compaction_seq: u64) -> Result<CompactionMarker> {
    let index = compaction_index(raw, compaction_seq)?;
    let SessionLogEntry::Compress { prompt } = &raw[index].1 else {
        unreachable!("compaction_index checked the entry type");
    };
    // Resolve this prefix separately: later edits must not change the marker's
    // archive bounds or its link to the view that existed before compaction.
    let archived = apply_log_mutations_nats(&raw[..index])?;
    let layout = compaction_layout(raw, &archived, compaction_seq)?;
    Ok(CompactionMarker {
        compaction_seq,
        summary: display_summary(prompt).to_owned(),
        from_seq: layout.from_seq,
        to_seq: layout.to_seq,
        kept_count: layout.kept_count,
        earlier_compaction: layout.earlier_compaction,
    })
}

fn page_view(
    mut view: TranscriptView,
    seq_range: Option<RangeInclusive<u64>>,
) -> Result<TranscriptView> {
    let Some(range) = seq_range else {
        return Ok(view);
    };
    ensure!(!range.is_empty(), "transcript sequence range is reversed");
    view.compaction = view
        .compaction
        .filter(|marker| range.contains(&marker.compaction_seq));
    view.entries.retain(|(seq, _)| range.contains(seq));
    Ok(view)
}

#[cfg(test)]
mod tests;
