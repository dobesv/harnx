//! A walk over one session's entries in stream order: through one consumer
//! while it delivers them, then one leader read per entry.

use super::{cohort_entry, delivered_entry, leader_read, open_stream, CohortEntry};
use crate::nats_session_log::batch_consumer::{
    open_consumer, ConsumerRead, Reading, LOAD_CONSUMER_TIMEOUT,
};
use crate::nats_session_log::unopened::log_unopened;
use crate::nats_session_log::READ_BY_NUMBER_MAX;
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Context as _, Result};
use async_nats::jetstream::{self, stream::Stream, Context};

/// The newest message on entry `number`'s subject.
pub(super) async fn find_entry(
    stream: &Stream<()>,
    loc: &CohortLocation,
    number: u64,
) -> Result<Option<CohortEntry>> {
    let subject = loc.entry_subject(number);
    let raw = leader_read(|| stream.get_last_raw_message_by_subject(&subject))
        .await
        .with_context(|| {
            format!(
                "Failed to read entry {number} of session log '{}'",
                loc.prefix
            )
        })?;
    raw.map(|raw| cohort_entry(loc, raw)).transpose()
}

/// The prefix's entries in stream order: through a consumer while it
/// delivers them, then one request each.
pub(super) struct PrefixWalk<'a> {
    stream: Stream<()>,
    loc: &'a CohortLocation,
    filter: String,
    /// The stream sequence after the entry returned last, where the next
    /// request looks from.
    from: u64,
    /// The entry looked up by subject, which the walk returns first.
    found: Option<CohortEntry>,
    /// The consumer delivering the entries after `found`, until it fails or
    /// runs out.
    reading: Option<Box<Reading>>,
}

impl<'a> PrefixWalk<'a> {
    /// A walk from entry `first`, reading through a consumer when the range
    /// up to `last` is longer than `READ_BY_NUMBER_MAX`.
    pub(super) async fn open_at(
        js: &Context,
        loc: &'a CohortLocation,
        first: u64,
        last: u64,
    ) -> Result<Self> {
        let stream = open_stream(js, loc).await?;
        let found = find_entry(&stream, loc, first).await?;
        let filter = loc.entries_filter();
        let reading = if last.saturating_sub(first) >= READ_BY_NUMBER_MAX {
            let start = found.as_ref().map_or(1, |found| found.stream_seq + 1);
            open_reading(js, &stream, loc, &filter, start).await
        } else {
            None
        };
        Ok(Self {
            stream,
            loc,
            filter,
            // Without entry `first`, look from the start of the stream so a
            // gap reads as the entries after it rather than as nothing.
            // Entries are never removed one at a time (deleting a session
            // purges its whole prefix), so entry `first` is missing only
            // from a prefix emptied since the caller read its tail, perhaps
            // behind the record's back and written again, or from a damaged
            // single-replica stream. The filter is this session's prefix, so
            // the scan reads only its own entries, and the ones before
            // `first` that it skips don't count against a window's caps.
            from: 1,
            found,
            reading,
        })
    }

    pub(super) async fn next_entry(&mut self) -> Result<Option<CohortEntry>> {
        let entry = match self.found.take() {
            Some(found) => Some(found),
            None => match self.next_delivered().await {
                Some(delivered) => Some(delivered),
                None => self.next_after_cursor().await?,
            },
        };
        if let Some(entry) = &entry {
            self.from = entry.stream_seq + 1;
        }
        Ok(entry)
    }

    /// The consumer's next entry; `None` without a consumer, or once it
    /// failed or had nothing more, when the walk lets it go and goes on one
    /// entry at a time from where it got to.
    async fn next_delivered(&mut self) -> Option<CohortEntry> {
        let reading = self.reading.as_mut()?;
        let ended = match reading.take().await {
            Ok(Some(message)) => match entry_delivered(self.loc, message) {
                Ok(entry) => return Some(entry),
                Err(error) => error,
            },
            Ok(None) => anyhow!("its consumer has nothing more to deliver"),
            Err(error) => error,
        };
        log::debug!(
            "Reading session log '{}' one entry at a time from stream sequence {}: {ended:#}",
            self.loc.prefix,
            self.from
        );
        self.finish().await;
        None
    }

    /// Delete the consumer, if the walk still reads through one, and wait
    /// for the answer.
    pub(super) async fn finish(&mut self) {
        if let Some(reading) = self.reading.take() {
            reading.finish().await;
        }
    }

    async fn next_after_cursor(&self) -> Result<Option<CohortEntry>> {
        let raw = leader_read(|| {
            self.stream
                .raw_message_builder()
                .sequence(self.from)
                .next_by_subject(self.filter.clone())
                .send()
        })
        .await
        .with_context(|| {
            format!(
                "Failed to read session log '{}' from stream sequence {}",
                self.loc.prefix, self.from
            )
        })?;
        raw.map(|raw| cohort_entry(self.loc, raw)).transpose()
    }
}

/// A consumer on the prefix's entries, `filter`, from stream sequence
/// `start`, or `None` when the broker wouldn't open one in time and the
/// walk reads one entry at a time.
async fn open_reading(
    js: &Context,
    stream: &Stream<()>,
    loc: &CohortLocation,
    filter: &str,
    start: u64,
) -> Option<Box<Reading>> {
    let read = ConsumerRead {
        stream_name: &loc.stream,
        filter_subject: filter.to_owned(),
        start_sequence: start,
        bound: LOAD_CONSUMER_TIMEOUT,
    };
    let opened = open_consumer(js.clone(), stream, read).await;
    match opened {
        Ok((reading, _pending)) => Some(reading),
        Err(error) => {
            log_unopened(&loc.prefix, start, &error);
            None
        }
    }
}

/// The entry a consumer delivered as `message`.
fn entry_delivered(loc: &CohortLocation, message: jetstream::Message) -> Result<CohortEntry> {
    let info = message
        .info()
        .map_err(|error| anyhow!("A session log message has no delivery info: {error}"))?;
    let (stream_seq, stored_at) = (info.stream_sequence, info.published);
    delivered_entry(loc, message.message, stream_seq, stored_at)
}
