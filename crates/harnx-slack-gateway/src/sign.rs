// SPDX-License-Identifier: MIT OR Apache-2.0

//! Slack's sign that an agent works.
//!
//! It matters less than the text and the prompts, so nothing waits long for it. But a sign that
//! nobody ends stays on for an hour, so an idle session tries to end it more than once.

use crate::{
    reply::{self, Patience},
    slack::{Slack, ThreadRef},
};
use std::time::Duration;

/// How long setting and ending the sign may take. Tests shorten it.
#[derive(Clone, Debug)]
pub struct SignTimings {
    /// For one call, which Slack usually answers within a second.
    pub call: Duration,
    /// For ending the sign, up to the start of the last try.
    pub end: Duration,
    /// Before the second try. Later ones wait longer.
    pub first_retry: Duration,
}

impl SignTimings {
    pub const DEFAULT: Self = Self {
        call: Duration::from_secs(2),
        end: Duration::from_secs(5),
        first_retry: Duration::from_millis(500),
    };
}

/// Set or end the sign with a single call. A failure only gets logged.
pub async fn try_set(slack: &Slack, thread: &ThreadRef, works: bool, timings: &SignTimings) {
    let slack = slack.clone().with_call_timeout(timings.call);
    if let Err(failure) = slack.set_processing(thread, works).await {
        let ThreadRef { channel, ts } = thread;
        log::warn!("can't set the status of the thread {channel}/{ts}: {failure}");
    }
}

/// End the sign, or give up after a while.
pub async fn end(slack: &Slack, thread: &ThreadRef, timings: &SignTimings) {
    let slack = slack.clone().with_call_timeout(timings.call);
    let limits = reply::Timings {
        retry_time: timings.end,
        first_retry: timings.first_retry,
        ..reply::Timings::DEFAULT
    };
    let mut patience = Patience::new(thread, &limits);
    let call = || slack.set_processing(thread, false);
    // Patience logs each failure.
    let _ = patience.attempt("agents.sessions.setStatus", call).await;
}
