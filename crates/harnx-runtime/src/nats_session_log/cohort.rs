//! A session log kept in a shared cohort stream.
//!
//! Each entry is its own subject, `<prefix>.<n>`, where `n` is the session's
//! own entry number. An append after entry `n` publishes to `<prefix>.<n+1>`
//! and is fenced on the newest message under `<prefix>.*`, so two writers
//! can't both take a number and a neighbouring session never moves this
//! session's tail.

use super::location::LogLocation;
use super::{deserialize_entry, is_stream_not_found, LogEnded, LogEndedError, READ_TIMEOUT};
use crate::nats_admin::stream_missing;
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Context as _, Result};
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::context::{
    CreateStreamError, CreateStreamErrorKind, GetStreamError, RequestError, RequestErrorKind,
};
use async_nats::jetstream::{
    message::StreamMessage,
    stream::{LastRawMessageError, LastRawMessageErrorKind, Stream},
    Context, ErrorCode,
};
use bytes::Bytes;
use harnx_core::session::SessionLogEntry;
use harnx_nats_common::leader_reads;
use harnx_nats_common::recovery::{retry_until, RECOVERY_TIMEOUT};
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::time::Instant;

/// The append mechanics: fencing, retries, and the first entry's checks.
mod append;

/// Reading entries by number: one entry, a range, or everything after one.
mod read;

/// Walking one session's entries in stream order.
mod prefix_walk;

/// Deleting a session's entries from the shared stream.
mod purge;

/// Listing the sessions a cohort stream holds, and the tail of each.
mod prefixes;

#[cfg(test)]
mod prefixes_tests;

pub(super) use append::append;
pub(crate) use prefixes::{list_cohort_prefixes, prefix_tail};
#[cfg(test)]
pub(crate) use prefixes::{CohortPrefixes, PrefixTail};
pub(crate) use purge::purge_cohort_log;
pub(super) use read::{
    decoded, entries_after, entry, latest, wait_for_entry, walk, Latest, Walked,
};
#[cfg(test)]
pub(super) use read::{entries, latest_through};

pub(super) struct CohortEntry {
    pub number: u64,
    pub stream_seq: u64,
    pub payload: Bytes,
    /// The `Nats-Msg-Id` it was stored with. A writer whose ack was lost
    /// finds its own entry by it.
    pub message_id: Option<String>,
    /// When the stream stored it, by the server's clock.
    pub stored_at: OffsetDateTime,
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
    /// A fresh read of the metadata named another location than the one
    /// appended to. Nothing was written; append there instead.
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
pub(super) async fn open_stream(js: &Context, loc: &CohortLocation) -> Result<Stream<()>> {
    js.get_stream_no_info(&loc.stream)
        .await
        .with_context(|| format!("Invalid cohort stream name '{}'", loc.stream))
}

/// How long the first lookup or creation of a cohort stream waits for its
/// answer.
const STREAM_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// The longest any later attempt waits for its answer.
const STREAM_REQUEST_TIMEOUT_MAX: Duration = Duration::from_secs(8);

/// The request timeout of an attempt that follows `timed_out` attempts
/// whose request went unanswered: `STREAM_REQUEST_TIMEOUT`, doubled for
/// each, up to `STREAM_REQUEST_TIMEOUT_MAX`. The first attempt is short so
/// that a dropped lookup is cut off quickly; a cluster that is slow to
/// answer, but does answer, gets longer and longer waits and still gets
/// through within the recovery window.
fn attempt_timeout(timed_out: u32) -> Duration {
    STREAM_REQUEST_TIMEOUT
        .saturating_mul(2u32.saturating_pow(timed_out))
        .min(STREAM_REQUEST_TIMEOUT_MAX)
}

/// The request timeouts of one retried cohort stream request, as
/// [`attempt_timeout`] sets them.
///
/// A clustered server answers no one for a lookup that arrives in the few
/// milliseconds after the meta leader accepts the stream's creation and
/// before the stream's preferred replica has applied it: only that replica
/// or the stream's leader may answer, and neither exists yet. A JetStream
/// context that sets no timeout of its own uses the connection's request
/// timeout, 10 seconds by default, so every creator caught in that gap would
/// wait that long. A short first timeout turns the dropped lookup into a
/// quick failure; the retry's lookup is answered, because by then the stream
/// has a leader.
///
/// Only an attempt that timed out lengthens the next one's wait. A quick
/// failure, such as no responders while a cluster starts or elects a
/// leader, says nothing about how long an answer takes, so it leaves the
/// next lookup's wait short.
#[derive(Default)]
struct RequestTimeouts {
    timed_out: AtomicU32,
}

impl RequestTimeouts {
    /// `js` with the next attempt's request timeout.
    fn context(&self, js: &Context) -> Context {
        let mut short = js.clone();
        short.set_timeout(self.next());
        short
    }

    fn next(&self) -> Duration {
        attempt_timeout(self.timed_out.load(Ordering::Relaxed))
    }

    /// Note whether an attempt's request went unanswered.
    fn observe(&self, timed_out: bool) {
        // Each timeout costs at least 2 seconds of a 15-second window, so
        // the count stays far from overflowing.
        if timed_out {
            self.timed_out.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Whether a stream creation failed because a request went unanswered.
fn creation_timed_out(error: &CreateStreamError) -> bool {
    error.kind() == CreateStreamErrorKind::TimedOut
}

/// Whether a stream lookup failed because its request went unanswered.
// qual:allow(coupling, deh) reason: "async-nats keeps a failed lookup's timeout only on its source, typed as RequestError."
fn lookup_timed_out(error: &GetStreamError) -> bool {
    std::error::Error::source(error)
        .and_then(|source| source.downcast_ref::<RequestError>())
        .is_some_and(|request| request.kind() == RequestErrorKind::TimedOut)
}

/// Open the cohort stream, creating it with `replicas` copies when missing.
/// Retried the way the legacy path retries opening its stream, each attempt
/// bounded as [`RequestTimeouts`] explains: 2 seconds, doubling after each
/// attempt that timed out, up to 8.
///
/// Each attempt looks the stream up before creating it. Sending the create
/// first would avoid the lookup the server can drop, but the server
/// re-proposes the stream's assignment to the meta group for every create
/// of an existing stream, so every session start would write to the
/// cluster's meta log. The lookup is only a read.
pub(super) async fn open_or_create_stream(
    js: &Context,
    loc: &CohortLocation,
    replicas: usize,
) -> Result<()> {
    // Refused before the first attempt: a location that is no cohort's is
    // not an outage to wait out.
    let config = loc.stream_config(replicas)?;
    let timeouts = RequestTimeouts::default();
    retry_until(
        Instant::now() + RECOVERY_TIMEOUT,
        || {
            let js = timeouts.context(js);
            let config = config.clone();
            let timeouts = &timeouts;
            async move {
                let result = js.get_or_create_stream(config).await;
                timeouts.observe(result.as_ref().is_err_and(creation_timed_out));
                result.map_err(anyhow::Error::new)
            }
        },
        |error| !is_stream_not_found(error),
    )
    .await
    .with_context(|| {
        format!(
            "Failed to create or open cohort stream '{}' with {replicas} replicas",
            loc.stream
        )
    })?;
    Ok(())
}

/// Look the cohort stream up for an append by a handle that only opens logs
/// that exist. Retried as [`open_or_create_stream`] is, since an append
/// waits out a recovering cluster. A missing stream is the lookup's own
/// stream-not-found error, which callers read as "no transcript yet", as a
/// legacy handle's is. Each lookup is bounded as [`RequestTimeouts`]
/// explains, 2 seconds and doubling after each one that timed out, up to 8,
/// since one racing the stream's creation can go unanswered.
pub(super) async fn require_stream(
    js: &Context,
    loc: &CohortLocation,
    storage_key: &str,
) -> Result<()> {
    let timeouts = RequestTimeouts::default();
    let found = retry_until(
        Instant::now() + RECOVERY_TIMEOUT,
        || {
            let js = timeouts.context(js);
            let stream = loc.stream.as_str();
            let timeouts = &timeouts;
            async move {
                let result = js.get_stream(stream).await;
                timeouts.observe(result.as_ref().is_err_and(lookup_timed_out));
                result.map_err(anyhow::Error::new)
            }
        },
        |error| !is_stream_not_found(error),
    )
    .await;
    match found {
        Ok(_) => Ok(()),
        Err(error) if is_stream_not_found(&error) => Err(error.context(no_log(loc, storage_key))),
        Err(error) => Err(error.context(format!("Failed to open cohort stream '{}'", loc.stream))),
    }
}

/// Look the cohort stream up once, for a required read: a legacy required
/// read makes one lookup of its stream and does not retry it, and neither
/// does this. A missing stream is the lookup's own stream-not-found error,
/// with context saying the session log's stream is missing; any other
/// failure is returned as it came.
pub(super) async fn stream_for_required_read(
    js: &Context,
    loc: &CohortLocation,
    storage_key: &str,
) -> Result<()> {
    match js.get_stream(&loc.stream).await {
        Ok(_) => Ok(()),
        Err(error) if stream_missing(&error.kind()) => Err(anyhow::Error::new(error)
            .context(no_log(loc, storage_key))
            .context("session log stream missing")),
        Err(error) => Err(error.into()),
    }
}

/// What a missing cohort stream means for the session whose log is in it.
fn no_log(loc: &CohortLocation, storage_key: &str) -> String {
    format!(
        "Session '{storage_key}' has no log under '{}': its cohort stream '{}' does not exist",
        loc.prefix, loc.stream
    )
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
        stored_at: raw.time,
        payload: raw.payload,
    })
}

/// The entry a consumer delivered as `message`, stored at stream sequence
/// `stream_seq` at `stored_at`, as its reply subject says.
pub(super) fn delivered_entry(
    loc: &CohortLocation,
    message: async_nats::Message,
    stream_seq: u64,
    stored_at: OffsetDateTime,
) -> Result<CohortEntry> {
    cohort_entry(
        loc,
        StreamMessage {
            subject: message.subject,
            sequence: stream_seq,
            headers: message.headers.unwrap_or_default(),
            payload: message.payload,
            time: stored_at,
        },
    )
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
    if !entry_of_another_incarnation(storage_key, loc, &entry) {
        held.hold(loc, entry.position());
    }
    decode(loc, entry).map(Some)
}

/// Whether `entry` was appended under another incarnation of the session
/// than `loc`'s.
fn entry_of_another_incarnation(
    storage_key: &str,
    loc: &CohortLocation,
    entry: &CohortEntry,
) -> bool {
    of_another_incarnation(
        &loc.message_id(storage_key, ""),
        entry.message_id.as_deref(),
    )
}

/// Whether a message stored with `message_id` was appended under another
/// incarnation than the one whose message ids begin with `ours`. A message
/// stored without an id says nothing.
pub(super) fn of_another_incarnation(ours: &str, message_id: Option<&str>) -> bool {
    message_id.is_some_and(|id| !id.starts_with(ours))
}

/// What every read and append of a deleted session answers.
pub(super) fn deleted(storage_key: &str) -> anyhow::Error {
    anyhow::Error::new(LogEndedError {
        storage_key: storage_key.to_owned(),
        ended: LogEnded::Deleted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attempt_timeout_doubles_from_two_seconds_and_stops_at_eight() {
        let seconds = [0, 1, 2, 3, u32::MAX].map(|attempt| attempt_timeout(attempt).as_secs());
        assert_eq!(seconds, [2, 4, 8, 8, 8]);
    }

    /// A failure that came back at once, as during a cluster's startup or
    /// failover, keeps the next lookup's wait short; only an unanswered
    /// request, from either kind of lookup, lengthens it.
    #[test]
    fn only_a_timed_out_attempt_lengthens_the_next_wait() {
        let lookup = |kind| {
            lookup_timed_out(&GetStreamError::with_source(
                async_nats::jetstream::context::GetStreamErrorKind::Request,
                RequestError::new(kind),
            ))
        };
        let open = |kind| creation_timed_out(&CreateStreamError::new(kind));
        let timeouts = RequestTimeouts::default();
        let mut seconds = vec![timeouts.next().as_secs()];
        for timed_out in [
            open(CreateStreamErrorKind::JetStreamUnavailable),
            lookup(RequestErrorKind::NoResponders),
            false,
            open(CreateStreamErrorKind::TimedOut),
            lookup(RequestErrorKind::NoResponders),
            lookup(RequestErrorKind::TimedOut),
        ] {
            timeouts.observe(timed_out);
            seconds.push(timeouts.next().as_secs());
        }
        assert_eq!(seconds, [2, 2, 2, 2, 4, 4, 8]);
    }
}
