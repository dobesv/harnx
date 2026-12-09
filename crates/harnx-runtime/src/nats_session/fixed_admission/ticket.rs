use anyhow::{ensure, Result};
use harnx_core::runtime_note::is_reserved_message_id;
use harnx_core::session::SessionLogEntry;
use serde::{Deserialize, Serialize};

/// Persist this ticket in the frontend's authority before calling append or close.
/// Restoring it must preserve every field, especially the original predecessor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixedAdmissionTicket {
    storage_key: String,
    invocation_id: String,
    prompt_id: String,
    closure_id: String,
    expected_predecessor: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixedAdmissionOutcome {
    Pending,
    Admitted {
        prompt_sequence: u64,
    },
    Closed {
        closure_sequence: u64,
    },
    /// An unrelated entry won the original predecessor. The missing prompt
    /// cannot be appended later; closure does not append at the newer tail.
    Fenced {
        sequence: u64,
    },
}

impl FixedAdmissionTicket {
    /// Restore identities from durable frontend authority, never from a new tail.
    pub fn from_parts(
        storage_key: String,
        invocation_id: String,
        prompt_id: String,
        closure_id: String,
        expected_predecessor: u64,
    ) -> Result<Self> {
        let ticket = Self {
            storage_key,
            invocation_id,
            prompt_id,
            closure_id,
            expected_predecessor,
        };
        ticket.validate()?;
        Ok(ticket)
    }

    pub fn storage_key(&self) -> &str {
        &self.storage_key
    }
    pub fn invocation_id(&self) -> &str {
        &self.invocation_id
    }
    pub fn prompt_id(&self) -> &str {
        &self.prompt_id
    }
    pub fn closure_id(&self) -> &str {
        &self.closure_id
    }
    pub fn expected_predecessor(&self) -> u64 {
        self.expected_predecessor
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.storage_key.is_empty()
                && !self.prompt_id.is_empty()
                && !self.closure_id.is_empty(),
            "empty fixed admission identity"
        );
        ensure!(
            !self.invocation_id.is_empty()
                && self
                    .invocation_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "fixed invocation identity must be a KV-safe segment"
        );
        // Every entry point (prepare, restore, append, close, reserve) funnels
        // through validate. A prompt admitted under a reserved prefix would
        // be silently skipped by every executable-prompt check.
        ensure!(
            !is_reserved_message_id(&self.prompt_id),
            "fixed prompt id uses a reserved message-id prefix"
        );
        // The invocation id also reaches the transcript: A2A republish flows
        // it into `with_admission_id`, which appends the prompt under it, so a
        // reserved prefix would make the worker skip the row it admitted.
        ensure!(
            !is_reserved_message_id(&self.invocation_id),
            "fixed invocation id uses a reserved message-id prefix"
        );
        ensure!(
            self.expected_predecessor < u64::MAX,
            "fixed admission predecessor overflow"
        );
        Ok(())
    }

    pub(crate) fn outcome(
        &self,
        entries: &[(u64, SessionLogEntry)],
    ) -> Result<FixedAdmissionOutcome> {
        self.outcome_view(crate::nats_session_metadata::AdmissionView::Materialized(
            entries,
        ))
    }

    pub(crate) fn outcome_view(
        &self,
        view: crate::nats_session_metadata::AdmissionView<'_>,
    ) -> Result<FixedAdmissionOutcome> {
        use crate::nats_session_metadata::AdmissionKind;
        self.validate()?;
        let entries = view.raw();
        let successor = self.expected_predecessor + 1;
        if let Some(row) = entries
            .iter()
            .find(|row| matches!(row.kind, AdmissionKind::User(Some(id)) if id == self.prompt_id))
        {
            let seq = row.sequence;
            ensure!(
                seq == successor,
                "fixed prompt identity at wrong predecessor"
            );
            return Ok(FixedAdmissionOutcome::Admitted {
                prompt_sequence: seq,
            });
        }
        let Some(row) = entries.iter().find(|row| row.sequence == successor) else {
            let tail = entries.last().map_or(0, |row| row.sequence);
            ensure!(
                tail == self.expected_predecessor,
                "fixed admission log gap or predecessor unavailable"
            );
            return Ok(FixedAdmissionOutcome::Pending);
        };
        if let AdmissionKind::Closed {
            invocation: invocation_id,
            prompt: prompt_id,
            closure: closure_id,
            predecessor: expected_predecessor,
        } = row.kind
        {
            if invocation_id == self.invocation_id && prompt_id == self.prompt_id {
                ensure!(
                    closure_id == self.closure_id
                        && expected_predecessor == self.expected_predecessor,
                    "fixed admission closure identity mismatch"
                );
                return Ok(FixedAdmissionOutcome::Closed {
                    closure_sequence: row.sequence,
                });
            }
        }
        Ok(FixedAdmissionOutcome::Fenced {
            sequence: row.sequence,
        })
    }

    pub(super) fn close_entry(&self) -> SessionLogEntry {
        SessionLogEntry::AdmissionClosed {
            invocation_id: self.invocation_id.clone(),
            prompt_id: self.prompt_id.clone(),
            closure_id: self.closure_id.clone(),
            expected_predecessor: self.expected_predecessor,
        }
    }
}
