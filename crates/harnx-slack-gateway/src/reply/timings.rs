// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::slack::SlackFailure;
use std::time::Duration;
use tokio::time::Instant;

/// How long the parts of writing a reply take. Tests shorten them.
#[derive(Clone, Debug)]
pub struct Timings {
    /// Between two flushes.
    pub flush_interval: Duration,
    /// How long one piece of text is tried when Slack has a problem or limits the rate.
    pub retry_time: Duration,
    /// Before the first new try. Later ones wait longer.
    pub first_retry: Duration,
    /// How long a message is written to. Slack ends it after 10 minutes.
    pub message_age: Duration,
}

impl Timings {
    pub const DEFAULT: Self = Self {
        flush_interval: Duration::from_secs(1),
        retry_time: Duration::from_secs(60),
        first_retry: Duration::from_millis(500),
        message_age: Duration::from_secs(9 * 60),
    };
}

impl Default for Timings {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// When to flush next.
pub struct NextFlush(Instant);

impl NextFlush {
    pub fn now() -> Self {
        Self(Instant::now())
    }

    pub fn time(&self) -> Instant {
        self.0
    }

    /// Not before `wait` has passed.
    pub fn postpone(&mut self, wait: Duration) {
        // Slack can name a time that is too far away to express.
        if let Some(until) = Instant::now().checked_add(wait) {
            self.0 = self.0.max(until);
        }
    }

    /// Not before the time that Slack asks to wait.
    pub fn heed(&mut self, failure: &SlackFailure) {
        if let SlackFailure::RateLimited { retry_after } = failure {
            self.postpone(*retry_after);
        }
    }
}
