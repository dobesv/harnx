//! Admission is separate from delivery epochs and editable conversation text.
//!
//! Origin (`External` vs `Inherited`) is supplied only by harness frontend adapters
//! or inherited runtime work — never inferred from message role, missing parent,
//! or transport. This distinction is central to nonrenewing run deadlines: only a
//! trusted external admission mints a new run boundary.
const OBSERVER_CAS_ATTEMPTS: usize = 16;

use super::{InvocationIdentity, RunIdentity, RunLimitsRecord, SessionMetadataStore};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use harnx_core::session::SessionLogEntry;
use serde::{Deserialize, Serialize};

mod joined;
mod prompt_scan;
pub(crate) mod view;
pub(crate) use view::AdmissionView;

pub use joined::{JoinedDispatch, VoidJoinRelease};

/// Authority supplied only by harness frontend adapters or inherited runtime work.
#[derive(Clone, Debug)]
pub enum AdmissionAuthority {
    /// A frontend has accepted a distinct external instruction. This is not an
    /// authentication claim about HTTP, message roles or shell processes.
    External { admitted_at: DateTime<Utc> },
    Inherited {
        parent: RunLimitsRecord,
        edge: super::InvocationEdgeKind,
        detached: bool,
        admitted_at: DateTime<Utc>,
    },
}

/// Persisted origin granted by the harness, not inferred from a message role
/// or a missing parent at worker pickup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdmissionOrigin {
    External,
    Inherited,
}

/// Original intent stored before the executable prompt. Target worker freezes
/// effective target policy in the immutable limits record before dispatch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvocationAdmission {
    pub origin: AdmissionOrigin,
    pub run_id: RunIdentity,
    pub invocation_id: InvocationIdentity,
    pub admitted_at: DateTime<Utc>,
    pub parent: Option<RunLimitsRecord>,
    pub parent_storage_key: Option<String>,
    pub edge: Option<super::InvocationEdgeKind>,
    /// Parent interruption does not propagate across this admission's edge.
    /// Run identity and inherited limits still apply.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
    pub timeout_secs: Option<u64>,
    /// `timeout_secs` may shorten the target's policy but not extend it. The
    /// admitting frontend may not have the target's configuration, so the
    /// worker applies this when it freezes the limits.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timeout_shorten_only: bool,
    pub token_budget: Option<u64>,
    pub prompt_content: Option<harnx_core::message::MessageContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_ticket: Option<crate::nats_session::fixed_admission::FixedAdmissionTicket>,
}

impl InvocationAdmission {
    pub fn new(
        authority: &AdmissionAuthority,
        invocation_id: String,
        timeout_secs: Option<u64>,
        token_budget: Option<u64>,
    ) -> Self {
        let (run_id, admitted_at, parent, edge) = match authority {
            AdmissionAuthority::External { admitted_at } => {
                (RunIdentity::new(), *admitted_at, None, None)
            }
            AdmissionAuthority::Inherited {
                parent,
                edge,
                admitted_at,
                ..
            } => (
                parent.run_id.clone(),
                *admitted_at,
                Some(parent.clone()),
                Some(*edge),
            ),
        };
        let origin = match authority {
            AdmissionAuthority::External { .. } => AdmissionOrigin::External,
            AdmissionAuthority::Inherited { .. } => AdmissionOrigin::Inherited,
        };
        Self {
            origin,
            run_id,
            invocation_id: InvocationIdentity::from_string(invocation_id),
            admitted_at,
            parent,
            parent_storage_key: None,
            edge,
            detached: matches!(
                authority,
                AdmissionAuthority::Inherited { detached: true, .. }
            ),
            timeout_secs,
            timeout_shorten_only: false,
            token_budget,
            prompt_content: None,
            fixed_ticket: None,
        }
    }

    /// The caller's timeout as the worker must resolve it against target policy.
    pub fn timeout_override(&self) -> super::CallTimeoutOverride {
        if self.timeout_shorten_only {
            super::CallTimeoutOverride::at_most(self.timeout_secs)
        } else {
            super::CallTimeoutOverride::from_optional(self.timeout_secs)
        }
    }
}

fn intent_key(storage: &str, id: &str) -> String {
    format!("sessions/{storage}/admissions/{id}")
}
fn head_key(storage: &str) -> String {
    format!("sessions/{storage}/admission_head")
}
fn prompt_key(storage: &str, id: &str) -> String {
    // Transcript IDs are opaque, not KV-safe identifiers (imports can contain
    // spaces or punctuation). The immutable binding still stores the real ID.
    let key = harnx_core::session_identity::session_key(Some(storage), id);
    format!("sessions/{storage}/prompt_admissions/{key}")
}

/// Why [`SessionMetadataStore::reserve_admission`] refused a new invocation.
/// Typed so the dispatch busy-race retry matches the refusal structurally
/// instead of on error text (issue #2672, review F3). The [`Display`] strings
/// are the caller-visible contract and are unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionBusy {
    /// The admission head names an invocation that is still running (or whose
    /// run is unconfirmed), so a new reservation would collide with it.
    ActiveInvocation { invocation_id: String },
    /// The head CAS kept changing within its bounded attempts.
    ReservationKeptChanging,
}

impl std::fmt::Display for SessionBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ActiveInvocation { invocation_id } => write!(
                f,
                "session busy: invocation {invocation_id} is active or admission is unconfirmed"
            ),
            Self::ReservationKeptChanging => {
                write!(f, "session busy: admission reservation kept changing")
            }
        }
    }
}

impl std::error::Error for SessionBusy {}

/// Compaction re-logs kept rows under their original ids; replay treats the
/// first occurrence as the operative prompt (a later copy is history).
/// Admission must agree: the original occurrence carries the invocation
/// binding, and a copy is skipped — otherwise a turn that covered the
/// original (TurnEnd through_seq) leaves the admission looking non-terminal
/// and the next prompt coalesces into the completed invocation.
#[cfg(test)]
fn repeated_user_row_copies(effective: &[(u64, SessionLogEntry)]) -> Vec<bool> {
    let mut earlier_ids = std::collections::HashSet::<&str>::new();
    effective
        .iter()
        .map(|(_, entry)| match entry {
            SessionLogEntry::Message {
                id: Some(id), role, ..
            } if role.is_user() => !earlier_ids.insert(id.as_str()),
            _ => false,
        })
        .collect()
}

impl SessionMetadataStore {
    pub async fn admission(&self, storage: &str, id: &str) -> Result<Option<InvocationAdmission>> {
        let key = intent_key(storage, id);
        let bytes = self.leader_value(&key).await?;
        bytes
            .map(|bytes| {
                let admission: InvocationAdmission =
                    serde_json::from_slice(&bytes).context("invalid invocation admission")?;
                ensure!(
                    admission.invocation_id.as_str() == id,
                    "invocation admission identity mismatch"
                );
                ensure!(
                    admission.parent.is_some() == admission.edge.is_some()
                        && admission.parent.is_some()
                            == (admission.origin == AdmissionOrigin::Inherited),
                    "invalid admission origin or ancestry"
                );
                if let Some(parent) = &admission.parent {
                    ensure!(
                        parent.run_id == admission.run_id,
                        "admission changed inherited run identity"
                    );
                }
                Ok(admission)
            })
            .transpose()
    }

    pub async fn prompt_admission(
        &self,
        storage: &str,
        prompt: &str,
    ) -> Result<Option<InvocationAdmission>> {
        let key = prompt_key(storage, prompt);
        let bytes = self.leader_value(&key).await?;
        match bytes {
            Some(bytes) => self.admission(storage, std::str::from_utf8(&bytes)?).await,
            None => Ok(None),
        }
    }

    /// Latest prompt bound to an invocation, including interactive steering.
    pub async fn invocation_prompt_seq(
        &self,
        storage: &str,
        id: &str,
        entries: &[(u64, SessionLogEntry)],
    ) -> Result<Option<u64>> {
        self.invocation_prompt_seq_view(storage, id, AdmissionView::Materialized(entries))
            .await
    }

    /// Reserve one execution invocation. Its log terminal permits replacement.
    /// Ordinary unbound reservations stay busy. Fixed reservations can instead
    /// prove non-executable closure at their immutable predecessor. An uncertain
    /// append never permits minting a replacement invocation.
    pub async fn reserve_admission(
        &self,
        storage: &str,
        intent: &InvocationAdmission,
        entries: &[(u64, SessionLogEntry)],
    ) -> Result<InvocationAdmission> {
        self.reserve_admission_view(storage, intent, AdmissionView::Materialized(entries))
            .await
    }

    pub(crate) async fn reserve_admission_view(
        &self,
        storage: &str,
        intent: &InvocationAdmission,
        view: AdmissionView<'_>,
    ) -> Result<InvocationAdmission> {
        let id = intent.invocation_id.as_str();
        ensure!(
            intent.fixed_ticket.is_some() || !view.closed(id, id),
            "fixed admission closed without prompt; cannot reserve ordinary replay"
        );
        if let Some(ticket) = &intent.fixed_ticket {
            ticket.validate()?;
            ensure!(
                ticket.storage_key() == storage
                    && ticket.invocation_id() == id
                    && intent.prompt_content.is_some(),
                "invalid fixed admission reservation"
            );
        }
        let frozen = self.frozen_admission(storage, intent).await?;
        if intent.fixed_ticket.is_some() || frozen.fixed_ticket.is_some() {
            ensure!(
                intent.fixed_ticket == frozen.fixed_ticket
                    && intent.prompt_content == frozen.prompt_content,
                "fixed admission identity or content mismatch"
            );
        }
        self.win_admission_head_view(storage, &frozen, view).await
    }

    /// The stored admission for this prompt id, or a create-only write of the
    /// intent itself when none exists yet. On an unconfirmed create, re-read
    /// the leader: a concurrent writer may have minted it first.
    async fn frozen_admission(
        &self,
        storage: &str,
        intent: &InvocationAdmission,
    ) -> Result<InvocationAdmission> {
        let id = intent.invocation_id.as_str();
        if let Some(saved) = self.admission(storage, id).await? {
            return Ok(saved);
        }
        let payload = serde_json::to_vec(intent)?;
        if self
            .kv_store()
            .update(intent_key(storage, id), payload.into(), 0)
            .await
            .is_err()
        {
            self.admission(storage, id)
                .await?
                .context("admission create unconfirmed")
        } else {
            Ok(intent.clone())
        }
    }

    /// Take the admission head for the frozen admission's invocation,
    /// replacing only terminal predecessors. A live predecessor refuses with
    /// the typed busy error so the caller's retry can downcast it (issue
    /// #2672, review F3); CAS exhaustion is the other typed refusal.
    /// `pub(crate)` so the dispatch race regressions can drive the win with
    /// a hand-held stale frozen snapshot (CodeRabbit A).
    pub(crate) async fn win_admission_head_view(
        &self,
        storage: &str,
        frozen: &InvocationAdmission,
        view: AdmissionView<'_>,
    ) -> Result<InvocationAdmission> {
        // Fence (CodeRabbit A): a frozen snapshot can go stale when a joined
        // record's void recovery recontents the stored candidate — the head
        // CAS below only sees the head, so a reserver paused since before the
        // recontent would otherwise win the head and deliver superseded
        // content against the authoritative joined record. `frozen_admission`
        // is create-only and `recontent_candidate_admission` is the only
        // rewriter of a stored intent, so a mismatch proves the snapshot is
        // stale; the typed busy refusal sends the caller back through its
        // bounded busy race to re-decide.
        let stored = self
            .admission(storage, frozen.invocation_id.as_str())
            .await?
            .context("frozen admission missing")?;
        if stored != *frozen {
            // Typed so the caller's busy-race retry downcasts it (CodeRabbit A).
            return Err(SessionBusy::ReservationKeptChanging.into());
        }
        let id = frozen.invocation_id.as_str();
        let head = head_key(storage);
        for _ in 0..OBSERVER_CAS_ATTEMPTS {
            let current = self.leader_entry(&head).await?;
            let revision = current.as_ref().map_or(0, |entry| entry.revision);
            if let Some(entry) = &current {
                let current_id = std::str::from_utf8(&entry.value)?;
                if current_id == id {
                    return Ok(frozen.clone());
                }
                if !self
                    .admission_is_terminal_view(storage, current_id, view)
                    .await?
                {
                    return Err(SessionBusy::ActiveInvocation {
                        invocation_id: current_id.to_owned(),
                    }
                    .into());
                }
            }
            if harnx_nats_common::cas::update(
                self.kv_store(),
                head.clone(),
                id.to_owned().into(),
                revision,
            )
            .await
            .is_ok()
            {
                return Ok(frozen.clone());
            }
        }
        Err(SessionBusy::ReservationKeptChanging.into())
    }

    pub async fn active_admission(
        &self,
        storage: &str,
        entries: &[(u64, SessionLogEntry)],
    ) -> Result<Option<InvocationAdmission>> {
        self.active_admission_view(storage, AdmissionView::Materialized(entries))
            .await
    }

    pub(crate) async fn active_admission_view(
        &self,
        storage: &str,
        view: AdmissionView<'_>,
    ) -> Result<Option<InvocationAdmission>> {
        let head = head_key(storage);
        let bytes = self.leader_value(&head).await?;
        let Some(bytes) = bytes else {
            return Ok(None);
        };
        let id = std::str::from_utf8(&bytes)?;
        if self.admission_is_terminal_view(storage, id, view).await? {
            return Ok(None);
        }
        Ok(Some(
            self.admission(storage, id)
                .await?
                .context("active admission missing")?,
        ))
    }

    /// Whether the invocation's log terminal or fixed-admission outcome proves
    /// its run closed. Shared with the dispatch join path, which must tell a
    /// replayable historical invocation from a leftover candidate intent.
    pub(crate) async fn admission_is_terminal(
        &self,
        storage: &str,
        id: &str,
        entries: &[(u64, SessionLogEntry)],
    ) -> Result<bool> {
        self.admission_is_terminal_view(storage, id, AdmissionView::Materialized(entries))
            .await
    }

    pub(crate) async fn admission_is_terminal_view(
        &self,
        storage: &str,
        id: &str,
        view: AdmissionView<'_>,
    ) -> Result<bool> {
        if let Some(ticket) = self
            .admission(storage, id)
            .await?
            .and_then(|a| a.fixed_ticket)
        {
            use crate::nats_session::fixed_admission::FixedAdmissionOutcome;
            ensure!(
                ticket.storage_key() == storage && ticket.invocation_id() == id,
                "fixed admission identity mismatch"
            );
            match ticket.outcome_view(view)? {
                FixedAdmissionOutcome::Closed { .. } | FixedAdmissionOutcome::Fenced { .. } => {
                    return Ok(true)
                }
                _ => {}
            }
        }
        let prompt = self.invocation_prompt_seq_view(storage, id, view).await?;
        Ok(prompt.is_some_and(|seq| view.terminal(seq).is_some()))
    }

    pub async fn bind_prompt_admission(
        &self,
        storage: &str,
        prompt: &str,
        invocation: &str,
    ) -> Result<()> {
        let key = prompt_key(storage, prompt);
        if self
            .kv_store()
            .update(&key, invocation.to_owned().into(), 0)
            .await
            .is_err()
        {
            let stored = self
                .leader_value(&key)
                .await?
                .context("prompt admission binding unconfirmed")?;
            ensure!(
                stored.as_ref() == invocation.as_bytes(),
                "prompt admission binding conflict"
            );
        }
        Ok(())
    }

    /// The invocation id the prompt's admission binding currently names, or
    /// `None` when the prompt was never bound. Raw binding value, unlike
    /// [`Self::prompt_admission`], which resolves the bound invocation.
    pub async fn prompt_admission_binding(
        &self,
        storage: &str,
        prompt: &str,
    ) -> Result<Option<String>> {
        let bytes = self.leader_value(&prompt_key(storage, prompt)).await?;
        bytes
            .map(|bytes| {
                std::str::from_utf8(&bytes)
                    .context("invalid prompt admission binding")
                    .map(str::to_owned)
            })
            .transpose()
    }

    /// The invocation id currently holding the admission head, if any. This is
    /// the concurrency-fenced pointer `reserve_admission` CASes; reading it
    /// tells a dispatcher whether its own prompt id owns the session.
    pub async fn admission_head(&self, storage: &str) -> Result<Option<String>> {
        let bytes = self.leader_value(&head_key(storage)).await?;
        bytes
            .map(|bytes| {
                let id = std::str::from_utf8(&bytes).context("invalid admission head")?;
                Ok(id.to_owned())
            })
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use harnx_core::message::{MessageContent, MessageRole};

    fn user_row(seq: u64, id: Option<&str>) -> (u64, SessionLogEntry) {
        (
            seq,
            SessionLogEntry::Message {
                id: id.map(str::to_owned),
                role: MessageRole::User,
                content: MessageContent::Text("prompt".into()),
                timestamp: None,
                fence_token: None,
            },
        )
    }

    fn assistant_row(seq: u64, id: &str) -> (u64, SessionLogEntry) {
        (
            seq,
            SessionLogEntry::Message {
                id: Some(id.to_owned()),
                role: MessageRole::Assistant,
                content: MessageContent::Text("reply".into()),
                timestamp: None,
                fence_token: None,
            },
        )
    }

    #[test]
    fn legacy_admission_defaults_to_attached_and_detached_round_trips() {
        let original = InvocationAdmission::new(
            &AdmissionAuthority::External {
                admitted_at: Utc::now(),
            },
            "legacy-admission".into(),
            None,
            None,
        );
        let mut json = serde_json::to_value(&original).unwrap();
        assert!(json.get("detached").is_none());
        let legacy: InvocationAdmission = serde_json::from_value(json.clone()).unwrap();
        assert!(!legacy.detached);
        assert_eq!(legacy, original);

        json["detached"] = serde_json::json!(true);
        let detached: InvocationAdmission = serde_json::from_value(json).unwrap();
        assert!(detached.detached);
        let encoded = serde_json::to_value(&detached).unwrap();
        assert_eq!(encoded["detached"], true);
        assert_eq!(
            serde_json::from_value::<InvocationAdmission>(encoded).unwrap(),
            detached
        );
    }

    #[test]
    fn admission_without_shorten_only_flag_keeps_replacing_the_target_policy() {
        use crate::nats_session_metadata::CallTimeoutOverride;
        let original = InvocationAdmission::new(
            &AdmissionAuthority::External {
                admitted_at: Utc::now(),
            },
            "legacy-timeout".into(),
            Some(7_200),
            None,
        );
        let mut json = serde_json::to_value(&original).unwrap();
        assert!(json.get("timeout_shorten_only").is_none());
        let legacy: InvocationAdmission = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(legacy, original);
        assert_eq!(
            legacy.timeout_override(),
            CallTimeoutOverride::from_optional(Some(7_200))
        );

        json["timeout_shorten_only"] = serde_json::json!(true);
        let flagged: InvocationAdmission = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(
            flagged.timeout_override(),
            CallTimeoutOverride::at_most(Some(7_200))
        );
        assert_eq!(serde_json::to_value(&flagged).unwrap(), json);
    }

    #[test]
    fn only_repeated_user_ids_flag_compaction_copies() {
        // The exact #2493 shape: an answered prompt, a terminal barrier, a
        // compaction re-log of the answered prompt under the same id, then a
        // fresh prompt. Only the re-logged copy is flagged.
        let entries = vec![
            user_row(1, Some("prompt-a")),
            assistant_row(2, "reply"),
            user_row(3, Some("prompt-a")),
            user_row(4, Some("prompt-b")),
        ];
        assert_eq!(
            repeated_user_row_copies(&entries),
            vec![false, false, true, false]
        );
    }

    #[test]
    fn distinct_and_idless_user_rows_are_never_copies() {
        let entries = vec![
            user_row(1, Some("prompt-a")),
            user_row(2, None),
            user_row(3, Some("prompt-b")),
        ];
        assert_eq!(
            repeated_user_row_copies(&entries),
            vec![false, false, false]
        );
    }
}
