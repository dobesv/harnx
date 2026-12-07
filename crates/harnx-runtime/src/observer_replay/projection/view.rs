//! Match HistorySnapshot's replay of the already selected default view.

use super::{EntryDescriptor, EntryKind, EntrySource, ReplayPlan};
use anyhow::{ensure, Result};
use harnx_core::{session::SessionLogEntry, session_reconstruct::apply_log_mutation};

pub(super) async fn snapshot_entries(replay: &ReplayPlan) -> Result<Vec<EntryDescriptor>> {
    // The materialized snapshot validates its input before applying its second
    // mutation pass. Raw Unknown rows discarded by default_view are not input.
    ensure!(
        !replay
            .default_view()
            .iter()
            .any(|entry| matches!(entry.kind, EntryKind::Unknown)),
        "unsupported or legacy entry found in canonical NATS transcript"
    );
    mutation_pass(replay, replay.default_view()).await
}

/// Reuse canonical mutation semantics for control helpers that historically
/// replay their already-effective input again, without decoding other rows.
pub(crate) async fn mutation_pass(
    replay: &ReplayPlan,
    entries: &[EntryDescriptor],
) -> Result<Vec<EntryDescriptor>> {
    let seed = crate::observer_replay::id_seed(replay.cut())?;
    let mut effective = Vec::new();
    let mut reader = replay.reader();
    for descriptor in entries {
        let seq = usize::try_from(descriptor.source.sequence())?;
        match descriptor.kind {
            EntryKind::EditEntries { .. } => {
                let EntrySource::Replacement {
                    edit_seq,
                    ordinal: outer_ordinal,
                } = descriptor.source
                else {
                    anyhow::bail!("Unexpected default-view edit source");
                };
                let edit = reader.read_descriptor(descriptor).await?;
                apply_log_mutation(
                    &mut effective,
                    seq,
                    &edit,
                    &replay.cut().identity().storage_key,
                    |ordinal, entry| {
                        ordinal.map_or_else(
                            || descriptor.clone(),
                            |inner_ordinal| {
                                EntryDescriptor::classify(
                                    EntrySource::NestedReplacement {
                                        edit_seq,
                                        outer_ordinal,
                                        inner_ordinal,
                                    },
                                    entry,
                                    &seed,
                                )
                            },
                        )
                    },
                );
            }
            EntryKind::Rewind { after_seq } => {
                apply_log_mutation(
                    &mut effective,
                    seq,
                    &SessionLogEntry::Rewind { after_seq },
                    &replay.cut().identity().storage_key,
                    |_, _| descriptor.clone(),
                );
            }
            EntryKind::TurnEnd { .. } | EntryKind::AdmissionClosed { .. } | EntryKind::Unknown => {}
            _ => effective.push((seq, descriptor.clone())),
        }
    }
    replay.cut().validate().await?;
    Ok(effective
        .into_iter()
        .map(|(_, descriptor)| descriptor)
        .collect())
}
