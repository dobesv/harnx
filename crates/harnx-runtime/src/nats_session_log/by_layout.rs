//! Sending a read to the layout the session's metadata names, and checking a
//! cached answer against the record again before a read reports nothing.

use super::cohort::{self, Latest};
use super::location::{resolve, Freshness, LogLocation};
use super::NatsSessionLog;
use crate::nats_admin::stream_missing;
use crate::session_log_layout::CohortLocation;
use anyhow::{bail, Result};
use async_nats::jetstream::stream::Stream;
use harnx_core::session::SessionLogEntry;
use std::future::Future;
use std::pin::Pin;

/// What a read answers when a fresh read of the metadata says the session's
/// transcript was deleted.
#[derive(Clone, Copy)]
pub(super) enum IfDeleted {
    Fail,
    ReadEmpty,
}

impl IfDeleted {
    fn deleted_read<T: Default>(self, storage_key: &str) -> Result<T> {
        match self {
            Self::Fail => Err(cohort::deleted(storage_key)),
            Self::ReadEmpty => Ok(T::default()),
        }
    }
}

/// How many times a required read of a cohort log may find it changed under
/// the read before it gives up.
const REQUIRED_READ_ATTEMPTS: u32 = 3;

/// The session's own stream as a legacy read opens it.
enum LegacyRead {
    /// `None`: the stream is missing and this handle only opens logs that
    /// exist.
    Opened(Option<Box<Stream>>),
    /// The stream is missing because the session's log is a cohort one now.
    Moved(CohortLocation),
}

/// The future `start` returns, on the heap.
///
/// An unoptimized build gives every future a function creates its own place
/// in that function's stack frame, so each caller in a chain pays for a
/// future's size several times over. The server's deepest call chains leave
/// little of a worker thread's stack, and the cohort paths' futures were
/// enough to overflow it from reads of legacy logs, which never run them. So
/// each operation's future is boxed where it starts, and its callers hold a
/// pointer. Within an operation, the paths only a cohort session takes are
/// boxed again, so that a legacy session's frames don't carry them.
///
/// `start` is called in this function's frame, which is gone by the time
/// the future is polled.
pub(super) fn off_stack<F: Future>(start: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(start())
}

impl NatsSessionLog {
    /// Run `cohort` on a cohort session's log and `legacy` on a legacy one,
    /// with the stream `legacy` reads (`None`: missing, for a handle that
    /// only opens logs that exist). `cohort` answers `None` when the
    /// session's prefix holds no entries.
    ///
    /// Only then, for a closed location, or for a missing legacy stream, is
    /// the metadata read again before the read is answered: a cached answer
    /// can belong to a session that was deleted and created again in another
    /// layout or place, and deletion purges the prefix or the stream. A
    /// prefix with entries is still the session's, so a poll past its tail
    /// costs no metadata read, and an existing legacy stream costs none.
    pub(super) async fn read_by_layout<T, Legacy, Cohort>(
        &self,
        if_deleted: IfDeleted,
        legacy: impl Fn(Option<Stream>) -> Legacy,
        cohort: impl Fn(CohortLocation) -> Cohort,
    ) -> Result<T>
    where
        T: Default,
        Legacy: Future<Output = Result<T>>,
        Cohort: Future<Output = Result<Option<T>>>,
    {
        off_stack(|| self.read_where_cached(if_deleted, legacy, cohort)).await
    }

    /// [`Self::read_by_layout`], from the layout the cache names.
    async fn read_where_cached<T, Legacy, Cohort>(
        &self,
        if_deleted: IfDeleted,
        legacy: impl Fn(Option<Stream>) -> Legacy,
        cohort: impl Fn(CohortLocation) -> Cohort,
    ) -> Result<T>
    where
        T: Default,
        Legacy: Future<Output = Result<T>>,
        Cohort: Future<Output = Result<Option<T>>>,
    {
        let cached = match resolve(&self.jetstream, &self.session_id, Freshness::Cached).await? {
            LogLocation::Legacy => {
                return match self.open_legacy_for_read().await? {
                    LegacyRead::Opened(stream) => legacy(stream.map(|stream| *stream)).await,
                    LegacyRead::Moved(fresh) => {
                        off_stack(|| self.read_fresh(if_deleted, fresh, cohort)).await
                    }
                }
            }
            LogLocation::Cohort(loc) => loc,
        };
        off_stack(|| self.read_cohort(if_deleted, cached, legacy, cohort)).await
    }

    /// Read the log at the cohort location the cache named.
    async fn read_cohort<T, Legacy, Cohort>(
        &self,
        if_deleted: IfDeleted,
        cached: CohortLocation,
        legacy: impl Fn(Option<Stream>) -> Legacy,
        cohort: impl Fn(CohortLocation) -> Cohort,
    ) -> Result<T>
    where
        T: Default,
        Legacy: Future<Output = Result<T>>,
        Cohort: Future<Output = Result<Option<T>>>,
    {
        if !cached.closed {
            if let Some(answer) = cohort(cached.clone()).await? {
                return Ok(answer);
            }
        }
        match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
            LogLocation::Legacy => legacy(self.open_stream_for_read().await?).await,
            LogLocation::Cohort(fresh) if fresh == cached && !fresh.closed => Ok(T::default()),
            LogLocation::Cohort(fresh) => self.read_fresh(if_deleted, fresh, cohort).await,
        }
    }

    /// Read where a fresh read of the metadata put the log.
    async fn read_fresh<T, Cohort>(
        &self,
        if_deleted: IfDeleted,
        fresh: CohortLocation,
        cohort: impl Fn(CohortLocation) -> Cohort,
    ) -> Result<T>
    where
        T: Default,
        Cohort: Future<Output = Result<Option<T>>>,
    {
        if fresh.closed {
            return if_deleted.deleted_read(&self.session_id);
        }
        Ok(cohort(fresh).await?.unwrap_or_default())
    }

    /// Open the session's own stream with the request `ensure_stream` starts
    /// with, so a stream that exists costs nothing extra. A missing one is
    /// checked against a fresh read of the metadata before it is created or
    /// read as empty; while the record still says legacy, the read goes on as
    /// it always has.
    async fn open_legacy_for_read(&self) -> Result<LegacyRead> {
        if let Some(stream) = self.find_stream().await? {
            return Ok(LegacyRead::Opened(Some(Box::new(stream))));
        }
        match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
            LogLocation::Cohort(loc) => Ok(LegacyRead::Moved(loc)),
            LogLocation::Legacy if self.creation_replicas.is_none() => Ok(LegacyRead::Opened(None)),
            LogLocation::Legacy => {
                let stream = self.open_stream_for_read().await?;
                Ok(LegacyRead::Opened(stream.map(Box::new)))
            }
        }
    }

    /// A deleted transcript reads as empty to a handle that only opens logs
    /// that exist, as a missing stream always has; a handle that may create
    /// one gets an error, so that a read never starts a deleted session
    /// again. Reads that error on a missing legacy stream use
    /// [`IfDeleted::Fail`].
    pub(super) fn optional_read(&self) -> IfDeleted {
        match self.creation_replicas {
            None => IfDeleted::ReadEmpty,
            Some(_) => IfDeleted::Fail,
        }
    }

    /// Read a retained admission transcript. For a legacy session, a deleted
    /// stream or an empty retention gap is refused instead of being treated
    /// as a new session.
    ///
    /// A cohort log is read only where a fresh read of the metadata puts it,
    /// so a closed location or a removed record fails the read. So does a
    /// missing legacy stream whose record still says legacy, a missing
    /// cohort stream, and a log that keeps changing while it is read.
    ///
    /// A cohort log exists once its record names an open location; nothing
    /// else marks it as started. So an open location whose stream exists
    /// and whose prefix holds no entries is an empty transcript, and a
    /// prefix whose entries were purged while the record still names it
    /// reads as empty too: this read cannot tell it from a session that has
    /// not written yet.
    pub async fn load_events_latest_required_async(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        off_stack(|| self.required_read()).await
    }

    /// [`Self::load_events_latest_required_async`], from the layout the cache
    /// names.
    async fn required_read(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        if resolve(&self.jetstream, &self.session_id, Freshness::Cached).await?
            == LogLocation::Legacy
        {
            return self.required_legacy_read().await;
        }
        match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
            LogLocation::Legacy => {
                let stream = self.required_own_stream().await?;
                self.legacy_latest_required(stream).await
            }
            LogLocation::Cohort(fresh) => off_stack(|| self.required_cohort_read(&fresh)).await,
        }
    }

    /// A required read of the session's own stream. A missing stream is
    /// checked against a fresh read of the metadata; while the record still
    /// says legacy, it is the error it always was, unless this process knew
    /// the session as cohort: then its transcript was deleted.
    async fn required_legacy_read(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        match self.jetstream.get_stream(&self.stream_name).await {
            Ok(stream) => self.legacy_latest_required(stream).await,
            Err(error) if stream_missing(&error.kind()) => {
                match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
                    LogLocation::Cohort(fresh) => {
                        off_stack(|| self.required_cohort_read(&fresh)).await
                    }
                    LogLocation::Legacy => Err(self.missing_own_stream(error)),
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    /// A required read of the cohort location a fresh read of the metadata
    /// named. An open location with no entries is an empty transcript when
    /// the record, read again, still names it and its stream exists. A log
    /// that stopped holding its entries during the read, or an empty one the
    /// record no longer names, was deleted, and perhaps created again,
    /// meanwhile, so the read starts over where the record now points, a few
    /// times at most.
    async fn required_cohort_read(
        &self,
        fresh: &CohortLocation,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        self.required_cohort_read_by(fresh, move |at| async move {
            cohort::latest(&self.jetstream, &at).await
        })
        .await
    }

    /// [`Self::required_cohort_read`], reading each location it tries with
    /// `read`, so a test can make the log change under the read on cue.
    pub(super) async fn required_cohort_read_by<Read>(
        &self,
        fresh: &CohortLocation,
        read: impl Fn(CohortLocation) -> Read,
    ) -> Result<Vec<(u64, SessionLogEntry)>>
    where
        Read: Future<Output = Result<Latest>>,
    {
        let mut at = fresh.clone();
        let mut changes = 0;
        loop {
            if at.closed {
                return Err(cohort::deleted(&self.session_id));
            }
            // Where the record points once the log turned out changed, if
            // the read already looked.
            let recorded = match read(at.clone()).await? {
                Latest::Entries(found) => return Ok(found),
                // The location was read fresh before the read, but a
                // deletion since then may have closed or removed the record
                // and purged the prefix, in a stream other sessions keep.
                Latest::Empty => match self.fresh_location().await? {
                    LogLocation::Cohort(now) if now == at => {
                        return self.empty_cohort_log(&at).await
                    }
                    now => Some(now),
                },
                Latest::Changed => None,
            };
            changes += 1;
            if changes == REQUIRED_READ_ATTEMPTS {
                bail!(
                    "session log '{}' kept changing during a required read",
                    at.prefix
                );
            }
            let recorded = match recorded {
                Some(recorded) => recorded,
                None => self.fresh_location().await?,
            };
            match recorded {
                LogLocation::Legacy => {
                    let stream = self.required_own_stream().await?;
                    return self.legacy_latest_required(stream).await;
                }
                LogLocation::Cohort(now) => at = now,
            }
        }
    }

    /// Where a fresh read of the record puts the log.
    async fn fresh_location(&self) -> Result<LogLocation> {
        resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await
    }

    /// An open location with no entries is an empty transcript, unless its
    /// stream is missing. A session's log gets its stream before anything
    /// can be written to it (`ensure_log_async` or the first append), so a
    /// missing stream is not taken for a session that hasn't written yet.
    async fn empty_cohort_log(&self, at: &CohortLocation) -> Result<Vec<(u64, SessionLogEntry)>> {
        cohort::stream_for_required_read(&self.jetstream, at, &self.session_id).await?;
        Ok(Vec::new())
    }
}
