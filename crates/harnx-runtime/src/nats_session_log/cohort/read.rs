//! Reading a session's entries by number. Entry `n` is the newest message
//! on `<prefix>.<n>`, and a range is walked in stream order over
//! `<prefix>.*`, so a neighbouring session's messages are never read. A
//! range of more than `READ_BY_NUMBER_MAX` entries is read through one
//! consumer, a capped batch at a time; a shorter one costs one
//! `next_by_subject` request per entry, and so does the rest of a walk
//! whose consumer couldn't be opened, failed, or ran out. Per-entry reads go
//! to the stream's leader, so they answer for whatever the consumer
//! couldn't.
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

use super::prefix_walk::{find_entry, PrefixWalk};
use super::{decode, open_stream, tail, CohortEntry};
use crate::nats_session_log::{READ_POLL_INTERVAL, READ_TIMEOUT};
use crate::session_log_layout::CohortLocation;
use anyhow::Result;
use async_nats::jetstream::Context;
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
pub(in crate::nats_session_log) async fn decoded(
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
/// However the walk ends, it deletes the consumer it read through and waits
/// for the answer before it returns.
// qual:allow(iosp) reason: "An empty range is answered before the walk makes a request, and the consumer is deleted after the passes whatever they returned; both belong to the call that owns the walk."
pub(in crate::nats_session_log) async fn walk(
    js: &Context,
    loc: &CohortLocation,
    first: u64,
    last: u64,
    visit: impl FnMut(CohortEntry) -> Result<ControlFlow<()>>,
) -> Result<Walked> {
    let wanted = WantedRange::new(first, last);
    if wanted.holds_none() {
        return Ok(Walked::Through);
    }
    let mut walk = PrefixWalk::open_at(js, loc, wanted.first, wanted.last).await?;
    let walked = visit_entries(&mut walk, wanted, visit).await;
    walk.finish().await;
    walked
}

/// [`walk`]'s passes over the prefix.
// qual:allow(iosp) reason: "Each pass reads one entry and decides at once whether to stop; splitting the loop from its stop rule would spread one decision over two functions."
async fn visit_entries(
    walk: &mut PrefixWalk<'_>,
    mut wanted: WantedRange,
    mut visit: impl FnMut(CohortEntry) -> Result<ControlFlow<()>>,
) -> Result<Walked> {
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
