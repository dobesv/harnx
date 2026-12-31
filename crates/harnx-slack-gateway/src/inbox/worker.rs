// SPDX-License-Identifier: MIT OR Apache-2.0

//! Handling one thread's messages in order.

use super::{subject, Attempt, DmEvent, HandleDm, Handled, Inbox};
use crate::{
    metrics::{self, EventResult},
    nats::{keep_alive, lost, Leases, SIGNS_OF_LIFE},
    slack::ThreadRef,
};
use anyhow::Result;
use async_nats::jetstream::{self, message::StreamMessage, stream::RawMessageErrorKind, AckKind};
use futures_util::FutureExt;
use harnx_nats_common::recovery::{self, RECOVERY_TIMEOUT};
use harnx_runtime::nats_lease::NatsSessionLease;
use std::{
    panic::AssertUnwindSafe,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Keeps the lease on a thread's messages apart from other leases about the thread.
const LEASE_SCOPE: &str = "slack-events";

pub struct Worker<H> {
    inbox: Inbox,
    handler: Arc<H>,
    leases: Leases,
    /// Start no further message.
    stop: CancellationToken,
    /// Drop the running ones too.
    give_up: CancellationToken,
}

/// What came of looking at a thread.
#[derive(Clone, Copy)]
enum Looked {
    /// None of its messages are left.
    Emptied,
    /// Another replica is handling it, or took it over from this one.
    Busy,
    /// Its oldest message has to be tried again.
    Retry,
    /// This replica is shutting down.
    Stopped,
}

impl<H: HandleDm> Worker<H> {
    pub fn new(
        inbox: Inbox,
        handler: Arc<H>,
        stop: CancellationToken,
        give_up: CancellationToken,
    ) -> Self {
        let leases = Leases::new(inbox.js.clone(), inbox.replicas, inbox.timings.lease);
        Self {
            inbox,
            handler,
            leases,
            stop,
            give_up,
        }
    }

    // qual:allow(dry, boilerplate) reason: "The arms carry configured delays, which no derive can."
    /// Look at the thread a delivery is about, then tell NATS when to look at it again.
    pub async fn answer(&self, delivery: jetstream::Message) {
        let looked = tokio::select! {
            looked = self.look_at(&delivery.subject) => looked,
            never = keep_alive(&delivery, self.inbox.timings.ack_wait / SIGNS_OF_LIFE) => match never {},
        };
        let looked = looked.unwrap_or_else(|error| {
            log::warn!("the thread {} has to wait: {error:#}", delivery.subject);
            Looked::Retry
        });
        let timings = &self.inbox.timings;
        let answer = match looked {
            Looked::Emptied => AckKind::Ack,
            Looked::Busy => AckKind::Nak(Some(timings.busy_delay)),
            Looked::Retry => AckKind::Nak(Some(timings.retry_delay)),
            Looked::Stopped => AckKind::Nak(None),
        };
        // Without an answer the thread is looked at once more, which does no harm.
        if let Err(error) = delivery.ack_with(answer).await {
            log::debug!("no answer sent for {}: {error}", delivery.subject);
        }
    }

    async fn look_at(&self, subject: &str) -> Result<Looked> {
        let Some(thread) = subject::thread(subject) else {
            log::warn!("ignoring a stored message with the unknown subject {subject}");
            return Ok(Looked::Emptied);
        };
        let name = format!("slack-{}-{}", thread.channel, thread.ts);
        let Some(lease) = self.leases.acquire(&name, LEASE_SCOPE).await? else {
            return Ok(Looked::Busy);
        };
        let looked = self.empty(&thread, &lease).await;
        // Before the answer, so that whoever is told about the thread next can have it.
        if let Err(error) = lease.release().await {
            log::warn!("the lease on the thread {subject} has to run out: {error:#}");
        }
        looked
    }

    /// Handle and remove the thread's messages, oldest first, while the lease is held.
    async fn empty(&self, thread: &ThreadRef, lease: &NatsSessionLease) -> Result<Looked> {
        let subject = subject::of(thread)?;
        loop {
            let Some(oldest) = self.oldest(&subject).await? else {
                return Ok(Looked::Emptied);
            };
            // Whether to go on is asked after the read, because much can happen during one.
            if self.stop.is_cancelled() {
                return Ok(Looked::Stopped);
            }
            let handled = tokio::select! {
                // The handler comes last, because it can write to Slack as soon as it is polled.
                biased;
                () = lost(lease) => return Ok(Looked::Busy),
                () = self.give_up.cancelled() => return Ok(Looked::Stopped),
                handled = self.handle(&oldest) => handled,
            };
            if handled == Handled::Retry {
                return Ok(Looked::Retry);
            }
            tokio::select! {
                biased;
                () = lost(lease) => return Ok(Looked::Busy),
                removed = self.remove(oldest.sequence) => removed?,
            }
        }
    }

    /// The oldest message stored for a thread. The stream's leader answers this, so a message
    /// stored a moment ago is not missed.
    async fn oldest(&self, subject: &str) -> Result<Option<StreamMessage>> {
        let stream = self.inbox.stream().await?;
        match stream.get_first_raw_message_by_subject(subject, 1).await {
            Ok(message) => Ok(Some(message)),
            Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// `Retry` means that the message has to stay.
    async fn handle(&self, message: &StreamMessage) -> Handled {
        // The error is left out because it can quote the message.
        let Ok(event) = serde_json::from_slice::<DmEvent>(&message.payload) else {
            log::warn!("removing the unreadable Slack message {}", message.sequence);
            metrics::event(EventResult::Unreadable);
            return Handled::GivenUp;
        };
        let id = event.event_id.clone();
        let attempt = self.attempt(age(message));
        // A message that makes the handler panic must not block its thread for a day.
        let handling = AssertUnwindSafe(self.handler.handle(event, attempt)).catch_unwind();
        let ended = handling.await;
        let handled = match (&ended, attempt) {
            (Ok(handled @ (Handled::Done | Handled::GivenUp)), _) => *handled,
            (_, Attempt::Normal) => Handled::Retry,
            (_, Attempt::Last) => Handled::GivenUp,
        };
        if ended.is_err() {
            log::error!("handling the Slack event {id} panicked");
            metrics::event(EventResult::Panicked);
        } else {
            metrics::event(handled.into());
        }
        log::debug!("the DM {id} in the thread {}: {handled:?}", message.subject);
        if handled != Handled::Retry {
            metrics::event_age(age(message));
        }
        handled
    }

    fn attempt(&self, age: Duration) -> Attempt {
        if age < self.inbox.timings.last_attempt_age {
            Attempt::Normal
        } else {
            Attempt::Last
        }
    }

    /// Remove the message with this sequence. It is worth a few tries, because a message that
    /// stays is handled again.
    async fn remove(&self, sequence: u64) -> Result<()> {
        let stream = self.inbox.stream().await?;
        let remove = || async {
            let Err(error) = stream.delete_message(sequence).await else {
                return Ok(());
            };
            // The answer to an earlier try can have been lost, and the error doesn't tell.
            match stream.get_raw_message(sequence).await {
                Err(read) if read.kind() == RawMessageErrorKind::NoMessageFound => Ok(()),
                _ => Err(error),
            }
        };
        recovery::retry_until(Instant::now() + RECOVERY_TIMEOUT, remove, |_| true).await
    }
}

/// How long ago a message was stored.
fn age(message: &StreamMessage) -> Duration {
    let stored = SystemTime::from(message.time);
    // The time comes from the broker, whose clock can be ahead.
    SystemTime::now().duration_since(stored).unwrap_or_default()
}
