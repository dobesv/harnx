//! Descriptors contain classifications and identities, never transcript bodies.

use chrono::{DateTime, Utc};
use harnx_core::{
    message::MessageRole,
    session::{CompactOutcome, SessionLogEntry},
    transcript_view::ViewEntry,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntrySource {
    Raw(u64),
    Replacement {
        edit_seq: u64,
        ordinal: usize,
    },
    /// Existing snapshot replay executes a second mutation pass over default_view.
    NestedReplacement {
        edit_seq: u64,
        outer_ordinal: usize,
        inner_ordinal: usize,
    },
}

impl EntrySource {
    pub fn sequence(self) -> u64 {
        match self {
            Self::Raw(seq)
            | Self::Replacement { edit_seq: seq, .. }
            | Self::NestedReplacement { edit_seq: seq, .. } => seq,
        }
    }
}

/// Identity/control metadata only. Large control details are refetched through
/// `EntrySource`, just like text, arguments, results and replacement documents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EntryKind {
    Message {
        id: Option<String>,
        role: MessageRole,
        is_context: bool,
        has_cid_attachments: bool,
    },
    ToolCalls {
        call_ids: Vec<Option<String>>,
    },
    ToolResults {
        result_ids: Vec<Option<String>>,
        has_surfaces: bool,
        has_handoff: bool,
    },
    ToolCallCompleted {
        tool_round_seq: u64,
    },
    InteractionRequested {
        tool_round_seq: u64,
        interaction_id: String,
    },
    SuspensionReady {
        tool_round_seq: u64,
        pending: Vec<String>,
    },
    InteractionResponse {
        interaction_id: String,
    },
    SurfaceAction,
    DataUrls,
    Compress,
    Clear,
    EditEntries {
        from: usize,
        to: usize,
    },
    Rewind {
        after_seq: usize,
    },
    Error,
    Cancel,
    TurnEnd {
        through_seq: u64,
        has_usage: bool,
    },
    SubAgentStarted,
    HandoffCommitted,
    HitlApprovalRequested {
        tool_call_id: String,
    },
    HitlApprovalDecision {
        tool_call_id: String,
    },
    CompactRequest {
        compaction_id: String,
    },
    CompactResult {
        compaction_id: String,
        is_compacted: bool,
    },
    AdmissionClosed {
        invocation_id: String,
        prompt_id: String,
        closure_id: String,
        expected_predecessor: u64,
    },
    Unknown,
}

/// Minted from pinned cut identity and source coordinates, never payload
/// text. Re-reading an edit while computing ancestry yields the same identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedIds {
    /// Raw synthetic message identity (also bases ID-less pending tool calls).
    pub message: String,
    pub runtime_note: String,
    /// Result-row identities, also used for synthetic missing tool responses.
    pub tool_results: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryDescriptor {
    pub source: EntrySource,
    pub kind: EntryKind,
    pub timestamp: Option<DateTime<Utc>>,
    pub worker_written: bool,
    pub generated: GeneratedIds,
}

impl ViewEntry for EntryDescriptor {
    fn sequence(&self) -> u64 {
        self.source.sequence()
    }
    fn is_compaction(&self) -> bool {
        matches!(self.kind, EntryKind::Compress)
    }
    fn proves_zero_kept(&self) -> bool {
        matches!(
            self.kind,
            EntryKind::TurnEnd { .. }
                | EntryKind::CompactResult {
                    is_compacted: true,
                    ..
                }
        )
    }
}

impl EntryDescriptor {
    /// Web-only presentation provenance, independent of generated message IDs
    /// and the broader `is_context` admission/ordering classification.
    pub(super) fn is_display_runtime_note(
        &self,
        content: &harnx_core::message::MessageContent,
    ) -> bool {
        match &self.kind {
            EntryKind::Message { id, role, .. } => {
                harnx_core::runtime_note::is_display_runtime_note(id.as_deref(), role, content)
            }
            EntryKind::Cancel | EntryKind::SubAgentStarted => true,
            _ => false,
        }
    }

    pub(super) fn classify(source: EntrySource, entry: &SessionLogEntry, seed: &[u8]) -> Self {
        let kind = classify_kind(entry);
        let result_count = match &kind {
            EntryKind::ToolCalls { call_ids } => call_ids.len(),
            EntryKind::ToolResults { result_ids, .. } => result_ids.len(),
            _ => 0,
        };
        let message = generated_id(seed, source, 0);
        Self {
            source,
            kind,
            timestamp: entry.timestamp(),
            worker_written: entry.fence_token().is_some_and(|fence| fence > 0)
                || matches!(entry, SessionLogEntry::ToolResults { .. }),
            generated: GeneratedIds {
                runtime_note: format!("runtime-note-v1-{message}"),
                message,
                tool_results: (0..result_count)
                    .map(|index| generated_id(seed, source, index + 1))
                    .collect(),
            },
        }
    }
}

fn generated_id(seed: &[u8], source: EntrySource, slot: usize) -> String {
    let mut hash = Sha256::new();
    hash.update(seed);
    hash.update(source.sequence().to_le_bytes());
    match source {
        EntrySource::Raw(_) => hash.update([0]),
        EntrySource::Replacement { ordinal, .. } => {
            hash.update([1]);
            hash.update((ordinal as u64).to_le_bytes());
        }
        EntrySource::NestedReplacement {
            outer_ordinal,
            inner_ordinal,
            ..
        } => {
            hash.update([2]);
            hash.update((outer_ordinal as u64).to_le_bytes());
            hash.update((inner_ordinal as u64).to_le_bytes());
        }
    }
    hash.update((slot as u64).to_le_bytes());
    let digest = hash.finalize();
    const UUID_BYTES: usize = 16;
    let mut bytes = [0; UUID_BYTES];
    bytes.copy_from_slice(&digest[..UUID_BYTES]);
    uuid::Builder::from_random_bytes(bytes)
        .into_uuid()
        .to_string()
}

// qual:allow(complexity, max_function_lines=100) reason: "exhaustive metadata classification mirrors the durable enum; splitting it hides coverage of new variants"
pub(super) fn classify_kind(entry: &SessionLogEntry) -> EntryKind {
    use SessionLogEntry as E;
    match entry {
        E::Message {
            id, role, content, ..
        } => EntryKind::Message {
            id: id.clone(),
            role: *role,
            is_context: harnx_core::runtime_note::is_runtime_context_id(id.as_deref())
                || harnx_core::timing_identity::is_timing_notice(&content.to_text()),
            has_cid_attachments: matches!(content, harnx_core::message::MessageContent::Array(parts) if parts.iter().any(|part| matches!(part, harnx_core::message::MessageContentPart::ImageUrl { image_url } if image_url.url.starts_with(harnx_core::attachments::CID_PREFIX)))),
        },
        E::ToolCalls { calls, .. } => EntryKind::ToolCalls {
            call_ids: calls.iter().map(|call| call.id.clone()).collect(),
        },
        E::ToolResults {
            results,
            handoff_selection,
            ..
        } => EntryKind::ToolResults {
            result_ids: results.iter().map(|result| result.id.clone()).collect(),
            has_surfaces: results
                .iter()
                .any(|result| !result.user_surfaces.is_empty()),
            has_handoff: handoff_selection.is_some(),
        },
        E::DataUrls { .. } => EntryKind::DataUrls,
        E::Compress { .. } => EntryKind::Compress,
        E::Clear => EntryKind::Clear,
        E::ToolCallCompleted { tool_round_seq, .. } => EntryKind::ToolCallCompleted {
            tool_round_seq: *tool_round_seq,
        },
        E::InteractionRequested {
            tool_round_seq,
            interaction_id,
            ..
        } => EntryKind::InteractionRequested {
            tool_round_seq: *tool_round_seq,
            interaction_id: interaction_id.clone(),
        },
        E::SuspensionReady {
            tool_round_seq,
            pending,
            ..
        } => EntryKind::SuspensionReady {
            tool_round_seq: *tool_round_seq,
            pending: pending.clone(),
        },
        E::InteractionResponse { interaction_id, .. } => EntryKind::InteractionResponse {
            interaction_id: interaction_id.clone(),
        },
        E::SurfaceAction { .. } => EntryKind::SurfaceAction,
        E::EditEntries { from, to, .. } => EntryKind::EditEntries {
            from: *from,
            to: *to,
        },
        E::Rewind { after_seq } => EntryKind::Rewind {
            after_seq: *after_seq,
        },
        E::Error { .. } => EntryKind::Error,
        E::Cancel { .. } => EntryKind::Cancel,
        E::TurnEnd {
            through_seq, usage, ..
        } => EntryKind::TurnEnd {
            through_seq: *through_seq,
            has_usage: usage.is_some(),
        },
        E::SubAgentStarted { .. } => EntryKind::SubAgentStarted,
        E::HandoffCommitted { .. } => EntryKind::HandoffCommitted,
        E::HitlApprovalRequested { tool_call_id, .. } => EntryKind::HitlApprovalRequested {
            tool_call_id: tool_call_id.clone(),
        },
        E::HitlApprovalDecision { tool_call_id, .. } => EntryKind::HitlApprovalDecision {
            tool_call_id: tool_call_id.clone(),
        },
        E::CompactRequest { compaction_id, .. } => EntryKind::CompactRequest {
            compaction_id: compaction_id.clone(),
        },
        E::CompactResult {
            compaction_id,
            outcome,
            ..
        } => EntryKind::CompactResult {
            compaction_id: compaction_id.clone(),
            is_compacted: matches!(outcome, CompactOutcome::Compacted),
        },
        E::AdmissionClosed {
            invocation_id,
            prompt_id,
            closure_id,
            expected_predecessor,
        } => EntryKind::AdmissionClosed {
            invocation_id: invocation_id.clone(),
            prompt_id: prompt_id.clone(),
            closure_id: closure_id.clone(),
            expected_predecessor: *expected_predecessor,
        },
        E::Unknown => EntryKind::Unknown,
    }
}
