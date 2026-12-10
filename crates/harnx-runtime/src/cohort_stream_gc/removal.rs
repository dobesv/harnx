//! The removal half of a cohort sweep: delete the cohort streams that are
//! old enough that no new session can be minted into them, hold no
//! messages, and that no session record names.

use super::CohortCleanupStats;
use crate::cohort_stream_orphans::mapped_stream;
use crate::nats_admin;
use crate::nats_session_metadata::{session_log_location, SessionMetadataStore};
use crate::session_log_layout::CohortStream;
use crate::session_stream_gc::StreamGcContext;
use anyhow::{Context, Result};
use std::collections::HashSet;

/// How many UTC dates after its own a cohort stream must be before it can be
/// deleted.
pub(crate) const COHORT_STREAM_MIN_AGE_DAYS: i64 = 2;

/// Whether `stream`'s date is at least two days before `now`'s UTC date.
///
/// A session's location is minted from its record's `created_at` when the
/// record is created, so by then every record that will ever name the
/// stream was written more than a day ago.
pub(crate) fn old_enough(stream: &CohortStream, now_unix_secs: u64) -> bool {
    let now = i64::try_from(now_unix_secs)
        .ok()
        .and_then(|secs| chrono::DateTime::from_timestamp(secs, 0));
    now.is_some_and(|now| (now.date_naive() - stream.date).num_days() >= COHORT_STREAM_MIN_AGE_DAYS)
}

/// The streams that live records name, from one listing of the records. A
/// closed location still names its stream. A record whose location can't be
/// read is an error naming its storage key: it may name any stream.
pub(crate) async fn streams_named_by_records(
    store: &SessionMetadataStore,
) -> Result<HashSet<String>> {
    let mut named = HashSet::new();
    for listed in store.list().await.context("list the session records")? {
        match session_log_location(&listed.metadata) {
            Ok(Some(location)) => {
                named.insert(location.stream);
            }
            Ok(None) => {}
            Err(error) => {
                return Err(error.context(format!(
                    "the record of session '{}' names a log location that can't be read",
                    listed.metadata.storage_key()
                )));
            }
        }
    }
    Ok(named)
}

/// Delete the streams of `old` that no record names and that hold no
/// messages, at most `max_deletions` of them. A record listing that fails,
/// or any record whose location can't be read, keeps every stream for this
/// pass and counts one error.
pub(super) async fn remove_empty_streams(
    ctx: &StreamGcContext,
    old: &[&CohortStream],
    max_deletions: usize,
    stats: &mut CohortCleanupStats,
) {
    if old.is_empty() {
        return;
    }
    let named = match streams_named_by_records(&ctx.metadata_store).await {
        Ok(named) => named,
        Err(error) => {
            log::warn!(
                "cohort stream removal skipped this pass: the session records do not say \
                 which streams they name: {error:#}"
            );
            stats.errors += 1;
            return;
        }
    };
    for stream in old.iter().filter(|stream| !named.contains(&stream.name)) {
        if stats.streams_deleted >= max_deletions {
            log::info!(
                "cohort stream removal reached the batch limit of {max_deletions}; the rest \
                 wait for the next pass"
            );
            return;
        }
        match delete_stream_if_empty(ctx, stream).await {
            Ok(true) => {
                log::info!("deleted old, empty cohort stream: stream={}", stream.name);
                stats.streams_deleted += 1;
            }
            Ok(false) => {}
            Err(error) => {
                log::warn!(
                    "cohort stream removal failed: stream={} err={error:#}",
                    stream.name
                );
                stats.errors += 1;
            }
        }
    }
}

/// Delete `stream` if a `STREAM.INFO` made just before shows it holds no
/// messages and still reads as a cohort stream, its subjects and its
/// settings both ([`mapped_stream`]). Any replica may answer that
/// request, so an answer that names no leader is refused as an error
/// ([`StreamGcContext::fresh_stream_info`]): the delete itself goes through
/// the meta leader and would remove entries a lagging replica has not seen.
/// `false` when it was kept or is already gone.
async fn delete_stream_if_empty(ctx: &StreamGcContext, stream: &CohortStream) -> Result<bool> {
    let Some(info) = ctx.fresh_stream_info(&stream.name).await? else {
        return Ok(false);
    };
    if info.state.messages > 0 || mapped_stream(&info.config).is_err() {
        return Ok(false);
    }
    // No writer targets this stream any more. A location is minted from its
    // record's `created_at` when the record is created, and the stream is
    // two dates past that day, so every record naming it is more than a day
    // old and in the listing the caller checked. Should a session still name
    // it, its log is created again when it is ensured, and by the first
    // append of a handle with a replica count (`open_or_create_stream`); a
    // handle that only opens logs is refused, as for any missing log. An
    // empty stream holds nothing a wrong removal could lose.
    match ctx.jetstream.delete_stream(&stream.name).await {
        Ok(_) => Ok(true),
        Err(error) if nats_admin::delete_stream_missing(&error.kind()) => Ok(false),
        Err(error) => Err(error).with_context(|| format!("delete cohort stream '{}'", stream.name)),
    }
}
