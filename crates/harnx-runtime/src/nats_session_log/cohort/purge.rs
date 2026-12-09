//! Deleting one session's log from a shared cohort stream. The stream holds
//! other sessions' logs, so it is never deleted; only the entries under the
//! session's prefix are purged.

use crate::nats_admin::stream_missing;
use crate::nats_session_log::by_layout::off_stack;
use crate::session_log_layout::CohortLocation;
use anyhow::{Context as _, Result};
use async_nats::jetstream::Context;

/// Purge every entry under `location`'s prefix; the number removed.
///
/// A missing stream holds no entries and is not created, so deleting a
/// session whose log was never written, or deleting one again, removes
/// nothing. The purge is filtered on the prefix alone, with no sequence, so
/// it removes the prefix's entries whatever their stream sequence.
pub(crate) async fn purge_cohort_log(js: &Context, location: &CohortLocation) -> Result<u64> {
    off_stack(|| purge_prefix(js, location)).await
}

async fn purge_prefix(js: &Context, location: &CohortLocation) -> Result<u64> {
    let stream = match js.get_stream(&location.stream).await {
        Ok(stream) => stream,
        Err(error) if stream_missing(&error.kind()) => return Ok(0),
        Err(error) => {
            return Err(anyhow::Error::new(error).context(format!(
                "Failed to open cohort stream '{}' to delete session log '{}'",
                location.stream, location.prefix
            )))
        }
    };
    let purged = stream
        .purge()
        .filter(location.entries_filter())
        .await
        .with_context(|| {
            format!(
                "Failed to purge session log '{}' from cohort stream '{}'",
                location.prefix, location.stream
            )
        })?;
    Ok(purged.purged)
}
