//! The pre-delete size probe of one cleanup candidate: what its deletion
//! is about to remove, read before the cascade so the report can say it.
use super::report::CleanupCandidate;
use super::{ManualCleanupOverrides, SessionCleanupResult, SessionCleanupStatus};
use crate::session_log_layout::CohortLocation;
use anyhow::{Context as _, Result};

/// A per-session error from the pre-mutation log size probe: recorded, never
/// fatal, and (in real runs) never charged as an admission.
pub(super) fn stream_probe_error(storage_key: &str, error: &anyhow::Error) -> SessionCleanupResult {
    log::warn!(
        "manual expired-session cleanup: session log inspection failed: session_id={storage_key} err={error:#}"
    );
    let mut result =
        SessionCleanupResult::new(storage_key.to_string(), SessionCleanupStatus::Error);
    result.detail = SessionCleanupResult::error_detail(error);
    result
}

/// What deleting the session is about to remove, read before the cascade:
/// a `SESSION_` stream's bytes, or a cohort log's entry count, since NATS
/// reports no bytes for one session's subjects in a shared stream.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LogSize {
    stream_bytes: u64,
    log_entries: u64,
}

impl LogSize {
    pub(super) fn on(self, mut result: SessionCleanupResult) -> SessionCleanupResult {
        result.stream_bytes = self.stream_bytes;
        result.log_entries = self.log_entries;
        result
    }
}

/// The candidate's pre-delete log size. A cohort session reads its log's
/// tail and no `SESSION_` stream; a session with neither log contributes
/// zero, never an error. The `fail_stream_probe_for` test hook injects the
/// broker-side failure nothing in this cluster can produce on demand.
pub(super) async fn log_size(
    jetstream: &async_nats::jetstream::Context,
    candidate: &CleanupCandidate,
    overrides: &ManualCleanupOverrides,
) -> Result<LogSize> {
    let storage_key = &candidate.storage_key;
    if overrides.fail_stream_probe_for.as_deref() == Some(storage_key) {
        anyhow::bail!("injected stream probe failure for '{storage_key}'");
    }
    match &candidate.cohort_log {
        Some(location) => Ok(LogSize {
            log_entries: cohort_log_entries(jetstream, location, storage_key).await?,
            ..LogSize::default()
        }),
        None => Ok(LogSize {
            stream_bytes: session_stream_bytes(jetstream, storage_key).await?,
            ..LogSize::default()
        }),
    }
}

/// The cohort log's tail number, which is how many entries it holds.
async fn cohort_log_entries(
    jetstream: &async_nats::jetstream::Context,
    location: &CohortLocation,
    storage_key: &str,
) -> Result<u64> {
    let tail = crate::nats_session_log::prefix_tail(jetstream, location)
        .await
        .with_context(|| {
            format!(
                "Failed to read the tail of session log '{}' for '{storage_key}'",
                location.prefix
            )
        })?;
    Ok(tail.map_or(0, |tail| tail.entries))
}

async fn session_stream_bytes(
    jetstream: &async_nats::jetstream::Context,
    storage_key: &str,
) -> Result<u64> {
    let name = crate::nats_session_log::stream_name_for_session(storage_key);
    match jetstream.get_stream(&name).await {
        Ok(stream) => Ok(stream.cached_info().state.bytes),
        Err(error) if crate::nats_admin::stream_missing(&error.kind()) => Ok(0),
        Err(error) => Err(error).with_context(|| {
            format!("Failed to inspect session stream '{name}' for '{storage_key}'")
        }),
    }
}
