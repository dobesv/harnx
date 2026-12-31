// SPDX-License-Identifier: MIT OR Apache-2.0

//! Waiting for something while the thread is this replica's.

use crate::{causes::causes, nats::lost, reply::ReplyError, slack::SlackFailure};
use harnx_runtime::nats_lease::NatsSessionLease;
use std::{future::Future, sync::OnceLock, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// How long saving may take after the time for handing over has run out.
const LAST_SAVE: Duration = Duration::from_secs(3);

/// Why a replica stops following a session.
#[derive(Debug, thiserror::Error)]
pub enum Halt {
    /// Another replica may have the thread by now, so nothing may be written any more.
    #[error("the lease was lost")]
    LeaseLost,
    #[error("handing over took too long")]
    OutOfTime,
    #[error("the thread is gone")]
    ThreadGone,
    #[error("{0}")]
    Slack(SlackFailure),
    /// The session can't be read. It may have been deleted.
    #[error("the session can't be read: {}", causes(.0))]
    Session(anyhow::Error),
    #[error("{}", causes(.0))]
    Failed(#[from] anyhow::Error),
}

impl From<ReplyError> for Halt {
    fn from(error: ReplyError) -> Self {
        match error {
            ReplyError::ThreadGone => Self::ThreadGone,
            ReplyError::Slack(failure) => Self::Slack(failure),
        }
    }
}

// qual:allow(srp, god_struct) reason: "select! hides that every wait uses the lease and the stop signal."
/// Ends every wait when the lease is lost, or some time after the replica was told to stop.
pub struct Waits<'a> {
    lease: &'a NatsSessionLease,
    stop: &'a CancellationToken,
    hand_over: Duration,
    /// When handing over has to be done. Set when the first wait sees that the replica stops.
    until: OnceLock<Instant>,
}

impl<'a> Waits<'a> {
    pub fn new(
        lease: &'a NatsSessionLease,
        stop: &'a CancellationToken,
        hand_over: Duration,
    ) -> Self {
        Self {
            lease,
            stop,
            hand_over,
            until: OnceLock::new(),
        }
    }

    /// Resolve once the replica is told to stop.
    pub async fn stopping(&self) {
        self.stop.cancelled().await;
    }

    // qual:allow(srp, slm) reason: "self is used inside select!, which rustqual can't see."
    /// Wait for `step`, which must be safe to drop at any await.
    pub async fn on<T, E>(&self, step: impl Future<Output = Result<T, E>>) -> Result<T, Halt>
    where
        Halt: From<E>,
    {
        tokio::select! {
            // The step comes last, because it can write to Slack as soon as it is polled.
            biased;
            () = lost(self.lease) => Err(Halt::LeaseLost),
            () = self.out_of_time() => Err(Halt::OutOfTime),
            done = step => Ok(done?),
        }
    }

    // qual:allow(srp, slm) reason: "self is used inside select!, which rustqual can't see."
    /// Wait a little for a last `step` that saves what is certain.
    pub async fn on_last<T>(&self, step: impl Future<Output = Result<T, Halt>>) -> Result<T, Halt> {
        tokio::select! {
            biased;
            () = lost(self.lease) => Err(Halt::LeaseLost),
            () = tokio::time::sleep(LAST_SAVE) => Err(Halt::OutOfTime),
            done = step => done,
        }
    }

    async fn out_of_time(&self) {
        self.stopping().await;
        let until = self.until.get_or_init(|| Instant::now() + self.hand_over);
        tokio::time::sleep_until(*until).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn the_log_never_quotes_stored_data() {
        let unreadable = || {
            let read = serde_json::from_str::<u8>("\"private\"");
            read.context("read the log").unwrap_err()
        };
        assert_eq!(
            Halt::Session(unreadable()).to_string(),
            "the session can't be read: read the log: unreadable data"
        );
        let failed = Halt::Failed(unreadable()).to_string();
        assert_eq!(failed, "read the log: unreadable data");
    }
}
