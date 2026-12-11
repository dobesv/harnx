//! Appending through a cut, to the log it pinned.
//!
//! `NatsSessionLog`'s own appends go wherever the session's record now
//! points, so a writer that decided from a cut would follow a session
//! deleted and created again into its new log. These appends refuse that
//! with [`ObserverIdentityLost`] instead.
//!
//! A cohort cut's append lands only under the prefix it pinned. A legacy
//! cut's append checks the session's own stream before it publishes, and a
//! cut that saw no stream checks the record too: a stream that was deleted
//! or created again is refused, and no stream is created for a session
//! already deleted. Those checks and the publish are separate requests, so
//! a legacy session deleted, or deleted and created again holding as many
//! entries, between them still receives the entry. The identity check after
//! every append then reports it as a refusal.

use super::{DurableObserver, ObservedLog, ObserverCut, ObserverIdentityLost};
use crate::nats_session_log::by_layout::off_stack;
use crate::nats_session_log::cohort::{self, Appended};
use crate::nats_session_log::location::{resolve, Freshness, LogLocation};
use crate::nats_session_log::{
    is_sequence_conflict, is_stream_not_found, log_ended, names_a_foreign_location,
    serialize_entry, NatsSessionLog,
};
use crate::session_log_layout::CohortLocation;
use anyhow::{bail, ensure, Result};
use bytes::Bytes;
use harnx_core::session::SessionLogEntry;
use harnx_nats_common::recovery::{retry_until, RECOVERY_TIMEOUT};
use std::future::Future;
use tokio::time::Instant;

impl ObserverCut {
    /// Append `entry` to the log this cut pinned.
    /// `expected_tail`: `Some(n)` appends only while the log holds exactly
    /// `n` entries; `None` appends after whatever the tail is.
    /// `Ok(Some(number))`: stored as entry `number`, and the cut was still
    /// the session's when checked after the append, or that check failed
    /// for a reason other than identity. `Ok(None)`: the tail is not
    /// `expected_tail` (never for `None`). `Err` downcasting to
    /// [`ObserverIdentityLost`]: the pinned log is not the session's, before
    /// the append or right after it. An entry stored in a log that stopped
    /// being the session's is reported as a refusal, so no writer acts on it.
    pub(crate) async fn try_append(
        &self,
        log: &NatsSessionLog,
        entry: &SessionLogEntry,
        expected_tail: Option<u64>,
        message_id: &str,
    ) -> Result<Option<u64>> {
        let identity = self.identity();
        ensure!(
            log.storage_key() == identity.storage_key,
            "Observer cut of session '{}' cannot append to session '{}'",
            identity.storage_key,
            log.storage_key()
        );
        let append = PinnedAppend {
            observer: &self.observer,
            log,
            entry,
            expected_tail,
            message_id,
        };
        off_stack(|| async move {
            match append.to_pinned_log().await? {
                Some(number) => self.confirm_stored(number).await,
                None => Ok(None),
            }
        })
        .await
    }

    /// Entry `number` is stored: check that the cut is still the session's.
    /// A failed read is not a lost identity, and the entry it was meant to
    /// confirm stands, so it is answered as stored.
    async fn confirm_stored(&self, number: u64) -> Result<Option<u64>> {
        match self.validate().await {
            Ok(()) => Ok(Some(number)),
            Err(error) if lost_identity(&error) => Err(error),
            Err(error) => {
                log::warn!(
                    "Could not check session '{}' after appending entry {number} through an observer cut; the entry stands: {error:#}",
                    self.identity().storage_key
                );
                Ok(Some(number))
            }
        }
    }
}

/// One append's arguments, shared by the pin kinds.
struct PinnedAppend<'a> {
    observer: &'a DurableObserver,
    log: &'a NatsSessionLog,
    entry: &'a SessionLogEntry,
    expected_tail: Option<u64>,
    message_id: &'a str,
}

impl PinnedAppend<'_> {
    async fn to_pinned_log(&self) -> Result<Option<u64>> {
        match &self.observer.identity.log {
            Some(ObservedLog::Cohort {
                stream,
                prefix,
                incarnation,
            }) => {
                let location = CohortLocation {
                    stream: stream.clone(),
                    prefix: prefix.clone(),
                    incarnation: incarnation.clone(),
                    closed: false,
                };
                self.to_prefix(&location).await
            }
            Some(ObservedLog::Legacy { stream_created_at }) => {
                retrying(|| self.check_pinned_stream(*stream_created_at)).await?;
                self.publish().await
            }
            None => {
                retrying(|| self.prepare_first_stream()).await?;
                self.publish().await
            }
        }
    }

    /// The open location the cut pinned. Each incarnation has its own
    /// prefix, so `cohort::append` sees a session created again as a record
    /// naming another location, and nothing is written elsewhere.
    async fn to_prefix(&self, location: &CohortLocation) -> Result<Option<u64>> {
        let payload = Bytes::from(serialize_entry(self.entry)?);
        let writer = self.log.cohort_writer();
        let appending = off_stack(|| {
            cohort::append(
                &writer,
                location,
                payload,
                self.expected_tail,
                self.message_id,
            )
        });
        match appending.await? {
            Appended::Entry(number) => Ok(Some(number)),
            Appended::Conflict => Ok(None),
            Appended::Moved(_) => Err(ObserverIdentityLost::StreamChanged.into()),
        }
    }

    /// The session's own stream, only while it is the generation the cut
    /// saw. A missing one was deleted with the session and is never made
    /// again here.
    async fn check_pinned_stream(&self, created_at: time::OffsetDateTime) -> Result<()> {
        let stream = self.log.find_stream().await?;
        ensure!(
            stream.is_some_and(|stream| stream.cached_info().created == created_at),
            ObserverIdentityLost::StreamChanged
        );
        Ok(())
    }

    /// The cut saw no stream: a legacy session before its first entry. The
    /// record, read through the cut's own observer, must still be the
    /// incarnation the cut pinned and still say legacy; that is what makes a
    /// stream that exists now the session's first one. A missing one is
    /// made after a fresh read through the location cache, which
    /// `ensure_stream` consults and which may still hold an answer from
    /// before the session was created again. `ensure_stream` reads the
    /// record once more before it creates the stream, and refuses a session
    /// deleted since.
    async fn prepare_first_stream(&self) -> Result<()> {
        ensure!(
            self.observer.read_metadata().await?.is_none(),
            ObserverIdentityLost::StreamChanged
        );
        if self.log.find_stream().await?.is_some() {
            return Ok(());
        }
        let log = self.log;
        if let LogLocation::Cohort(_) =
            resolve(log.jetstream(), log.storage_key(), Freshness::Fresh).await?
        {
            bail!(ObserverIdentityLost::StreamChanged);
        }
        log.ensure_stream().await.map_err(first_stream_refusal)?;
        Ok(())
    }

    async fn publish(&self) -> Result<Option<u64>> {
        let message_id = self.message_id.to_owned();
        match self
            .log
            .publish_legacy(self.entry, message_id, self.expected_tail)
            .await
        {
            Ok(number) => Ok(Some(number)),
            Err(error) if is_sequence_conflict(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

/// Run `prepare` until it succeeds, retrying broker failures for as long as
/// `NatsSessionLog`'s own appends retry opening a stream. Each attempt checks
/// the pin again. It stops at once on an answer that waiting won't change: a
/// lost identity, a missing stream a handle may not create, a record naming
/// a log that isn't the session's, or a deleted session.
async fn retrying<Prepare>(prepare: impl FnMut() -> Prepare) -> Result<()>
where
    Prepare: Future<Output = Result<()>>,
{
    retry_until(Instant::now() + RECOVERY_TIMEOUT, prepare, |error| {
        !lost_identity(error)
            && !is_stream_not_found(error)
            && !names_a_foreign_location(error)
            && !log_ended(error)
    })
    .await
}

/// `ensure_stream`'s error for the cut's first stream, as the cut reports
/// it. A session deleted between the cut's own record check and the
/// creation is refused as deleted there, which to a cut is a session that is
/// gone. Any other error is returned unchanged.
pub(super) fn first_stream_refusal(error: anyhow::Error) -> anyhow::Error {
    if log_ended(&error) {
        ObserverIdentityLost::SessionMissing.into()
    } else {
        error
    }
}

/// Whether `error` is, or was caused by, an [`ObserverIdentityLost`].
fn lost_identity(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<ObserverIdentityLost>())
}
