//! Payload-free, incarnation-pinned cuts for read-only observers.
//!
//! A stream handle addresses a name, not a generation. Metadata checks
//! bracket a cut's capture and each `read_window` page of up to 1,000
//! entries, not each record; a cursor's pages are checked only after they
//! are read. A session deleted and recreated mid-read may fail that read or
//! show stale content, but appends stay fenced. Dropping a read future
//! cancels it; no producer task is spawned.
//!
//! The session's metadata record says which layout its log uses. A legacy
//! cut is bounded by its own `SESSION_<hash>` stream's sequences and pinned to
//! that stream's creation time. A cohort cut is bounded by the session's entry
//! numbers and pinned to the location and incarnation the record names; it
//! never reads a shared cohort stream's sequences. Capturing a cohort cut
//! reads the newest entry under the prefix, the one broker request that
//! answers a prefix's tail. It discards that payload undecoded. Identity
//! checks of a cohort observer read only the record.
//!
//! A writer that decides from a cut appends through
//! [`ObserverCut::try_append`], never through `NatsSessionLog`'s own appends:
//! those go wherever the record now points, which for a session deleted and
//! created again is a log the cut never saw. `try_append` refuses once the
//! pinned log is no longer the session's; the module `pinned_append` says
//! how far that holds for each layout.

mod cohort_log;
mod forward;
mod identity;
mod legacy;
mod pinned_append;
#[cfg(test)]
mod pinned_append_tests;

pub use forward::{ForwardEntry, ForwardRead, FORWARD_BATCH_BYTES, FORWARD_BATCH_MESSAGES};
pub use identity::{ObservedLog, ObserverIdentity, ObserverIdentityLost};

use super::{LogWindow, NatsSessionLog};
use crate::nats_session_metadata::{session_log_location, SessionMetadata, SessionMetadataStore};
use crate::session_log_layout::CohortLocation;
use anyhow::{ensure, Result};
use async_nats::jetstream::stream::Stream;
use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use harnx_core::session::SessionLogEntry;

/// A cohort window of this many entries or fewer is read by number. Each
/// costs one request; a consumer costs four (the first entry's lookup,
/// creation, a pull and deletion), so live follow and interrupt polls,
/// which mostly find one or two new entries, don't open one per poll. A
/// legacy window always uses a consumer: a legacy point read costs two
/// requests and fails on a hole.
const WINDOW_BY_NUMBER: u64 = 3;

/// Captures successive cuts without ever rebinding a known stream generation.
/// An initially absent stream can be adopted only by a later, revalidated cut
/// or by [`DurableObserver::refresh_identity`].
#[derive(Clone)]
pub struct DurableObserver {
    log: NatsSessionLog,
    store: SessionMetadataStore,
    identity: ObserverIdentity,
}

/// Immutable read boundary in entry numbers. Contains no decoded history bodies.
#[derive(Clone)]
pub struct ObserverCut {
    observer: DurableObserver,
    bounds: ObserverBounds,
}

#[derive(Clone)]
struct ObserverBounds {
    upper_sequence: u64,
    retained_tail: u64,
    /// How many entries the log held through `upper_sequence` at capture.
    retained_entries: u64,
}

/// Discovery progress, not delivery authority. Polling must never advance the
/// writer's advisory fence: only ordered authoritative output can do that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObserverCursor {
    identity: Option<ObserverIdentity>,
    scanned_through: u64,
    last_read_sequence: u64,
}

/// The log a fresh metadata read names, opened without reading entries.
enum CurrentLog {
    /// `None`: the session's own stream doesn't exist. Boxed: a stream
    /// handle carries its cached INFO.
    Legacy(Option<Box<Stream>>),
    Cohort(CohortLocation),
}

impl DurableObserver {
    pub fn new(
        log: NatsSessionLog,
        store: SessionMetadataStore,
        metadata_created_at: DateTime<Utc>,
    ) -> Self {
        let storage_key = log.storage_key().to_owned();
        Self {
            log,
            store,
            identity: ObserverIdentity {
                storage_key,
                metadata_created_at,
                log: None,
            },
        }
    }

    /// Capture the current upper bound and retained tail. A legacy capture
    /// uses only STREAM.INFO, never MSG.GET; deleted-sequence metadata can
    /// grow with the number of retention holes. A cohort capture reads the
    /// prefix's tail entry.
    pub async fn capture_cut(&mut self) -> Result<ObserverCut> {
        self.capture_cut_through(u64::MAX).await
    }

    /// Freeze a receipt's prefix even when the log has advanced.
    pub async fn capture_cut_through(&mut self, through_seq: u64) -> Result<ObserverCut> {
        let location = self.read_metadata().await?;
        self.capture_located(location, through_seq).await
    }

    /// [`Self::capture_cut_through`] starting from `metadata`, a record the
    /// caller has just read, in place of reading it again. The record is
    /// still read after the capture.
    pub async fn capture_cut_through_with(
        &mut self,
        metadata: &SessionMetadata,
        through_seq: u64,
    ) -> Result<ObserverCut> {
        metadata.validate_storage_key(self.log.storage_key())?;
        let location = self.check_metadata(metadata)?;
        self.capture_located(location, through_seq).await
    }

    async fn capture_located(
        &mut self,
        location: Option<CohortLocation>,
        through_seq: u64,
    ) -> Result<ObserverCut> {
        let (log, bounds) = match &location {
            None => self.capture_legacy(through_seq).await?,
            Some(location) => Box::pin(self.capture_cohort(location, through_seq)).await?,
        };
        ensure!(
            self.read_metadata().await? == location,
            ObserverIdentityLost::StreamChanged
        );
        // Adoption happens only after all checks succeed. Failed/cancelled
        // capture leaves the previously pinned observer unchanged.
        let mut observer = self.clone();
        observer.identity.log = log;
        // A cohort cut is pinned by the record alone, which the read above
        // just rechecked; validating again would only repeat it. A legacy
        // cut still has to recheck its stream's identity.
        if location.is_none() {
            observer.validate().await?;
        }
        *self = observer.clone();
        Ok(ObserverCut { observer, bounds })
    }

    /// Read the record fresh, check it is still the authorized incarnation
    /// and names the pinned layout, and return its cohort location (`None`
    /// for a legacy session).
    async fn read_metadata(&self) -> Result<Option<CohortLocation>> {
        let record = self
            .store
            .get(self.log.storage_key())
            .await?
            .ok_or(ObserverIdentityLost::SessionMissing)?;
        self.check_metadata(&record.metadata)
    }

    /// Check a record is the authorized incarnation and names the pinned
    /// layout, and return its cohort location.
    fn check_metadata(&self, metadata: &SessionMetadata) -> Result<Option<CohortLocation>> {
        ensure!(
            metadata.created_at == self.identity.metadata_created_at,
            ObserverIdentityLost::SessionChanged
        );
        let location = session_log_location(metadata)?;
        let same_log = match (&self.identity.log, &location) {
            (None, _) | (Some(ObservedLog::Legacy { .. }), None) => true,
            (Some(pinned @ ObservedLog::Cohort { .. }), Some(location)) => pinned.pins(location),
            _ => false,
        };
        // A closed location is a deleted transcript, like a missing legacy
        // stream whose record remains.
        ensure!(
            same_log && !location.as_ref().is_some_and(|location| location.closed),
            ObserverIdentityLost::StreamChanged
        );
        Ok(location)
    }

    /// Fresh checks; a cached Stream::cached_info alone is never authority.
    pub async fn validate(&self) -> Result<()> {
        self.validated_log().await.map(|_| ())
    }

    /// Recheck identity and adopt a log first seen absent, reading no
    /// entries and leaving every earlier cut unchanged. A legacy session
    /// costs one STREAM.INFO; a cohort session only the record.
    pub async fn refresh_identity(&mut self) -> Result<()> {
        self.identity.log = match self.validated_log().await? {
            CurrentLog::Legacy(stream) => stream.map(|stream| ObservedLog::Legacy {
                stream_created_at: stream.cached_info().created,
            }),
            CurrentLog::Cohort(location) => Some(ObservedLog::from(location)),
        };
        Ok(())
    }

    async fn validated_log(&self) -> Result<CurrentLog> {
        match self.read_metadata().await? {
            None => {
                let stream = self.open_stream().await?;
                self.check_stream(stream.as_ref().map(|stream| stream.cached_info()))?;
                // An immutable absent-stream cut stays empty, even if a first stream
                // now exists. Only capture_cut and refresh_identity may adopt that
                // stream for later work.
                ensure!(
                    self.read_metadata().await?.is_none(),
                    ObserverIdentityLost::StreamChanged
                );
                Ok(CurrentLog::Legacy(stream.map(Box::new)))
            }
            // The record alone pins a cohort log; the reads that follow
            // check the entries they return.
            Some(location) => Ok(CurrentLog::Cohort(location)),
        }
    }
}

impl ObserverCut {
    /// Continue bounded discovery under this cut's pinned incarnation.
    pub fn durable_observer(&self) -> DurableObserver {
        self.observer.clone()
    }

    pub fn identity(&self) -> &ObserverIdentity {
        &self.observer.identity
    }

    /// The metadata store this cut's incarnation was pinned against.
    pub(crate) fn metadata_store(&self) -> &SessionMetadataStore {
        &self.observer.store
    }

    /// Highest entry number this cut covers (a legacy stream sequence).
    pub fn upper_sequence(&self) -> u64 {
        self.bounds.upper_sequence
    }

    /// Greatest retained sequence at capture, not physical H after tail deletes.
    pub fn retained_tail(&self) -> u64 {
        self.bounds.retained_tail
    }

    /// How many entries the log held through [`Self::upper_sequence`] when
    /// this cut was captured. A cohort log holds every number through it; a
    /// legacy stream fewer when records were deleted. A plan of this cut
    /// with more entries holds some that are gone.
    pub fn retained_entries(&self) -> u64 {
        self.bounds.retained_entries
    }

    pub async fn validate(&self) -> Result<()> {
        self.observer.validate().await
    }

    /// Revalidate the same incarnation and capture no later than this old cut.
    /// Consumers must separately check that previously referenced rows remain.
    pub async fn capture_prefix(&self, through_seq: u64) -> Result<Self> {
        self.observer
            .clone()
            .capture_cut_through(through_seq.min(self.upper_sequence()))
            .await
    }

    /// One bounded page through immutable H, read forward from one
    /// consumer between two identity checks. In a legacy stream, holes in
    /// the stream sequence advance scanned_through. A cohort log numbers its
    /// entries without gaps, so a missing entry number fails the page with
    /// [`ObserverIdentityLost`] instead, after a record recheck.
    /// Transport/decode/identity failures expose no partial page.
    pub async fn read_window(&self, after_sequence: u64) -> Result<LogWindow> {
        self.observer.validate().await?;
        self.read_checked_window(after_sequence).await
    }

    /// [`Self::read_window`] without the identity check before the read,
    /// for a reader that checked this cut after its last read. The check
    /// after the read is the one that clears the page: the forward read
    /// itself refuses a stream or prefix other than the pinned one.
    async fn read_checked_window(&self, after_sequence: u64) -> Result<LogWindow> {
        let window = if after_sequence >= self.bounds.upper_sequence {
            LogWindow::default()
        } else {
            self.forward_window(after_sequence).await?
        };
        self.observer.validate().await?;
        log::debug!(target: "harnx_observer_resources", "observer_resource window_records={} window_raw_bytes={} window_record_limit={} window_byte_limit={}", window.entries.len(), window.scanned_bytes(), super::window::SCAN_RECORD_LIMIT, super::window::SCAN_BYTE_LIMIT);
        Ok(window)
    }

    /// The entries after `after` until either cap stops the page or the read
    /// passes H. A page stopped by a cap drops its read, whose consumer is
    /// then deleted in the background. Type-erased: auto-trait checks through
    /// the consumer's concrete future overflow rustc's recursion limit in
    /// crates that call this one.
    fn forward_window(&self, after: u64) -> BoxFuture<'_, Result<LogWindow>> {
        Box::pin(async move {
            let end = self.bounds.upper_sequence;
            let location = self
                .identity()
                .log
                .as_ref()
                .and_then(ObservedLog::cohort_location);
            if let Some(location) = location.filter(|_| end - after <= WINDOW_BY_NUMBER) {
                return self.cohort_window_by_number(&location, after, end).await;
            }
            let mut read = self.read_forward(after).await?;
            let mut window = LogWindow::default();
            while let Some(next) = read.next().await? {
                if window.take_entry(next.number, next.payload_bytes, next.entry, end) {
                    break;
                }
            }
            window.scanned_through = Some(read.scanned_through());
            Ok(window)
        })
    }

    /// Refetch a descriptor target. Unlike discovery, a missing referenced row
    /// invalidates the cut; callers must not silently omit it from projection.
    pub async fn read_entry(&self, sequence: u64) -> Result<SessionLogEntry> {
        self.observer.validate().await?;
        let entry = self.read_pinned_entry(sequence).await?;
        self.observer.validate().await?;
        Ok(entry)
    }

    /// One entry by number from the pinned log, with no metadata-record read.
    /// It checks only what the log itself shows: a cohort entry's
    /// incarnation, or a legacy stream's creation time. A session deleted
    /// and created again may therefore answer from the log this cut pinned;
    /// [`Self::read_entry`] adds the record checks around it.
    pub async fn read_pinned_entry(&self, sequence: u64) -> Result<SessionLogEntry> {
        ensure!(
            sequence > 0 && sequence <= self.bounds.upper_sequence,
            "Entry outside observer cut"
        );
        let Some(log) = &self.identity().log else {
            anyhow::bail!("A cut over entries has no pinned log");
        };
        match log.cohort_location() {
            Some(location) => Ok(Box::pin(self.read_cohort_entry(&location, sequence))
                .await?
                .1),
            None => Box::pin(self.read_legacy_entry(sequence)).await,
        }
    }
}

impl ObserverCursor {
    pub fn scanned_through(&self) -> u64 {
        self.scanned_through
    }

    // qual:api -- durable read progress, deliberately separate from writer delivery.
    pub fn last_read_sequence(&self) -> u64 {
        self.last_read_sequence
    }

    /// Start tail discovery after an already-discovered cut, without treating
    /// discovery as delivery of that cut to an HTTP client.
    pub fn after_cut(cut: &ObserverCut) -> Self {
        Self {
            identity: Some(cut.identity().clone()),
            scanned_through: cut.upper_sequence(),
            last_read_sequence: cut.retained_tail(),
        }
    }

    /// Advances atomically after a completely validated page. Dropped/failed
    /// reads leave both positions unchanged. Payload ownership passes to caller.
    ///
    /// Each page is checked after it is read, not before: that check is
    /// what clears the page, and one before it would repeat the check that
    /// captured the cut or closed the previous page.
    pub async fn read_next(&mut self, cut: &ObserverCut) -> Result<LogWindow> {
        if let Some(identity) = &self.identity {
            ensure!(
                identity.admits(cut.identity()),
                "Observer cursor incarnation changed"
            );
        }
        let window = cut.read_checked_window(self.scanned_through).await?;
        self.identity = Some(cut.identity().clone());
        if let Some(sequence) = window.scanned_through {
            self.scanned_through = sequence;
        }
        if let Some((sequence, _)) = window.entries.last() {
            self.last_read_sequence = *sequence;
        }
        Ok(window)
    }
}
