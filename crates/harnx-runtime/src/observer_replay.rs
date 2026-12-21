//! Fixed-cut, payload-light canonical replay plans.
//!
//! Discovery retains source coordinates and identity/control metadata only.
//! Payloads stay in JetStream and are resolved through a one-record cache. Raw
//! physical order and effective logical order remain separate. Memory is O(rows
//! and identity bytes), plus a bounded read window and the largest record/edit;
//! this is not a constant-memory index or a replacement for worker Session replay.

mod advance;
mod controls;
mod descriptor;
mod projection;

pub(crate) use projection::mutation_pass;
mod queries;
mod reader;
pub mod resources;
pub use advance::{advanced, log_advance_fallback, FrontierMovedBack, RetainedEntriesChanged};
pub use descriptor::{EntryDescriptor, EntryKind, EntrySource, GeneratedIds};
pub use projection::{MessageGroup, ProjectedGroup, ProjectionPlan};
pub use reader::SourceReader;

use crate::nats_session_log::{ObservedLog, ObserverCursor, ObserverCut, ObserverIdentityLost};
use anyhow::{ensure, Context, Result};
use harnx_core::{
    session::{ContextTokens, SessionLogEntry},
    session_reconstruct::apply_log_mutation,
    transcript_view::{
        archive_bounds, compaction_layout_from_bounds, default_view_boundary, raw_compaction_seq,
        validate_sequences, ArchiveBounds, CompactionLayout, ViewEntry,
    },
};
use serde::Serialize;
use std::sync::atomic::{AtomicUsize, Ordering};

static SCANS: AtomicUsize = AtomicUsize::new(0);

/// How many replay scans this process has started, full or incremental.
/// Tests take the difference across one operation to count the log passes it
/// made; the count is process-wide, so concurrent work in the same process
/// shows up too.
// qual:test_helper
#[doc(hidden)]
pub fn replay_scan_count() -> usize {
    SCANS.load(Ordering::Relaxed)
}

static FULL_SCANS: AtomicUsize = AtomicUsize::new(0);

/// How many of [`replay_scan_count`]'s scans read the log from its start;
/// an advance past an earlier cut isn't one.
// qual:test_helper
#[doc(hidden)]
pub fn replay_full_scan_count() -> usize {
    FULL_SCANS.load(Ordering::Relaxed)
}

/// All retained plan data, excluding the payload-free broker/cut handle.
/// Serialization makes the resource boundary inspectable without exposing an
/// alternate transcript representation on the wire.
#[derive(Clone, Debug, Serialize)]
pub struct ReplayMetadata {
    pub raw: Vec<EntryDescriptor>,
    pub effective: Vec<EntryDescriptor>,
    pub default_view_start: usize,
    pub compaction: Option<CompactionLayout>,
    /// One entry per raw `Compress`, in sequence order, recorded when the scan
    /// reaches it. Lets `advance` lay out the default view without reading the
    /// pre-compaction archive again; three integers per compaction.
    pub archives: Vec<ArchiveBounds>,
    pub context_tokens: Option<ContextTokens>,
    pub attention_sequence: u64,
    pub has_raw_unknown: bool,
}

#[derive(Clone)]
pub struct ReplayPlan {
    cut: ObserverCut,
    metadata: ReplayMetadata,
    seed: Vec<u8>,
}

impl ReplayPlan {
    /// Discover a fixed cut. Unknown classifications remain visible so the
    /// serve loader can repair raw unread-attention before reconstruction fails.
    /// Call `validate_canonical` before projecting canonical NATS output.
    pub async fn discover(cut: ObserverCut) -> Result<Self> {
        let mut plan = Box::pin(Self::scan(cut)).await?;
        plan.resolve_layout()?;
        Ok(plan)
    }

    /// Successful raw coverage is useful to observer controls and attention
    /// repair even when later transcript layout or projection is invalid.
    pub async fn scan(cut: ObserverCut) -> Result<Self> {
        let seed = id_seed(&cut)?;
        let metadata = scan(&cut, cut.upper_sequence(), &seed).await?;
        validate_sequences(&metadata.raw)?;
        // Each page was checked after it was read. A cut with no entries
        // has no page, so it is checked here.
        if cut.upper_sequence() == 0 {
            cut.validate().await?;
        }
        Ok(Self {
            cut,
            metadata,
            seed,
        })
    }

    /// Lay out the default view from what the scan recorded. Reads nothing,
    /// so it adds no identity check to the scan's.
    pub fn resolve_layout(&mut self) -> Result<()> {
        resolve_compaction(&mut self.metadata)
    }

    /// Advance an observer through bounded durable windows, retaining metadata
    /// only. Reads only rows after the previous cut: archive bounds recorded by
    /// earlier scans are reused, so polling a compacted session never rereads
    /// its archive. Failed reads leave the prior plan and scan frontier untouched.
    pub async fn advance(&mut self, cut: ObserverCut) -> Result<()> {
        self.metadata = Box::pin(self.advanced_metadata(&cut)).await?;
        self.cut = cut;
        Ok(())
    }

    /// This plan's metadata carried through `cut`, reading only the rows
    /// after this plan's cut. Copies the metadata once, after the checks
    /// that can refuse the advance without reading the log.
    async fn advanced_metadata(&self, cut: &ObserverCut) -> Result<ReplayMetadata> {
        self.cut.validate().await?;
        let old = self.cut.identity();
        let new = cut.identity();
        ensure!(old.admits(new), ObserverIdentityLost::SessionChanged);
        ensure!(
            cut.upper_sequence() >= self.cut.upper_sequence(),
            FrontierMovedBack
        );
        let mut metadata = scan_from(
            cut,
            cut.upper_sequence(),
            &self.seed,
            self.metadata.clone(),
            ObserverCursor::after_cut(&self.cut),
        )
        .await?;
        // Each page scanned was checked after it was read, and the check of
        // this plan's cut covers a log it already pinned. A log first pinned
        // by `cut` with no page to read has had neither.
        if cut.upper_sequence() == self.cut.upper_sequence() && old.log != new.log {
            cut.validate().await?;
        }
        resolve_compaction(&mut metadata)?;
        Ok(metadata)
    }

    /// Mint generated IDs from the current cut, as a full scan of it would.
    /// `advance` keeps the first cut's IDs so a follower's stay stable; a
    /// caller whose output must match a fresh load of the same cut reseeds.
    /// Reads nothing.
    pub fn reseed(&mut self) -> Result<()> {
        let seed = id_seed(&self.cut)?;
        if seed != self.seed {
            for descriptor in self
                .metadata
                .raw
                .iter_mut()
                .chain(self.metadata.effective.iter_mut())
            {
                descriptor.reseed(&seed);
            }
            self.seed = seed;
        }
        Ok(())
    }

    pub fn cut(&self) -> &ObserverCut {
        &self.cut
    }
    pub fn metadata(&self) -> &ReplayMetadata {
        &self.metadata
    }
    pub fn raw(&self) -> &[EntryDescriptor] {
        &self.metadata.raw
    }
    pub fn effective(&self) -> &[EntryDescriptor] {
        &self.metadata.effective
    }
    pub fn default_view(&self) -> &[EntryDescriptor] {
        &self.metadata.effective[self.metadata.default_view_start..]
    }
    pub fn reader(&self) -> SourceReader {
        SourceReader::new(self.cut.clone())
    }

    pub fn validate_canonical(&self) -> Result<()> {
        let has_raw_unknown = self.metadata.has_raw_unknown;
        ensure!(
            !has_raw_unknown,
            "unsupported or legacy entry found in canonical NATS transcript '{}'",
            self.cut.identity().storage_key
        );
        Ok(())
    }
}

async fn scan(cut: &ObserverCut, end: u64, seed: &[u8]) -> Result<ReplayMetadata> {
    FULL_SCANS.fetch_add(1, Ordering::Relaxed);
    let metadata = ReplayMetadata {
        raw: Vec::new(),
        effective: Vec::new(),
        default_view_start: 0,
        compaction: None,
        archives: Vec::new(),
        context_tokens: None,
        attention_sequence: 0,
        has_raw_unknown: false,
    };
    scan_from(cut, end, seed, metadata, ObserverCursor::default()).await
}

async fn scan_from(
    cut: &ObserverCut,
    end: u64,
    seed: &[u8],
    mut metadata: ReplayMetadata,
    mut cursor: ObserverCursor,
) -> Result<ReplayMetadata> {
    SCANS.fetch_add(1, Ordering::Relaxed);
    let mut effective: Vec<(usize, EntryDescriptor)> = std::mem::take(&mut metadata.effective)
        .into_iter()
        .map(|descriptor| (descriptor.source.sequence() as usize, descriptor))
        .collect();
    while cursor.scanned_through() < end {
        let before = cursor.scanned_through();
        let window = Box::pin(cursor.read_next(cut)).await?;
        for (seq, entry) in window.entries {
            if seq > end {
                break;
            }
            let physical = usize::try_from(seq)
                .with_context(|| format!("JetStream seq {seq} does not fit into usize"))?;
            let raw = EntryDescriptor::classify(EntrySource::Raw(seq), &entry, seed);
            if raw.is_compaction() {
                record_archive(&mut metadata, &effective, seq);
            }
            observe_raw(&mut metadata, seq, &entry);
            apply_log_mutation(
                &mut effective,
                physical,
                &entry,
                &cut.identity().storage_key,
                |ordinal, replacement| {
                    ordinal.map_or_else(
                        || raw.clone(),
                        |ordinal| {
                            EntryDescriptor::classify(
                                EntrySource::Replacement {
                                    edit_seq: seq,
                                    ordinal,
                                },
                                replacement,
                                seed,
                            )
                        },
                    )
                },
            );
            metadata.raw.push(raw);
        }
        ensure!(
            cursor.scanned_through() > before,
            "Observer discovery made no progress through fixed cut"
        );
        tokio::task::yield_now().await;
    }
    metadata.effective = effective
        .into_iter()
        .map(|(_, descriptor)| descriptor)
        .collect();
    Ok(metadata)
}

/// `effective` and `metadata.raw` hold exactly the prefix before the marker at
/// `seq`, which is what its archive resolves.
fn record_archive(metadata: &mut ReplayMetadata, effective: &[(usize, EntryDescriptor)], seq: u64) {
    let bounds = archive_bounds(
        &metadata.raw,
        effective.iter().map(|(_, descriptor)| descriptor),
        seq,
    );
    metadata.archives.push(bounds);
}

fn observe_raw(metadata: &mut ReplayMetadata, seq: u64, entry: &SessionLogEntry) {
    match entry {
        SessionLogEntry::TurnEnd {
            through_seq,
            context_tokens,
            ..
        } => {
            metadata.context_tokens = context_tokens.clone();
            if *through_seq > 0 {
                metadata.attention_sequence = seq;
            }
        }
        SessionLogEntry::Compress { .. }
        | SessionLogEntry::Clear
        | SessionLogEntry::EditEntries { .. }
        | SessionLogEntry::Rewind { .. } => metadata.context_tokens = None,
        SessionLogEntry::HitlApprovalRequested { .. } => metadata.attention_sequence = seq,
        SessionLogEntry::Unknown => metadata.has_raw_unknown = true,
        _ => {}
    }
}

fn id_seed(cut: &ObserverCut) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let identity = cut.identity();
    let coordinates = serde_json::to_vec(&(
        &identity.storage_key,
        identity.metadata_created_at,
        identity.log.as_ref().map(ObservedLog::seed),
        cut.upper_sequence(),
    ))?;
    Ok(Sha256::digest(coordinates).to_vec())
}

/// In-memory only: the boundary's archive bounds were recorded during scan.
fn resolve_compaction(metadata: &mut ReplayMetadata) -> Result<()> {
    metadata.compaction = None;
    validate_sequences(&metadata.raw)?;
    let boundary = default_view_boundary(&metadata.effective);
    metadata.default_view_start = boundary.map_or(0, |index| index + 1);
    let raw_boundary = boundary.and_then(|index| {
        raw_compaction_seq(&metadata.raw, metadata.effective[index].source.sequence())
    });
    if let Some(seq) = raw_boundary {
        let bounds = metadata
            .archives
            .binary_search_by_key(&seq, |bounds| bounds.compaction_seq)
            .map(|index| metadata.archives[index])
            .map_err(|_| anyhow::anyhow!("Observer archive bounds missing for compaction {seq}"))?;
        metadata.compaction = Some(compaction_layout_from_bounds(&metadata.raw, bounds)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
