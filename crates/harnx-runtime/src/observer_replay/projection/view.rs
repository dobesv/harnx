//! Match HistorySnapshot's replay of the already selected default view.

use super::{EntryDescriptor, EntryKind, EntrySource, ReplayPlan, SourceReader};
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
/// Edits it reads come from the log unchecked, so a pass that read one
/// checks the cut's identity after it. One that read none used only the
/// plan, which its scan already checked.
pub(crate) async fn mutation_pass(
    replay: &ReplayPlan,
    entries: &[EntryDescriptor],
) -> Result<Vec<EntryDescriptor>> {
    let seed = crate::observer_replay::id_seed(replay.cut())?;
    let mut effective = Vec::new();
    let mut reader = replay.reader();
    let mut read_log = false;
    for descriptor in entries {
        let seq = usize::try_from(descriptor.source.sequence())?;
        match descriptor.kind {
            EntryKind::EditEntries { .. } => {
                apply_edit(replay, &mut reader, &mut effective, descriptor, &seed).await?;
                read_log = true;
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
    if read_log {
        replay.cut().validate().await?;
    }
    Ok(effective
        .into_iter()
        .map(|(_, descriptor)| descriptor)
        .collect())
}

/// Read the edit `descriptor` names and apply it to `effective`, classifying
/// the rows it nests with the pass's `seed`.
async fn apply_edit(
    replay: &ReplayPlan,
    reader: &mut SourceReader,
    effective: &mut Vec<(usize, EntryDescriptor)>,
    descriptor: &EntryDescriptor,
    seed: &[u8],
) -> Result<()> {
    let seq = usize::try_from(descriptor.source.sequence())?;
    let EntrySource::Replacement {
        edit_seq,
        ordinal: outer_ordinal,
    } = descriptor.source
    else {
        anyhow::bail!("Unexpected default-view edit source");
    };
    let edit = reader.read_descriptor(descriptor).await?;
    apply_log_mutation(
        effective,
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
                        seed,
                    )
                },
            )
        },
    );
    Ok(())
}
