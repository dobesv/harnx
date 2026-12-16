// SPDX-License-Identifier: MIT OR Apache-2.0

use chrono::{DateTime, Duration, Utc};
use std::sync::{Mutex, PoisonError};

/// The longest delay the watcher schedules: configured intervals, GitHub's
/// `Retry-After` and reset hints are clamped to it, so stored times stay serializable
/// and date arithmetic can't overflow.
pub const MAX_DELAY: Duration = Duration::days(10 * 366);

/// `seconds` as a delay, clamped to `MAX_DELAY`.
pub fn seconds_delay(seconds: u64) -> Duration {
    i64::try_from(seconds)
        .ok()
        .filter(|seconds| *seconds < MAX_DELAY.num_seconds())
        .map_or(MAX_DELAY, Duration::seconds)
}

/// `at + delay`, with `delay` clamped to `MAX_DELAY` and the sum saturating.
pub fn later(at: DateTime<Utc>, delay: Duration) -> DateTime<Utc> {
    at.checked_add_signed(delay.min(MAX_DELAY))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// Wall-clock source, injectable so schedules and rate-limit pauses can be tested.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// The real clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A clock that only moves when told to.
#[derive(Debug)]
// qual:api — tests of the poller (T5) drive time with this.
pub struct ManualClock(Mutex<DateTime<Utc>>);

impl ManualClock {
    // qual:api
    pub fn starting_at(at: DateTime<Utc>) -> Self {
        Self(Mutex::new(at))
    }

    pub fn advance(&self, by: chrono::Duration) {
        let mut now = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *now += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
