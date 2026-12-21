use crate::session_log_layout::CohortLocation;
use anyhow::{bail, Context, Result};
use async_nats::jetstream::{
    self,
    message::{PublishMessage, StreamMessage},
    stream::LastRawMessageErrorKind,
};
use bytes::Bytes;
use harnx_core::{session::SessionLogEntry, session_log::SessionLog};
use std::time::Duration;
use tokio::runtime::{Builder, Handle};
use tokio::time::timeout;

pub(crate) const STREAM_NAME_PREFIX: &str = "SESSION_";
const DUPLICATE_WINDOW: Duration = Duration::from_secs(120);
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a read that waits for an entry looks at the log again.
const READ_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Bounded physical inspection reads (plan #1550 Task 4): one-page scans with
/// record/byte caps, purged-range-safe progress, and continuation lookup.
mod observer;
pub use observer::{
    DurableObserver, ForwardEntry, ForwardRead, ObservedLog, ObserverCursor, ObserverCut,
    ObserverIdentity, ObserverIdentityLost, FORWARD_BATCH_BYTES, FORWARD_BATCH_MESSAGES,
};
mod window;

/// Which layout a session's log uses, read from its metadata record.
mod location;

/// Appends to a session log kept in a shared cohort stream.
mod cohort;

/// Sending a read to the session's layout.
mod by_layout;

mod compaction_append;
pub(crate) use compaction_append::append_compaction_marker;

/// Opening a legacy session's own stream.
mod legacy_stream;

/// Telling a refused append apart from a failed one.
mod conflict;

/// Finding where a session's log already is, without creating anything.
mod existing;

/// Making a session's log exist, for handles that only open logs.
mod ensure;

/// The number of a session's newest entry.
mod tail_number;

/// Following a session's entries as they are appended.
mod follow;

/// Why a session's log can no longer be used.
mod ended;

use by_layout::IfDeleted;
pub(crate) use cohort::purge_cohort_log;
use cohort::Appended;
pub(crate) use cohort::{list_cohort_prefixes, prefix_tail};
#[cfg(test)]
pub(crate) use cohort::{CohortPrefixes, PrefixTail};
pub(crate) use conflict::{is_sequence_conflict, TailConflict};
pub(crate) use ended::{log_ended, LogEnded, LogEndedError};
pub(crate) use follow::{Followed, FollowedLog};
use location::{resolve, Freshness, LogLocation};

pub use window::{LogWindow, SCAN_BYTE_LIMIT, SCAN_RECORD_LIMIT};

/// One session's durable log.
///
/// Entries are numbered from 1 in the order they were appended, and reads
/// and appends speak in these numbers. A cohort session's entry number is
/// the last token of the entry's subject; a legacy session's is the entry's
/// sequence in the session's own stream, which counts the same way.
#[derive(Clone)]
pub struct NatsSessionLog {
    jetstream: jetstream::Context,
    session_id: String,
    stream_name: String,
    subject: String,
    creation_replicas: Option<usize>,
    held_tail: cohort::HeldTail,
}

/// Where a call goes once the session's layout is known.
enum Target {
    /// The session's own stream, which exists.
    Legacy,
    Cohort(CohortLocation),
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
            held_tail: cohort::HeldTail::default(),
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
        self.append_entry(entry, message_id.into(), None).await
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
        self.append_entry(entry, message_id.into(), Some(expected_last_sequence))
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

    /// [`Self::append_fenced`] without loading the entries after
    /// `expected_tail` on a conflict: `Ok(None)` instead. It appends wherever
    /// the session's record points now; a writer that decides from an
    /// observer cut uses [`ObserverCut::try_append`].
    async fn try_append_fenced(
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
            Err(error) => match by_layout::off_stack(|| {
                compaction_append::confirm_legacy_prompt(self, entry, expected_tail, message_id)
            })
            .await
            {
                Ok(Some(seq)) => Ok(Some(seq)),
                Ok(None) if is_sequence_conflict(&error) => Ok(None),
                Ok(None) => Err(error),
                Err(read_error) => Err(error.context(format!(
                    "could not confirm the retained prompt: {read_error:#}"
                ))),
            },
        }
    }

    /// Append to wherever the session's metadata says its log lives.
    async fn append_entry(
        &self,
        entry: &SessionLogEntry,
        message_id: String,
        expected_tail: Option<u64>,
    ) -> Result<u64> {
        by_layout::off_stack(|| self.append_where_cached(entry, message_id, expected_tail)).await
    }

    /// [`Self::append_entry`], starting from the layout the cache names.
    async fn append_where_cached(
        &self,
        entry: &SessionLogEntry,
        message_id: String,
        expected_tail: Option<u64>,
    ) -> Result<u64> {
        let cached = resolve(&self.jetstream, &self.session_id, Freshness::Cached).await?;
        let mut target = self.append_target(cached).await?;
        loop {
            let loc = match target {
                Target::Legacy => {
                    return self.publish_legacy(entry, message_id, expected_tail).await
                }
                Target::Cohort(loc) => loc,
            };
            let payload = Bytes::from(serialize_entry(entry)?);
            let writer = self.cohort_writer();
            let appending = by_layout::off_stack(|| {
                cohort::append(&writer, &loc, payload, expected_tail, &message_id)
            });
            match appending.await? {
                Appended::Entry(number) => return Ok(number),
                Appended::Conflict => return Err(TailConflict.into()),
                Appended::Moved(moved) => target = self.append_target(moved).await?,
            }
        }
    }

    fn cohort_writer(&self) -> cohort::Writer<'_> {
        cohort::Writer {
            js: &self.jetstream,
            storage_key: &self.session_id,
            creating: self.creation_replicas,
            held: &self.held_tail,
        }
    }

    async fn append_target(&self, location: LogLocation) -> Result<Target> {
        // Retry transient broker failures while opening the stream, but stop
        // immediately on a "stream not found": for an open-existing-only handle
        // (`creation_replicas == None`) that's a policy error, not a blip, so
        // retrying it just burns the recovery window before the same failure.
        // A creation-capable handle never sees not-found here (`get_or_create`
        // makes it), so this only changes the None path. A deleted session
        // is refused at once too: its record won't come back by waiting.
        harnx_nats_common::recovery::retry_until(
            tokio::time::Instant::now() + harnx_nats_common::recovery::RECOVERY_TIMEOUT,
            || self.target(location.clone()),
            |error| {
                !is_stream_not_found(error) && !names_a_foreign_location(error) && !log_ended(error)
            },
        )
        .await
    }

    async fn target(&self, location: LogLocation) -> Result<Target> {
        match location {
            LogLocation::Cohort(loc) => Ok(Target::Cohort(loc)),
            LogLocation::Legacy => self.legacy_target().await,
        }
    }

    /// `ensure_stream`, except that a missing stream is first checked against
    /// a fresh read of the metadata: the session may be a cohort one, which
    /// a process that never read its record takes for legacy. A failed
    /// lookup goes back to `append_target`'s retry, so no stream is created
    /// before that check.
    async fn legacy_target(&self) -> Result<Target> {
        if self.find_stream().await?.is_some() {
            return Ok(Target::Legacy);
        }
        match resolve(&self.jetstream, &self.session_id, Freshness::Fresh).await? {
            LogLocation::Cohort(loc) => Ok(Target::Cohort(loc)),
            LogLocation::Legacy => {
                self.ensure_stream().await?;
                Ok(Target::Legacy)
            }
        }
    }

    async fn publish_legacy(
        &self,
        entry: &SessionLogEntry,
        message_id: String,
        expected_tail: Option<u64>,
    ) -> Result<u64> {
        let publish_message = PublishMessage::build().message_id(message_id);
        let publish_message = match expected_tail {
            Some(expected) => publish_message.expected_last_sequence(expected),
            None => publish_message,
        };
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
        self.read_by_layout(
            self.optional_read(),
            |stream| self.read_all_from(stream, 1),
            move |loc| async move { cohort::entries_after(&self.jetstream, &loc, 0).await },
        )
        .await
    }

    /// Load the entries numbered after `seq`, each with its entry number, so
    /// an attached client can advance its replay cursor.
    pub async fn load_events_after_async(&self, seq: u64) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(start_sequence) = seq.checked_add(1) else {
            return Ok(Vec::new());
        };
        self.read_by_layout(
            self.optional_read(),
            |stream| self.read_all_from(stream, start_sequence),
            move |loc| async move { cohort::entries_after(&self.jetstream, &loc, seq).await },
        )
        .await
    }

    /// Like [`load_events_async`], but first waits (bounded) until the log
    /// holds entry `min_seq`, providing read-your-writes consistency.
    ///
    /// An append returns the entry's number, but a read straight after can
    /// momentarily see a shorter log (for a legacy session, `stream.info()`
    /// can report a lower `last_sequence`). A worker that re-reads the log
    /// immediately after persisting its own turn output (e.g. the end-of-turn
    /// drain re-read) must observe its own writes, otherwise it re-folds
    /// already-answered messages. Pass the highest entry number the worker has
    /// appended to ensure the read reflects it. `min_seq == 0` is a plain load.
    pub async fn load_events_at_least_async(
        &self,
        min_seq: u64,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        self.read_by_layout(
            self.optional_read(),
            |stream| self.legacy_load_at_least(stream, min_seq),
            move |loc| async move {
                cohort::wait_for_entry(&self.jetstream, &loc, min_seq).await?;
                cohort::entries_after(&self.jetstream, &loc, 0).await
            },
        )
        .await
    }

    async fn legacy_load_at_least(
        &self,
        stream: Option<jetstream::stream::Stream>,
        min_seq: u64,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(mut stream) = stream else {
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
                tokio::time::sleep(READ_POLL_INTERVAL).await;
            }
        }
        // Opened again, as it always was, so a legacy read's requests stay
        // what they were.
        self.read_all_from(self.open_stream_for_read().await?, 1)
            .await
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
    /// A cohort session's tail is the newest entry under its prefix, and a
    /// missing cohort stream holds none. A closed cohort location is an
    /// error on any handle, where a read that loads entries through a handle
    /// that only opens logs answers an empty log. A legacy session's read
    /// goes through `ensure_stream`: a creation-capable handle (with a
    /// configured replica count) creates the stream when missing, and a
    /// read-only handle errors with stream-not-found instead of reporting
    /// absence — either way wrong for a read-only probe of a session that may
    /// have no metadata. Probe existence with `jetstream::Context::get_stream`;
    /// a stream whose metadata write never landed is invisible forever to the
    /// retention GC that enumerates KV metadata (`remote_session_cleanup.rs`)
    /// (GH #2650).
    pub async fn last_entry_async(&self) -> Result<Option<(u64, SessionLogEntry)>> {
        self.read_by_layout(
            IfDeleted::Fail,
            |stream| async move {
                // A read-only handle errors on a missing stream here, the
                // stream-not-found `ensure_stream` reports.
                let stream = match stream {
                    Some(stream) => stream,
                    None => self.ensure_stream().await?,
                };
                self.legacy_last_entry(&stream).await
            },
            move |loc| async move { Ok(self.cohort_last_entry(&loc).await?.map(Some)) },
        )
        .await
    }

    async fn cohort_last_entry(
        &self,
        loc: &CohortLocation,
    ) -> Result<Option<(u64, SessionLogEntry)>> {
        cohort::last_entry(&self.jetstream, loc, &self.held_tail, &self.session_id).await
    }

    async fn legacy_last_entry(
        &self,
        stream: &jetstream::stream::Stream,
    ) -> Result<Option<(u64, SessionLogEntry)>> {
        let Some(raw) = self.last_raw_message(stream).await? else {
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

    async fn legacy_latest_required(
        &self,
        mut stream: jetstream::stream::Stream,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        let info = stream.info().await?;
        anyhow::ensure!(
            info.state.messages > 0 || info.state.last_sequence == 0,
            "session log retention gap: admission predecessor unavailable"
        );
        self.load_latest_from_stream(stream).await
    }

    pub async fn load_events_latest_async(&self) -> Result<Vec<(u64, SessionLogEntry)>> {
        self.read_by_layout(
            self.optional_read(),
            |stream| self.legacy_latest(stream),
            move |loc| async move { cohort::entries_after(&self.jetstream, &loc, 0).await },
        )
        .await
    }

    async fn legacy_latest(
        &self,
        stream: Option<jetstream::stream::Stream>,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(stream) = stream else {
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

    async fn open_stream_for_read(&self) -> Result<Option<jetstream::stream::Stream>> {
        match self.ensure_stream().await {
            Ok(stream) => Ok(Some(stream)),
            // A deleted transcript reads as empty to a handle that only
            // opens logs, as a missing legacy stream does.
            Err(error)
                if self.creation_replicas.is_none()
                    && (is_stream_not_found(&error) || log_ended(&error)) =>
            {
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
    async fn read_all_from(
        &self,
        stream: Option<jetstream::stream::Stream>,
        start_sequence: u64,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        let Some(mut stream) = stream else {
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

/// A record naming a log that isn't the session's: refused at once, as
/// asking again gets the same record.
fn names_a_foreign_location(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<crate::session_log_layout::ForeignLocation>())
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

#[cfg(test)]
#[path = "nats_session_log/location_tests.rs"]
mod location_tests;

#[cfg(test)]
#[path = "nats_session_log/cohort_test_support.rs"]
pub(crate) mod cohort_test_support;

#[cfg(test)]
#[path = "nats_session_log/cohort_tests.rs"]
mod cohort_tests;

#[cfg(test)]
#[path = "nats_session_log/cohort_read_tests.rs"]
mod cohort_read_tests;

#[cfg(test)]
#[path = "nats_session_log/layout_change_tests.rs"]
mod layout_change_tests;

#[cfg(test)]
#[path = "nats_session_log/legacy_request_tests.rs"]
mod legacy_request_tests;

#[cfg(test)]
#[path = "nats_session_log/cold_cohort_tests.rs"]
mod cold_cohort_tests;

#[cfg(test)]
#[path = "nats_session_log/foreign_location_tests.rs"]
mod foreign_location_tests;

#[cfg(test)]
#[path = "nats_session_log/append_recovery_tests.rs"]
mod append_recovery_tests;

#[cfg(test)]
#[path = "nats_session_log/re_creation_tests.rs"]
mod re_creation_tests;

#[cfg(test)]
#[path = "nats_session_log/stale_window_tests.rs"]
mod stale_window_tests;

#[cfg(test)]
#[path = "nats_session_log/future_size_tests.rs"]
mod future_size_tests;

#[cfg(test)]
#[path = "nats_session_log/tail_number_tests.rs"]
mod tail_number_tests;

#[cfg(test)]
#[path = "nats_session_log/follow_tests.rs"]
mod follow_tests;

#[cfg(test)]
#[path = "nats_session_log/ensure_tests.rs"]
mod ensure_tests;

#[cfg(test)]
#[path = "nats_session_log/required_read_tests.rs"]
mod required_read_tests;

#[cfg(test)]
#[path = "nats_session_log/deleted_session_tests.rs"]
mod deleted_session_tests;

#[cfg(test)]
#[path = "nats_session_log/forward_read_tests.rs"]
mod forward_read_tests;
