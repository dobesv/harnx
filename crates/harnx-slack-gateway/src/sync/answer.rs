// SPDX-License-Identifier: MIT OR Apache-2.0

//! Following a session for all of its threads, and telling NATS how that went.

use super::{
    failures::Failures,
    finished::{Finished, Notice},
    sync_thread, SyncDeps, SyncEnd,
};
use crate::{
    causes::causes,
    nats::keep_alive,
    records::{SyncRecord, SyncThreads},
    slack::ThreadRef,
};
use anyhow::{anyhow, Result};
use async_nats::jetstream::{AckKind, Message};
use futures_util::future::join_all;
use harnx_runtime::session_notices::storage_key_of;
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

// qual:allow(srp, god_struct) reason: "follow calls follow_thread in a closure, which rustqual can't see."
pub struct Answerer {
    deps: Arc<SyncDeps>,
    places: Arc<Semaphore>,
    stop: CancellationToken,
    finished: Finished,
    failures: Failures,
}

/// What a notice led to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// Nothing is left to do for the notice.
    Done,
    /// Look again after this time, because something failed or another replica follows a thread
    /// and may die.
    Retry(Duration),
    /// Somebody has to go on soon.
    HandOver,
}

impl Outcome {
    /// What two threads of a session lead to.
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::HandOver, _) | (_, Self::HandOver) => Self::HandOver,
            (Self::Retry(one), Self::Retry(other)) => Self::Retry(one.min(other)),
            (retry @ Self::Retry(_), Self::Done) | (Self::Done, retry) => retry,
        }
    }
}

impl Answerer {
    pub fn new(deps: Arc<SyncDeps>, places: Arc<Semaphore>, stop: CancellationToken) -> Self {
        let memory = deps.timings.longest_retry * 2;
        Self {
            deps,
            places,
            stop,
            finished: Finished::new(memory),
            failures: Failures::new(memory),
        }
    }

    /// Follow the session that `delivery` is about. `place` is for the first of its threads.
    pub async fn answer(&self, delivery: Message, place: Option<OwnedSemaphorePermit>) {
        let answer = tokio::select! {
            answer = Box::pin(self.work_on(&delivery, place)) => answer,
            never = keep_alive(&delivery, self.deps.timings.progress) => match never {},
        };
        let Some(answer) = answer else {
            return;
        };
        // Without an answer the session is looked at once more, which does no harm.
        if let Err(error) = delivery.ack_with(answer).await {
            log::debug!("no answer sent for {}: {error}", delivery.subject);
        }
    }

    /// Returns what to tell NATS. `None` leaves it to bring the notice up again.
    async fn work_on(
        &self,
        delivery: &Message,
        place: Option<OwnedSemaphorePermit>,
    ) -> Option<AckKind> {
        let (Some(session), Ok(info)) = (storage_key_of(&delivery.subject), delivery.info()) else {
            log::warn!(
                "ignoring a notice with the unknown subject {}",
                delivery.subject
            );
            return Some(AckKind::Ack);
        };
        let notice = Notice {
            session,
            sequence: info.stream_sequence,
        };
        let followed = self.follow(&notice, place).await;
        let outcome = followed.unwrap_or_else(|error| self.failed(session, None, &error));
        match outcome {
            Outcome::Done => {
                self.finished.forget(&notice);
                Some(AckKind::Ack)
            }
            Outcome::Retry(delay) => Some(AckKind::Nak(Some(delay))),
            Outcome::HandOver => self.hand_over(session).await,
        }
    }

    /// Have some replica go on with the session. The new notice takes the place of the old one.
    async fn hand_over(&self, session: &str) -> Option<AckKind> {
        let told = self.deps.announce(session).await;
        if let Err(error) = &told {
            log::warn!(
                "nobody was told to go on with session {session}: {}",
                causes(error)
            );
        }
        told.is_ok().then_some(AckKind::Ack)
    }

    async fn follow(
        &self,
        notice: &Notice<'_>,
        place: Option<OwnedSemaphorePermit>,
    ) -> Result<Outcome> {
        let mut threads = self.deps.records.sync_threads(notice.session).await?;
        if threads.is_empty() {
            threads = self.deps.stop_listening(notice.session).await?;
        }
        let SyncThreads {
            mut records,
            has_unreadable,
        } = threads;
        if !has_unreadable {
            self.failures.forget(notice.session, None);
        }
        let finished = self.finished.threads(notice);
        records.retain(|record| !finished.contains(&record.thread));
        let places = std::iter::once(place).chain(std::iter::repeat_with(|| None));
        let threads = records.into_iter().zip(places);
        let threads = threads.map(|(record, place)| self.follow_thread(notice, record, place));
        let outcomes = join_all(threads).await;
        let outcome = outcomes.into_iter().fold(Outcome::Done, Outcome::and);
        if !has_unreadable {
            return Ok(outcome);
        }
        // Another replica can go on with that thread if its version is newer.
        let error = anyhow!("a thread's record can't be read");
        Ok(outcome.and(self.failed(notice.session, None, &error)))
    }

    async fn follow_thread(
        &self,
        notice: &Notice<'_>,
        record: SyncRecord,
        place: Option<OwnedSemaphorePermit>,
    ) -> Outcome {
        let Some(_place) = self.place_or_wait(place).await else {
            return Outcome::HandOver;
        };
        let thread = record.thread.clone();
        let got_on = || self.failures.forget(notice.session, thread.clone());
        match sync_thread(&self.deps, record, &self.stop, &got_on).await {
            Err(error) => self.failed(notice.session, thread, &error),
            Ok(SyncEnd::Busy) => Outcome::Retry(self.deps.timings.busy_delay),
            Ok(SyncEnd::StoppedEarly) => {
                got_on();
                Outcome::HandOver
            }
            Ok(SyncEnd::Idle | SyncEnd::SessionGone | SyncEnd::ThreadGone) => {
                got_on();
                self.finished.add(notice, thread);
                Outcome::Done
            }
        }
    }

    /// `thread` is `None` when the error isn't about one thread.
    fn failed(&self, session: &str, thread: Option<ThreadRef>, error: &anyhow::Error) -> Outcome {
        let failures = self.failures.add(session, thread);
        let delay = self.deps.timings.retry_delay(failures);
        let causes = causes(error);
        log::warn!("session {session} is tried again in {delay:?}: {causes}");
        Outcome::Retry(delay)
    }

    /// `None` when the replica stops before there is a place.
    async fn place_or_wait(
        &self,
        place: Option<OwnedSemaphorePermit>,
    ) -> Option<OwnedSemaphorePermit> {
        if place.is_some() {
            return place;
        }
        let waiting = self.places.clone().acquire_owned();
        self.stop.run_until_cancelled(waiting).await?.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::Outcome::{Done, HandOver, Retry};
    use std::time::Duration;

    #[test]
    fn the_thread_that_needs_attention_first_decides() {
        let (soon, later) = (Duration::from_secs(5), Duration::from_secs(300));
        for (one, other, expected) in [
            (Done, Done, Done),
            (Done, Retry(later), Retry(later)),
            (Retry(soon), Retry(later), Retry(soon)),
            (HandOver, Retry(soon), HandOver),
            (HandOver, Done, HandOver),
        ] {
            assert_eq!(one.and(other), expected);
            assert_eq!(other.and(one), expected);
        }
    }
}
