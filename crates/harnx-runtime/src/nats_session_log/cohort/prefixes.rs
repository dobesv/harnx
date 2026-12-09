//! Listing the session prefixes a cohort stream holds, and how far each
//! one's log goes.
//!
//! A prefix is found by its entry 1 alone, so one listing of the stream's
//! first-entry subjects names every prefix that holds entries. A prefix
//! with entries always has entry 1: numbering starts at 1; an append is
//! accepted only while the entry it follows is the newest under the prefix
//! (`append.rs`, `publish`), so no number is skipped; the stream has no age
//! or per-subject limit that could remove one entry on its own; and a purge
//! removes a whole prefix.

use super::tail;
use crate::nats_session_log::by_layout::off_stack;
use crate::session_log_layout::{CohortLocation, CohortStream};
use anyhow::{Context as _, Result};
use async_nats::jetstream::{self, Context, ErrorCode};
use harnx_nats_common::leader_reads;

/// The prefixes one listing of a cohort stream found.
#[derive(Debug, Default)]
pub(crate) struct CohortPrefixes {
    /// The open location of each prefix with entries.
    pub locations: Vec<CohortLocation>,
    /// Subjects the listing gave that no prefix `mint` gives could hold.
    pub unparsed: Vec<String>,
}

/// How far one prefix's log goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PrefixTail {
    /// The newest entry's number, which is how many entries the prefix holds.
    pub entries: u64,
    /// When the stream stored the newest entry, in seconds since the epoch.
    pub last_write_unix_secs: u64,
}

/// Every prefix of `stream` that holds entries, as the stream leader lists
/// them. A missing stream holds none.
pub(crate) async fn list_cohort_prefixes(
    js: &Context,
    stream: &CohortStream,
) -> Result<CohortPrefixes> {
    off_stack(|| list(js, stream)).await
}

/// The newest entry under `location`'s prefix: `None` when the prefix holds
/// none or the stream is missing.
pub(crate) async fn prefix_tail(
    js: &Context,
    location: &CohortLocation,
) -> Result<Option<PrefixTail>> {
    off_stack(|| read_tail(js, location)).await
}

async fn list(js: &Context, stream: &CohortStream) -> Result<CohortPrefixes> {
    let filter = stream.first_entries_filter();
    let subjects = match leader_reads::subjects(js, &stream.name, &filter).await {
        Ok(subjects) => subjects,
        Err(error) if stream_not_found(&error) => return Ok(CohortPrefixes::default()),
        Err(error) => {
            return Err(error.context(format!(
                "Failed to list the session logs in cohort stream '{}'",
                stream.name
            )))
        }
    };
    let mut prefixes = CohortPrefixes::default();
    for subject in subjects.into_keys() {
        match stream.location_of(&subject) {
            Some(location) => prefixes.locations.push(location),
            None => prefixes.unparsed.push(subject),
        }
    }
    Ok(prefixes)
}

async fn read_tail(js: &Context, location: &CohortLocation) -> Result<Option<PrefixTail>> {
    let Some(entry) = tail(js, location).await? else {
        return Ok(None);
    };
    let last_write_unix_secs =
        u64::try_from(entry.stored_at.unix_timestamp()).with_context(|| {
            format!(
                "Entry {} of session log '{}' was stored before the Unix epoch",
                entry.number, location.prefix
            )
        })?;
    Ok(Some(PrefixTail {
        entries: entry.number,
        last_write_unix_secs,
    }))
}

/// Whether the server refused a request because the stream does not exist.
// qual:allow(coupling, deh) reason: "leader_reads::subjects answers with anyhow, which keeps the server's refusal typed only inside its chain."
fn stream_not_found(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<jetstream::Error>())
        .any(|refusal| refusal.kind() == ErrorCode::STREAM_NOT_FOUND)
}
