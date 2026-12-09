//! Admission predicates need identities and raw terminal evidence, not message bodies.

use crate::observer_replay::{EntryKind, ReplayPlan};
use anyhow::Result;
use harnx_core::session::SessionLogEntry;

#[derive(Clone, Copy)]
pub(crate) enum AdmissionView<'a> {
    Materialized(&'a [(u64, SessionLogEntry)]),
    Observer(&'a ReplayPlan),
}

#[derive(Clone, Copy)]
pub(crate) enum AdmissionKind<'a> {
    User(Option<&'a str>),
    CompactRequest(&'a str),
    CompactResult(&'a str),
    TurnEnd(u64),
    Abnormal,
    Closed {
        invocation: &'a str,
        prompt: &'a str,
        closure: &'a str,
        predecessor: u64,
    },
    Other,
}

#[derive(Clone, Copy)]
pub(crate) struct AdmissionRow<'a> {
    pub sequence: u64,
    pub kind: AdmissionKind<'a>,
}

impl<'a> AdmissionView<'a> {
    pub fn raw(self) -> Vec<AdmissionRow<'a>> {
        match self {
            Self::Materialized(entries) => entries
                .iter()
                .map(|(sequence, entry)| AdmissionRow {
                    sequence: *sequence,
                    kind: materialized_kind(entry),
                })
                .collect(),
            Self::Observer(plan) => plan
                .raw()
                .iter()
                .map(|entry| AdmissionRow {
                    sequence: entry.source.sequence(),
                    kind: descriptor_kind(&entry.kind),
                })
                .collect(),
        }
    }

    pub fn candidates(self) -> Result<Vec<(u64, String)>> {
        match self {
            Self::Materialized(entries) => {
                let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(entries)?;
                Ok(candidates(effective.iter().map(|(sequence, entry)| {
                    AdmissionRow {
                        sequence: *sequence,
                        kind: materialized_kind(entry),
                    }
                })))
            }
            Self::Observer(plan) => Ok(candidates(plan.effective().iter().map(|entry| {
                AdmissionRow {
                    sequence: entry.source.sequence(),
                    kind: descriptor_kind(&entry.kind),
                }
            }))),
        }
    }

    pub fn closed(self, invocation: &str, prompt: &str) -> bool {
        self.raw().iter().any(|row| matches!(row.kind, AdmissionKind::Closed { invocation: i, prompt: p, .. } if i == invocation || p == prompt))
    }

    pub fn root(self, id: &str, fixed_prompt: Option<&str>) -> Option<u64> {
        self.raw().iter().find_map(|row| match row.kind {
            AdmissionKind::User(Some(prompt)) if prompt == id || Some(prompt) == fixed_prompt => {
                Some(row.sequence)
            }
            AdmissionKind::CompactRequest(prompt) if prompt == id => Some(row.sequence),
            _ => None,
        })
    }

    pub fn terminal(self, prompt: u64) -> Option<u64> {
        let raw = self.raw();
        let maintenance = raw.iter().find_map(|row| match row.kind {
            AdmissionKind::CompactRequest(id) if row.sequence == prompt => Some(id),
            _ => None,
        });
        raw.iter().find_map(|row| {
            (row.sequence > prompt
                && match row.kind {
                    AdmissionKind::TurnEnd(through) => maintenance.is_none() && through >= prompt,
                    AdmissionKind::Abnormal => true,
                    AdmissionKind::CompactResult(id) => maintenance == Some(id),
                    _ => false,
                })
            .then_some(row.sequence)
        })
    }
}

fn candidates<'a>(rows: impl Iterator<Item = AdmissionRow<'a>>) -> Vec<(u64, String)> {
    let mut seen = std::collections::HashSet::new();
    let mut candidates = Vec::new();
    for row in rows {
        let id = match row.kind {
            AdmissionKind::User(Some(id)) if seen.insert(id) => id,
            AdmissionKind::CompactRequest(id) => id,
            _ => continue,
        };
        candidates.push((row.sequence, id.to_owned()));
    }
    candidates.reverse();
    candidates
}

fn descriptor_kind(kind: &EntryKind) -> AdmissionKind<'_> {
    match kind {
        EntryKind::Message { id, role, .. } if role.is_user() => AdmissionKind::User(id.as_deref()),
        EntryKind::CompactRequest { compaction_id } => AdmissionKind::CompactRequest(compaction_id),
        EntryKind::CompactResult { compaction_id, .. } => {
            AdmissionKind::CompactResult(compaction_id)
        }
        EntryKind::TurnEnd { through_seq, .. } => AdmissionKind::TurnEnd(*through_seq),
        EntryKind::Cancel | EntryKind::Error => AdmissionKind::Abnormal,
        EntryKind::AdmissionClosed {
            invocation_id,
            prompt_id,
            closure_id,
            expected_predecessor,
        } => AdmissionKind::Closed {
            invocation: invocation_id,
            prompt: prompt_id,
            closure: closure_id,
            predecessor: *expected_predecessor,
        },
        _ => AdmissionKind::Other,
    }
}

fn materialized_kind(entry: &SessionLogEntry) -> AdmissionKind<'_> {
    match entry {
        SessionLogEntry::Message { id, role, .. } if role.is_user() => {
            AdmissionKind::User(id.as_deref())
        }
        SessionLogEntry::CompactRequest { compaction_id, .. } => {
            AdmissionKind::CompactRequest(compaction_id)
        }
        SessionLogEntry::CompactResult { compaction_id, .. } => {
            AdmissionKind::CompactResult(compaction_id)
        }
        SessionLogEntry::TurnEnd { through_seq, .. } => AdmissionKind::TurnEnd(*through_seq),
        SessionLogEntry::Cancel { .. } | SessionLogEntry::Error { .. } => AdmissionKind::Abnormal,
        SessionLogEntry::AdmissionClosed {
            invocation_id,
            prompt_id,
            closure_id,
            expected_predecessor,
        } => AdmissionKind::Closed {
            invocation: invocation_id,
            prompt: prompt_id,
            closure: closure_id,
            predecessor: *expected_predecessor,
        },
        _ => AdmissionKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_admission_matches_either_identity_independently() {
        let rows = [(
            1,
            SessionLogEntry::AdmissionClosed {
                invocation_id: "invocation".into(),
                prompt_id: "prompt".into(),
                closure_id: "closure".into(),
                expected_predecessor: 0,
            },
        )];
        let view = AdmissionView::Materialized(&rows);
        assert!(view.closed("invocation", "steered-prompt"));
        assert!(view.closed("other-invocation", "prompt"));
        assert!(view.closed("invocation", "prompt"));
        assert!(!view.closed("other-invocation", "steered-prompt"));
    }
}
