//! Appending after entry `n`: publish to `<prefix>.<n+1>` with the two
//! expected-sequence headers, so the server accepts it only while entry `n`
//! is the newest message under the session's prefix.

use super::{
    cohort_entry, entry, of_another_incarnation, tail, Appended, CohortEntry, Position, Writer,
};
use crate::nats_session_log::conflict::transient_cohort_publish;
use crate::nats_session_log::location::{resolve_fresh_for_append, LogLocation};
use crate::nats_session_log::{is_sequence_conflict, is_stream_not_found};
use crate::session_log_layout::CohortLocation;
use anyhow::{Context as _, Result};
use async_nats::jetstream::{
    self,
    context::{GetStreamError, GetStreamErrorKind},
    message::PublishMessage,
    publish::PublishAck,
    Context, ErrorCode,
};
use bytes::Bytes;
use harnx_nats_common::leader_reads;
use harnx_nats_common::recovery::{retry_until, RecoveryDeadlineExceeded, RECOVERY_TIMEOUT};
use std::cmp::Ordering;
use std::time::Duration;
use tokio::time::Instant;

/// Widens `Nats-Expected-Last-Subject-Sequence` from the published subject to
/// every subject matching its value. async-nats has no typed builder for it.
const EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT: &str = "Nats-Expected-Last-Subject-Sequence-Subject";

/// Append `payload` after `expected_tail` (`None`: after whatever the tail
/// is, retrying when it moves).
pub(in crate::nats_session_log) async fn append(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    payload: Bytes,
    expected_tail: Option<u64>,
    caller_id: &str,
) -> Result<Appended> {
    if loc.closed {
        return refresh_closed(writer, loc).await;
    }
    let message_id = loc.message_id(writer.storage_key, caller_id);
    match expected_tail {
        Some(number) => append_fenced(writer, loc, payload, number, &message_id).await,
        None => append_unfenced(writer, loc, payload, &message_id).await,
    }
}

/// A closed location may be a cached answer from before the session was
/// created again, so it is checked once against the record before the
/// append is refused.
async fn refresh_closed(writer: &Writer<'_>, loc: &CohortLocation) -> Result<Appended> {
    let current = resolve_fresh_for_append(writer.js, writer.storage_key).await?;
    if current != LogLocation::Cohort(loc.clone()) {
        return Ok(Appended::Moved(current));
    }
    Err(super::deleted(writer.storage_key))
}

async fn append_fenced(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    payload: Bytes,
    number: u64,
    message_id: &str,
) -> Result<Appended> {
    let after = match writer.held.position_of(loc, number) {
        Some(position) => position,
        None => match locate(writer, loc, number, message_id).await? {
            Located::At(position) => position,
            Located::Elsewhere(answer) => return Ok(answer),
        },
    };
    publish_after(writer, loc, payload, after, message_id).await
}

enum Located {
    At(Position),
    Elsewhere(Appended),
}

/// Read the tail to find entry `number`'s stream sequence; for `number == 0`,
/// to confirm the log is empty before the first-entry checks.
async fn locate(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    number: u64,
    message_id: &str,
) -> Result<Located> {
    let tail = tail(writer.js, loc).await?;
    if let Some(moved) = moved_since(writer, loc, tail.as_ref()).await? {
        return Ok(Located::Elsewhere(Appended::Moved(moved)));
    }
    Ok(match tail {
        None if number == 0 => Located::At(Position::EMPTY),
        Some(entry) if entry.number == number => Located::At(entry.position()),
        other => {
            Located::Elsewhere(own_entry_or_conflict(writer, loc, other, number, message_id).await?)
        }
    })
}

/// Where to append instead when `tail` was written under another
/// incarnation of the session. A session deleted and created again on the
/// same day keeps its stream and prefix, and a cached location would stamp
/// the old incarnation on the new log's entries, which a retry through the
/// new one would not recognise. `None`: append here.
async fn moved_since(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    tail: Option<&CohortEntry>,
) -> Result<Option<LogLocation>> {
    if !tail.is_some_and(|entry| of_another_incarnation(writer.storage_key, loc, entry)) {
        return Ok(None);
    }
    let current = resolve_fresh_for_append(writer.js, writer.storage_key).await?;
    Ok((current != LogLocation::Cohort(loc.clone())).then_some(current))
}

/// A tail other than the expected one is a conflict, unless this append's
/// own entry `after + 1` is stored, by an earlier attempt whose ack was
/// lost: as the tail, or behind entries another writer appended since. A
/// single-replica stream refuses that attempt's retry instead of answering
/// it as a duplicate.
async fn own_entry_or_conflict(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    tail: Option<CohortEntry>,
    after: u64,
    message_id: &str,
) -> Result<Appended> {
    let (Some(tail), Some(next)) = (tail, after.checked_add(1)) else {
        return Ok(Appended::Conflict);
    };
    let own = |entry: &CohortEntry| entry.message_id.as_deref() == Some(message_id);
    Ok(match tail.number.cmp(&next) {
        Ordering::Equal if own(&tail) => {
            writer.held.hold(loc, tail.position());
            Appended::Entry(next)
        }
        Ordering::Greater => match entry(writer.js, loc, next).await? {
            Some(stored) if own(&stored) => Appended::Entry(next),
            _ => Appended::Conflict,
        },
        _ => Appended::Conflict,
    })
}

/// Unfenced appends never failed on contention in the legacy layout, so a
/// lost race is retried for as long as a broker outage would be.
async fn append_unfenced(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    payload: Bytes,
    message_id: &str,
) -> Result<Appended> {
    let deadline = Instant::now() + RECOVERY_TIMEOUT;
    let mut lost = 0;
    loop {
        // Each round's tail: the session can be created again while the
        // loop waits out a lost race. `moved_since` reads the record only
        // for another incarnation's tail, and an unchanged record carries on.
        let tail = tail(writer.js, loc).await?;
        if let Some(moved) = moved_since(writer, loc, tail.as_ref()).await? {
            return Ok(Appended::Moved(moved));
        }
        let after = tail.map_or(Position::EMPTY, |entry| entry.position());
        match publish_after(writer, loc, payload.clone(), after, message_id).await? {
            Appended::Conflict if Instant::now() < deadline => {
                lost += 1;
                tokio::time::sleep(pause_after_lost_race(lost)).await;
            }
            Appended::Conflict => {
                return Err(anyhow::Error::new(RecoveryDeadlineExceeded))
                    .with_context(|| format!("Session log '{}' tail kept moving", loc.prefix))
            }
            answer => return Ok(answer),
        }
    }
}

/// The pause after one lost race, and the most races it is multiplied by.
/// A replicated stream refuses a publish while the one that beat it is
/// proposed but not yet applied, and a tail read straight after can still
/// return the old tail: retrying at once would repeat the stale expectation.
/// One Raft commit takes a few milliseconds, so the first pause covers it,
/// and the pause grows to 50 ms so that many writers on one session spread
/// out.
const LOST_RACE_PAUSE: Duration = Duration::from_millis(5);
const LOST_RACE_PAUSE_STEPS: u32 = 10;

/// How long to wait after losing `lost` races in a row.
fn pause_after_lost_race(lost: u32) -> Duration {
    LOST_RACE_PAUSE * lost.min(LOST_RACE_PAUSE_STEPS)
}

async fn publish_after(
    writer: &Writer<'_>,
    loc: &CohortLocation,
    payload: Bytes,
    after: Position,
    message_id: &str,
) -> Result<Appended> {
    // No entry follows the largest number; a caller expecting it is behind.
    let Some(next) = after.next() else {
        return Ok(Appended::Conflict);
    };
    if after.number == 0 {
        if let Some(moved) = prepare_first_entry(writer, loc).await? {
            return Ok(Appended::Moved(moved));
        }
    }
    match publish(writer.js, loc, payload, after, message_id).await {
        Ok(ack) if ack.duplicate => duplicate_entry(writer.js, loc, ack.sequence)
            .await
            .map(Appended::Entry),
        Ok(ack) => {
            let written = Position {
                number: next,
                stream_seq: ack.sequence,
            };
            writer.held.hold(loc, written);
            Ok(Appended::Entry(written.number))
        }
        Err(error) if is_sequence_conflict(&error) => {
            let tail = tail_after_refusal(writer.js, loc, after).await?;
            // A held position skips the tail read, so the refusal can be
            // this append's first sight of a session created again.
            if let Some(moved) = moved_since(writer, loc, tail.as_ref()).await? {
                return Ok(Appended::Moved(moved));
            }
            own_entry_or_conflict(writer, loc, tail, after.number, message_id).await
        }
        Err(error) => Err(error),
    }
}

/// How long a refused append waits for the tail to move off the entry it
/// expected, and how often it looks. A replicated stream's leader refuses a
/// publish (10164) as soon as the one that beat it is proposed, and until
/// that one is applied the tail still shows the old entry: a conflict
/// answered then would carry no newer entry. Applying takes one Raft commit,
/// a few milliseconds on a healthy cluster; half a second covers a slow
/// commit and stays far inside the recovery window. A refusal whose tail has
/// already moved doesn't wait.
const REFUSAL_SETTLE: Duration = Duration::from_millis(500);
const REFUSAL_POLL: Duration = Duration::from_millis(10);

/// The tail after a refused publish, once it has moved off `after` or the
/// settle time has passed.
async fn tail_after_refusal(
    js: &Context,
    loc: &CohortLocation,
    after: Position,
) -> Result<Option<CohortEntry>> {
    let deadline = Instant::now() + REFUSAL_SETTLE;
    loop {
        let tail = tail(js, loc).await?;
        let unchanged = tail.as_ref().map_or(Position::EMPTY, CohortEntry::position) == after;
        if !unchanged || Instant::now() >= deadline {
            return Ok(tail);
        }
        tokio::time::sleep(REFUSAL_POLL).await;
    }
}

/// Entry 1 goes only to the location a fresh read of the metadata names: a
/// session deleted and created again has a new one, and the cached answer
/// must not be written to. Only a handle that may create the log writes it.
async fn prepare_first_entry(
    writer: &Writer<'_>,
    loc: &CohortLocation,
) -> Result<Option<LogLocation>> {
    let current = resolve_fresh_for_append(writer.js, writer.storage_key).await?;
    if current != LogLocation::Cohort(loc.clone()) {
        return Ok(Some(current));
    }
    let Some(replicas) = writer.creating else {
        return Err(no_transcript(loc, writer.storage_key));
    };
    // Retried the way the legacy path retries opening its stream.
    retry_until(
        Instant::now() + RECOVERY_TIMEOUT,
        || async {
            writer
                .js
                .get_or_create_stream(loc.stream_config(replicas))
                .await
                .map_err(anyhow::Error::new)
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
    Ok(None)
}

/// The error a handle without a creation replica count gets for a log with
/// no entries: the stream-not-found error a legacy handle gets for a missing
/// stream, so callers that read it as "no transcript yet" still do.
fn no_transcript(loc: &CohortLocation, storage_key: &str) -> anyhow::Error {
    let context = format!(
        "Session '{storage_key}' has no log under '{}' in stream '{}', and this handle has no creation replica count to start one",
        loc.prefix, loc.stream
    );
    let not_found = serde_json::from_value::<jetstream::Error>(serde_json::json!({
        "code": 404,
        "err_code": ErrorCode::STREAM_NOT_FOUND.0,
        "description": "stream not found",
    }));
    match not_found {
        Ok(error) => anyhow::Error::new(GetStreamError::new(GetStreamErrorKind::JetStream(error))),
        Err(error) => anyhow::Error::new(error),
    }
    .context(context)
}

/// Publish the entry after `after`, accepted only while `after` is the
/// newest under the prefix. A retry after a lost ack repeats the same id and
/// expectation, so it can't store a second copy.
async fn publish(
    js: &Context,
    loc: &CohortLocation,
    payload: Bytes,
    after: Position,
    message_id: &str,
) -> Result<PublishAck> {
    let number = after
        .next()
        .context("no session log entry follows the largest entry number")?;
    let subject = loc.entry_subject(number);
    let message = PublishMessage::build()
        .payload(payload)
        .message_id(message_id)
        .expected_last_subject_sequence(after.stream_seq)
        .header(EXPECTED_LAST_SUBJECT_SEQUENCE_SUBJECT, loc.entries_filter());
    retry_until(
        Instant::now() + RECOVERY_TIMEOUT,
        || async {
            js.send_publish(subject.clone(), message.clone())
                .await?
                .await
        },
        transient_cohort_publish,
    )
    .await
    .with_context(|| format!("JetStream did not ack session log entry '{subject}'"))
}

/// A duplicate ack carries the stream sequence of the message first stored
/// with this id; its subject says which entry that is.
async fn duplicate_entry(js: &Context, loc: &CohortLocation, stream_seq: u64) -> Result<u64> {
    let stream = js.get_stream_no_info(&loc.stream).await?;
    let raw = leader_reads::retry_transient(|| async {
        stream
            .get_raw_message(stream_seq)
            .await
            .map_err(anyhow::Error::new)
    })
    .await
    .with_context(|| {
        format!(
            "Failed to read the entry stored at stream sequence {stream_seq} in '{}'",
            loc.stream
        )
    })?;
    cohort_entry(loc, raw).map(|entry| entry.number)
}
