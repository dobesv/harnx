//! Sending a read to the layout the session's metadata names, and checking a
//! cached answer against the record again before a read reports nothing.

use super::cohort;
use super::location::{resolve, Freshness, LogLocation};
use super::NatsSessionLog;
use crate::nats_admin::stream_missing;
use crate::session_log_layout::CohortLocation;
use anyhow::Result;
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
    /// missing legacy stream whose record still says legacy. An open cohort
    /// location whose prefix holds no entries reads as an empty transcript,
    /// though: a legacy session gets an empty stream when it is created, so
    /// a missing one means lost entries, but a cohort session has no such
    /// marker, and a session that never started looks the same as one whose
    /// entries were lost. That is safe while nothing creates cohort sessions;
    /// what marks a started cohort log has to be settled before anything
    /// does.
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
                let stream = self.jetstream.get_stream(&self.stream_name).await?;
                self.legacy_latest_required(stream).await
            }
            LogLocation::Cohort(fresh) => off_stack(|| self.required_cohort_read(&fresh)).await,
        }
    }

    /// A required read of the session's own stream. A missing stream is
    /// checked against a fresh read of the metadata; while the record still
    /// says legacy, it is the error it always was.
    async fn required_legacy_read(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        match self.jetstream.get_stream(&self.stream_name).await {
            Ok(stream) => self.legacy_latest_required(stream).await,
            Err(error) if stream_missing(&error.kind()) => {
                match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
                    LogLocation::Cohort(fresh) => {
                        off_stack(|| self.required_cohort_read(&fresh)).await
                    }
                    LogLocation::Legacy => Err(error.into()),
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    /// A required read of the cohort location a fresh read of the metadata
    /// named. An open location with no entries answers an empty transcript,
    /// whether the session never started, its entries were lost, or its log
    /// was purged during the read: nothing marks a started cohort log yet,
    /// which is safe only while nothing creates cohort sessions.
    async fn required_cohort_read(
        &self,
        fresh: &CohortLocation,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        if fresh.closed {
            return Err(cohort::deleted(&self.session_id));
        }
        Ok(cohort::entries_after(&self.jetstream, fresh, 0)
            .await?
            .unwrap_or_default())
    }
}
