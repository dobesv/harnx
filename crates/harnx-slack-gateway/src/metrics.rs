// SPDX-License-Identifier: MIT OR Apache-2.0

//! Prometheus metrics, exported through `--metrics-addr`.
//!
//! Every label has a small, fixed set of values. An ID in one would add a series for each channel,
//! person or session.

use crate::{inbox::Handled, slack::SlackFailure};
use std::time::Duration;

/// Slack messages by `result` (see [`EventResult`]).
pub const EVENTS_TOTAL: &str = "harnx_slack_events_total";
/// Messages in the stream, also those being handled. The same number for all replicas.
pub const EVENTS_WAITING: &str = "harnx_slack_events_waiting";
/// Seconds from storing a message until it was handled or given up.
pub const EVENT_AGE_SECONDS: &str = "harnx_slack_event_age_seconds";
/// Threads this replica follows a session for right now. Counts one for each pair of thread and
/// session.
pub const THREADS_FOLLOWED: &str = "harnx_slack_threads_followed";
/// How often this replica went on with a thread in the middle of a reply.
pub const TAKEOVERS_TOTAL: &str = "harnx_slack_takeovers_total";
/// Calls to Slack that failed, by `method` and `kind` (see [`SlackFailure::kind`]).
pub const API_ERRORS_TOTAL: &str = "harnx_slack_api_errors_total";
/// Seconds from reading something in a session until Slack had taken all of it.
pub const OUTPUT_DELAY_SECONDS: &str = "harnx_slack_output_delay_seconds";

/// What came of a Slack message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventResult {
    Done,
    /// It is tried again.
    Retry,
    /// It failed for too long.
    GivenUp,
    /// It was removed, because it isn't in the gateway's format.
    Unreadable,
    /// It made the gateway panic. It is tried again unless it is too old.
    Panicked,
    /// NATS didn't take it. Slack sends it again.
    NotStored,
}

impl From<Handled> for EventResult {
    fn from(handled: Handled) -> Self {
        match handled {
            Handled::Done => Self::Done,
            Handled::Retry => Self::Retry,
            Handled::GivenUp => Self::GivenUp,
        }
    }
}

impl EventResult {
    // qual:allow(dry, repeated_matches) reason: "Other enums have names for labels too, but not these."
    fn label(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Retry => "retry",
            Self::GivenUp => "given_up",
            Self::Unreadable => "unreadable",
            Self::Panicked => "panicked",
            Self::NotStored => "not_stored",
        }
    }
}

pub(crate) fn event(result: EventResult) {
    metrics::counter!(EVENTS_TOTAL, "result" => result.label()).increment(1);
}

pub(crate) fn event_age(age: Duration) {
    metrics::histogram!(EVENT_AGE_SECONDS).record(age.as_secs_f64());
}

pub(crate) fn events_waiting(count: u64) {
    metrics::gauge!(EVENTS_WAITING).set(count as f64);
}

pub(crate) fn takeover() {
    metrics::counter!(TAKEOVERS_TOTAL).increment(1);
}

pub(crate) fn api_error(method: &'static str, failure: &SlackFailure) {
    let labels = [("method", method), ("kind", failure.kind())];
    metrics::counter!(API_ERRORS_TOTAL, &labels).increment(1);
}

pub(crate) fn output_delay(delay: Duration) {
    metrics::histogram!(OUTPUT_DELAY_SECONDS).record(delay.as_secs_f64());
}

/// Counts a thread as followed until it is dropped.
pub(crate) struct Followed(());

impl Followed {
    pub fn begin() -> Self {
        metrics::gauge!(THREADS_FOLLOWED).increment(1.0);
        Self(())
    }
}

impl Drop for Followed {
    fn drop(&mut self) {
        metrics::gauge!(THREADS_FOLLOWED).decrement(1.0);
    }
}
