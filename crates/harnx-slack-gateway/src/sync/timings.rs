// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::{reply, sign::SignTimings};
use std::time::Duration;

/// How long the parts of keeping threads in sync take. Tests shorten them.
#[derive(Clone, Debug)]
pub struct SyncTimings {
    /// How long a thread waits for a replica that gives no sign of life. NATS counts it in whole
    /// seconds.
    pub lease: Duration,
    /// How often to tell NATS that a notice is still being worked on. NATS waits 30 s for that.
    pub progress: Duration,
    /// Before the next look at a session of which another replica follows a thread.
    pub busy_delay: Duration,
    /// Before the first new try after a failure. The wait doubles each time.
    pub first_retry: Duration,
    pub longest_retry: Duration,
    /// How long a replica keeps a thread before another one may have it. In the middle of a
    /// passage it keeps it twice as long.
    pub longest_follow: Duration,
    /// How long calls to Slack may go on after shutdown was asked for.
    pub hand_over: Duration,
    /// How long handing over all threads may take.
    pub shutdown: Duration,
    /// How often to check that the consumer can still deliver.
    pub consumer_check: Duration,
    pub reply: reply::Timings,
    pub sign: SignTimings,
    pub sweep: SweepTimings,
}

const DEFAULT_TIMINGS: SyncTimings = SyncTimings {
    lease: Duration::from_secs(30),
    progress: Duration::from_secs(10),
    busy_delay: Duration::from_secs(5),
    first_retry: Duration::from_secs(5),
    longest_retry: Duration::from_secs(5 * 60),
    longest_follow: Duration::from_secs(10 * 60),
    hand_over: Duration::from_secs(8),
    shutdown: Duration::from_secs(16),
    consumer_check: Duration::from_secs(60),
    reply: reply::Timings::DEFAULT,
    sign: SignTimings::DEFAULT,
    sweep: SweepTimings {
        interval: Duration::from_secs(15 * 60),
        window: Duration::from_secs(24 * 60 * 60),
        pause: Duration::from_millis(100),
    },
};

impl Default for SyncTimings {
    fn default() -> Self {
        DEFAULT_TIMINGS
    }
}

impl SyncTimings {
    /// How long to wait after this many failures in a row.
    pub fn retry_delay(&self, failures: u32) -> Duration {
        let factor = 2_u32.saturating_pow(failures.saturating_sub(1));
        let delay = self.first_retry.saturating_mul(factor);
        delay.min(self.longest_retry)
    }
}

/// How often the sweep runs, and what it looks at.
#[derive(Clone, Debug)]
pub struct SweepTimings {
    /// Between two sweeps.
    pub interval: Duration,
    /// Sessions whose threads had no change for longer than this are left alone.
    pub window: Duration,
    /// Between two notices.
    pub pause: Duration,
}

impl Default for SweepTimings {
    fn default() -> Self {
        DEFAULT_TIMINGS.sweep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_after_a_failure_grows_up_to_a_limit() {
        let timings = SyncTimings::default();
        for (failures, expected) in [(1, 5), (2, 10), (3, 20), (6, 160), (7, 300), (9_000, 300)] {
            let delay = timings.retry_delay(failures);
            assert_eq!(delay, Duration::from_secs(expected), "{failures}");
        }
    }
}
