//! A session log kept in a shared cohort stream.
//!
//! Each entry is its own subject, `<prefix>.<n>`, where `n` is the session's
//! own entry number. An append after entry `n` publishes to `<prefix>.<n+1>`
//! and is fenced on the newest message under `<prefix>.*`, so two writers
//! can't both take a number and a neighbouring session never moves this
//! session's tail.

use super::location::LogLocation;
use super::{deserialize_entry, READ_TIMEOUT};
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Context as _, Result};
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::{
    message::StreamMessage,
    stream::{LastRawMessageError, LastRawMessageErrorKind, Stream},
    Context, ErrorCode,
};
use bytes::Bytes;
use harnx_core::session::SessionLogEntry;
use harnx_nats_common::leader_reads;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

/// The append mechanics: fencing, retries, and the first entry's checks.
mod append;

/// Reading entries by number: one entry, a range, or everything after one.
mod read;

pub(super) use append::append;
#[cfg(test)]
pub(super) use read::entries;
pub(super) use read::{entries_after, entry, wait_for_entry, walk, Walked};

pub(super) struct CohortEntry {
    pub number: u64,
    pub stream_seq: u64,
    pub payload: Bytes,
    /// The `Nats-Msg-Id` it was stored with. A writer whose ack was lost
    /// finds its own entry by it.
    pub message_id: Option<String>,
}

impl CohortEntry {
    fn position(&self) -> Position {
        Position {
            number: self.number,
            stream_seq: self.stream_seq,
        }
    }
}

pub(super) enum Appended {
    Entry(u64),
    Conflict,
    /// Before writing entry 1, a fresh read of the metadata named another
    /// location. Nothing was written; append there instead.
    Moved(LogLocation),
}

/// The entry an append follows; both zero for an empty log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Position {
    number: u64,
    stream_seq: u64,
}

impl Position {
    const EMPTY: Self = Self {
        number: 0,
        stream_seq: 0,
    };

    /// The number of the entry that follows this one; none follows the
    /// largest number.
    fn next(self) -> Option<u64> {
        self.number.checked_add(1)
    }
}

/// The newest entry a handle wrote or read, so that a fenced append after it
/// can skip the tail read. Entry `n`'s stream sequence never changes, so a
/// stale answer can only make the server refuse the publish.
#[derive(Clone, Default)]
pub(super) struct HeldTail(Arc<Mutex<Option<(CohortLocation, Position)>>>);

impl HeldTail {
    fn position_of(&self, location: &CohortLocation, number: u64) -> Option<Position> {
        let held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.as_ref()
            .filter(|(at, position)| at == location && position.number == number)
            .map(|(_, position)| *position)
    }

    fn hold(&self, location: &CohortLocation, position: Position) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some((location.clone(), position));
    }
}

/// What an append needs to know about the handle making it.
pub(super) struct Writer<'a> {
    pub js: &'a Context,
    pub storage_key: &'a str,
    /// Replica count for a missing stream; `None` for a handle that only
    /// opens logs that already exist.
    pub creating: Option<usize>,
    pub held: &'a HeldTail,
}

/// The newest entry under the prefix, or `None` when it holds none.
pub(super) async fn tail(js: &Context, loc: &CohortLocation) -> Result<Option<CohortEntry>> {
    let stream = open_stream(js, loc).await?;
    let filter = loc.entries_filter();
    let raw = leader_read(|| stream.get_last_raw_message_by_subject(&filter))
        .await
        .with_context(|| {
            format!(
                "Failed to read the tail of session log '{}' in stream '{}'",
                loc.prefix, loc.stream
            )
        })?;
    raw.map(|raw| cohort_entry(loc, raw)).transpose()
}

/// A handle on the cohort stream; opening it makes no request.
async fn open_stream(js: &Context, loc: &CohortLocation) -> Result<Stream<()>> {
    js.get_stream_no_info(&loc.stream)
        .await
        .with_context(|| format!("Invalid cohort stream name '{}'", loc.stream))
}

/// One leader read, bounded by `READ_TIMEOUT`. An empty prefix or a missing
/// stream is an answer, `None`; only a read the cluster couldn't answer yet
/// is retried.
async fn leader_read<F, Fut>(request: F) -> Result<Option<StreamMessage>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<StreamMessage, LastRawMessageError>>,
{
    leader_reads::retry_transient(|| async {
        match tokio::time::timeout(READ_TIMEOUT, request()).await {
            Ok(Ok(raw)) => Ok(Some(raw)),
            Ok(Err(error)) if holds_nothing(error.kind()) => Ok(None),
            Ok(Err(error)) => Err(anyhow::Error::new(error)),
            // Unanswered, the same as a request the client gave up on.
            Err(elapsed) => Err(anyhow::Error::new(LastRawMessageError::with_source(
                LastRawMessageErrorKind::Other,
                elapsed,
            ))),
        }
    })
    .await
}

/// A missing stream holds no entries: it is shared, and its first session
/// creates it.
fn holds_nothing(kind: LastRawMessageErrorKind) -> bool {
    match kind {
        LastRawMessageErrorKind::NoMessageFound => true,
        LastRawMessageErrorKind::JetStream(error) => error.kind() == ErrorCode::STREAM_NOT_FOUND,
        _ => false,
    }
}

fn cohort_entry(loc: &CohortLocation, raw: StreamMessage) -> Result<CohortEntry> {
    let number = loc.entry_number(raw.subject.as_str()).ok_or_else(|| {
        anyhow!(
            "Message '{}' at stream sequence {} is outside session log '{}'",
            raw.subject,
            raw.sequence,
            loc.prefix
        )
    })?;
    Ok(CohortEntry {
        number,
        stream_seq: raw.sequence,
        message_id: raw
            .headers
            .get(NATS_MESSAGE_ID)
            .map(|id| id.as_str().to_owned()),
        payload: raw.payload,
    })
}

pub(super) fn decode(loc: &CohortLocation, entry: CohortEntry) -> Result<(u64, SessionLogEntry)> {
    let decoded = deserialize_entry(&entry.payload).with_context(|| {
        format!(
            "Failed to deserialize entry {} of session log '{}'",
            entry.number, loc.prefix
        )
    })?;
    Ok((entry.number, decoded))
}

/// The tail, decoded, remembered so a fenced append after it needs no read.
/// A tail written under another incarnation of the session is not
/// remembered: the append then reads the tail itself and finds out where
/// the session's log is now.
pub(super) async fn last_entry(
    js: &Context,
    loc: &CohortLocation,
    held: &HeldTail,
    storage_key: &str,
) -> Result<Option<(u64, SessionLogEntry)>> {
    let Some(entry) = tail(js, loc).await? else {
        return Ok(None);
    };
    if !of_another_incarnation(storage_key, loc, &entry) {
        held.hold(loc, entry.position());
    }
    decode(loc, entry).map(Some)
}

/// Whether `entry` was appended under another incarnation of the session
/// than `loc`'s. An entry stored without a message id says nothing.
fn of_another_incarnation(storage_key: &str, loc: &CohortLocation, entry: &CohortEntry) -> bool {
    let ours = loc.message_id(storage_key, "");
    entry
        .message_id
        .as_deref()
        .is_some_and(|id| !id.starts_with(&ours))
}

/// What every read and append of a closed location answers.
pub(super) fn deleted(storage_key: &str) -> anyhow::Error {
    anyhow!("The transcript of session '{storage_key}' was deleted")
}
