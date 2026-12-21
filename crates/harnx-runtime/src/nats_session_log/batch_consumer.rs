//! A bounded read of one log through an ephemeral pull consumer: created,
//! pulled one capped batch at a time, and deleted. The observer's forward
//! read and the session log loaders read through it.

use super::unopened::Unopened;
use super::{FORWARD_BATCH_BYTES, FORWARD_BATCH_MESSAGES};
use anyhow::{anyhow, bail, Context as _, Result};
use async_nats::jetstream::consumer::pull::{BatchConfig, Config};
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer};
use async_nats::jetstream::stream::{ConsumerErrorKind, Stream};
use async_nats::jetstream::{self};
use async_nats::{StatusCode, Subject, Subscriber};
use futures_util::StreamExt;
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::timeout;

/// How long a load waits for the broker to create its consumer, answer a
/// pull, or delete the consumer. A load that gives up goes on one entry at a
/// time, which is always safe, so a stuck server or a slow meta leader costs
/// it seconds rather than the read timeout. A forward read has nothing to
/// fall back to and waits the full read timeout.
pub(in crate::nats_session_log) const LOAD_CONSUMER_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the broker keeps a read's consumer with no pull for it. Reads
/// delete their consumers themselves; this removes one left behind. It is
/// long enough that a pass held up by a slow client keeps its consumer.
const INACTIVE_THRESHOLD: Duration = Duration::from_secs(5 * 60);

/// The broker ends a byte-capped pull with this when the next message
/// doesn't fit what is left of the cap, and keeps that message for the
/// next pull.
const SIZE_EXCEEDS_CAP: &str = "Message Size Exceeds MaxBytes";

/// The broker sends this after a pull that delivered all it asked for.
const BATCH_COMPLETED: &str = "Batch Completed";

/// How the broker ended a pull.
#[derive(Debug, PartialEq, Eq)]
enum PullEnd {
    /// It delivered all it was asked for.
    Delivered,
    /// The next message didn't fit what was left of the byte cap.
    TooLarge,
    /// Nothing more is there.
    Empty,
}

/// An open consumer, the batch it delivered that the read hasn't handed
/// out, and the consumer to delete when done.
// qual:allow(srp, god_struct) reason: "`finish` ends the delete guard's life early and needs nothing the pulls use; the guard stays a field so dropping a reading still deletes its consumer"
pub(in crate::nats_session_log) struct Reading {
    js: jetstream::Context,
    consumer: PullConsumer,
    /// Each pull is answered on its own subject under this inbox, so a
    /// status the broker sends after a pull that already delivered all it
    /// asked for, `409 Batch Completed`, is never taken for the next pull's
    /// answer.
    inbox: String,
    pulls: u64,
    /// How long each pull waits for its answers.
    bound: Duration,
    /// The pull sent and not yet answered in full. It lives here, not in
    /// the future reading its answers, so a read whose `next()` was
    /// cancelled finishes that pull before it sends another.
    in_flight: Option<InFlight>,
    replies: Subscriber,
    pub(in crate::nats_session_log) held: VecDeque<async_nats::Message>,
    /// The size of the held messages, as the broker counts them.
    pub(in crate::nats_session_log) held_bytes: usize,
    /// Dropped with the read, which deletes the consumer, unless
    /// [`Reading::finish`] already did.
    delete_on_drop: ReadConsumer,
}

struct InFlight {
    answers: Subject,
    batch: usize,
    received: usize,
}

/// The consumer a read deletes when it is done. Dropping it deletes the
/// consumer in the background; it exists from just before the consumer is
/// created, so a read cancelled while it is being opened leaves none behind.
struct ReadConsumer(Option<ConsumerName>);

struct ConsumerName {
    js: jetstream::Context,
    stream: String,
    name: String,
    /// How long each delete waits for the broker.
    bound: Duration,
    /// The broker answered the create. Until then the create may still be
    /// on its way, and the broker may handle a delete sent after it first.
    created: bool,
}

/// How long after a failed delete of a consumer whose create was never
/// answered the delete is tried again, in case the create landed after it.
const UNANSWERED_CREATE_RETRIES: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(500),
    Duration::from_secs(2),
];

impl Reading {
    /// Delete the consumer and wait for the broker to answer, at most the
    /// bound the consumer was opened with. A read on a runtime dropped right
    /// after it, such as a blocking load's, ends this way, since a delete
    /// left to the background would be cancelled with the runtime.
    ///
    /// The guard keeps the consumer's name until the broker confirms the
    /// delete, so a finish cancelled midway, as a load dropped by its
    /// caller's timeout is, or one whose delete failed or timed out, still
    /// leaves the delete to the dropped reading. Best effort: a consumer
    /// that delete misses too goes after its inactivity threshold.
    pub(in crate::nats_session_log) async fn finish(mut self: Box<Self>) {
        let deleted = match &self.delete_on_drop.0 {
            Some(consumer) => consumer.delete().await,
            None => true,
        };
        if deleted {
            self.delete_on_drop.0 = None;
        }
    }

    /// The next message the consumer delivered, pulling another batch once
    /// the held one is handed out, or `None` once the broker has nothing
    /// more to deliver.
    pub(in crate::nats_session_log) async fn take(&mut self) -> Result<Option<jetstream::Message>> {
        if self.held.is_empty() && !self.pull().await? {
            return Ok(None);
        }
        let message = self
            .held
            .pop_front()
            .context("The session log's consumer ended before the read's end")?;
        self.held_bytes = self.held_bytes.saturating_sub(message.length);
        Ok(Some(jetstream::Message {
            context: self.js.clone(),
            message,
        }))
    }

    /// Pull the next batch: `true` once some of it is held, `false` when
    /// the broker has nothing more. The broker refuses a message larger
    /// than the byte cap to every capped pull, ending each with nothing, so
    /// a capped pull refused that way is followed by one for that message
    /// alone, with no byte cap.
    async fn pull(&mut self) -> Result<bool> {
        if self.in_flight.is_none() {
            let messages = FORWARD_BATCH_MESSAGES.unsigned_abs() as usize;
            self.send(messages, FORWARD_BATCH_BYTES).await?;
        }
        let mut ended = self.receive().await?;
        if self.held.is_empty() && ended == PullEnd::TooLarge {
            self.send(1, 0).await?;
            ended = self.receive().await?;
        }
        match (self.held.is_empty(), ended) {
            (false, _) => Ok(true),
            (true, PullEnd::Empty) => Ok(false),
            (true, ended) => {
                bail!("The session log's consumer ended before the read's end ({ended:?})")
            }
        }
    }

    /// Ask for up to `batch` messages and `max_bytes` bytes (zero: no byte
    /// cap). The pull doesn't wait for messages: the broker answers at once
    /// with what it has.
    async fn send(&mut self, batch: usize, max_bytes: usize) -> Result<()> {
        let pull = BatchConfig {
            batch,
            max_bytes,
            no_wait: true,
            ..Default::default()
        };
        self.pulls += 1;
        let answers = Subject::from(format!("{}.{}", self.inbox, self.pulls));
        // Recorded before sending: a pull cancelled mid-send is waited for,
        // and fails the read if it never went out, rather than another
        // being sent beside one that did.
        self.in_flight = Some(InFlight {
            answers: answers.clone(),
            batch,
            received: 0,
        });
        timeout(self.bound, self.consumer.request_batch(pull, answers))
            .await
            .context("Timed out asking for more of the session log")?
            .context("Failed to ask for more of the session log")?;
        Ok(())
    }

    /// Hold what the broker sends for the pull in flight until it has sent
    /// all it was asked for or says why it stopped.
    async fn receive(&mut self) -> Result<PullEnd> {
        loop {
            let Some(pull) = &mut self.in_flight else {
                return Ok(PullEnd::Delivered);
            };
            if pull.received >= pull.batch {
                self.in_flight = None;
                return Ok(PullEnd::Delivered);
            }
            let bound = self.bound;
            let reply = timeout(bound, self.replies.next())
                .await
                .map_err(|_| anyhow!("Timed out after {bound:?} reading the session log"))?
                .context("The session log's consumer stopped answering")?;
            let status = reply.status.filter(|status| *status != StatusCode::OK);
            let Some(status) = status else {
                pull.received += 1;
                self.held_bytes += reply.length;
                self.held.push_back(reply);
                continue;
            };
            // A message keeps the subject it was stored under; only a status
            // carries the subject of the pull it answers.
            if reply.subject != pull.answers {
                continue;
            }
            self.in_flight = None;
            return match (status, reply.description.as_deref()) {
                (StatusCode::NOT_FOUND | StatusCode::TIMEOUT, _) => Ok(PullEnd::Empty),
                (StatusCode::REQUEST_TERMINATED, Some(SIZE_EXCEEDS_CAP)) => Ok(PullEnd::TooLarge),
                (StatusCode::REQUEST_TERMINATED, Some(BATCH_COMPLETED)) => Ok(PullEnd::Delivered),
                // No responders: the consumer is gone.
                (status, description) => bail!(
                    "The session log's consumer failed: {status} {}",
                    description.unwrap_or_default()
                ),
            };
        }
    }
}

impl ReadConsumer {
    fn new(js: jetstream::Context, stream: String, name: String, bound: Duration) -> Self {
        Self(Some(ConsumerName {
            js,
            stream,
            name,
            bound,
            created: false,
        }))
    }

    /// The broker created the consumer.
    fn created(mut self) -> Self {
        if let Some(consumer) = &mut self.0 {
            consumer.created = true;
        }
        self
    }

    /// The broker refused to create the consumer, so there is none to
    /// delete.
    fn forget(mut self) {
        self.0 = None;
    }
}

/// Best effort: a consumer left behind goes when it has been idle for its
/// inactivity threshold, as does one released outside a runtime.
impl Drop for ReadConsumer {
    fn drop(&mut self) {
        if let (Some(consumer), Ok(runtime)) =
            (self.0.take(), tokio::runtime::Handle::try_current())
        {
            runtime.spawn(async move { consumer.delete().await });
        }
    }
}

impl ConsumerName {
    /// Delete the consumer: `true` once the broker confirmed it. One whose
    /// create was never answered may not exist yet, so a failed delete of
    /// it is tried again a few times.
    async fn delete(&self) -> bool {
        let retries: &[Duration] = if self.created {
            &[]
        } else {
            &UNANSWERED_CREATE_RETRIES
        };
        if self.try_delete().await {
            return true;
        }
        for &delay in retries {
            tokio::time::sleep(delay).await;
            if self.try_delete().await {
                return true;
            }
        }
        log::debug!(
            "Could not delete consumer '{}' on stream '{}' after a read",
            self.name,
            self.stream
        );
        false
    }

    async fn try_delete(&self) -> bool {
        let deleted = timeout(
            self.bound,
            self.js
                .delete_consumer_from_stream(&self.name, &self.stream),
        )
        .await;
        matches!(deleted, Ok(Ok(_)))
    }
}

/// What a read's consumer delivers, and how long its create, each pull's
/// answers and its delete wait for the broker: `READ_TIMEOUT` for a read
/// that fails without the consumer, [`LOAD_CONSUMER_TIMEOUT`] for a load
/// that goes on without it.
pub(in crate::nats_session_log) struct ConsumerRead<'a> {
    /// The stream's name, which the consumer's delete needs.
    pub(in crate::nats_session_log) stream_name: &'a str,
    /// The subject it delivers messages on; empty for every message in the
    /// stream.
    pub(in crate::nats_session_log) filter_subject: String,
    pub(in crate::nats_session_log) start_sequence: u64,
    pub(in crate::nats_session_log) bound: Duration,
}

/// An ephemeral pull consumer on `stream`'s messages on the read's filter
/// subject, or on all of them, from its start sequence, and how many messages it had to
/// deliver when it was opened. It keeps no acknowledgement state and one
/// in-memory replica.
///
/// The reply subscription comes first and the consumer is named here, so
/// the handle that deletes it exists before the broker creates it: a read
/// cancelled at any point while it opens leaves no consumer behind.
pub(in crate::nats_session_log) async fn open_consumer<I>(
    js: jetstream::Context,
    stream: &Stream<I>,
    read: ConsumerRead<'_>,
) -> Result<(Box<Reading>, u64), Unopened> {
    let ConsumerRead {
        stream_name,
        filter_subject,
        start_sequence,
        bound,
    } = read;
    let client = js.client();
    let inbox = client.new_inbox();
    let replies = timeout(bound, client.subscribe(format!("{inbox}.*")))
        .await
        .map_err(|_| anyhow!("Timed out"))
        .and_then(|subscribed| subscribed.map_err(anyhow::Error::new))
        .context("Failed to start reading the session log")
        .map_err(Unopened::failed)?;
    let name = format!("harnx-read-{}", uuid::Uuid::new_v4().simple());
    let to_delete = ReadConsumer::new(js.clone(), stream_name.to_owned(), name.clone(), bound);
    let config = Config {
        name: Some(name),
        filter_subject,
        deliver_policy: DeliverPolicy::ByStartSequence { start_sequence },
        ack_policy: AckPolicy::None,
        inactive_threshold: INACTIVE_THRESHOLD,
        num_replicas: 1,
        memory_storage: true,
        ..Default::default()
    };
    let (consumer, to_delete) = create(stream, config, to_delete, bound).await?;
    let pending = consumer.cached_info().num_pending;
    Ok((
        Box::new(Reading {
            js,
            consumer,
            inbox,
            pulls: 0,
            bound,
            in_flight: None,
            replies,
            held: VecDeque::new(),
            held_bytes: 0,
            delete_on_drop: to_delete,
        }),
        pending,
    ))
}

/// Ask the broker to create the consumer `config` names, waiting at most
/// `bound`: the consumer, and `to_delete` marked created. A create refused
/// outright leaves nothing to delete; after one that timed out or failed
/// in transit the consumer may yet exist, and dropping `to_delete` removes
/// it.
async fn create<I>(
    stream: &Stream<I>,
    config: Config,
    to_delete: ReadConsumer,
    bound: Duration,
) -> Result<(PullConsumer, ReadConsumer), Unopened> {
    let error = match timeout(bound, stream.create_consumer(config)).await {
        Ok(Ok(consumer)) => return Ok((consumer, to_delete.created())),
        Ok(Err(error)) => error,
        Err(_) => {
            return Err(Unopened::failed(anyhow!(
                "Timed out opening a consumer to read the session log"
            )))
        }
    };
    let kind = error.kind();
    if matches!(
        kind,
        ConsumerErrorKind::JetStream(_)
            | ConsumerErrorKind::InvalidName
            | ConsumerErrorKind::InvalidConsumerType
    ) {
        to_delete.forget();
    }
    let error =
        anyhow::Error::new(error).context("Failed to open a consumer to read the session log");
    Err(match kind {
        ConsumerErrorKind::JetStream(_) => Unopened::refused(error),
        _ => Unopened::failed(error),
    })
}
