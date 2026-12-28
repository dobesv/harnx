//! The number of a session's newest entry, without reading the entry.
//!
//! A question about the tail must never start a log, so the log is found
//! through [`Existing`], which creates nothing.

use super::by_layout::off_stack;
use super::cohort;
use super::existing::Existing;
use super::follow::FollowedLog;
use super::location::{resolve, Freshness, LogLocation};
use super::NatsSessionLog;
use crate::session_log_layout::CohortLocation;
use anyhow::{ensure, Result};
use async_nats::jetstream::stream::Stream;
use harnx_nats_common::leader_reads::answered_by_leader;

impl NatsSessionLog {
    /// The number of the log's newest entry, 0 for a log that holds none.
    ///
    /// A legacy session answers its stream's last sequence from the one
    /// request that opens the stream; a missing stream is an error and is
    /// never created, whatever this handle's replica count. A cohort
    /// session answers the newest entry under its prefix. A closed cohort
    /// location, or a record removed with its entries, is a deleted
    /// transcript.
    pub async fn tail_number_async(&self) -> Result<u64> {
        off_stack(|| self.tail_number_where_cached()).await
    }

    /// [`Self::tail_number_async`], from the layout the cache names.
    async fn tail_number_where_cached(&self) -> Result<u64> {
        let cached = match resolve(&self.jetstream, &self.session_id, Freshness::Cached).await? {
            LogLocation::Cohort(cached) => cached,
            LogLocation::Legacy => {
                return match self.own_stream_or_fresh().await? {
                    Existing::Legacy(stream) => Ok(last_sequence(&stream)),
                    Existing::Cohort(fresh) => off_stack(|| self.cohort_tail_number(fresh)).await,
                };
            }
        };
        off_stack(|| self.cached_cohort_tail_number(cached)).await
    }

    /// The tail at the cohort location the cache named. Only an empty prefix
    /// or a closed location sends the record to be read again: deletion
    /// purges the prefix, and a session created again may live elsewhere.
    async fn cached_cohort_tail_number(&self, cached: CohortLocation) -> Result<u64> {
        if !cached.closed {
            if let Some(tail) = cohort::tail(&self.jetstream, &cached).await? {
                return Ok(tail.number);
            }
        }
        match self.existing_after_fresh_read().await? {
            Existing::Legacy(stream) => Ok(last_sequence(&stream)),
            // The prefix was empty a moment ago.
            Existing::Cohort(fresh) if fresh == cached => Ok(0),
            Existing::Cohort(fresh) => self.cohort_tail_number(fresh).await,
        }
    }

    /// The number of the newest entry in `followed`, the log a follower was
    /// on. Unlike [`Self::tail_number_async`], this doesn't answer for
    /// another log the session has had since: it finds the log as
    /// [`Self::follow_after`] does with `same_as`, and fails as that does
    /// when the session was deleted, or deleted and created again. The one
    /// exception is a legacy session created again as a legacy one. Nothing
    /// tells the two logs apart, so this answers for the new one.
    ///
    /// The answer always comes from the stream's leader. A legacy stream that
    /// has none right now is an error.
    pub(crate) async fn tail_number_of(&self, followed: &FollowedLog) -> Result<u64> {
        off_stack(|| self.followed_tail_number(followed)).await
    }

    async fn followed_tail_number(&self, followed: &FollowedLog) -> Result<u64> {
        let location = match self.existing_same_as(Some(followed)).await? {
            Existing::Legacy(stream) => {
                // Without a leader, a replica that may lack the last entries
                // answers from its own store.
                ensure!(
                    answered_by_leader(stream.cached_info().cluster.as_ref()),
                    "The JetStream log stream '{}' of session '{}' has no leader",
                    self.stream_name,
                    self.session_id
                );
                return Ok(last_sequence(&stream));
            }
            Existing::Cohort(location) => location,
        };
        let tail = self.cohort_tail_number(location).await?;
        if tail == 0 {
            // Deleting a session purges its entries, and that may have
            // happened since the record was read. By then the record says so.
            self.existing_same_as(Some(followed)).await?;
        }
        Ok(tail)
    }

    /// The tail at an open cohort location.
    async fn cohort_tail_number(&self, location: CohortLocation) -> Result<u64> {
        Ok(cohort::tail(&self.jetstream, &location)
            .await?
            .map_or(0, |tail| tail.number))
    }
}

/// The stream's last sequence, from the info that opening it returned.
fn last_sequence(stream: &Stream) -> u64 {
    stream.cached_info().state.last_sequence
}
