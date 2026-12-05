//! Payload-free, incarnation-pinned cuts for read-only observers.
//!
//! A stream handle addresses a name, not a generation. Every bounded read is
//! staged between fresh metadata and broker identity checks before returning
//! any payload. Dropping a read future cancels it; no producer task is spawned.

use super::{is_stream_not_found, LogWindow, NatsSessionLog, READ_TIMEOUT};
use crate::nats_session_metadata::SessionMetadataStore;
use anyhow::{ensure, Context, Result};
use async_nats::jetstream::stream::{Info, Stream};
use chrono::{DateTime, Utc};
use harnx_core::session::SessionLogEntry;
use tokio::time::timeout;

/// Confirmed loss of an observer's authorized session identity, not a read outage.
/// Callers must discard cached state rather than retry into a new incarnation.
#[derive(Debug)]
pub enum ObserverIdentityLost {
    SessionMissing,
    SessionChanged,
    StreamChanged,
}

impl std::fmt::Display for ObserverIdentityLost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionMissing => formatter.write_str("Not Found"),
            Self::SessionChanged => formatter.write_str("Observer session incarnation changed"),
            Self::StreamChanged => {
                formatter.write_str("Observer stream disappeared or incarnation changed")
            }
        }
    }
}

impl std::error::Error for ObserverIdentityLost {}

/// Identity authorized at attachment, independent of mutable KV revisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObserverIdentity {
    pub storage_key: String,
    pub metadata_created_at: DateTime<Utc>,
    pub stream_created_at: Option<time::OffsetDateTime>,
}

/// Captures successive cuts without ever rebinding a known stream generation.
/// An initially absent stream can be adopted only by a later, revalidated cut.
#[derive(Clone)]
pub struct DurableObserver {
    log: NatsSessionLog,
    store: SessionMetadataStore,
    identity: ObserverIdentity,
}

/// Immutable physical read boundary. Contains no decoded history bodies.
#[derive(Clone)]
pub struct ObserverCut {
    observer: DurableObserver,
    bounds: ObserverBounds,
}

#[derive(Clone)]
struct ObserverBounds {
    upper_sequence: u64,
    retained_tail: u64,
}

/// Discovery progress, not delivery authority. Polling must never advance the
/// writer's advisory fence: only ordered authoritative output can do that.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObserverCursor {
    identity: Option<ObserverIdentity>,
    scanned_through: u64,
    last_read_sequence: u64,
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
                stream_created_at: None,
            },
        }
    }

    /// Capture physical H and retained A using only STREAM.INFO, never MSG.GET.
    /// Deleted-sequence metadata can grow with the number of retention holes.
    pub async fn capture_cut(&mut self) -> Result<ObserverCut> {
        self.capture_cut_through(u64::MAX).await
    }

    /// Freeze a receipt's physical prefix even when the stream has advanced.
    pub async fn capture_cut_through(&mut self, through_seq: u64) -> Result<ObserverCut> {
        self.validate_metadata().await?;
        let stream = self.open_stream().await?;
        let info = match stream {
            Some(stream) => Some(
                timeout(
                    READ_TIMEOUT,
                    stream.info_builder().with_deleted(true).fetch(),
                )
                .await
                .context("Timed out inspecting observer retained tail")??
                .info,
            ),
            None => None,
        };
        self.check_stream(info.as_ref())?;
        self.validate_metadata().await?;
        // Adoption happens only after all checks succeed. Failed/cancelled
        // capture leaves the previously pinned observer unchanged.
        let mut observer = self.clone();
        observer.identity.stream_created_at = info.as_ref().map(|info| info.created);
        observer.validate().await?;
        let (upper_sequence, retained_tail) = match info {
            Some(info) => {
                let upper = info.state.last_sequence.min(through_seq);
                (upper, retained_tail(&info, upper)?)
            }
            None => (0, 0),
        };
        *self = observer.clone();
        Ok(ObserverCut {
            observer,
            bounds: ObserverBounds {
                upper_sequence,
                retained_tail,
            },
        })
    }

    async fn validate_metadata(&self) -> Result<()> {
        let record = self
            .store
            .get(self.log.storage_key())
            .await?
            .ok_or(ObserverIdentityLost::SessionMissing)?;
        ensure!(
            record.metadata.created_at == self.identity.metadata_created_at,
            ObserverIdentityLost::SessionChanged
        );
        Ok(())
    }

    async fn open_stream(&self) -> Result<Option<Stream>> {
        match timeout(
            READ_TIMEOUT,
            self.log.jetstream.get_stream(&self.log.stream_name),
        )
        .await
        {
            Ok(Ok(stream)) => Ok(Some(stream)),
            Ok(Err(error)) => {
                let error = anyhow::Error::from(error);
                if is_stream_not_found(&error) {
                    Ok(None)
                } else {
                    Err(error).context("Failed to inspect observer stream")
                }
            }
            Err(error) => Err(error).context("Timed out inspecting observer stream"),
        }
    }

    fn check_stream(&self, info: Option<&Info>) -> Result<()> {
        if let Some(created) = self.identity.stream_created_at {
            ensure!(
                info.is_some_and(|info| info.created == created),
                ObserverIdentityLost::StreamChanged
            );
        }
        Ok(())
    }

    /// Fresh checks; a cached Stream::cached_info alone is never authority.
    pub async fn validate(&self) -> Result<()> {
        self.validated_stream().await.map(|_| ())
    }

    async fn validated_stream(&self) -> Result<Option<Stream>> {
        self.validate_metadata().await?;
        let stream = self.open_stream().await?;
        self.check_stream(stream.as_ref().map(|stream| stream.cached_info()))?;
        // An immutable absent-stream cut stays empty, even if a first stream
        // now exists. Only capture_cut may adopt that stream for later work.
        self.validate_metadata().await?;
        Ok(stream)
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

    pub fn upper_sequence(&self) -> u64 {
        self.bounds.upper_sequence
    }

    /// Greatest retained sequence at capture, not physical H after tail deletes.
    pub fn retained_tail(&self) -> u64 {
        self.bounds.retained_tail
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

    /// One bounded physical page through immutable H. Confirmed holes advance
    /// scanned_through; transport/decode/identity failures expose no partial page.
    pub async fn read_window(&self, after_sequence: u64) -> Result<LogWindow> {
        let stream = self.observer.validated_stream().await?;
        let window = if after_sequence >= self.bounds.upper_sequence {
            LogWindow::default()
        } else if let Some(stream) = stream {
            self.observer
                .log
                .scan_window(
                    &stream,
                    super::window::ScanRange {
                        start: after_sequence.saturating_add(1),
                        end: self.bounds.upper_sequence,
                    },
                )
                .await?
        } else {
            // A nonempty cut always has a pinned stream, whose absence failed
            // validated_stream above. Initially absent cuts have H = 0.
            LogWindow::default()
        };
        self.observer.validate().await?;
        log::debug!(target: "harnx_observer_resources", "observer_resource window_records={} window_raw_bytes={} window_record_limit={} window_byte_limit={}", window.entries.len(), window.scanned_bytes(), super::window::SCAN_RECORD_LIMIT, super::window::SCAN_BYTE_LIMIT);
        Ok(window)
    }

    /// Refetch a descriptor target. Unlike discovery, a missing referenced row
    /// invalidates the cut; callers must not silently omit it from projection.
    pub async fn read_entry(&self, sequence: u64) -> Result<SessionLogEntry> {
        ensure!(
            sequence > 0 && sequence <= self.bounds.upper_sequence,
            "Entry outside observer cut"
        );
        let stream = self
            .observer
            .validated_stream()
            .await?
            .context("Observer stream missing")?;
        let entry =
            super::window::fetch_scan_entry(&stream, sequence, self.observer.log.storage_key())
                .await?;
        let entry = match entry {
            super::window::ScanFetch::Missing => {
                anyhow::bail!("Observer referenced entry {sequence} missing")
            }
            super::window::ScanFetch::Entry { sequence, payload } => {
                super::window::window_entry(&payload, sequence, self.observer.log.storage_key())?
            }
        };
        self.observer.validate().await?;
        Ok(entry)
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
    pub async fn read_next(&mut self, cut: &ObserverCut) -> Result<LogWindow> {
        if let Some(identity) = &self.identity {
            ensure!(
                identity.storage_key == cut.identity().storage_key
                    && identity.metadata_created_at == cut.identity().metadata_created_at
                    && (identity.stream_created_at.is_none()
                        || identity.stream_created_at == cut.identity().stream_created_at),
                "Observer cursor incarnation changed"
            );
        }
        let window = cut.read_window(self.scanned_through).await?;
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

fn retained_tail(info: &Info, upper_sequence: u64) -> Result<u64> {
    if info.state.messages == 0 || upper_sequence < info.state.first_sequence {
        return Ok(0);
    }
    let deleted = info.state.deleted.as_deref().unwrap_or_default();
    ensure!(
        info.state.deleted_count.unwrap_or(0) == deleted.len() as u64,
        "Incomplete observer deletion metadata"
    );
    // Broker deletion details need not be ordered. Only metadata is sorted;
    // effective transcript order must never be sorted by physical sequence.
    let mut deleted = deleted.to_vec();
    deleted.sort_unstable();
    let mut tail = upper_sequence;
    for sequence in deleted.into_iter().rev() {
        if sequence == tail {
            tail = tail.saturating_sub(1);
        } else if sequence < tail {
            break;
        }
    }
    ensure!(
        tail >= info.state.first_sequence,
        "Invalid observer retained tail"
    );
    Ok(tail)
}
