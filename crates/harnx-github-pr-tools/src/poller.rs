// SPDX-License-Identifier: MIT OR Apache-2.0

//! The watch poller: on each wake, every stored watch that is due is fetched, diffed
//! against its cursors and, when something happened, sent to its session as one prompt.
//!
//! A batch is staged in the watch record before it is delivered and committed after,
//! so a crash between the two is finished on a later wake without a duplicate: the
//! batch is delivered again under the same admission id
//! `ghpr-watch-<generation>-<batch_seq>`, which replays the stored prompt and
//! re-publishes its activation. Only the process holding the poller lease runs wakes
//! (see `leader`).

mod batch;
mod delivery;
pub mod leader;
mod panics;
#[cfg(test)]
mod tests;
mod waiting;

pub use delivery::BatchDelivery;

use crate::{
    config::WatchSettings,
    pr_ref::PrRef,
    watch::{
        baseline, diff, render, Batch, Clock, Cursors, Fetched, Fetcher, RateLimitPolicy, Snapshot,
        Tick, WatchingSession,
    },
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use harnx_blob_store::pr_watches::{PrWatch, PrWatches, StoredPrWatch, WriteError};
use harnx_session_delivery::session_metadata;
use std::{panic::AssertUnwindSafe, sync::Arc};

/// What one poll of one watch did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollOutcome {
    /// The session is gone or was recreated; the watch was deleted.
    SessionGone,
    /// The watch outlived its TTL and was deleted.
    Expired,
    /// The pull request closed; its final batch (if any) was delivered and the watch deleted.
    Ended,
    /// Not due yet, or nothing was fetched.
    NotDue,
    /// Fetched; nothing new.
    Unchanged,
    /// A batch reached the session.
    Delivered,
    /// The fetch didn't complete (network, access or rate limit); retried later.
    FetchFailed,
    /// A staged batch couldn't be delivered yet; retried next wake.
    DeliveryPending,
    /// Another writer changed the record; skipped this wake.
    Conflict,
    /// A waiting branch watch found its pull request already watched by another of
    /// the session's watches; the waiting watch was deleted without a message.
    Superseded,
}

/// Metric labels, in declaration order of [`PollOutcome`].
const OUTCOME_LABELS: [&str; 10] = [
    "session_gone",
    "expired",
    "ended",
    "not_due",
    "unchanged",
    "delivered",
    "fetch_failed",
    "delivery_pending",
    "conflict",
    "superseded",
];

impl PollOutcome {
    pub fn label(self) -> &'static str {
        OUTCOME_LABELS[self as usize]
    }
}

/// A fetch that didn't complete: what to record and when to try again.
struct Failure {
    error: String,
    next_poll_at: DateTime<Utc>,
}

/// What a complete read of `what` returned, or what to record for one that wasn't.
fn classify<T>(
    what: &str,
    outcome: Fetched<T>,
    now: DateTime<Utc>,
    active: chrono::Duration,
) -> std::result::Result<T, Failure> {
    let retry = now + active;
    let (error, next_poll_at) = match outcome {
        Fetched::Complete(value) => return Ok(value),
        Fetched::Transient(error) => (format!("GitHub request failed: {error}"), retry),
        Fetched::NotAccessible(error) => (format!("{what} not accessible: {error}"), retry),
        Fetched::RateLimited { bucket, resume_at } => (
            format!("rate limited on {bucket:?} until {resume_at}"),
            retry.max(resume_at),
        ),
        Fetched::Paused { bucket, resume_at } => (
            format!("polling paused on {bucket:?} until {resume_at}"),
            resume_at.max(now),
        ),
    };
    Err(Failure {
        error,
        next_poll_at,
    })
}

/// When a watch last saw activity, after a poll at `now` that did or didn't find a change.
fn last_activity(watch: &PrWatch, now: DateTime<Utc>, changed: bool) -> DateTime<Utc> {
    if changed {
        now
    } else {
        watch.last_activity_at
    }
}

/// How many of `watches` poll at the idle interval: bound watches without activity for
/// `idle_after`. A watch still waiting for its pull request never goes idle.
fn idle_count(
    watches: &[StoredPrWatch],
    now: DateTime<Utc>,
    idle_after: chrono::Duration,
) -> usize {
    watches
        .iter()
        .filter(|s| !s.watch.is_waiting() && now - s.watch.last_activity_at >= idle_after)
        .count()
}

/// What the poller needs. `fetcher` and `policy` are shared with registration.
pub struct PollerDeps {
    pub watches: PrWatches,
    /// Usually a `harnx_session_delivery::SessionDelivery`.
    pub delivery: Arc<dyn BatchDelivery>,
    pub fetcher: Arc<Fetcher>,
    pub policy: Arc<RateLimitPolicy>,
    pub clock: Arc<dyn Clock>,
    pub settings: WatchSettings,
}

pub struct Poller {
    deps: PollerDeps,
}

impl Poller {
    pub fn new(deps: PollerDeps) -> Self {
        Self { deps }
    }

    /// Poll every stored watch once. Requests are shared across watches of this wake.
    pub async fn wake(&self) -> Result<Vec<(String, PollOutcome)>> {
        let tick = Tick::default();
        let watches = self.deps.watches.list_all().await?;
        self.record_gauges(&watches);
        let mut outcomes = Vec::with_capacity(watches.len());
        for stored in watches {
            let key = stored.watch.key();
            let polled = AssertUnwindSafe(self.poll(&tick, stored.clone()))
                .catch_unwind()
                .await;
            match polled {
                Ok(Ok(outcome)) => {
                    crate::metrics::record_poll(outcome.label());
                    outcomes.push((key, outcome));
                }
                Ok(Err(error)) => {
                    crate::metrics::record_poll("error");
                    log::warn!("PR watch {key}: poll failed: {error:#}");
                }
                Err(panic) => {
                    crate::metrics::record_poll("error");
                    let message = panics::message(panic.as_ref());
                    log::error!("PR watch {key}: poll panicked: {message}");
                    self.defer_after_panic(stored, &message).await;
                }
            }
        }
        Ok(outcomes)
    }

    /// Poll one watch now, outside a wake. The webhook receiver doesn't call this: it
    /// only moves `next_poll_at` and leaves polling to the leader's wakes.
    // qual:api — test entry point; the poller itself uses `wake`.
    pub async fn poll_one(&self, stored: StoredPrWatch) -> Result<PollOutcome> {
        self.poll(&Tick::default(), stored).await
    }

    async fn poll(&self, tick: &Tick, stored: StoredPrWatch) -> Result<PollOutcome> {
        if !self.session_matches(&stored.watch).await? {
            return self.delete(&stored, PollOutcome::SessionGone).await;
        }
        let mut stored = stored;
        let mut resolved = None;
        if let Some(pending) = stored.watch.pending.clone() {
            match self.resolve_pending(stored, pending).await? {
                batch::Step::Continue(next) => {
                    stored = *next;
                    resolved = Some(PollOutcome::Delivered);
                }
                batch::Step::Done(outcome) => return Ok(outcome),
            }
        }
        let now = self.deps.clock.now();
        if now >= stored.watch.expires_at {
            return self.delete(&stored, PollOutcome::Expired).await;
        }
        if now < stored.watch.next_poll_at {
            return Ok(resolved.unwrap_or(PollOutcome::NotDue));
        }
        let watch = &stored.watch;
        let Some(number) = watch.number else {
            // A waiting watch only ever stages a terminal batch (several open pull
            // requests), and resolving that ended the watch above.
            return self.poll_waiting(tick, stored).await;
        };
        let pr = PrRef::new(&watch.owner, &watch.repo, number)?;
        let outcome = self.deps.fetcher.fetch(tick, &pr).await;
        match classify(
            "pull request",
            outcome,
            self.deps.clock.now(),
            self.deps.settings.active,
        ) {
            Ok(snapshot) => self.apply(stored, &pr, &snapshot).await,
            Err(failure) => self.record_failure(stored, failure).await,
        }
    }

    /// Whether the watch's session still exists as the incarnation that registered it.
    async fn session_matches(&self, watch: &PrWatch) -> Result<bool> {
        let metadata = session_metadata(self.deps.delivery.jetstream(), &watch.storage_key).await?;
        Ok(metadata.is_some_and(|m| m.created_at == watch.session_created_at))
    }

    /// Diff a complete snapshot and act on it.
    async fn apply(
        &self,
        stored: StoredPrWatch,
        pr: &PrRef,
        snapshot: &Snapshot,
    ) -> Result<PollOutcome> {
        let now = self.deps.clock.now();
        let watch = &stored.watch;
        let author = self.deps.fetcher.self_author();
        let session = WatchingSession {
            session_id: &watch.session_id,
            storage_key: &watch.storage_key,
            author: author.as_ref(),
        };
        let cursors = match Cursors::from_value(watch.cursors.clone()) {
            Ok(cursors) => cursors,
            Err(error) => {
                log::warn!("PR watch {}: re-baselining: {error}", watch.key());
                let Ok(fresh) = baseline(snapshot, session) else {
                    return self.delete(&stored, PollOutcome::Ended).await;
                };
                return self
                    .store_unchanged(&stored, fresh.cursors, now, false)
                    .await;
            }
        };
        let found = diff(snapshot, &cursors, session);
        if found.events.is_empty() {
            if found.terminal {
                return self.delete(&stored, PollOutcome::Ended).await;
            }
            return self
                .store_unchanged(&stored, found.cursors, now, found.changed)
                .await;
        }
        let text = render(Batch {
            label: &pr.label(),
            pr_url: watch.pr_url.as_deref().unwrap_or_default(),
            events: &found.events,
            incomplete: found.incomplete,
            opened: None,
        });
        let last_activity = last_activity(watch, now, found.changed);
        let pending = harnx_blob_store::pr_watches::PendingBatch {
            batch_seq: watch.batch_seq,
            text,
            cursors_after: serde_json::to_value(&found.cursors)?,
            terminal: found.terminal,
            last_activity_at_after: last_activity,
            next_poll_at_after: self.next_poll(now, last_activity),
        };
        self.stage_and_deliver(stored, pending).await
    }

    async fn store_unchanged(
        &self,
        stored: &StoredPrWatch,
        cursors: Cursors,
        now: DateTime<Utc>,
        changed: bool,
    ) -> Result<PollOutcome> {
        let mut watch = stored.watch.clone();
        watch.last_activity_at = last_activity(&watch, now, changed);
        watch.next_poll_at = self.next_poll(now, watch.last_activity_at);
        watch.cursors = serde_json::to_value(&cursors)?;
        watch.last_error = None;
        Ok(match self.update(&watch, stored.revision).await? {
            Some(_) => PollOutcome::Unchanged,
            None => PollOutcome::Conflict,
        })
    }

    /// Keep cursors and activity; note the error and when to try again.
    async fn record_failure(&self, stored: StoredPrWatch, failure: Failure) -> Result<PollOutcome> {
        let Failure {
            error,
            next_poll_at,
        } = failure;
        log::info!("PR watch {}: {error}", stored.watch.key());
        let mut watch = stored.watch.clone();
        watch.last_error = Some(error);
        watch.next_poll_at = next_poll_at;
        Ok(match self.update(&watch, stored.revision).await? {
            Some(_) => PollOutcome::FetchFailed,
            None => PollOutcome::Conflict,
        })
    }

    fn next_poll(&self, now: DateTime<Utc>, last_activity: DateTime<Utc>) -> DateTime<Utc> {
        now + self.deps.settings.interval(now - last_activity)
    }

    fn record_gauges(&self, watches: &[StoredPrWatch]) {
        let idle = idle_count(
            watches,
            self.deps.clock.now(),
            self.deps.settings.idle_after,
        );
        let paused = self.deps.policy.paused_bucket_count();
        crate::metrics::record_wake(watches.len() - idle, idle, paused);
    }

    /// CAS write; `None` when another writer got in first.
    async fn update(&self, watch: &PrWatch, revision: u64) -> Result<Option<u64>> {
        match self.deps.watches.update_checked(watch, revision).await {
            Ok(revision) => Ok(Some(revision)),
            Err(WriteError::Conflict) => Ok(None),
            Err(WriteError::Unavailable(error)) => Err(error),
        }
    }

    /// CAS delete; reports `outcome`, or `Conflict` when the record changed.
    async fn delete(&self, stored: &StoredPrWatch, outcome: PollOutcome) -> Result<PollOutcome> {
        let watch = &stored.watch;
        let deleted = self
            .deps
            .watches
            .delete_checked(watch, stored.revision)
            .await;
        match deleted {
            Ok(()) => {
                log::info!("PR watch {}: deleted ({})", watch.key(), outcome.label());
                Ok(outcome)
            }
            Err(WriteError::Conflict) => Ok(PollOutcome::Conflict),
            Err(WriteError::Unavailable(error)) => Err(error),
        }
    }
}
