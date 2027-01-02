// SPDX-License-Identifier: MIT OR Apache-2.0

//! When to try rows again that Slack had a problem with.

use crate::slack::SlackFailure;
use std::time::Duration;
use tokio::time::Instant;

const LONGEST_DELAY: Duration = Duration::from_secs(60);

/// Rows wait on their own, longer after each failure, because text mustn't wait for them.
#[derive(Default)]
pub struct RowsRetry {
    /// What went wrong with the rows the last time they were tried, while that matters.
    failure: Option<SlackFailure>,
    /// Whether that was in the current flush.
    has_failed: bool,
    /// Whether the current flush leaves the rows out.
    is_waiting: bool,
    until: Option<Instant>,
    delay: Duration,
    /// The delay, or longer if Slack asked for that.
    wait: Duration,
}

impl RowsRetry {
    pub fn begin_flush(&mut self) {
        self.is_waiting = self.until.is_some_and(|until| Instant::now() < until);
        self.has_failed = false;
        if !self.is_waiting {
            self.failure = None;
        }
    }

    /// The same at the end of a reply, where the rows have their last chance to get into its
    /// message. So they are tried early, unless they still wait because of a failure.
    pub fn begin_end(&mut self) {
        self.begin_flush();
        self.is_waiting &= self.failure.is_some();
    }

    /// The wait only counts from here. An end that follows at once then never tries the rows a
    /// second time, however long the text took after they failed.
    pub fn end_flush(&mut self) {
        if self.has_failed {
            self.start_waiting();
        }
    }

    pub fn is_waiting(&self) -> bool {
        self.is_waiting
    }

    /// When the rows are due.
    pub fn time(&self) -> Option<Instant> {
        self.until
    }

    /// When the rows are due, if that is within `time`. `None` after a call that timed out: the next
    /// one may take as long.
    pub fn due_within(&self, time: Duration) -> Option<Instant> {
        let is_short = |failure: &SlackFailure| {
            matches!(failure, SlackFailure::Temporary(_)) && !failure.is_timeout()
        };
        let latest = Instant::now().checked_add(time)?;
        let until = self.until.filter(|until| *until <= latest)?;
        self.failure.as_ref().is_some_and(is_short).then_some(until)
    }

    /// Slack had a problem. The first time, wait for `first`, or as long as Slack asks.
    pub fn wait_after(&mut self, failure: SlackFailure, first: Duration) {
        self.delay = (self.delay * 2).clamp(first.min(LONGEST_DELAY), LONGEST_DELAY);
        self.wait = match &failure {
            SlackFailure::RateLimited { retry_after } => self.delay.max(*retry_after),
            _ => self.delay,
        };
        self.start_waiting();
        self.is_waiting = true;
        self.has_failed = true;
        self.failure = Some(failure);
    }

    fn start_waiting(&mut self) {
        let now = Instant::now();
        // Slack can name a time that is too far away to express.
        let until = now.checked_add(self.wait);
        self.until = until.or_else(|| now.checked_add(LONGEST_DELAY));
    }

    /// What went wrong in this flush.
    pub fn failure(&self) -> Option<&SlackFailure> {
        self.failure.as_ref().filter(|_| self.has_failed)
    }

    /// Why the rows wait. After this the next end tries them.
    pub fn take_failure(&mut self) -> Option<SlackFailure> {
        self.failure.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: Duration = Duration::from_millis(500);

    fn failed(times: usize) -> RowsRetry {
        let mut retry = RowsRetry::default();
        for _ in 0..times {
            retry.wait_after(SlackFailure::Temporary("HTTP 503".into()), FIRST);
        }
        retry
    }

    #[tokio::test(start_paused = true)]
    async fn rows_wait_longer_after_each_failure() {
        let delays = [1, 2, 3, 20].map(|times| failed(times).time().unwrap() - Instant::now());
        let expected = [500, 1_000, 2_000, 60_000].map(Duration::from_millis);
        assert_eq!(delays, expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flush_goes_without_the_rows_until_they_are_due() {
        let mut retry = failed(1);
        assert!(retry.is_waiting() && retry.failure().is_some());
        retry.begin_flush();
        assert!(retry.is_waiting() && retry.failure().is_none());
        tokio::time::advance(FIRST).await;
        retry.begin_flush();
        assert!(!retry.is_waiting() && retry.take_failure().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_end_tries_early_once_the_failure_was_reported() {
        let mut retry = failed(1);
        retry.begin_flush();
        retry.begin_end();
        assert!(retry.is_waiting());
        assert!(retry.take_failure().is_some());
        retry.begin_flush();
        assert!(retry.is_waiting());
        retry.begin_end();
        assert!(!retry.is_waiting());
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_is_as_long_as_slack_asks() {
        for (seconds, expected) in [
            (0, FIRST),
            (90, Duration::from_secs(90)),
            (u64::MAX, LONGEST_DELAY),
        ] {
            let retry_after = Duration::from_secs(seconds);
            let mut retry = RowsRetry::default();
            retry.wait_after(SlackFailure::RateLimited { retry_after }, FIRST);
            tokio::time::advance(FIRST).await;
            retry.end_flush();
            assert_eq!(retry.time().unwrap() - Instant::now(), expected);
        }
    }
}
