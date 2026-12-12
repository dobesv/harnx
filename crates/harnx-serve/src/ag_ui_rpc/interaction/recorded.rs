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
    authorized: Option<chrono::DateTime<chrono::Utc>>,
) -> anyhow::Result<Option<InteractionResponse>> {
    let read = crate::local_observer::LocalObserver::load_authorized(config, key, None, authorized)
        .await?;
    // Keep reconstruction failures visible even if the requested answer survives.
    read.source()?;
    from_replay(&read.replay, interaction_id, request_seq).await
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
