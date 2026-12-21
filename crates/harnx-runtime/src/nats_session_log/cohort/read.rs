//! Reading a session's entries by number. Entry `n` is the newest message
//! on `<prefix>.<n>`, and a range is walked in stream order with
//! `next_by_subject` over `<prefix>.*`, so a neighbouring session's messages
//! are never read and each entry costs one request.
//!
//! A walk detects a purge and rewrite only when it meets the rewrite: a
//! number that doesn't rise while it runs ([`WalkStep::Restarted`]). A
//! prefix purged and rewritten in full before the walk starts looks like
//! the original. A number missing from the range is handed back as a lost
//! entry; callers that promise every entry, such as an observer cut, check
//! for gaps themselves.
//!
//! There is no fast path that asks for `<prefix>.<n+1>` by exact subject:
//! the server already skips neighbours through its per-block subject index,
//! so measured lookups cost no less, and an exact lookup would step over a
//! rewrite that the walk meets mid-way.

use super::{cohort_entry, decode, leader_read, open_stream, tail, CohortEntry};
use crate::nats_session_log::{READ_POLL_INTERVAL, READ_TIMEOUT};
use crate::session_log_layout::CohortLocation;
use anyhow::{Context as _, Result};
use async_nats::jetstream::{stream::Stream, Context};
use harnx_core::session::SessionLogEntry;
use std::ops::ControlFlow;
use tokio::time::Instant;

/// Entry `number`, or `None` when the prefix has no such entry.
pub(in crate::nats_session_log) async fn entry(
    js: &Context,
    loc: &CohortLocation,
    number: u64,
) -> Result<Option<CohortEntry>> {
    if number == 0 {
        return Ok(None);
    }
    let stream = open_stream(js, loc).await?;
    find_entry(&stream, loc, number).await
}

/// Entries numbered `first` up to `tail`'s number that exist, in order, for
/// a log whose tail was `tail` when it was read. `None` when the walk ended
/// short of that tail, or reached its number at another message than the
/// one the tail read found: the prefix was emptied since, or emptied behind
/// the record's back and written again, and part of the log, or the entries
/// written in its place, is no answer. A prefix written again up to the
/// tail's number holds an entry with that number too; only the stream
/// sequence, unique within the stream, tells the two apart.
pub(in crate::nats_session_log) async fn entries(
    js: &Context,
    loc: &CohortLocation,
    first: u64,
    tail: &CohortEntry,
) -> Result<Option<Vec<CohortEntry>>> {
    let mut found = Vec::new();
    let walked = walk(js, loc, first, tail.number, |entry| {
        found.push(entry);
        Ok(ControlFlow::Continue(()))
    })
    .await?;
    let reached_the_tail = first.max(1) > tail.number
        || found
            .last()
            .is_some_and(|last| last.position() == tail.position());
    Ok((walked == Walked::Through && reached_the_tail).then_some(found))
}

/// What a read of a whole log found.
#[derive(Debug)]
pub(in crate::nats_session_log) enum Latest {
    Entries(Vec<(u64, SessionLogEntry)>),
    /// The prefix holds no entries.
    Empty,
    /// It held some when its tail was read, and by the end of the walk it
    /// no longer held all of them: the prefix was emptied behind the
    /// record's back, and may have been written again since.
    Changed,
}

/// Every entry up to the tail as it is now, decoded.
pub(in crate::nats_session_log) async fn latest(
    js: &Context,
    loc: &CohortLocation,
) -> Result<Latest> {
    let Some(tail) = tail(js, loc).await? else {
        return Ok(Latest::Empty);
    };
    latest_through(js, loc, &tail).await
}

/// Every entry up to `tail`, the tail when [`latest`] read it.
pub(in crate::nats_session_log) async fn latest_through(
    js: &Context,
    loc: &CohortLocation,
    tail: &CohortEntry,
) -> Result<Latest> {
    Ok(match decoded(js, loc, 1, tail).await? {
        Some(found) => Latest::Entries(found),
        None => Latest::Changed,
    })
}

/// The entries after `after` up to the tail as it is now, decoded; `None`
/// when the prefix holds no entries, or stopped holding the ones up to that
/// tail while they were read (see [`entries`]). Past the tail this is the
/// tail read alone.
pub(in crate::nats_session_log) async fn entries_after(
    js: &Context,
    loc: &CohortLocation,
    after: u64,
) -> Result<Option<Vec<(u64, SessionLogEntry)>>> {
    let Some(tail) = tail(js, loc).await? else {
        return Ok(None);
    };
    let Some(first) = after.checked_add(1) else {
        return Ok(Some(Vec::new()));
    };
    decoded(js, loc, first, &tail).await
}

/// [`entries`], decoded.
async fn decoded(
    js: &Context,
    loc: &CohortLocation,
    first: u64,
    tail: &CohortEntry,
) -> Result<Option<Vec<(u64, SessionLogEntry)>>> {
    let Some(found) = entries(js, loc, first, tail).await? else {
        return Ok(None);
    };
    found
        .into_iter()
        .map(|entry| decode(loc, entry))
        .collect::<Result<_>>()
        .map(Some)
}

/// Wait until the tail is entry `min` or later, or until `READ_TIMEOUT`
/// passes; the caller reads whatever is there either way.
pub(in crate::nats_session_log) async fn wait_for_entry(
    js: &Context,
    loc: &CohortLocation,
    min: u64,
) -> Result<()> {
    let deadline = Instant::now() + READ_TIMEOUT;
    while min > 0 && Instant::now() < deadline {
        if tail(js, loc).await?.is_some_and(|tail| tail.number >= min) {
            break;
        }
        tokio::time::sleep(READ_POLL_INTERVAL).await;
    }
    Ok(())
}

/// Hand `visit` the entries numbered `first..=last` that exist, in order,
/// until it breaks. Entry `first` is looked up by its subject; without it,
/// the walk looks from the start of the stream for the first entry after it.
// qual:allow(iosp) reason: "Each pass reads one entry and decides at once whether to stop; splitting the loop from its stop rule would spread one decision over two functions."
pub(in crate::nats_session_log) async fn walk(
    js: &Context,
    loc: &CohortLocation,
    first: u64,
    last: u64,
    mut visit: impl FnMut(CohortEntry) -> Result<ControlFlow<()>>,
) -> Result<Walked> {
    let mut wanted = WantedRange::new(first, last);
    if wanted.holds_none() {
        return Ok(Walked::Through);
    }
    let mut walk = PrefixWalk::open_at(js, loc, wanted.first).await?;
    while let Some(entry) = walk.next_entry().await? {
        match wanted.admit(entry.number) {
            WalkStep::Skip => {}
            WalkStep::Past => return Ok(Walked::Through),
            WalkStep::Restarted => return Ok(Walked::Short),
            WalkStep::Take { last } => {
                if visit(entry)?.is_break() {
                    return Ok(Walked::Short);
                }
                if last {
                    return Ok(Walked::Through);
                }
            }
        }
    }
    Ok(Walked::Short)
}

/// The newest message on entry `number`'s subject.
async fn find_entry(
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

/// Which entries a walk takes.
struct WantedRange {
    first: u64,
    last: u64,
    /// The number of the entry taken last.
    taken: Option<u64>,
}

enum WalkStep {
    Take {
        last: bool,
    },
    /// Before `first`: the walk is still looking for it.
    Skip,
    /// After `last`: the log goes on past the range.
    Past,
    /// Not after the entry taken last: the prefix was emptied behind the
    /// record's back and written again.
    Restarted,
}

/// How a walk ended.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::nats_session_log) enum Walked {
    /// It examined every number in its range: it took entry `last`, or met
    /// a later entry, so any number it didn't take is a lost entry.
    Through,
    /// It stopped before the range's end: `visit` broke, the prefix ran out,
    /// or it met an entry not after the one it took last.
    Short,
}

impl WantedRange {
    fn new(first: u64, last: u64) -> Self {
        Self {
            first: first.max(1),
            last,
            taken: None,
        }
    }

    fn holds_none(&self) -> bool {
        self.first > self.last
    }

    /// Numbers only rise while a prefix keeps its entries, and a session
    /// created again gets a prefix of its own. A number that doesn't rise
    /// means the prefix was emptied behind the record's back and written
    /// again while the walk ran, so the walk ends with the entries it
    /// already has.
    fn admit(&mut self, number: u64) -> WalkStep {
        if self.taken.is_some_and(|taken| number <= taken) {
            return WalkStep::Restarted;
        }
        if number > self.last {
            return WalkStep::Past;
        }
        if number < self.first {
            return WalkStep::Skip;
        }
        self.taken = Some(number);
        WalkStep::Take {
            last: number == self.last,
        }
    }
}

/// The prefix's entries in stream order, one request each.
struct PrefixWalk<'a> {
    stream: Stream<()>,
    loc: &'a CohortLocation,
    filter: String,
    /// The stream sequence the next request looks from.
    from: u64,
    /// The entry looked up by subject, which the walk returns first.
    found: Option<CohortEntry>,
}

impl<'a> PrefixWalk<'a> {
    async fn open_at(js: &Context, loc: &'a CohortLocation, first: u64) -> Result<Self> {
        let stream = open_stream(js, loc).await?;
        let found = find_entry(&stream, loc, first).await?;
        Ok(Self {
            stream,
            loc,
            filter: loc.entries_filter(),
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
        })
    }

    async fn next_entry(&mut self) -> Result<Option<CohortEntry>> {
        let entry = match self.found.take() {
            Some(found) => Some(found),
            None => self.next_after_cursor().await?,
        };
        if let Some(entry) = &entry {
            self.from = entry.stream_seq + 1;
        }
        Ok(entry)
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
