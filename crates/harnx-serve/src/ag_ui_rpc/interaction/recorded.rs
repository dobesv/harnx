use crate::session_actor::SessionKey;
use harnx_core::{interaction::InteractionResponse, session::SessionLogEntry};
use harnx_runtime::observer_replay::{EntryKind, ReplayPlan};

/// Conflicts include the durable answer, not an inferred opposite action: two
/// confirmations with the same action but different notes also conflict.
pub(super) async fn response(
    config: &harnx_runtime::config::Config,
    key: &SessionKey,
    interaction_id: &str,
    request_seq: u64,
) -> anyhow::Result<Option<InteractionResponse>> {
    if key.cluster() == harnx_runtime::config::LOCAL_CLUSTER_KEY {
        let read = crate::local_observer::LocalObserver::load(config, key, None).await?;
        // Keep reconstruction failures visible, even if the requested answer
        // itself survives mutations. No transcript payload is built here.
        read.source()?;
        return from_replay(&read.replay, interaction_id, request_seq).await;
    }
    // Remote compatibility remains materialized until its T5 migration.
    let (_, entries) = crate::load_nats_session(config, key.target(), key.session()).await?;
    let effective = harnx_core::session_reconstruct::apply_log_mutations_nats(&entries)?;
    Ok(effective
        .into_iter()
        .find_map(|(_, entry)| matching_response(entry, interaction_id, request_seq)))
}

async fn from_replay(
    replay: &ReplayPlan,
    interaction_id: &str,
    request_seq: u64,
) -> anyhow::Result<Option<InteractionResponse>> {
    replay.cut().validate().await?;
    let mut reader = replay.reader();
    // RPC display recovery historically scans one mutation pass, first answer
    // wins, across all rounds. Decision recovery uses a different, double-pass
    // round-scoped view and cannot substitute for this query.
    for row in replay.effective().iter().filter(|row| {
        matches!(&row.kind, EntryKind::InteractionResponse { interaction_id: id } if id == interaction_id)
    }) {
        if let Some(response) = matching_response(
            reader.read_descriptor(row).await?,
            interaction_id,
            request_seq,
        ) {
            return Ok(Some(response));
        }
    }
    replay.cut().validate().await?;
    Ok(None)
}

fn matching_response(
    entry: SessionLogEntry,
    interaction_id: &str,
    request_seq: u64,
) -> Option<InteractionResponse> {
    match entry {
        SessionLogEntry::InteractionResponse {
            interaction_id: id,
            request_seq: seq,
            response,
            ..
        } if id == interaction_id && seq == request_seq => Some(response),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
