//! Fixed-cut, payload-light canonical replay plans.
//!
//! Discovery retains source coordinates and identity/control metadata only.
//! Payloads stay in JetStream and are resolved through a one-record cache. Raw
//! physical order and effective logical order remain separate. Memory is O(rows
//! and identity bytes), plus a bounded read window and the largest record/edit;
//! this is not a constant-memory index or a replacement for worker Session replay.

mod descriptor;
mod queries;
mod reader;
pub use descriptor::{EntryDescriptor, EntryKind, EntrySource, GeneratedIds};
pub use reader::SourceReader;

use crate::nats_session_log::{ObserverCursor, ObserverCut};
use anyhow::{ensure, Context, Result};
use harnx_core::{
    session::{ContextTokens, SessionLogEntry},
    session_reconstruct::apply_log_mutation,
    transcript_view::{
        compaction_layout, default_view_boundary, raw_compaction_seq, validate_sequences,
        CompactionLayout,
    },
};
use serde::Serialize;

/// All retained plan data, excluding the payload-free broker/cut handle.
/// Serialization makes the resource boundary inspectable without exposing an
/// alternate transcript representation on the wire.
#[derive(Clone, Debug, Serialize)]
pub struct ReplayMetadata {
    pub raw: Vec<EntryDescriptor>,
    pub effective: Vec<EntryDescriptor>,
    pub default_view_start: usize,
    pub compaction: Option<CompactionLayout>,
    pub context_tokens: Option<ContextTokens>,
    pub attention_sequence: u64,
    pub has_raw_unknown: bool,
}

#[derive(Clone)]
// qual:api -- fixed-cut replay handle consumed by later observer projection migrations.
pub struct ReplayPlan {
    cut: ObserverCut,
    metadata: ReplayMetadata,
}

impl ReplayPlan {
    /// Discover a fixed cut. Unknown classifications remain visible so the
    /// serve loader can repair raw unread-attention before reconstruction fails.
    /// Call `validate_canonical` before projecting canonical NATS output.
    pub async fn discover(cut: ObserverCut) -> Result<Self> {
        let seed = id_seed(&cut)?;
        let mut metadata = scan(&cut, cut.upper_sequence(), &seed).await?;
        validate_sequences(&metadata.raw)?;
        let boundary = default_view_boundary(&metadata.effective);
        metadata.default_view_start = boundary.map_or(0, |index| index + 1);
        let raw_boundary = boundary.and_then(|index| {
            raw_compaction_seq(&metadata.raw, metadata.effective[index].source.sequence())
        });
        if let Some(seq) = raw_boundary {
            // A second bounded pass resolves only this marker's original raw
            // prefix. Do not retain a full effective copy for every compaction.
            let archived = scan(&cut, seq - 1, &seed).await?;
            let prefix_len = metadata
                .raw
                .partition_point(|entry| entry.source.sequence() < seq);
            ensure!(
                archived.raw == metadata.raw[..prefix_len],
                "Observer referenced archive prefix changed during discovery"
            );
            metadata.compaction = Some(compaction_layout(&metadata.raw, &archived.effective, seq)?);
        }
        cut.validate().await?;
        Ok(Self { cut, metadata })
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

    // qual:api -- loader preflight after attention repair, before canonical projection.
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
    let mut metadata = ReplayMetadata {
        raw: Vec::new(),
        effective: Vec::new(),
        default_view_start: 0,
        compaction: None,
        context_tokens: None,
        attention_sequence: 0,
        has_raw_unknown: false,
    };
    let mut effective = Vec::new();
    let mut cursor = ObserverCursor::default();
    while cursor.scanned_through() < end {
        let before = cursor.scanned_through();
        let window = cursor.read_next(cut).await?;
        for (seq, entry) in window.entries {
            if seq > end {
                break;
            }
            let physical = usize::try_from(seq)
                .with_context(|| format!("JetStream seq {seq} does not fit into usize"))?;
            let raw = EntryDescriptor::classify(EntrySource::Raw(seq), &entry, seed);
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
        identity
            .stream_created_at
            .map(|created| created.to_string()),
        cut.upper_sequence(),
    ))?;
    Ok(Sha256::digest(coordinates).to_vec())
}
