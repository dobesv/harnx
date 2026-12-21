//! Reading a cut forward in bulk: one ephemeral pull consumer on the stream
//! that holds the pinned log, filtered to the session's own entries, in
//! place of one request per entry.
//!
//! A read numbers entries as the cut does: a cohort entry by the last token
//! of its subject, a legacy entry by its stream sequence. It ends at the
//! cut's upper bound. It checks only what the stream hands it: a cohort
//! entry's incarnation, and that cohort numbers run on without a gap; a
//! legacy stream's creation time, once, against the pinned one. It reads no
//! metadata record while it runs, so a session deleted and created again
//! under a running read may fail the read or let it finish on the old log.
//! Reading never writes to the log.
//!
//! The read asks for one batch at a time, capped at
//! [`FORWARD_BATCH_MESSAGES`] messages and [`FORWARD_BATCH_BYTES`] bytes,
//! and asks for the next only once it has handed out the last. So the
//! client holds at most one batch the read has not handed out, never more
//! than the byte cap, or a single entry larger than the cap, which the
//! broker refuses to every capped pull and the read then asks for alone.
//!
//! A consumer that is gone, or a broker that stops answering, fails the
//! read; it isn't recreated. A broker with nothing more to deliver before
//! the cut's bound ends a legacy read, whose missing records are holes, and
//! fails a cohort read as a lost prefix. The consumer is deleted in the
//! background once the read reaches its end, fails, or is dropped, or is
//! cancelled while it opens, inside a Tokio runtime. Its five-minute
//! inactivity threshold removes any the client could not delete, such as
//! one dropped outside a runtime.
//!
//! `next()` may be cancelled and called again: a pull it sent is finished
//! before another is sent, so the read still holds no more than one batch.

use super::cohort_log::check_incarnation;
use super::ObserverCut;
use crate::nats_session_log::batch_consumer::{open_consumer, ConsumerRead, Reading};
use crate::nats_session_log::window::window_entry;
use crate::nats_session_log::{cohort, READ_TIMEOUT};
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, bail, Result};
use harnx_core::session::SessionLogEntry;
use time::OffsetDateTime;

/// Most messages one pull asks for. The read asks for the next batch only
/// once it has handed out every message of the last one, so the client
/// holds no more than this many undelivered messages, and no more than
/// [`FORWARD_BATCH_BYTES`] of them.
pub const FORWARD_BATCH_MESSAGES: i64 = 512;

/// Most bytes one pull asks for, as the broker counts a message: payload,
/// headers and subject. An entry larger than this comes alone, in a pull of
/// its own with no byte cap, so the client holds at most this many bytes or
/// one entry, whichever is larger.
pub const FORWARD_BATCH_BYTES: usize = 1024 * 1024;

/// One entry of a forward read.
#[derive(Debug)]
pub struct ForwardEntry {
    pub number: u64,
    pub entry: SessionLogEntry,
    /// The stored payload's size, for a caller that caps a page in bytes.
    pub payload_bytes: usize,
}

/// A cut's entries after a given number, in order, from one consumer.
pub struct ForwardRead {
    cut: ObserverCut,
    numbering: Numbering,
    state: State,
    scanned_through: u64,
}

/// How a read numbers the messages its consumer delivers.
enum Numbering {
    /// A cohort entry's number is the last token of its subject.
    Subject(CohortLocation),
    /// A legacy entry's number is its stream sequence.
    StreamSequence,
}

enum State {
    Reading(Box<Reading>),
    /// Everything through the cut's bound was read; no consumer is left.
    Ended,
    /// A step failed; the consumer is gone and the read gives nothing more.
    Failed,
}

/// A message as its consumer delivered it.
struct Delivered {
    message: async_nats::Message,
    stream_seq: u64,
    /// Messages on the consumer's filter after this one, when it was sent.
    pending: u64,
    stored_at: OffsetDateTime,
}

enum Admitted {
    Entry {
        entry: Box<ForwardEntry>,
        last: bool,
    },
    /// After the cut's bound.
    Past,
}

impl ObserverCut {
    /// Entries numbered after `after` through `upper_sequence()`, in order.
    pub async fn read_forward(&self, after: u64) -> Result<ForwardRead> {
        if after >= self.upper_sequence() {
            return Ok(self.ended_read(Numbering::StreamSequence, after));
        }
        let Some(log) = &self.identity().log else {
            bail!("A cut over entries has no pinned log");
        };
        match log.cohort_location() {
            Some(location) => self.forward_cohort(location, after).await,
            None => self.forward_legacy(after).await,
        }
    }

    /// The shared stream's sequences say nothing about where the session's
    /// entries are, so the first one is looked up by its subject. Entries
    /// are never removed one at a time, so a missing one means the prefix
    /// was purged.
    async fn forward_cohort(&self, location: CohortLocation, after: u64) -> Result<ForwardRead> {
        let js = &self.observer.log.jetstream;
        let Some(first) = cohort::entry(js, &location, after + 1).await? else {
            return Err(self.lost_entries().await);
        };
        let stream = cohort::open_stream(js, &location).await?;
        let filter = location.entries_filter();
        let consumer = ConsumerRead {
            stream_name: &location.stream,
            filter_subject: filter,
            start_sequence: first.stream_seq,
            bound: READ_TIMEOUT,
        };
        let (reading, pending) = open_consumer(js.clone(), &stream, consumer).await?;
        let mut read = self.ended_read(Numbering::Subject(location), after);
        read.state = State::Reading(reading);
        // The entry just looked up is gone already.
        if pending == 0 {
            read.release(State::Failed);
            return Err(self.lost_entries().await);
        }
        Ok(read)
    }

    /// The stream is opened once and must be the generation the cut
    /// pinned. A missing or different stream is reported after a record
    /// recheck, so a deleted session reads as missing. Holes are stepped
    /// over: a consumer delivers only messages that are there.
    async fn forward_legacy(&self, after: u64) -> Result<ForwardRead> {
        let stream = self.observer.open_stream().await?;
        let pinned = stream.as_ref().is_some_and(|stream| {
            self.observer
                .check_stream(Some(stream.cached_info()))
                .is_ok()
        });
        let Some(stream) = stream.filter(|_| pinned) else {
            return Err(self.lost_entries().await);
        };
        let mut read = self.ended_read(Numbering::StreamSequence, after);
        let state = &stream.cached_info().state;
        if state.messages == 0 || state.first_sequence > self.upper_sequence() {
            return Ok(read);
        }
        let log = &self.observer.log;
        let consumer = ConsumerRead {
            stream_name: &log.stream_name,
            filter_subject: log.subject.clone(),
            start_sequence: after + 1,
            bound: READ_TIMEOUT,
        };
        let (reading, pending) = open_consumer(log.jetstream.clone(), &stream, consumer).await?;
        read.state = State::Reading(reading);
        // With nothing after `after`, no message would ever come to say so.
        if pending == 0 {
            read.release(State::Ended);
        }
        Ok(read)
    }

    fn ended_read(&self, numbering: Numbering, after: u64) -> ForwardRead {
        ForwardRead {
            cut: self.clone(),
            numbering,
            state: State::Ended,
            scanned_through: after,
        }
    }
}

impl ForwardRead {
    /// The next entry, or `None` once the cut's upper bound has been passed.
    /// A failure ends the read.
    pub async fn next(&mut self) -> Result<Option<ForwardEntry>> {
        let result = self.advance().await;
        if result.is_err() {
            self.release(State::Failed);
        }
        result
    }

    /// Highest number examined: the last yielded entry, or the upper bound
    /// once the read has passed it (legacy holes included).
    pub fn scanned_through(&self) -> u64 {
        self.scanned_through
    }

    /// The messages the client holds for this read that it hasn't handed
    /// out yet, and their size as the broker counts it.
    pub fn held(&self) -> (usize, usize) {
        match &self.state {
            State::Reading(reading) => (reading.held.len(), reading.held_bytes),
            State::Ended | State::Failed => (0, 0),
        }
    }

    async fn advance(&mut self) -> Result<Option<ForwardEntry>> {
        loop {
            let Some(delivered) = self.receive().await? else {
                self.scanned_through = self.scanned_through.max(self.cut.upper_sequence());
                return Ok(None);
            };
            match self.admit(delivered).await? {
                Admitted::Past => self.release(State::Ended),
                Admitted::Entry { entry, last } => {
                    if last {
                        self.release(State::Ended);
                    }
                    return Ok(Some(*entry));
                }
            }
        }
    }

    /// The next message, or `None` once the read has ended.
    async fn receive(&mut self) -> Result<Option<Delivered>> {
        let reading = match &mut self.state {
            State::Reading(reading) => reading,
            State::Ended => return Ok(None),
            State::Failed => bail!("This forward read of the session log already failed"),
        };
        let Some(message) = reading.take().await? else {
            return self.delivered_nothing().await;
        };
        let info = message
            .info()
            .map_err(|error| anyhow!("A session log message has no delivery info: {error}"))?;
        let (stream_seq, pending, stored_at) = (info.stream_sequence, info.pending, info.published);
        Ok(Some(Delivered {
            message: message.message,
            stream_seq,
            pending,
            stored_at,
        }))
    }

    /// The broker has nothing more to deliver before the cut's bound,
    /// though it had when the consumer was opened or the last message sent.
    /// What was there since went away: holes in a legacy stream, which the
    /// read steps over to its end, but a cohort prefix that was purged.
    async fn delivered_nothing(&mut self) -> Result<Option<Delivered>> {
        match self.numbering {
            Numbering::StreamSequence => {
                self.release(State::Ended);
                Ok(None)
            }
            Numbering::Subject(_) => Err(self.cut.lost_entries().await),
        }
    }

    async fn admit(&mut self, delivered: Delivered) -> Result<Admitted> {
        let upper = self.cut.upper_sequence();
        let (number, payload_bytes, entry) = match &self.numbering {
            Numbering::Subject(location) => {
                let pending = delivered.pending;
                let entry = cohort::delivered_entry(
                    location,
                    delivered.message,
                    delivered.stream_seq,
                    delivered.stored_at,
                )?;
                // Numbers run on without gaps and are never removed one at
                // a time, so a gap, an entry before the read's start, or a
                // prefix that runs out before the cut's bound, is a prefix
                // purged or started again. The gap comes first: an entry
                // after it may be another incarnation's.
                if entry.number != self.scanned_through + 1
                    || (entry.number < upper && pending == 0)
                {
                    return Err(self.cut.lost_entries().await);
                }
                check_incarnation(self.cut.observer.log.storage_key(), location, &entry)?;
                let payload_bytes = entry.payload.len();
                let (number, entry) = cohort::decode(location, entry)?;
                (number, payload_bytes, entry)
            }
            Numbering::StreamSequence => {
                let sequence = delivered.stream_seq;
                if sequence > upper {
                    return Ok(Admitted::Past);
                }
                let payload = &delivered.message.payload;
                let entry = window_entry(payload, sequence, self.cut.observer.log.storage_key())?;
                (sequence, payload.len(), entry)
            }
        };
        self.scanned_through = number;
        Ok(Admitted::Entry {
            entry: Box::new(ForwardEntry {
                number,
                entry,
                payload_bytes,
            }),
            // Nothing pending: the stream holds nothing more to read, and
            // the holes up to the bound need no message.
            last: number >= upper || delivered.pending == 0,
        })
    }

    /// Stop reading, leaving the read in `then`, and delete the consumer in
    /// the background so the entry that ended the read is handed out at
    /// once.
    fn release(&mut self, then: State) {
        // Dropping the reading deletes its consumer.
        drop(std::mem::replace(&mut self.state, then));
    }
}

impl Drop for ForwardRead {
    fn drop(&mut self) {
        self.release(State::Ended);
    }
}
