// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pull matching watches' next poll forward to `now + settle`.
//!
//! Only `next_poll_at` changes, and only ever earlier: a watch already due by then
//! (including one past due, which the leader may be fetching right now) is left
//! alone, so webhook traffic never pushes a poll back.
//!
//! A watch whose last poll failed (`last_error` set) is left alone too. Its
//! `next_poll_at` is the poller's retry time, and for a rate limit or a pause that's
//! the resume time GitHub gave. The pause itself is held per process, so pulling the
//! poll forward could make a new leader call GitHub before the backoff ends. Other
//! failures keep their own short retry schedule. Any successful poll clears
//! `last_error`, after which deliveries mark the watch again.
//!
//! Marks still race the poller's checked writes. A wake stages a batch with a later
//! `next_poll_at`; a mark landing between that stage and the commit makes the commit
//! lose its compare-and-set. The staged batch stays in the record, and the next wake
//! delivers it again under the same admission id, which replays the stored prompt
//! instead of appending a second one: no batch is lost or duplicated.

use super::Target;
use crate::watch::clock::later;
use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use harnx_blob_store::pr_watches::{PrWatches, StoredPrWatch, WriteError};

/// Checked writes per watch before a conflicting one is left to polling.
const MAX_ATTEMPTS: usize = 3;

/// What one delivery did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MarkOutcome {
    /// Watches any target matched, each counted once.
    pub matched: usize,
    /// Watches whose `next_poll_at` this call moved earlier. Matched watches already
    /// due by `now + settle`, or backing off after a failed poll, aren't.
    pub marked: usize,
    /// Whether marking a matched watch failed for a reason other than a lost race
    /// (its checked write, or the reread after a conflict); the delivery is then
    /// answered `503`. A record that can't be read while listing doesn't count: the
    /// store logs and skips it, as it does for the poller, since such failures (a
    /// record that won't decode) usually persist and would fail every delivery.
    pub unavailable: bool,
}

/// How one matched watch ended.
#[derive(Debug, PartialEq, Eq)]
enum Mark {
    Marked,
    Skipped,
    Unavailable,
}

/// List every watch and mark the ones `targets` match as due at `now + settle`. Fails
/// only when the listing fails; per-watch failures show in
/// [`MarkOutcome::unavailable`].
pub async fn mark_due(
    watches: &PrWatches,
    targets: &[Target],
    now: DateTime<Utc>,
    settle: Duration,
) -> Result<MarkOutcome> {
    if targets.is_empty() {
        return Ok(MarkOutcome::default());
    }
    let listed = watches.list_all().await?;
    Ok(mark_listed(watches, listed, targets, now, settle).await)
}

/// [`mark_due`] over an already-read listing. Each record's revision is used for the
/// checked write, so a stale one goes through conflict handling.
pub async fn mark_listed(
    watches: &PrWatches,
    listed: Vec<StoredPrWatch>,
    targets: &[Target],
    now: DateTime<Utc>,
    settle: Duration,
) -> MarkOutcome {
    let due_at = later(now, settle);
    let matched: Vec<StoredPrWatch> = listed
        .into_iter()
        .filter(|stored| matches_any(targets, stored))
        .collect();
    let mut outcome = MarkOutcome {
        matched: matched.len(),
        ..MarkOutcome::default()
    };
    for stored in matched {
        let mark = mark_one(watches, stored, targets, due_at).await;
        outcome.marked += usize::from(mark == Mark::Marked);
        outcome.unavailable |= mark == Mark::Unavailable;
    }
    outcome
}

fn matches_any(targets: &[Target], stored: &StoredPrWatch) -> bool {
    targets.iter().any(|target| target.matches(&stored.watch))
}

/// The record with `next_poll_at` set to `due_at`, or `None` when it is already due
/// by then or its last poll failed and it is waiting out the poller's retry time.
fn rescheduled(stored: &StoredPrWatch, due_at: DateTime<Utc>) -> Option<StoredPrWatch> {
    let watch = &stored.watch;
    (watch.last_error.is_none() && watch.next_poll_at > due_at).then(|| {
        let mut stored = stored.clone();
        stored.watch.next_poll_at = due_at;
        stored
    })
}

/// Move one watch's next poll to `due_at`, rereading and retrying after a lost race
/// as long as the fresh record still matches and is scheduled later.
async fn mark_one(
    watches: &PrWatches,
    stored: StoredPrWatch,
    targets: &[Target],
    due_at: DateTime<Utc>,
) -> Mark {
    let key = stored.watch.key();
    let mut current = stored;
    for attempt in 1..=MAX_ATTEMPTS {
        let Some(next) = rescheduled(&current, due_at) else {
            return Mark::Skipped;
        };
        match watches.update_checked(&next.watch, next.revision).await {
            Ok(_) => return Mark::Marked,
            Err(WriteError::Unavailable(error)) => {
                log::warn!("webhook could not mark PR watch {key} due: {error:#}");
                return Mark::Unavailable;
            }
            Err(WriteError::Conflict) if attempt == MAX_ATTEMPTS => break,
            Err(WriteError::Conflict) => match reread(watches, &key, targets).await {
                Ok(Some(fresh)) => current = fresh,
                Ok(None) => return Mark::Skipped,
                Err(()) => return Mark::Unavailable,
            },
        }
    }
    log::info!("webhook gave up marking PR watch {key} due after {MAX_ATTEMPTS} conflicts");
    Mark::Skipped
}

/// The record under `key` if it still exists and still matches.
async fn reread(
    watches: &PrWatches,
    key: &str,
    targets: &[Target],
) -> Result<Option<StoredPrWatch>, ()> {
    match watches.get(key).await {
        Ok(fresh) => Ok(fresh.filter(|stored| matches_any(targets, stored))),
        Err(error) => {
            log::warn!("webhook could not reread PR watch {key}: {error:#}");
            Err(())
        }
    }
}
