//! Reading a range of a legacy session's entries from its own stream, where
//! an entry's number is its stream sequence: through one consumer while it
//! delivers them, then one lookup per sequence.

use super::batch_consumer::{open_consumer, ConsumerRead, Reading, LOAD_CONSUMER_TIMEOUT};
use super::unopened::log_unopened;
use super::{deserialize_entry, NatsSessionLog, READ_BY_NUMBER_MAX, READ_TIMEOUT};
use anyhow::{anyhow, Context as _, Result};
use async_nats::jetstream::{
    self,
    stream::{LastRawMessageErrorKind, Stream},
};
use harnx_core::session::SessionLogEntry;
use tokio::time::timeout;

impl NatsSessionLog {
    /// Read all persisted entries with stream sequence `>= start_sequence`,
    /// through the stream's last sequence when the read starts.
    ///
    /// A range longer than `READ_BY_NUMBER_MAX` is read through an ephemeral
    /// pull consumer, one batch at a time. Each pull asks the broker not to
    /// wait (`no_wait`), so it answers at once with what it holds and the
    /// read never blocks on entries appended after it started. This read
    /// once looked up every entry on its own because async-nats's `fetch`
    /// returned short batches under a current-thread runtime; the batch
    /// consumer sends its own pulls and reads their answers itself. Whatever
    /// the consumer doesn't deliver, because it failed or ran out before the
    /// last sequence, is read one lookup per sequence, which steps over
    /// holes. Each lookup is bounded by `READ_TIMEOUT`; the consumer's
    /// create, pulls and delete by `LOAD_CONSUMER_TIMEOUT`, since giving up
    /// on the consumer only means reading by number.
    pub(super) async fn read_all_from(
        &self,
        stream: Option<Stream>,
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

    /// The entries from stream sequence `start_sequence` through
    /// `last_sequence`, skipping missing sequences.
    pub(super) async fn read_range(
        &self,
        stream: &Stream,
        start_sequence: u64,
        last_sequence: u64,
    ) -> Result<Vec<(u64, SessionLogEntry)>> {
        if last_sequence < start_sequence {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        let mut next = start_sequence;
        if last_sequence - start_sequence >= READ_BY_NUMBER_MAX {
            next = self
                .read_delivered(stream, start_sequence, last_sequence, &mut entries)
                .await;
        }
        self.read_by_number(stream, next, last_sequence, &mut entries)
            .await?;
        Ok(entries)
    }

    /// Add the entries from `start_sequence` through `last_sequence` that
    /// one consumer delivers to `entries`, then delete the consumer and
    /// return the sequence after the last one it delivered. A consumer the
    /// broker won't open, one that fails, and one that runs out before
    /// `last_sequence` all leave the rest to be read by number.
    async fn read_delivered(
        &self,
        stream: &Stream,
        start_sequence: u64,
        last_sequence: u64,
        entries: &mut Vec<(u64, SessionLogEntry)>,
    ) -> u64 {
        // Unfiltered, as the lookups by sequence are: the stream is the
        // session's own, so it reads the same messages they would.
        let read = ConsumerRead {
            stream_name: &self.stream_name,
            filter_subject: String::new(),
            start_sequence,
            bound: LOAD_CONSUMER_TIMEOUT,
        };
        let opened = open_consumer(self.jetstream.clone(), stream, read).await;
        let mut reading = match opened {
            Ok((reading, _pending)) => reading,
            Err(error) => {
                log_unopened(&self.session_id, start_sequence, &error);
                return start_sequence;
            }
        };
        let mut next = start_sequence;
        while next <= last_sequence {
            match take_delivered(&mut reading).await {
                // Appended after the read found the stream's last sequence,
                // and not decoded: it isn't part of the read. The consumer
                // delivers every message in the stream in order, so every
                // sequence it passed over up to the last one is a hole:
                // nothing is left to read by number.
                Ok(Some((sequence, _))) if sequence > last_sequence => {
                    next = last_sequence + 1;
                    break;
                }
                Ok(Some((sequence, message))) => match decode(sequence, &message) {
                    Ok(entry) => {
                        entries.push((sequence, entry));
                        next = sequence + 1;
                    }
                    Err(error) => {
                        log_reading_by_number(&self.session_id, next, &error);
                        break;
                    }
                },
                Ok(None) => {
                    let ran_out = "its consumer has nothing more to deliver";
                    log_reading_by_number(&self.session_id, next, &ran_out);
                    break;
                }
                Err(error) => {
                    log_reading_by_number(&self.session_id, next, &error);
                    break;
                }
            }
        }
        reading.finish().await;
        next
    }

    /// Add each entry from stream sequence `from` through `last_sequence` to
    /// `entries`, one lookup each, stepping over missing sequences.
    async fn read_by_number(
        &self,
        stream: &Stream,
        from: u64,
        last_sequence: u64,
        entries: &mut Vec<(u64, SessionLogEntry)>,
    ) -> Result<()> {
        for seq in from..=last_sequence {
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
                    return Err(anyhow!(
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
        Ok(())
    }
}

fn log_reading_by_number(session_id: &str, from: u64, why: &dyn std::fmt::Display) {
    log::debug!(
        "Reading session log '{session_id}' one entry at a time from stream sequence {from}: {why:#}"
    );
}

/// The next message `reading` delivers, with its stream sequence, or
/// `None` once it has nothing more.
async fn take_delivered(reading: &mut Reading) -> Result<Option<(u64, jetstream::Message)>> {
    let Some(message) = reading.take().await? else {
        return Ok(None);
    };
    let sequence = message
        .info()
        .map_err(|error| anyhow!("A session log message has no delivery info: {error}"))?
        .stream_sequence;
    Ok(Some((sequence, message)))
}

/// The entry `message`, stored at stream sequence `sequence`, holds.
fn decode(sequence: u64, message: &jetstream::Message) -> Result<SessionLogEntry> {
    deserialize_entry(&message.payload).with_context(|| {
        format!("Failed to deserialize the session log entry at stream sequence {sequence}")
    })
}
