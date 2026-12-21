// SPDX-License-Identifier: MIT OR Apache-2.0

//! The watcher's rate-limit policy, installed as the client's `RequestPolicy` so it sees
//! every request, including App installation lookups and token mints.
//!
//! - A rate-limit response pauses its bucket. The wait is GitHub's hint, never
//!   shortened: `Retry-After`, else `x-ratelimit-reset` when the primary limit is spent.
//!   Without a hint it is 60 seconds, doubling with each consecutive hit in that bucket
//!   up to an hour. The count resets only after a complete watch fetch that saw no
//!   rate-limit response in the bucket.
//! - Low-remaining guard: when `x-ratelimit-remaining` drops below the configured
//!   minimum, the bucket pauses until `x-ratelimit-reset`, but only once the current
//!   watch's fetch has finished. Registration ignores this soft pause
//!   (`ignoring_low_remaining_pauses`) and honors only rate-limit pauses.
//! - A paused `app` bucket (JWT requests) pauses every installation bucket too.
//!
//! Pauses are per process; a new lease holder starts unpaused.

use super::clock::{later, seconds_delay, Clock, MAX_DELAY};
use chrono::{DateTime, Duration, TimeZone, Utc};
use harnx_github::{Bucket, Paused, RateLimit, RequestPolicy, ResponseRate};
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
};

/// Default for `HARNX_GITHUB_PR_WATCH_MIN_RATE_REMAINING`.
pub const DEFAULT_MIN_REMAINING: u64 = 500;
const FIRST_BACKOFF_SECONDS: i64 = 60;
const MAX_BACKOFF_SECONDS: i64 = 3600;
/// Doublings after which the back-off is at its cap anyway; keeps the shift in range.
const MAX_DOUBLINGS: u32 = 16;

tokio::task_local! {
    static IGNORE_LOW_REMAINING: ();
}

/// Run `future` (a registration) so that low-remaining pauses don't stop its requests.
/// Rate-limit pauses still do.
pub async fn ignoring_low_remaining_pauses<F: Future>(future: F) -> F::Output {
    IGNORE_LOW_REMAINING.scope((), future).await
}

#[derive(Clone, Debug, Default)]
struct BucketState {
    /// Rate-limit pause.
    hard_until: Option<DateTime<Utc>>,
    /// Low-remaining pause.
    soft_until: Option<DateTime<Utc>>,
    /// Low-remaining pause waiting for the current fetch to finish.
    deferred_soft: Option<DateTime<Utc>>,
    consecutive_hits: u32,
    throttled_in_fetch: bool,
    used_in_fetch: bool,
}

#[derive(Debug, Default)]
struct PolicyState {
    buckets: HashMap<Bucket, BucketState>,
    /// Fetches running now. A registration fetch can overlap the poller's, so pauses
    /// are deferred until the last of them finishes.
    in_fetch: usize,
    /// Whether any fetch in the current overlapping run ended incomplete.
    run_incomplete: bool,
}

pub struct RateLimitPolicy {
    clock: Arc<dyn Clock>,
    min_remaining: u64,
    state: Mutex<PolicyState>,
}

impl RateLimitPolicy {
    pub fn new(clock: Arc<dyn Clock>, min_remaining: u64) -> Self {
        Self {
            clock,
            min_remaining,
            state: Mutex::default(),
        }
    }

    /// When requests in `bucket` may resume, if it is paused now (including a pause of
    /// the `app` bucket for installation buckets).
    // qual:api — inspection hook; the poller doesn't consult it (paused requests fail
    // fast in `before_send`), but tests assert pause windows through it.
    pub fn paused_until(&self, bucket: Bucket) -> Option<DateTime<Utc>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        blocking_until(&state.buckets, bucket, self.clock.now(), true)
    }

    /// Like `paused_until`, counting only rate-limit pauses: what a registration honors.
    pub fn hard_paused_until(&self, bucket: Bucket) -> Option<DateTime<Utc>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        blocking_until(&state.buckets, bucket, self.clock.now(), false)
    }

    /// When a rate-limited `bucket` may resume: its pause, or now if it has none.
    pub fn resume_at(&self, bucket: Bucket) -> DateTime<Utc> {
        self.hard_paused_until(bucket)
            .unwrap_or_else(|| self.clock.now())
    }

    /// The latest rate-limit pause over every bucket, for a failure that doesn't say
    /// which bucket it hit (a branch lookup).
    pub fn latest_hard_pause(&self) -> Option<DateTime<Utc>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now();
        state
            .buckets
            .values()
            .filter_map(|bucket| bucket.hard_until)
            .filter(|until| *until > now)
            .max()
    }

    /// How many buckets are paused now, for the paused-buckets gauge.
    pub fn paused_bucket_count(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now();
        state
            .buckets
            .keys()
            .filter(|bucket| blocking_until(&state.buckets, **bucket, now, true).is_some())
            .count()
    }

    /// A watch fetch starts: low-remaining pauses wait until the last running fetch
    /// ends. The fetch ends when the returned guard is finished or dropped, so a
    /// cancelled fetch (its future dropped mid-request) still ends, as incomplete.
    pub(crate) fn begin_fetch(&self) -> FetchRun<'_> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.in_fetch += 1;
        if state.in_fetch == 1 {
            state.run_incomplete = false;
            for bucket in state.buckets.values_mut() {
                bucket.used_in_fetch = false;
                bucket.throttled_in_fetch = false;
            }
        }
        FetchRun {
            policy: self,
            complete: false,
        }
    }

    /// A watch fetch ended. When no other fetch is still running, buckets used without
    /// a rate-limit response by fetches that all completed have their back-off reset,
    /// and deferred low-remaining pauses take effect.
    fn finish_fetch(&self, complete: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.in_fetch = state.in_fetch.saturating_sub(1);
        state.run_incomplete |= !complete;
        if state.in_fetch > 0 {
            return;
        }
        let complete = !state.run_incomplete;
        for bucket in state.buckets.values_mut().filter(|b| b.used_in_fetch) {
            if complete && !bucket.throttled_in_fetch {
                bucket.consecutive_hits = 0;
            }
            bucket.soft_until = bucket.soft_until.max(bucket.deferred_soft.take());
            bucket.used_in_fetch = false;
            bucket.throttled_in_fetch = false;
        }
    }
}

/// One running watch fetch; see `RateLimitPolicy::begin_fetch`.
#[must_use = "dropping the guard ends the fetch as incomplete"]
pub(crate) struct FetchRun<'a> {
    policy: &'a RateLimitPolicy,
    complete: bool,
}

impl FetchRun<'_> {
    /// End the fetch, recording whether it read everything.
    pub(crate) fn finish(mut self, complete: bool) {
        self.complete = complete;
    }
}

impl Drop for FetchRun<'_> {
    fn drop(&mut self) {
        self.policy.finish_fetch(self.complete);
    }
}

impl RequestPolicy for RateLimitPolicy {
    fn before_send(&self, bucket: &Bucket) -> Result<(), Paused> {
        let soft = IGNORE_LOW_REMAINING.try_with(|_| ()).is_err();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match blocking_until(&state.buckets, *bucket, self.clock.now(), soft) {
            Some(resume_at) => Err(Paused { resume_at }),
            None => Ok(()),
        }
    }

    fn after_response(&self, bucket: &Bucket, response: &ResponseRate) {
        let now = self.clock.now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        crate::metrics::record_response(response.status.as_u16(), response.throttle.is_some());
        let in_fetch = state.in_fetch > 0;
        let entry = state.buckets.entry(*bucket).or_default();
        entry.used_in_fetch |= in_fetch;
        let reset = response.rate.reset_at.map(|seconds| epoch(seconds, now));
        match response.throttle {
            Some(_) => record_throttle(entry, now, &response.rate, reset),
            None => record_remaining(entry, &response.rate, reset, (self.min_remaining, in_fetch)),
        }
    }
}

fn record_throttle(
    entry: &mut BucketState,
    now: DateTime<Utc>,
    rate: &RateLimit,
    reset: Option<DateTime<Utc>>,
) {
    entry.consecutive_hits = entry.consecutive_hits.saturating_add(1);
    entry.throttled_in_fetch = true;
    let until = if let Some(seconds) = rate.retry_after {
        later(now, seconds_delay(seconds.max(1)))
    } else if let Some(reset) = reset.filter(|_| rate.remaining == Some(0)) {
        reset.max(later(now, Duration::seconds(1)))
    } else {
        let doublings = (entry.consecutive_hits - 1).min(MAX_DOUBLINGS);
        let seconds = (FIRST_BACKOFF_SECONDS << doublings).min(MAX_BACKOFF_SECONDS);
        later(now, Duration::seconds(seconds))
    };
    entry.hard_until = entry.hard_until.max(Some(until));
}

fn record_remaining(
    entry: &mut BucketState,
    rate: &RateLimit,
    reset: Option<DateTime<Utc>>,
    (min, in_fetch): (u64, bool),
) {
    let (Some(remaining), Some(reset)) = (rate.remaining, reset) else {
        return;
    };
    if remaining >= min {
        return;
    }
    if in_fetch {
        entry.deferred_soft = entry.deferred_soft.max(Some(reset));
    } else {
        entry.soft_until = entry.soft_until.max(Some(reset));
    }
}

fn blocking_until(
    buckets: &HashMap<Bucket, BucketState>,
    bucket: Bucket,
    now: DateTime<Utc>,
    soft: bool,
) -> Option<DateTime<Utc>> {
    let own = buckets.get(&bucket);
    let app = matches!(bucket, Bucket::Installation(_))
        .then(|| buckets.get(&Bucket::App))
        .flatten();
    [own, app]
        .into_iter()
        .flatten()
        .flat_map(|state| [Some(state.hard_until), soft.then_some(state.soft_until)])
        .flatten()
        .flatten()
        .filter(|until| *until > now)
        .max()
}

/// `x-ratelimit-reset` as a time, no later than `MAX_DELAY` from now; a nonsense value
/// pauses for the longest delay instead of overflowing.
fn epoch(seconds: u64, now: DateTime<Utc>) -> DateTime<Utc> {
    let ceiling = later(now, MAX_DELAY);
    i64::try_from(seconds)
        .ok()
        .and_then(|seconds| Utc.timestamp_opt(seconds, 0).single())
        .map_or(ceiling, |at| at.min(ceiling))
}

#[cfg(test)]
mod tests;
