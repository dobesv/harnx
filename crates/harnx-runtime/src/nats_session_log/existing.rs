//! Finding where a session's log already is, without creating anything.
//!
//! This resolves the layout the way `read_by_layout` does: the cached
//! answer, then the session's own stream, and a fresh read of the record
//! only when that stream is missing. It can't share `read_by_layout`, which
//! creates a missing legacy stream for a handle with a replica count. A
//! question about the tail, and following a log, must never start one; the
//! one operation that does, `ensure_log_async`, looks before it creates.

use super::cohort;
use super::follow::FollowedLog;
use super::location::{known_cohort, resolve, Freshness, KnownCohort, LogLocation};
use super::NatsSessionLog;
use crate::session_log_layout::CohortLocation;
use anyhow::Result;
use async_nats::jetstream::{context::GetStreamError, stream::Stream};

/// A log that already exists, found without creating anything.
pub(super) enum Existing {
    /// The session's own stream, opened.
    Legacy(Box<Stream>),
    /// An open cohort location.
    Cohort(CohortLocation),
}

impl Existing {
    /// The log a follower opened here is on.
    pub(super) fn log(&self) -> FollowedLog {
        match self {
            Self::Legacy(_) => FollowedLog::Legacy,
            Self::Cohort(location) => FollowedLog::cohort(location),
        }
    }
}

/// What one look at the session's own stream, and a record read only when
/// that stream is missing, found.
pub(super) enum Found {
    /// The session's own stream, opened.
    OwnStream(Box<Stream>),
    /// The session's own stream is missing; `location` is where a fresh
    /// read of the record puts the log, and `missing` the lookup's
    /// stream-not-found error.
    Recorded {
        location: LogLocation,
        missing: Box<GetStreamError>,
    },
}

impl NatsSessionLog {
    /// The session's own stream, and only when that is missing, where a
    /// fresh read of the record puts the log. An existing stream costs one
    /// request and no record read.
    pub(super) async fn own_stream_then_record(&self) -> Result<Found> {
        let missing = match self.look_up_stream().await? {
            Ok(stream) => return Ok(Found::OwnStream(Box::new(stream))),
            Err(missing) => missing,
        };
        Ok(Found::Recorded {
            location: resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await?,
            missing,
        })
    }

    /// For a session the cache takes for legacy: its own stream, and only
    /// when that is missing, where a fresh read of the record puts the log.
    /// A missing stream whose record still says legacy is the lookup's
    /// stream-not-found error, as a legacy required read returns it, unless
    /// this process knew the session as a cohort one whose record is gone:
    /// then its transcript was deleted. The cache already answers legacy for
    /// such a session, which is how it gets here. The fresh read has updated
    /// the cache by then, so a session created again as a legacy one, whose
    /// record clears what the cache remembered, gets the error it always did.
    pub(super) async fn own_stream_or_fresh(&self) -> Result<Existing> {
        match self.own_stream_then_record().await? {
            Found::OwnStream(stream) => Ok(Existing::Legacy(stream)),
            Found::Recorded {
                location: LogLocation::Cohort(fresh),
                ..
            } => self.open_location(fresh),
            Found::Recorded {
                location: LogLocation::Legacy,
                ..
            } if known_cohort(&self.jetstream, &self.session_id) == Some(KnownCohort::Deleted) => {
                Err(cohort::deleted(&self.session_id))
            }
            Found::Recorded {
                location: LogLocation::Legacy,
                missing,
            } => Err(anyhow::Error::new(*missing).context(format!(
                "The JetStream log stream '{}' of session '{}' does not exist",
                self.stream_name, self.session_id
            ))),
        }
    }

    /// Where a fresh read of the record puts the log, once the cohort
    /// location the cache named turned out closed or empty, or for a
    /// follower that was on a cohort log, whatever the cache says. The
    /// record is gone, or the session was created again as a legacy one,
    /// when it says legacy; only the latter has a stream.
    pub(super) async fn existing_after_fresh_read(&self) -> Result<Existing> {
        match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
            LogLocation::Legacy => self
                .find_stream()
                .await?
                .map(|stream| Existing::Legacy(Box::new(stream)))
                .ok_or_else(|| cohort::deleted(&self.session_id)),
            LogLocation::Cohort(fresh) => self.open_location(fresh),
        }
    }

    /// A closed location is a deleted transcript.
    fn open_location(&self, location: CohortLocation) -> Result<Existing> {
        if location.closed {
            return Err(cohort::deleted(&self.session_id));
        }
        Ok(Existing::Cohort(location))
    }
}
