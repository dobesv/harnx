//! The check that finds a followed session idle, and that notices when the
//! session is gone.
//!
//! It asks the broker on its own schedule and needs nothing from the
//! follower's consumer, which goes quiet both when a session is deleted and
//! when it can't be reached.

use crate::nats_lease::{find_lease_bucket, leader_says_held, lease_holder_in, NatsLeaseConfig};
use crate::nats_session_log::{log_ended, FollowedLog, NatsSessionLog};
use anyhow::Result;
use async_nats::jetstream::kv;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio::time::Instant;

/// The wait before each check.
const CHECK_DELAY: Duration = Duration::from_secs(1);

/// How many checks in a row must find no lease. All but the last may be
/// answered by a replica, with what the lease was before its latest change.
/// The last one asks the leader.
const FREE_CHECKS: u32 = 2;

/// How old a lease read may be when its answer is taken, counted from when
/// it was first asked for, retries included. A check is paused while the
/// caller isn't in `next()`, and an answer that arrived meanwhile waits for
/// it. A worker may have taken the lease since.
const MAX_LEASE_AGE: Duration = Duration::from_secs(2);

/// How many checks in a row may fail before the error is returned.
const MAX_FAILURES: u32 = 3;

/// Checks a session about once a second.
pub(super) struct IdleCheck {
    counts: Counts,
    /// The wait and then the reads of the check in progress. It is kept here
    /// so that a caller dropping `next()` pauses it. Restarted by every call,
    /// it would never finish for a caller with a short timer.
    running: Running,
}

/// A check in progress. It gives back the reader for the next one, and when
/// it began to ask for the lease.
type Running = Pin<Box<dyn Future<Output = (Reader, Instant, Result<Found>)> + Send>>;

/// What a check found.
enum Found {
    /// A worker holds the session.
    Held,
    /// No worker does. `tail` is the number of the log's newest entry, if
    /// this check read it.
    Free { tail: Option<u64> },
}

impl IdleCheck {
    /// Check the session of `log`, which the follower knows as `followed`.
    pub(super) fn new(log: NatsSessionLog, followed: FollowedLog) -> Self {
        let reader = Reader {
            log,
            followed,
            lease_config: NatsLeaseConfig::default(),
            lease_bucket: None,
        };
        Self {
            counts: Counts::default(),
            running: reader.check_later(false),
        }
    }

    /// Wait until the session is idle with nothing in its log after entry
    /// `position`. The next call starts over.
    ///
    /// An error is a [`LogEndedError`](super::LogEndedError), or the third
    /// failed check in a row. Every failed check after that is returned too.
    ///
    /// Cancel-safe: a check's answer is counted, and the next check in place,
    /// before anything else is awaited.
    pub(super) async fn idle_at(&mut self, position: u64) -> Result<()> {
        loop {
            let (reader, asked, found) = (&mut self.running).await;
            let idle = self.counts.is_idle(found, asked.elapsed(), position);
            self.running = reader.check_later(self.counts.next_needs_tail());
            if idle? {
                return Ok(());
            }
        }
    }
}

/// What the latest checks found.
#[derive(Default)]
struct Counts {
    /// Checks that found no lease, with no reason since to start over.
    free: u32,
    /// Checks that failed in a row.
    failures: u32,
    /// The follower's position when the last check completed.
    position: Option<u64>,
}

impl Counts {
    /// Count a check that began to ask for the lease `age` ago. True means
    /// the session is idle at `position`, and the count starts over.
    ///
    /// Finding no lease counts only if that is recent and the position hasn't
    /// moved since the check before. An entry returned meanwhile may be from
    /// a worker that took the lease after the check asked for it.
    fn is_idle(&mut self, found: Result<Found>, age: Duration, position: u64) -> Result<bool> {
        let last = self.position.replace(position);
        let moved = last.is_some_and(|last| last != position);
        if moved {
            self.free = 0;
        }
        let found = match found {
            Ok(found) => found,
            Err(error) => return self.failed(error).map(|()| false),
        };
        // However old, a read that succeeded ends a row of failures.
        self.failures = 0;
        let stale = age > MAX_LEASE_AGE;
        match found {
            Found::Free { tail } if !stale && !moved => Ok(self.found_free(tail, position)),
            _ => {
                self.free = 0;
                Ok(false)
            }
        }
    }

    /// Count a check that found no lease. A tail the follower hasn't reached
    /// keeps the count: the entries up to it are still to be returned.
    fn found_free(&mut self, tail: Option<u64>, position: u64) -> bool {
        self.free = self.free.saturating_add(1);
        let idle = self.free >= FREE_CHECKS && tail.is_some_and(|tail| position >= tail);
        if idle {
            self.free = 0;
        }
        idle
    }

    /// Count a failed check, and return its error if it is one to return.
    fn failed(&mut self, error: anyhow::Error) -> Result<()> {
        self.failures = self.failures.saturating_add(1);
        if log_ended(&error) || self.failures >= MAX_FAILURES {
            return Err(error);
        }
        log::debug!(
            "session follower could not check whether its session is idle: failures={} error={error:#}",
            self.failures
        );
        Ok(())
    }

    /// Whether finding no lease once more is enough, so that the tail has to
    /// be read too.
    fn next_needs_tail(&self) -> bool {
        self.free + 1 >= FREE_CHECKS
    }
}

/// What a check reads from.
struct Reader {
    log: NatsSessionLog,
    followed: FollowedLog,
    lease_config: NatsLeaseConfig,
    /// None until a worker has taken a lease on this cluster.
    lease_bucket: Option<kv::Store>,
}

impl Reader {
    /// Check after [`CHECK_DELAY`], counted from now.
    fn check_later(mut self, with_tail: bool) -> Running {
        let delay = tokio::time::sleep(CHECK_DELAY);
        Box::pin(async move {
            delay.await;
            let asked = Instant::now();
            let found = self.check(with_tail).await;
            (self, asked, found)
        })
    }

    /// Look for a lease and, if there is none and `with_tail` asks for it,
    /// read the tail. The tail comes second, so that it counts the entries a
    /// worker wrote just before it released the lease.
    ///
    /// A check that reads the tail can find the session idle, so it gets the
    /// lease from the leader. A listener is told of a run right after its
    /// worker took the lease, and a replica may not have that yet.
    async fn check(&mut self, with_tail: bool) -> Result<Found> {
        if self.is_held(with_tail).await? {
            return Ok(Found::Held);
        }
        let tail = if with_tail {
            Some(self.log.tail_number_of(&self.followed).await?)
        } else {
            None
        };
        Ok(Found::Free { tail })
    }

    async fn is_held(&mut self, ask_leader: bool) -> Result<bool> {
        if self.lease_bucket.is_none() {
            self.lease_bucket = find_lease_bucket(self.log.jetstream(), &self.lease_config).await?;
        }
        let Some(bucket) = &self.lease_bucket else {
            return Ok(false);
        };
        let (config, session) = (&self.lease_config, self.log.storage_key());
        if ask_leader {
            return leader_says_held(bucket, config, session).await;
        }
        Ok(lease_holder_in(bucket, config, session).await?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nats_session_log::{LogEnded, LogEndedError};
    use anyhow::anyhow;

    const FRESH: Duration = Duration::from_millis(5);
    const STALE: Duration = Duration::from_millis(2001);

    /// No lease, and the log's newest entry is `tail`.
    fn free(tail: u64) -> Result<Found> {
        Ok(Found::Free { tail: Some(tail) })
    }

    /// Counts after one check that found no lease with the follower at entry
    /// 1, so that one more is enough.
    fn one_free_at_1() -> Counts {
        let mut counts = Counts::default();
        let first = Ok(Found::Free { tail: None });
        assert!(!counts.is_idle(first, FRESH, 1).unwrap());
        assert!(counts.next_needs_tail());
        counts
    }

    #[test]
    fn the_second_free_check_at_the_tail_is_idle() {
        let mut counts = one_free_at_1();
        assert!(counts.is_idle(free(1), FRESH, 1).unwrap());
        assert!(!counts.next_needs_tail(), "it starts over");
    }

    #[test]
    fn an_unread_tail_keeps_the_count_while_the_position_stays() {
        let mut counts = one_free_at_1();
        assert!(!counts.is_idle(free(2), FRESH, 1).unwrap());
        assert!(counts.next_needs_tail());
    }

    /// The lease was free when the check asked. Then a worker took it and
    /// wrote entry 2, which was returned before the check read the tail.
    #[test]
    fn a_check_during_which_the_position_moved_does_not_count() {
        for tail in [1, 2] {
            let mut counts = one_free_at_1();
            assert!(!counts.is_idle(free(tail), FRESH, 2).unwrap());
            assert!(!counts.next_needs_tail(), "it starts over");
        }
    }

    #[test]
    fn a_failed_check_does_not_hide_that_the_position_moved() {
        let mut counts = one_free_at_1();
        counts.is_idle(Err(anyhow!("no answer")), FRESH, 2).unwrap();
        assert!(!counts.is_idle(free(2), FRESH, 2).unwrap());
        assert!(counts.is_idle(free(2), FRESH, 2).unwrap());
    }

    #[test]
    fn a_stale_free_check_does_not_count() {
        let mut counts = one_free_at_1();
        assert!(!counts.is_idle(free(1), STALE, 1).unwrap());
        assert!(!counts.next_needs_tail(), "it starts over");
    }

    #[test]
    fn a_held_lease_resets_the_count_at_any_age() {
        for age in [FRESH, STALE] {
            let mut counts = one_free_at_1();
            assert!(!counts.is_idle(Ok(Found::Held), age, 1).unwrap());
            assert!(!counts.next_needs_tail());
        }
    }

    fn fail(counts: &mut Counts) -> Result<bool> {
        counts.is_idle(Err(anyhow!("no answer")), FRESH, 1)
    }

    #[test]
    fn the_third_failure_in_a_row_is_returned() {
        let mut counts = Counts::default();
        for succeeded in [Ok(Found::Held), free(2)] {
            assert!(!fail(&mut counts).unwrap());
            assert!(!fail(&mut counts).unwrap());
            assert!(!counts.is_idle(succeeded, FRESH, 1).unwrap());
        }
        assert!(!fail(&mut counts).unwrap());
        assert!(!fail(&mut counts).unwrap());
        fail(&mut counts).unwrap_err();
        fail(&mut counts).unwrap_err();
    }

    /// Too old to count towards idle, it still shows the broker answers.
    #[test]
    fn a_stale_answer_ends_a_row_of_failures() {
        let mut counts = Counts::default();
        for stale in [Ok(Found::Held), free(1)] {
            assert!(!fail(&mut counts).unwrap());
            assert!(!fail(&mut counts).unwrap());
            assert!(!counts.is_idle(stale, STALE, 1).unwrap());
        }
        assert!(!fail(&mut counts).unwrap());
        assert!(!fail(&mut counts).unwrap());
        fail(&mut counts).unwrap_err();
    }

    #[test]
    fn the_end_of_the_log_is_returned_at_once() {
        let ended = anyhow::Error::new(LogEndedError {
            storage_key: "s".into(),
            ended: LogEnded::Deleted,
        });
        let answer = Counts::default().is_idle(Err(ended), FRESH, 1);
        let error = answer.unwrap_err();
        assert!(log_ended(&error), "{error:#}");
    }
}
