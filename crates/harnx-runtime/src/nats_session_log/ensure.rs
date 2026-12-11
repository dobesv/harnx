//! Making a session's log appendable by handles that only open logs.
//!
//! A legacy log exists once its session's own stream does. A cohort log
//! exists once its metadata record names an open location; the shared
//! stream that location is in may still be missing, and a handle with no
//! replica count can't create it. This creates whichever is missing, and
//! looks before it creates: the session's own stream first, then a fresh
//! read of the record, so a cohort session never gets a `SESSION_<hash>`
//! stream and a closed location is refused. Once a deleted session's record
//! is gone, the record reads as legacy. A process that knew the session as
//! cohort refuses it as deleted, and so does one that never read its record,
//! from the deletion marker the purge left at the record's key, while the
//! marker lasts: `ensure_stream` reads the record again before it creates
//! the session's own stream.

use super::by_layout::off_stack;
use super::cohort;
use super::existing::Found;
use super::location::{resolve, Freshness, LogLocation};
use super::NatsSessionLog;
use anyhow::{bail, Result};

impl NatsSessionLog {
    /// Make the log exist, so that a handle that only opens existing logs
    /// can append to it. Requires a replica count.
    ///
    /// An existing own stream is a legacy log, found with one request and no
    /// record read. Otherwise the record is read fresh: legacy, or no record,
    /// creates the session's own stream; an open cohort location creates or
    /// opens its cohort stream; a closed one is a deleted transcript.
    pub async fn ensure_log_async(&self) -> Result<()> {
        off_stack(|| self.ensure_where_cached()).await
    }

    /// [`Self::ensure_log_async`], from the layout the cache names.
    async fn ensure_where_cached(&self) -> Result<()> {
        let Some(replicas) = self.creation_replicas else {
            bail!(
                "The log handle of session '{}' has no creation replica count, so it cannot ensure the log",
                self.session_id
            );
        };
        let recorded = match resolve(&self.jetstream, &self.session_id, Freshness::Cached).await? {
            LogLocation::Legacy => match self.own_stream_then_record().await? {
                Found::OwnStream(_) => return Ok(()),
                Found::Recorded { location, .. } => location,
            },
            // A cached location can belong to a session deleted since, whose
            // stream must not be made again.
            LogLocation::Cohort(_) => {
                resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await?
            }
        };
        match recorded {
            LogLocation::Legacy => self.ensure_stream().await.map(drop),
            LogLocation::Cohort(loc) if loc.closed => Err(cohort::deleted(&self.session_id)),
            LogLocation::Cohort(loc) => {
                off_stack(|| cohort::open_or_create_stream(&self.jetstream, &loc, replicas)).await
            }
        }
    }
}
