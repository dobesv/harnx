//! Derivation of pending interactions from durable session log.

pub(crate) mod selection;

use anyhow::Result;
use harnx_core::{
    interaction::InteractionRequest, session::SessionLogEntry,
    session_reconstruct::apply_log_mutations_nats,
};
use serde::{Deserialize, Serialize};

/// One pending interaction requiring user decision, derived from durable session log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingInteraction {
    pub request_seq: u64,
    pub tool_round_seq: u64,
    pub tool_call_id: String,
    pub interaction_id: String,
    pub request: InteractionRequest,
}

impl PendingInteraction {
    pub fn request(&self) -> &InteractionRequest {
        &self.request
    }

    pub fn summary(&self) -> &str {
        &self.request.summary
    }

    pub fn producer(&self) -> &str {
        &self.request.producer
    }
}

/// Derive all currently pending interactions from the session log.
///
/// Gated by the latest `SuspensionReady` in each open round. An interaction is only
/// visible when listed in that round's latest `SuspensionReady.pending`. Accepted
/// responses clear the interaction; round completion (`ToolResults`) or cancellation
/// clears the whole round.
pub fn derive_pending_interactions(
    entries: &[(u64, SessionLogEntry)],
) -> Result<Vec<PendingInteraction>> {
    let effective = apply_log_mutations_nats(entries)?;
    Ok(selection::pending_indices(&effective)
        .into_iter()
        .filter_map(|index| {
            let (seq, entry) = &effective[index];
            let SessionLogEntry::InteractionRequested {
                tool_round_seq,
                tool_call_id,
                interaction_id,
                ..
            } = entry
            else {
                return None;
            };
            Some(PendingInteraction {
                request_seq: *seq,
                tool_round_seq: *tool_round_seq,
                tool_call_id: tool_call_id.clone(),
                interaction_id: interaction_id.clone(),
                request: interaction_request_from_entry(entry)?,
            })
        })
        .collect())
}

/// Reconstruct an `InteractionRequest` from a log entry, if it is `InteractionRequested`.
pub fn interaction_request_from_entry(entry: &SessionLogEntry) -> Option<InteractionRequest> {
    match entry {
        SessionLogEntry::InteractionRequested {
            interaction_id,
            producer,
            step_path,
            key,
            kind,
            payload,
            summary,
            chain_version,
            ..
        } => Some(InteractionRequest {
            interaction_id: interaction_id.clone(),
            producer: producer.clone(),
            step_path: step_path.clone(),
            key: key.clone(),
            kind: kind.clone(),
            payload: payload.clone(),
            summary: summary.clone(),
            chain_version: chain_version.clone(),
        }),
        _ => None,
    }
}

pub(crate) fn open_rounds(entries: &[(u64, SessionLogEntry)]) -> Vec<u64> {
    selection::open_rounds(entries)
}

pub(crate) fn entries_for_round(
    entries: &[(u64, SessionLogEntry)],
    round_seq: u64,
) -> &[(u64, SessionLogEntry)] {
    &entries[selection::round_range(entries, round_seq)]
}

pub(crate) fn latest_suspension_ready(
    round_entries: &[(u64, SessionLogEntry)],
    round_seq: u64,
) -> Option<&[String]> {
    round_entries
        .iter()
        .rev()
        .find_map(|(_, entry)| match entry {
            SessionLogEntry::SuspensionReady {
                tool_round_seq,
                pending,
                ..
            } if *tool_round_seq == round_seq => Some(pending.as_slice()),
            _ => None,
        })
}

pub(crate) fn find_request_by_id(
    entries: &[(u64, SessionLogEntry)],
    interaction_id: &str,
) -> Option<PendingInteraction> {
    entries.iter().rev().find_map(|(seq, entry)| {
        if let SessionLogEntry::InteractionRequested {
            tool_round_seq,
            tool_call_id,
            interaction_id: id,
            ..
        } = entry
        {
            if id == interaction_id {
                let request = interaction_request_from_entry(entry)?;
                return Some(PendingInteraction {
                    request_seq: *seq,
                    tool_round_seq: *tool_round_seq,
                    tool_call_id: tool_call_id.clone(),
                    interaction_id: id.clone(),
                    request,
                });
            }
        }
        None
    })
}

pub(crate) fn round_is_terminal(entries: &[(u64, SessionLogEntry)], round_seq: u64) -> bool {
    entries.iter().any(|(seq, entry)| {
        *seq > round_seq
            && matches!(
                entry,
                SessionLogEntry::ToolResults { .. }
                    | SessionLogEntry::Cancel { .. }
                    | SessionLogEntry::Clear
                    | SessionLogEntry::TurnEnd { .. }
            )
    })
}

/// The answer recorded for this request, with its entry number.
pub(crate) fn existing_response(
    round_entries: &[(u64, SessionLogEntry)],
    interaction_id: &str,
    request_seq: u64,
) -> Option<(u64, harnx_core::interaction::InteractionResponse)> {
    round_entries.iter().find_map(|(seq, entry)| match entry {
        SessionLogEntry::InteractionResponse {
            interaction_id: id,
            request_seq: req_seq,
            response,
            ..
        } if id == interaction_id && *req_seq == request_seq => Some((*seq, response.clone())),
        _ => None,
    })
}
