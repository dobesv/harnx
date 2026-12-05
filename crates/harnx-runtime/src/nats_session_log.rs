use anyhow::{bail, Context, Result};
use async_nats::jetstream::{
    self,
    message::{PublishMessage, StreamMessage},
    stream::{Config as StreamConfig, LastRawMessageErrorKind, RetentionPolicy},
};
use bytes::Bytes;
use harnx_core::{session::SessionLogEntry, session_log::SessionLog};
use std::time::Duration;
use tokio::runtime::{Builder, Handle};
use tokio::time::timeout;

pub(crate) const STREAM_NAME_PREFIX: &str = "SESSION_";
const DUPLICATE_WINDOW: Duration = Duration::from_secs(120);
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded physical inspection reads (plan #1550 Task 4): one-page scans with
/// record/byte caps, purged-range-safe progress, and continuation lookup.
mod observer;
pub use observer::{
    DurableObserver, ObserverCursor, ObserverCut, ObserverIdentity, ObserverIdentityLost,
};
mod window;

pub use window::{LogWindow, SCAN_BYTE_LIMIT, SCAN_RECORD_LIMIT};

#[derive(Clone)]
pub struct NatsSessionLog {
    jetstream: jetstream::Context,
    session_id: String,
    stream_name: String,
    subject: String,
    creation_replicas: Option<usize>,
}

impl NatsSessionLog {
    pub fn jetstream(&self) -> &jetstream::Context {
        &self.jetstream
    }

    /// Agent-scoped identity shared by this transcript and its admission records.
    pub fn storage_key(&self) -> &str {
        &self.session_id
    }

    /// Open a named agent's local session ID. Internal workers already carry
    /// the derived storage key and use `new` directly.
    pub fn for_agent(jetstream: jetstream::Context, agent: &str, session_id: &str) -> Self {
        Self::new(
            jetstream,
            harnx_core::session_identity::session_key(Some(agent), session_id),
        )
    }

    /// Open an existing transcript by its agent-scoped storage key.
    ///
    /// This handle never creates a missing stream. Call [`Self::new_with_replicas`]
    /// when the caller knows the cluster's configured replica count and may be
    /// the first process to touch the transcript.
    pub fn new(jetstream: jetstream::Context, session_id: impl Into<String>) -> Self {
        let session_id = session_id.into();
        Self {
            jetstream,
            stream_name: stream_name_for_session(&session_id),
            subject: subject_for_session(&session_id),
            session_id,
            creation_replicas: None,
        }
    }

    /// Open or create a transcript using the cluster's configured replica count.
    ///
    /// Callers must reserve canonical session metadata before using this handle.
    /// Use [`Self::new`] to inspect a transcript before metadata creation.
    pub fn new_with_replicas(
        jetstream: jetstream::Context,
        session_id: impl Into<String>,
        replicas: usize,
    ) -> Self {
        Self::new(jetstream, session_id).with_replicas(replicas)
    }

    /// Allow this handle to create a missing transcript with `replicas` copies.
    pub fn with_replicas(mut self, replicas: usize) -> Self {
        self.creation_replicas = Some(replicas);
        self
    }

    pub async fn append_event_async(&self, entry: &SessionLogEntry) -> Result<u64> {
        self.append_event_with_message_id_async(entry, new_message_id())
            .await
    }

    pub async fn append_event_with_message_id_async(
        &self,
        entry: &SessionLogEntry,
        message_id: impl Into<String>,
    ) -> Result<u64> {
        self.append_event_with_publish_message_async(
            entry,
            PublishMessage::build().message_id(message_id.into()),
        )
        .await
    }

    pub async fn append_event_with_expected_last_sequence_async(
        &self,
        entry: &SessionLogEntry,
        expected_last_sequence: u64,
    ) -> Result<u64> {
        self.append_event_with_expected_last_sequence_and_message_id_async(
            entry,
            expected_last_sequence,
            new_message_id(),
        )
        .await
    }

    pub async fn append_event_with_expected_last_sequence_and_message_id_async(
        &self,
        entry: &SessionLogEntry,
        expected_last_sequence: u64,
        message_id: impl Into<String>,
    ) -> Result<u64> {
        self.append_event_with_publish_message_async(
            entry,
            PublishMessage::build()
                .message_id(message_id.into())
                .expected_last_sequence(expected_last_sequence),
        )
        .await
    }

    /// Append with `Nats-Expected-Last-Sequence = expected_tail`. On a tail
    /// conflict, return everything appended after `expected_tail` so the
    /// caller can decide (section 4 of the spec) instead of retrying blindly.
    pub async fn append_fenced(
        &self,
        entry: &SessionLogEntry,
        expected_tail: u64,
        message_id: &str,
    ) -> Result<FencedAppend> {
        match self
            .try_append_fenced(entry, expected_tail, message_id)
            .await?
        {
            Some(seq) => Ok(FencedAppend::Appended(seq)),
            None => Ok(FencedAppend::Conflict {
                entries: self.load_events_after_async(expected_tail).await?,
            }),
        }
    }

    /// Same tail CAS without materializing a conflict suffix. Observer callers
    /// must validate their pinned bounded view before deciding whether to retry.
    pub(crate) async fn try_append_fenced(
        &self,
        entry: &SessionLogEntry,
        expected_tail: u64,
        message_id: &str,
    ) -> Result<Option<u64>> {
        match self
            .append_event_with_expected_last_sequence_and_message_id_async(
                entry,
                expected_tail,
                message_id.to_string(),
            )
            .await
        {
            Ok(seq) => Ok(Some(seq)),
            Err(error) if is_sequence_conflict(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn append_event_with_publish_message_async(
        &self,
        entry: &SessionLogEntry,
        publish_message: PublishMessage,
    ) -> Result<u64> {
        // Retry transient broker failures while opening the stream, but stop
        // immediately on a "stream not found": for an open-existing-only handle
        // (`creation_replicas == None`) that's a policy error, not a blip, so
        // retrying it just burns the recovery window before the same failure.
        // A creation-capable handle never sees not-found here (`get_or_create`
        // makes it), so this only changes the None path.
        harnx_nats_common::recovery::retry_until(
            tokio::time::Instant::now() + harnx_nats_common::recovery::RECOVERY_TIMEOUT,
            || self.ensure_stream(),
            |error| !is_stream_not_found(error),
        )
        .await?;
        let payload = serialize_entry(entry)?;
        // The same message ID and CAS expectation survive a lost publish ack.
        // A conflict is authoritative and is never retried as a new append.
        let message = publish_message.payload(Bytes::from(payload));
        let ack = harnx_nats_common::recovery::retry_until(
            tokio::time::Instant::now() + harnx_nats_common::recovery::RECOVERY_TIMEOUT,
            || async {
                self.jetstream
                    .send_publish(self.subject.clone(), message.clone())
                    .await?
                    .await
            },
            harnx_nats_common::recovery::transient_publish,
        )
        .await
        .with_context(|| {
            format!(
                "JetStream did not ack session log entry for session '{}'",
                self.session_id
            )
        })?;
        Ok(ack.sequence)
    }

    pub async fn load_events_async(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        self.read_all_from(1).await
    }

    /// Load durable entries appended after `seq`, retaining their stream
    /// sequence numbers so an attached client can advance its replay cursor.
    pub async fn load_events_after_async(&self, seq: u64) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(start_sequence) = seq.checked_add(1) else {
            return Ok(Vec::new());
        };
        self.read_all_from(start_sequence).await
    }

    /// Like [`load_events_async`], but first waits (bounded) until the stream's
    /// `last_sequence` reaches `min_seq`, providing read-your-writes consistency.
    ///
    /// A publish ack returns the durable sequence, but a subsequent `stream.info()`
    /// round-trip can momentarily report a lower `last_sequence`. A worker that
    /// re-reads the log immediately after persisting its own turn output (e.g. the
    /// end-of-turn drain re-read) must observe its own writes, otherwise it
    /// re-folds already-answered messages. Pass the max sequence the worker has
    /// appended to ensure the read reflects it. `min_seq == 0` is a plain load.
    pub async fn load_events_at_least_async(
        &self,
        min_seq: u64,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(mut stream) = self.open_stream_for_read().await? else {
            return Ok(Vec::new());
        };
        if min_seq > 0 {
            let deadline = tokio::time::Instant::now() + READ_TIMEOUT;
            loop {
                let last_sequence = stream
                    .info()
                    .await
                    .map(|info| info.state.last_sequence)
                    .unwrap_or(0);
                if last_sequence >= min_seq || tokio::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        }
        self.read_all_from(1).await
    }

    pub async fn replay_from_async(&self, seq: u64) -> Result<Vec<SessionLogEntry>> {
        self.load_events_after_async(seq)
            .await
            .map(|entries| entries.into_iter().map(|(_, entry)| entry).collect())
    }

    /// The log's last entry, or `None` for an empty log. One request: the tail
    /// is all a fenced append needs, and all an interrupt request looks at
    /// before deciding, so neither pays for the transcript above it.
    ///
    /// Goes through `ensure_stream`: a creation-capable handle (with a
    /// configured replica count) creates the stream when missing, and a
    /// read-only handle errors with stream-not-found instead of reporting
    /// absence — either way wrong for a read-only probe of a session that may
    /// have no metadata. Probe existence with `jetstream::Context::get_stream`;
    /// a stream whose metadata write never landed is invisible forever to the
    /// retention GC that enumerates KV metadata (`remote_session_cleanup.rs`)
    /// (GH #2650).
    pub async fn last_entry_async(&self) -> Result<Option<(u64, SessionLogEntry)>> {
        let stream = self.ensure_stream().await?;
        let Some(raw) = self.last_raw_message(&stream).await? else {
            return Ok(None);
        };
        let entry = deserialize_entry(&raw.payload).with_context(|| {
            format!(
                "Failed to deserialize session log entry for session '{}' at stream sequence {}",
                self.session_id, raw.sequence
            )
        })?;
        Ok(Some((raw.sequence, entry)))
    }

    async fn last_raw_message(
        &self,
        stream: &jetstream::stream::Stream,
    ) -> Result<Option<StreamMessage>> {
        match stream.get_last_raw_message_by_subject(&self.subject).await {
            Ok(raw) => Ok(Some(raw)),
            Err(err) if matches!(err.kind(), LastRawMessageErrorKind::NoMessageFound) => Ok(None),
            Err(err) => Err(err).with_context(|| {
                format!(
                    "Failed to get latest JetStream session log entry for session '{}' subject '{}'",
                    self.session_id, self.subject
                )
            }),
        }
    }

    /// Read a retained admission transcript, refusing a deleted stream or an
    /// empty retention gap instead of treating it as a new session.
    pub async fn load_events_latest_required_async(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        let mut stream = self.jetstream.get_stream(&self.stream_name).await?;
        let info = stream.info().await?;
        anyhow::ensure!(
            info.state.messages > 0 || info.state.last_sequence == 0,
            "session log retention gap: admission predecessor unavailable"
        );
        self.load_latest_from_stream(stream).await
    }

    pub async fn load_events_latest_async(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(stream) = self.open_stream_for_read().await? else {
            return Ok(Vec::new());
        };
        self.load_latest_from_stream(stream).await
    }

    async fn load_latest_from_stream(
        &self,
        mut stream: jetstream::stream::Stream,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(latest) = self.last_raw_message(&stream).await? else {
            return Ok(Vec::new());
        };
        let first_sequence = stream
            .info()
            .await
            .with_context(|| {
                format!(
                    "Failed to inspect JetStream log stream '{}' for session '{}'",
                    self.stream_name, self.session_id
                )
            })?
            .state
            .first_sequence;
        let start = first_sequence.max(1);

        self.read_range(&stream, start, latest.sequence).await
    }

    async fn ensure_stream(&self) -> Result<jetstream::stream::Stream> {
        let Some(replicas) = self.creation_replicas else {
            return self
                .jetstream
                .get_stream(&self.stream_name)
                .await
                .with_context(|| {
                    format!(
                        "Failed to open existing JetStream log stream '{}' for session '{}' without a configured creation replica count",
                        self.stream_name, self.session_id
                    )
                });
        };

        self.jetstream
            .get_or_create_stream(StreamConfig {
                name: self.stream_name.clone(),
                subjects: vec![self.subject.clone()],
                retention: RetentionPolicy::Limits,
                duplicate_window: DUPLICATE_WINDOW,
                num_replicas: replicas,
                ..Default::default()
            })
            .await
            .with_context(|| {
                format!(
                    "Failed to create or open JetStream log stream '{}' for session '{}' with {} replicas",
                    self.stream_name, self.session_id, replicas
                )
            })
    }

    async fn open_stream_for_read(&self) -> Result<Option<jetstream::stream::Stream>> {
        match self.ensure_stream().await {
            Ok(stream) => Ok(Some(stream)),
            Err(error) if self.creation_replicas.is_none() && is_stream_not_found(&error) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Read all persisted entries with stream sequence `>= start_sequence`.
    ///
    /// Uses JetStream's direct per-sequence `get_raw_message` lookup rather than
    /// a consumer. For a bounded historical read this is deterministic and
    /// terminates cleanly: a consumer's message stream is a live subscription
    /// that blocks waiting for new messages, and the pull-consumer `fetch` path
    /// proved flaky here (partial/short batches under a current-thread Tokio
    /// runtime). Direct get works regardless of runtime flavor and never blocks
    /// on future messages. Each lookup is bounded by `READ_TIMEOUT`.
    async fn read_all_from(&self, start_sequence: u64) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(mut stream) = self.open_stream_for_read().await? else {
            return Ok(Vec::new());
        };
        let stream_info = stream.info().await.with_context(|| {
            format!(
                "Failed to inspect JetStream log stream '{}' for session '{}'",
                self.stream_name, self.session_id
            )
        })?;
        let first_sequence = stream_info.state.first_sequence;
        let last_sequence = stream_info.state.last_sequence;
        let message_count = stream_info.state.messages;

        if message_count == 0 || last_sequence < start_sequence {
            return Ok(Vec::new());
        }

        self.read_range(
            &stream,
            start_sequence.max(first_sequence).max(1),
            last_sequence,
        )
        .await
    }

    async fn read_range(
        &self,
        stream: &jetstream::stream::Stream,
        start_sequence: u64,
        last_sequence: u64,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        if last_sequence < start_sequence {
            return Ok(Vec::new());
        }

        let mut entries = Vec::new();
        for seq in start_sequence..=last_sequence {
            let raw = match timeout(READ_TIMEOUT, stream.get_raw_message(seq)).await {
                Ok(Ok(raw)) => raw,
                // Sequence may have been removed (retention/limits) leaving a gap;
                // skip missing sequences rather than failing the whole read.
                Ok(Err(error)) if error.kind() == LastRawMessageErrorKind::NoMessageFound => {
                    continue;
                }
                Ok(Err(error)) => {
                    return Err(error).with_context(|| format!(
                        "Failed to read JetStream session log for session '{}' at stream sequence {}",
                        self.session_id, seq
                    ));
                }
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "Timed out after {:?} reading JetStream session log for session '{}' at stream sequence {}",
                        READ_TIMEOUT,
                        self.session_id,
                        seq
                    ));
                }
            };
            let entry = deserialize_entry(&raw.payload).with_context(|| {
                format!(
                    "Failed to deserialize session log entry for session '{}' at stream sequence {}",
                    self.session_id, raw.sequence
                )
            })?;
            entries.push((raw.sequence, entry));
        }
        Ok(entries)
    }
}

fn is_stream_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<jetstream::context::GetStreamError>()
            .is_some_and(|error| match error.kind() {
                jetstream::context::GetStreamErrorKind::JetStream(error) => {
                    error.kind() == jetstream::ErrorCode::STREAM_NOT_FOUND
                }
                _ => false,
            })
    })
}

/// Outcome of [`NatsSessionLog::append_fenced`].
pub enum FencedAppend {
    Appended(u64),
    /// The tail moved. `entries` are every entry after `expected_tail`.
    Conflict {
        entries: Vec<(u64, SessionLogEntry)>,
    },
}

pub(crate) fn is_sequence_conflict(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<jetstream::context::PublishError>()
            .is_some_and(|error| {
                error.kind() == jetstream::context::PublishErrorKind::WrongLastSequence
            })
    })
}

impl SessionLog for NatsSessionLog {
    fn append_event(&mut self, entry: &SessionLogEntry) -> Result<u64> {
        block_on_session_log_future(self.append_event_async(entry))?
    }

    fn load_events(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        block_on_session_log_future(self.load_events_async())?
    }

    fn replay_from(&self, seq: u64) -> Result<Vec<SessionLogEntry>> {
        block_on_session_log_future(self.replay_from_async(seq))?
    }
}

pub fn serialize_entry(entry: &SessionLogEntry) -> Result<String> {
    serde_yaml::to_string(entry).context("Failed to serialize SessionLogEntry")
}

pub fn deserialize_entry(payload: &[u8]) -> Result<SessionLogEntry> {
    serde_yaml::from_slice(payload).context("Failed to deserialize SessionLogEntry")
}

pub fn load_session_from_entries(
    entries: &[(u64, SessionLogEntry)],
    name: &str,
) -> Result<harnx_core::session::Session> {
    let raw_entries: Vec<(usize, SessionLogEntry)> = entries
        .iter()
        .map(|(seq, entry)| {
            usize::try_from(*seq)
                .map(|seq| (seq, entry.clone()))
                .context("session log sequence does not fit into usize")
        })
        .collect::<Result<_>>()?;
    crate::config::session::replay_log_entries_for_external(&raw_entries, name, false)
}

pub fn load_session_from_entries_with_metadata(
    entries: &[(u64, SessionLogEntry)],
    name: &str,
    session: harnx_core::session::Session,
) -> Result<harnx_core::session::Session> {
    load_session_from_entries_with_metadata_policy(entries, name, session, false)
}

/// Reconstruct a session snapshot for an observer while a worker still holds
/// its lease. The durable log may legitimately end with tool calls whose
/// results have not been appended yet.
pub fn load_session_from_entries_with_metadata_preserving_pending(
    entries: &[(u64, SessionLogEntry)],
    name: &str,
    session: harnx_core::session::Session,
) -> Result<harnx_core::session::Session> {
    load_session_from_entries_with_metadata_policy(entries, name, session, true)
}

fn load_session_from_entries_with_metadata_policy(
    entries: &[(u64, SessionLogEntry)],
    name: &str,
    session: harnx_core::session::Session,
    preserve_pending: bool,
) -> Result<harnx_core::session::Session> {
    let raw_entries: Vec<(usize, SessionLogEntry)> = entries
        .iter()
        .map(|(seq, entry)| {
            usize::try_from(*seq)
                .map(|seq| (seq, entry.clone()))
                .context("session log sequence does not fit into usize")
        })
        .collect::<Result<_>>()?;
    crate::config::session::replay_nats_entries_into_session(
        &raw_entries,
        name,
        session,
        preserve_pending,
    )
}

pub fn load_session_from_yaml(content: &str, name: &str) -> Result<harnx_core::session::Session> {
    let raw_entries = crate::config::session::collect_raw_log_entries(content, name)?;
    crate::config::session::replay_log_entries_for_external(&raw_entries, name, false)
}

pub fn subject_for_session(session_id: &str) -> String {
    format!("sessions.{session_id}.log")
}

pub fn stream_name_for_session(session_id: &str) -> String {
    // JetStream uses stream names as directory names. Hash the exact ID so
    // case-sensitive IDs stay distinct on case-insensitive filesystems, and
    // long IDs cannot exceed the filesystem's filename limit after encoding.
    format!(
        "{STREAM_NAME_PREFIX}{}",
        harnx_core::crypto::sha256(session_id)
    )
}

/// Unique idempotency key for a single append.
///
/// Each logical append gets a fresh UUID so that two distinct entries with
/// identical serialized content (e.g. two identical user messages, or two
/// duplicate log entries with the same text are BOTH stored — a content-derived
/// id would make JetStream's `duplicate_window` silently drop the second.
/// The id still protects against an accidental double-publish of the *same*
/// `send_publish` call within the dedup window.
fn new_message_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn block_on_session_log_future<F>(future: F) -> Result<F::Output>
where
    F: std::future::Future + Send,
    F::Output: Send,
{
    if Handle::try_current().is_ok() {
        bail!(
            "NatsSessionLog: use append_event_async/load_events_async/replay_from_async from within a Tokio runtime; sync SessionLog methods are only supported from non-async callers"
        );
    }

    Ok(Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Failed to build temporary Tokio runtime for NatsSessionLog")?
        .block_on(future))
}

#[cfg(test)]
#[path = "nats_session_log/fenced_tests.rs"]
mod fenced_tests;

#[cfg(test)]
#[path = "nats_session_log/window_tests.rs"]
mod window_tests;
