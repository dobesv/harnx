// SPDX-License-Identifier: MIT OR Apache-2.0

//! Trying a call to Slack again.

use super::Timings;
use crate::slack::{SlackFailure, ThreadRef};
use std::{future::Future, time::Duration};
use tokio::time::Instant;

const LONGEST_DELAY: Duration = Duration::from_secs(5);

/// The time left for getting one piece of text to Slack, by whatever calls.
pub struct Patience<'a> {
    thread: &'a ThreadRef,
    until: Instant,
    first_delay: Duration,
    next_delay: Duration,
}

impl<'a> Patience<'a> {
    pub fn new(thread: &'a ThreadRef, timings: &Timings) -> Self {
        Self {
            thread,
            until: Instant::now() + timings.retry_time,
            first_delay: timings.first_retry,
            next_delay: timings.first_retry,
        }
    }

    /// Make a call. When it fails in a way that may pass, wait and make it again.
    pub async fn attempt<T, F>(
        &mut self,
        method: &str,
        call: impl FnMut() -> F,
    ) -> Result<T, SlackFailure>
    where
        F: Future<Output = Result<T, SlackFailure>>,
    {
        self.attempt_while(method, |_| true, call).await
    }

    /// The same, but only make it again after a failure that `is_worth_it`.
    pub async fn attempt_while<T, F>(
        &mut self,
        method: &str,
        is_worth_it: impl Fn(&SlackFailure) -> bool,
        mut call: impl FnMut() -> F,
    ) -> Result<T, SlackFailure>
    where
        F: Future<Output = Result<T, SlackFailure>>,
    {
        loop {
            let failure = match call().await {
                Ok(answer) => return Ok(answer),
                Err(failure) => failure,
            };
            let ThreadRef { channel, ts } = self.thread;
            log::warn!("{method} failed for the thread {channel}/{ts}: {failure}");
            let delay = is_worth_it(&failure).then(|| self.delay_after(&failure));
            let Some(delay) = delay.flatten() else {
                return Err(failure);
            };
            tokio::time::sleep(delay).await;
        }
    }

    /// How long to wait before the next try, or `None` when there is no point in one.
    fn delay_after(&mut self, failure: &SlackFailure) -> Option<Duration> {
        let delay = match failure {
            SlackFailure::RateLimited { retry_after } => (*retry_after).max(self.first_delay),
            SlackFailure::Temporary(_) => {
                let next = (self.next_delay * 2).min(LONGEST_DELAY);
                std::mem::replace(&mut self.next_delay, next)
            }
            _ => return None,
        };
        let time_left = self.until.saturating_duration_since(Instant::now());
        (delay <= time_left).then_some(delay)
    }
}
