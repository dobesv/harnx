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
use super::NatsSessionLog;
use crate::session_log_layout::CohortLocation;
use anyhow::{anyhow, Result};
use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::consumer::{
    push::{Ordered, OrderedConfig},
    DeliverPolicy,
};
use async_nats::jetstream::stream::Stream;
use bytes::Bytes;
use futures_util::StreamExt;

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

/// How a follower numbers the messages its consumer delivers.
enum Numbering {
    /// A legacy log's entry number is its stream sequence.
    StreamSequence,
    /// A cohort entry's number is the last token of its subject, under
    /// `location`'s prefix. `incarnation` is how the message ids of entries
    /// appended under that location begin.
    Subject {
        location: CohortLocation,
        incarnation: String,
    },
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
    /// A cohort follower ends with an error at an entry appended under
    /// another incarnation of the session than the one it opened: the log
    /// was started again. It also ends with an error at an entry numbered no
    /// higher than the last one it delivered. That is a log started again
    /// or a replay, and the follower cannot tell which: async-nats recreates
    /// an ordered consumer from the last stream sequence it delivered, or
    /// from the start of the filter when it has delivered nothing, whatever
    /// start it was configured with.
    ///
    /// A follower opened again from an entry number alone cannot tell a log
    /// created again from the old one once the new log reaches that number:
    /// it resumes inside the new log and misses its earlier entries. A
    /// watcher that must survive a re-creation needs the incarnation carried
    /// with its cursor; nothing deletes a cohort log yet.
    pub(crate) async fn follow_after(
        &self,
        client: &async_nats::Client,
        after: u64,
    ) -> Result<Follower> {
        off_stack(|| self.follow_where_cached(client, after)).await
    }

    /// [`Self::follow_after`], from the layout the cache names. A cached
    /// cohort location is only a hint that the record has one: a follower
    /// waits on its location for as long as it runs, and a cache entry never
    /// expires, so the record is read again before the follower opens.
    async fn follow_where_cached(
        &self,
        client: &async_nats::Client,
        after: u64,
    ) -> Result<Follower> {
        let existing = match resolve(&self.jetstream, &self.session_id, Freshness::Cached).await? {
            LogLocation::Legacy => self.own_stream_or_fresh().await?,
            LogLocation::Cohort(_) => self.existing_after_fresh_read().await?,
        };
        match existing {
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
        let incarnation = location.message_id(&self.session_id, "");
        Ok(Follower {
            messages,
            numbering: Numbering::Subject {
                location,
                incarnation,
            },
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
    /// The next entry, waiting for one to be appended. An error from the
    /// consumer is passed on; the caller decides whether to follow again.
    /// A message the follower can't take, such as the first entry of a log
    /// started again or an entry replayed, is the last answer: what follows
    /// it belongs to another log or repeats this one.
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
    /// The number of `message`. A cohort entry must belong to the
    /// incarnation the follower opened and be numbered above `last`, the
    /// entry delivered before it; a legacy stream's sequences only ever
    /// rise.
    fn number(&self, message: &async_nats::jetstream::Message, last: u64) -> Result<u64> {
        match self {
            Self::StreamSequence => Ok(message
                .info()
                .map_err(|error| anyhow!("{error}"))?
                .stream_sequence),
            Self::Subject {
                location,
                incarnation,
            } => {
                let subject = message.subject.as_str();
                let number = location.entry_number(subject).ok_or_else(|| {
                    anyhow!(
                        "Message '{subject}' is outside session log '{}'",
                        location.prefix
                    )
                })?;
                let message_id = message
                    .headers
                    .as_ref()
                    .and_then(|headers| headers.get(NATS_MESSAGE_ID))
                    .map(|id| id.as_str());
                if cohort::of_another_incarnation(incarnation, message_id) {
                    return Err(anyhow!(
                        "Session log '{}' was started again: entry {number} was appended under another incarnation of the session",
                        location.prefix
                    ));
                }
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
