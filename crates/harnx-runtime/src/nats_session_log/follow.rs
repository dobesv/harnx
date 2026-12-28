//! Following a session's log: its entries, in order, as they are appended.
//!
//! A follower is an ordered push consumer on the stream that holds the log,
//! filtered to the session's own entries. A legacy session's consumer is on
//! its own stream, and an entry's number is its stream sequence. A cohort
//! session's consumer is on the shared cohort stream, filtered to the
//! session's prefix, and an entry's number is the last token of its
//! subject; the cohort stream's sequences stay in here.
//!
//! The log is found through [`Existing`], as `tail_number` finds it, so
//! following a log never creates one.

use super::by_layout::off_stack;
use super::cohort;
use super::existing::Existing;
use super::location::{resolve, Freshness, LogLocation};
use super::{LogEnded, LogEndedError, NatsSessionLog};
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Result};
use async_nats::jetstream::consumer::{
    push::{Ordered, OrderedConfig},
    DeliverPolicy,
};
use async_nats::jetstream::stream::Stream;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

/// One entry of a followed log.
pub(crate) struct Followed {
    pub number: u64,
    pub payload: Bytes,
}

/// The entries of one session's log, as they are appended.
pub(crate) struct Follower {
    messages: Ordered,
    numbering: Numbering,
    /// The number delivered last, or the entry the follower started after.
    last: u64,
    /// Set by a message the follower couldn't number, after which it
    /// delivers nothing more.
    ended: bool,
}

/// The log a follower is on. Callers save it as JSON next to an entry number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "layout", rename_all = "snake_case")]
pub enum FollowedLog {
    /// A legacy session's own stream.
    Legacy,
    /// One incarnation of a cohort session's log. The incarnation alone
    /// identifies it: every location is minted with a fresh one, so two
    /// locations of a session never share an incarnation, whatever stream
    /// or prefix they name.
    Cohort { incarnation: String },
}

impl FollowedLog {
    pub(super) fn cohort(location: &CohortLocation) -> Self {
        Self::Cohort {
            incarnation: location.incarnation.clone(),
        }
    }
}

/// How a follower numbers the messages its consumer delivers.
enum Numbering {
    /// A legacy log's entry number is its stream sequence.
    StreamSequence,
    /// A cohort entry's number is the last token of its subject, under the
    /// location's prefix. A session created again gets a prefix of its own,
    /// so every subject under this one belongs to the location's
    /// incarnation.
    Subject(CohortLocation),
}

impl NatsSessionLog {
    /// The entries after entry `after`, in order, as they are appended.
    ///
    /// A legacy session's stream must exist. A cohort session's log is
    /// opened where a fresh read of its record puts it, whatever this
    /// process cached, so a follower never attaches to a location the
    /// session has left, and a closed location is a deleted transcript; a
    /// cohort follower pays one record read each time it is opened. It
    /// starts after entry `after`, which must still be there, or at the
    /// start of the prefix for 0.
    ///
    /// A cohort follower stays on the prefix it opened, so it never sees a
    /// session created again, which gets a prefix of its own. It ends with
    /// an error at an entry numbered no higher than the last one it
    /// delivered: the prefix was emptied behind the record's back and
    /// written again, or the consumer replayed it, and the follower cannot
    /// tell which. async-nats recreates an ordered consumer from the last
    /// stream sequence it delivered, or from the start of the filter when it
    /// has delivered nothing, whatever start it was configured with.
    ///
    /// `same_as` is the log an earlier follower of this cursor was on. An
    /// entry number means nothing in another log, so a follower opened again
    /// with it opens only that log: where the session was deleted and
    /// created again since, in another incarnation or the other layout,
    /// opening fails with [`LogEnded::CreatedAgain`], and where it was
    /// deleted, with [`LogEnded::Deleted`]. A legacy session whose stream
    /// is missing fails as it does without `same_as`. For an hour after a
    /// deletion the marker at the record's key could tell a deleted session
    /// from one whose stream is not there yet, but a follower does not ask:
    /// it creates nothing, and its callers classify stream-not-found.
    /// Without `same_as`, the follower opens whatever log the session has
    /// now.
    pub(crate) async fn follow_after(
        &self,
        client: &async_nats::Client,
        after: u64,
        same_as: Option<&FollowedLog>,
    ) -> Result<Follower> {
        off_stack(|| self.follow_existing(client, after, same_as)).await
    }

    async fn follow_existing(
        &self,
        client: &async_nats::Client,
        after: u64,
        same_as: Option<&FollowedLog>,
    ) -> Result<Follower> {
        match self.existing_same_as(same_as).await? {
            Existing::Legacy(stream) => {
                let deliver_policy = DeliverPolicy::ByStartSequence {
                    start_sequence: after + 1,
                };
                let messages =
                    follow_on(&stream, client, self.subject.clone(), deliver_policy).await?;
                Ok(Follower {
                    messages,
                    numbering: Numbering::StreamSequence,
                    last: after,
                    ended: false,
                })
            }
            Existing::Cohort(location) => {
                off_stack(|| self.follow_cohort(client, location, after)).await
            }
        }
    }

    /// The log the session has now, which fails with
    /// [`LogEnded::CreatedAgain`] where it isn't the one `same_as` names.
    pub(super) async fn existing_same_as(&self, same_as: Option<&FollowedLog>) -> Result<Existing> {
        let existing = self.existing_to_follow(same_as).await?;
        if same_as.is_some_and(|followed| *followed != existing.log()) {
            return Err(anyhow::Error::new(LogEndedError {
                storage_key: self.session_id.clone(),
                ended: LogEnded::CreatedAgain,
            }));
        }
        Ok(existing)
    }

    /// The log to follow, from the layout the cache names. A cached cohort
    /// location is only a hint that the record has one: a follower waits on
    /// its location for as long as it runs, and a cache entry never expires,
    /// so the record is read again before the follower opens. A follower
    /// that was on a cohort log reads the record whatever the cache says: a
    /// cache that lost the session answers legacy, and a missing stream
    /// would then be a stream-not-found error, not the deletion it is.
    async fn existing_to_follow(&self, same_as: Option<&FollowedLog>) -> Result<Existing> {
        if let Some(FollowedLog::Cohort { .. }) = same_as {
            return self.existing_after_fresh_read().await;
        }
        match resolve(&self.jetstream, &self.session_id, Freshness::Cached).await? {
            LogLocation::Legacy => self.own_stream_or_fresh().await,
            LogLocation::Cohort(_) => self.existing_after_fresh_read().await,
        }
    }

    async fn follow_cohort(
        &self,
        client: &async_nats::Client,
        location: CohortLocation,
        after: u64,
    ) -> Result<Follower> {
        let deliver_policy = if after == 0 {
            DeliverPolicy::All
        } else {
            let entry = cohort::entry(&self.jetstream, &location, after)
                .await?
                .ok_or_else(|| {
                    anyhow!(
                        "Entry {after} of session log '{}' is gone, so it can't be followed from there",
                        location.prefix
                    )
                })?;
            DeliverPolicy::ByStartSequence {
                start_sequence: entry.stream_seq + 1,
            }
        };
        let stream = cohort::open_stream(&self.jetstream, &location).await?;
        let messages =
            follow_on(&stream, client, location.entries_filter(), deliver_policy).await?;
        Ok(Follower {
            messages,
            numbering: Numbering::Subject(location),
            last: after,
            ended: false,
        })
    }
}

/// An ordered push consumer on `stream`'s messages on `filter_subject`.
async fn follow_on<I>(
    stream: &Stream<I>,
    client: &async_nats::Client,
    filter_subject: String,
    deliver_policy: DeliverPolicy,
) -> Result<Ordered> {
    let consumer = stream
        .create_consumer(OrderedConfig {
            // A push consumer is delivered to a subject, not pulled; an
            // ordered consumer still needs one of its own; `Default::default`
            // leaves this empty, which the server treats as "no push
            // subject" and then rejects for carrying an idle heartbeat
            // (`consumer idle heartbeat requires a push based consumer`).
            deliver_subject: client.new_inbox(),
            filter_subject,
            deliver_policy,
            ..Default::default()
        })
        .await?;
    Ok(consumer.messages().await?)
}

impl Follower {
    /// The log this follower is on.
    pub(crate) fn log(&self) -> FollowedLog {
        match &self.numbering {
            Numbering::StreamSequence => FollowedLog::Legacy,
            Numbering::Subject(location) => FollowedLog::cohort(location),
        }
    }

    /// The next entry, waiting for one to be appended. An error from the
    /// consumer is passed on; the caller decides whether to follow again.
    /// A message the follower can't take, such as an entry numbered no
    /// higher than the last one delivered, is the last answer: the prefix
    /// was emptied behind the record's back and written again, or the
    /// consumer replayed it, and either way what follows repeats numbers
    /// already delivered.
    pub(crate) async fn next(&mut self) -> Option<Result<Followed>> {
        if self.ended {
            return None;
        }
        let message = match self.messages.next().await? {
            Ok(message) => message,
            Err(error) => return Some(Err(error.into())),
        };
        let numbered = self.numbering.number(&message, self.last);
        match numbered {
            Ok(number) => self.last = number,
            Err(_) => self.ended = true,
        }
        Some(numbered.map(|number| Followed {
            number,
            payload: message.message.payload,
        }))
    }
}

impl Numbering {
    /// The number of `message`. A cohort entry must be numbered above
    /// `last`, the entry delivered before it; a legacy stream's sequences
    /// only ever rise.
    fn number(&self, message: &async_nats::jetstream::Message, last: u64) -> Result<u64> {
        match self {
            Self::StreamSequence => Ok(message
                .info()
                .map_err(|error| anyhow!("{error}"))?
                .stream_sequence),
            Self::Subject(location) => {
                let subject = message.subject.as_str();
                let number = location.entry_number(subject).ok_or_else(|| {
                    anyhow!(
                        "Message '{subject}' is outside session log '{}'",
                        location.prefix
                    )
                })?;
                if number <= last {
                    return Err(anyhow!(
                        "Session log '{}': entry {number} is not above the last one delivered, {last}; the log was started again or the consumer replayed it",
                        location.prefix
                    ));
                }
                Ok(number)
            }
        }
    }
}
