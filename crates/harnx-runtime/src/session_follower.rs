//! Following one session from a saved position: its log entries, in order, as
//! they are appended, the live events of the running turn between them, and
//! when the session goes idle.
//!
//! A caller can stop at any time and continue later, in this process or
//! another, from the [`SessionPosition`] it saved.

use crate::nats_event_sink::{subscribe, AdvisoryEnvelope};
use crate::nats_session_log::{deserialize_entry, log_ended, Followed, Follower, NatsSessionLog};
use anyhow::{ensure, Result};
use async_nats::jetstream;
use futures_util::StreamExt;
use harnx_core::event::AgentEvent;
use harnx_core::session::SessionLogEntry;
use idle::IdleCheck;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

mod idle;

pub use crate::nats_session_log::{FollowedLog, LogEnded, LogEndedError};

/// How long the follower waits before opening its log again, however it lost
/// it.
const REOPEN_DELAY: Duration = Duration::from_millis(250);

/// How many times in a row opening the log again may fail before
/// [`SessionFollower::next`] returns the error.
const MAX_REOPEN_FAILURES: u32 = 20;

/// How many times in a row the consumer may be lost, with no entry between,
/// before that is worth a warning.
const LOSSES_BEFORE_WARNING: u32 = 5;

/// Where a caller is in a session. Save it to continue from there later.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPosition {
    /// The last entry the caller has dealt with, 0 for none.
    pub entry: u64,
    /// The log `entry` belongs to; None only before anything was followed.
    pub log: Option<FollowedLog>,
}

/// What [`SessionFollower::next`] returns.
#[derive(Debug)]
pub enum FollowItem {
    /// The session's next log entry.
    Entry {
        number: u64,
        entry: Box<SessionLogEntry>,
    },
    /// An event of the running turn, such as a piece of text as it is
    /// generated. It follows the last entry returned or skipped.
    ///
    /// Not every event is a turn's output: workers also publish
    /// `session-updated` wake-ups here. So a live event doesn't prove that a
    /// turn is running.
    ///
    /// Live events are a preview, and any of them may be missed. An entry
    /// that comes later carries the full text, so a caller must replace the
    /// preview with it, not append both.
    Live(Box<AgentEvent>),
    /// No worker holds the session, and every entry in its log has been
    /// returned or skipped.
    ///
    /// A queued prompt that no worker has claimed yet counts as idle: a
    /// worker claiming it sends the session's listeners a new notice. A
    /// session waiting for an approval isn't always idle, because its worker
    /// may still hold it.
    ///
    /// The follower goes on after this. If nothing changes, it returns `Idle`
    /// again about every 2 seconds.
    ///
    /// Finding that no worker holds the session counts only while it is
    /// recent: [`SessionFollower::next`] has to take a check's answer within
    /// 2 seconds of the check starting to ask. A check only moves inside
    /// `next()`, so a caller that calls it seldom, or never for long enough
    /// for a whole check to finish, may get neither `Idle` nor the end of a
    /// deleted session.
    Idle,
}

/// Follows one session's log from a saved position, with the running turn's
/// live events in between, and reports when the session is idle.
///
/// A caller may stop at any time, before [`FollowItem::Idle`] too, and
/// continue later from [`Self::position`]. If a session notice led it here,
/// [`session_notices::consumer`](crate::session_notices::consumer) says when
/// to ack that.
///
/// The log decides the order. A live event names the entry it came after. It
/// is returned once that entry has been, and dropped if a later one has been
/// too. Live events aren't replayed, so a follower has only those published
/// since it was opened, and if they stop it carries on with entries alone.
///
/// When its consumer fails, the follower opens the log again after the last
/// entry it returned, so a caller sees each entry once. It keeps no entry it
/// has returned.
///
/// About once a second the follower checks whether a worker holds the
/// session. Once two checks in a row find that none does, with no entry
/// returned between them, it also checks that the log is still the session's,
/// and compares its position with the log's last entry. This doesn't depend
/// on the consumer, which just goes quiet when a session is deleted. While a
/// worker holds the session, a deletion is only noticed when the log is
/// opened again. One case can't be told apart: a session with a stream of its
/// own (`FollowedLog::Legacy`), deleted and created again with another. Both
/// count as the same log.
pub struct SessionFollower {
    log: NatsSessionLog,
    position: SessionPosition,
    source: LogSource,
    live: LiveEvents,
    idle: IdleCheck,
    /// Failed attempts to open the log again since it was last open.
    reopen_failures: u32,
    /// Times the consumer was lost since the last entry.
    losses: u32,
}

/// Where the next entry comes from.
enum LogSource {
    Following(Box<Follower>),
    /// The wait before the log is opened again, then the opening. It is kept
    /// here so that a caller dropping `next()` pauses it. Restarted by every
    /// call, it would never finish for a caller with a short timer.
    Reopening(Opening),
}

/// What a [`LogSource`] came up with.
enum LogAnswer {
    Read(Option<Result<Followed>>),
    Opened(Result<Box<Follower>>),
}

/// Wait for `source`'s next answer.
///
/// Cancel-safe: an entry is only taken from the follower by the poll that
/// returns it, and an opening stays where it is.
async fn next_answer(source: &mut LogSource) -> LogAnswer {
    match source {
        LogSource::Following(follower) => LogAnswer::Read(follower.next().await),
        LogSource::Reopening(opening) => LogAnswer::Opened(opening.await),
    }
}

/// The session's live events, read one at a time.
struct LiveEvents {
    /// None once the subscription has ended.
    subscriber: Option<async_nats::Subscriber>,
    /// The event received last, until its entry has been returned.
    held: Option<AdvisoryEnvelope>,
}

impl LiveEvents {
    /// Receive the next event into `held`. This waits forever while an event
    /// is held and once the subscription has ended, so it never finishes
    /// without having done something.
    ///
    /// Cancel-safe: a received event is in `held` before anything is awaited.
    async fn receive(&mut self, storage_key: &str) {
        let subscriber = match &mut self.subscriber {
            Some(subscriber) if self.held.is_none() => subscriber,
            _ => return std::future::pending().await,
        };
        let Some(message) = subscriber.next().await else {
            log::debug!("session follower's live events ended: session={storage_key}");
            self.subscriber = None;
            return;
        };
        match AdvisoryEnvelope::from_bytes(&message.payload) {
            Ok(envelope) => self.held = Some(envelope),
            // Without the error, which can quote the text of a message.
            Err(_) => log::warn!(
                "session follower skipping undecodable live event: session={storage_key}"
            ),
        }
    }

    /// Take the held event if `entry`, the last one returned, is the entry it
    /// came after. If `entry` is a later one, the event is dropped.
    fn due(&mut self, entry: u64) -> Option<Box<AgentEvent>> {
        let held = self.held.take_if(|held| held.after_seq <= entry)?;
        (held.after_seq == entry).then(|| Box::new(held.event))
    }
}

/// Type-erased, so callers' futures don't contain the whole open path.
type Opening = Pin<Box<dyn Future<Output = Result<Box<Follower>>> + Send>>;

impl SessionFollower {
    /// Follow the session `storage_key` from the entry after `from`. A
    /// position past entry 0 must name its log.
    ///
    /// Nothing is retried here: the first error is returned. It downcasts to
    /// [`LogEndedError`] when `from` belongs to a log the session no longer
    /// has, because the session was deleted, or deleted and created again. A
    /// deleted session that had a stream of its own (`FollowedLog::Legacy`)
    /// fails with JetStream's stream-not-found error instead, because nothing
    /// tells it from a session whose stream isn't there yet. If it was created
    /// again with a stream of its own, that counts as the same log: `from` is
    /// accepted, and the new log's entries up to `from.entry` are skipped.
    ///
    /// A session with no entries may have no log yet, so this can fail on it.
    /// A worker's notice doesn't lead to such a session, because it is only
    /// sent once a prompt is in the log.
    pub async fn open(
        js: jetstream::Context,
        storage_key: &str,
        from: SessionPosition,
    ) -> Result<Self> {
        ensure!(
            from.entry == 0 || from.log.is_some(),
            "the position at entry {} of session '{storage_key}' doesn't name its log",
            from.entry
        );
        // Before the log is opened, so that no event published after the
        // opening is missed.
        let subscriber = subscribe(&js, storage_key).await?;
        let log = NatsSessionLog::new(js, storage_key);
        let follower = open_log(log.clone(), from.clone()).await?;
        let followed = follower.log();
        Ok(Self {
            idle: IdleCheck::new(log.clone(), followed.clone()),
            log,
            position: SessionPosition {
                entry: from.entry,
                log: Some(followed),
            },
            source: LogSource::Following(follower),
            live: LiveEvents {
                subscriber: Some(subscriber),
                held: None,
            },
            reopen_failures: 0,
            losses: 0,
        })
    }

    /// The next item, waiting for one.
    ///
    /// The position has moved to an entry by the time it is returned. An
    /// entry that can't be decoded is logged and skipped. A live event leaves
    /// the position where it is. While the log is being opened again, live
    /// events that follow the last entry are still returned.
    ///
    /// An error is a [`LogEndedError`], returned at once when the log is found
    /// to be no longer the session's. Otherwise it means that opening the log
    /// again failed 20 times in a row, or that checking whether the session is
    /// idle failed 3 times in a row. The second is also how a deleted session
    /// that had a stream of its own ends. Calling again after an error carries
    /// on from the same position, and returns the next failure of the same
    /// kind without retrying.
    ///
    /// This can wait without end, so callers need a time limit of their own.
    /// One case is a consumer that is stuck while there are entries it hasn't
    /// delivered and no worker holds the session. That is neither idle nor an
    /// error, and lasts until the NATS client recovers the consumer.
    ///
    /// Cancel-safe: dropping the future loses nothing. Everything received
    /// and any reopening or check in progress stay in `self`, and the next
    /// call carries on from there, so callers may use this in `select!` or
    /// under a timeout of any length. Getting [`FollowItem::Idle`] takes more:
    /// see what it says about checks.
    pub async fn next(&mut self) -> Result<FollowItem> {
        loop {
            // First, or a newer entry could overtake the event.
            if let Some(event) = self.live.due(self.position.entry) {
                return Ok(FollowItem::Live(event));
            }
            // Every branch must be safe to drop at any await: another one
            // finishing drops it, and so does the caller. The log is first,
            // so that an event isn't returned when a later entry is there,
            // and the idle check last, so that it doesn't cut off either.
            tokio::select! {
                biased;
                answer = next_answer(&mut self.source) => {
                    if let Some(item) = self.answered(answer)? {
                        return Ok(item);
                    }
                }
                () = self.live.receive(self.log.storage_key()) => {}
                idle = self.idle.idle_at(self.position.entry) => {
                    return idle.map(|()| FollowItem::Idle);
                }
            }
        }
    }

    /// The last entry returned or skipped, and the log it is in.
    pub fn position(&self) -> SessionPosition {
        self.position.clone()
    }

    /// Take what the log's source came up with. None means to go on waiting.
    fn answered(&mut self, answer: LogAnswer) -> Result<Option<FollowItem>> {
        match answer {
            LogAnswer::Read(read) => Ok(self.received(read)),
            LogAnswer::Opened(opened) => self.reopened(opened).map(|()| None),
        }
    }

    /// Take the consumer's answer: an entry to return, or None after skipping
    /// one or losing the consumer.
    fn received(&mut self, answer: Option<Result<Followed>>) -> Option<FollowItem> {
        let lost = match answer {
            // Before it has received an entry, a consumer async-nats creates
            // again starts at the log's first one, wherever it started before.
            Some(Ok(followed)) if followed.number <= self.position.entry => {
                format!("its consumer went back to entry {}", followed.number)
            }
            Some(Ok(followed)) => return self.entry(followed),
            Some(Err(error)) => format!("{error:#}"),
            None => "its consumer ended".to_owned(),
        };
        log::debug!(
            "session follower opening its log again: session={} after={} reason={lost}",
            self.log.storage_key(),
            self.position.entry
        );
        self.losses = self.losses.saturating_add(1);
        if self.losses == LOSSES_BEFORE_WARNING {
            log::warn!(
                "session follower keeps losing its consumer: session={} after={} reason={lost}",
                self.log.storage_key(),
                self.position.entry
            );
        }
        self.reopen();
        None
    }

    /// Move the position to an entry and decode it, or log why it can't be.
    fn entry(&mut self, Followed { number, payload }: Followed) -> Option<FollowItem> {
        self.position.entry = number;
        self.losses = 0;
        match deserialize_entry(&payload) {
            Ok(entry) => Some(FollowItem::Entry {
                number,
                entry: Box::new(entry),
            }),
            Err(_) => {
                // Without the error, which can quote the text of a message.
                log::warn!(
                    "session follower skipping undecodable entry: session={} entry={number}",
                    self.log.storage_key()
                );
                None
            }
        }
    }

    /// Open the log again after [`REOPEN_DELAY`], counted from now.
    fn reopen(&mut self) {
        let delay = tokio::time::sleep(REOPEN_DELAY);
        let open = open_log(self.log.clone(), self.position.clone());
        self.source = LogSource::Reopening(Box::pin(async move {
            delay.await;
            open.await
        }));
    }

    /// Take the result of a reopening. An error is one to return; other
    /// failures are tried again.
    fn reopened(&mut self, opened: Result<Box<Follower>>) -> Result<()> {
        let error = match opened {
            Ok(follower) => {
                self.reopen_failures = 0;
                self.source = LogSource::Following(follower);
                return Ok(());
            }
            Err(error) => error,
        };
        self.reopen_failures = self.reopen_failures.saturating_add(1);
        // The finished future must not be polled again, even by a call after
        // the error is returned.
        self.reopen();
        if log_ended(&error) || self.reopen_failures >= MAX_REOPEN_FAILURES {
            return Err(error);
        }
        log::debug!(
            "session follower could not open its log: session={} failures={} error={error:#}",
            self.log.storage_key(),
            self.reopen_failures
        );
        Ok(())
    }
}

/// The number of the newest entry in `log`, the log a [`SessionPosition`] of
/// the session `storage_key` names. It is 0 when there is none. A position
/// with this entry has nothing left to follow.
///
/// This costs a few small reads, and no consumer. The answer comes from the
/// log's leader. It fails as [`SessionFollower::open`] does when the session
/// no longer has that log.
pub async fn last_entry(
    js: &jetstream::Context,
    storage_key: &str,
    log: &FollowedLog,
) -> Result<u64> {
    let session = NatsSessionLog::new(js.clone(), storage_key);
    session.tail_number_of(log).await
}

/// Open `log` after `from`, on the log `from` names if it names one.
fn open_log(log: NatsSessionLog, from: SessionPosition) -> Opening {
    Box::pin(async move {
        let client = log.jetstream().client();
        log.follow_after(&client, from.entry, from.log.as_ref())
            .await
            .map(Box::new)
    })
}

#[cfg(test)]
mod tests;
