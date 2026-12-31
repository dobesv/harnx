// SPDX-License-Identifier: MIT OR Apache-2.0

//! The DMs that wait to be handled, in a JetStream stream that every replica reads.
//!
//! The stream holds the messages, and one leaves it only after it was handled. The consumer only
//! tells the replicas which threads to look at. That keeps a thread in order: whatever a delivery
//! is about, its receiver starts with the thread's oldest message.

mod event;
mod intake;
mod subject;
mod worker;

pub use event::{dm_from_push, DmEvent};
pub use intake::{run_inbox, MAX_THREADS_AT_ONCE};

use anyhow::{ensure, Context, Result};
use async_nats::jetstream::{
    self,
    consumer::{pull, AckPolicy, Consumer, DeliverPolicy},
    context::CreateStreamErrorKind,
    message::PublishMessage,
    stream::{Config, DiscardPolicy, RetentionPolicy, StorageType, Stream},
    ErrorCode,
};
use harnx_nats_common::recovery;
use std::{future::Future, time::Duration};

pub const STREAM: &str = "HARNX_SLACK_EVENTS";
pub const CONSUMER: &str = "gateway";

/// How long a message waits for a gateway that can handle it.
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Slack sends an event it got no acknowledgement for again, the last time after about 6 minutes.
const DUPLICATE_WINDOW: Duration = Duration::from_secs(10 * 60);

/// What the gateway does with a DM.
///
/// Handling has to be safe to repeat, also after it was cut off half way. This replica drops the
/// future when it shuts down or loses the thread, and a replica can die at any moment. The message
/// is then handled again, here or elsewhere.
pub trait HandleDm: Send + Sync + 'static {
    fn handle(&self, event: DmEvent, attempt: Attempt) -> impl Future<Output = Handled> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handled {
    Done,
    /// Try the message again later. The thread's later messages wait for it.
    Retry,
    /// It failed on its last attempt.
    GivenUp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    Normal,
    /// The message has waited too long. It is removed after this, whatever comes of it.
    Last,
}

/// Tests shorten these.
#[derive(Clone, Debug)]
pub struct InboxTimings {
    /// The longest that storing a message may take. Slack waits 3 s for the acknowledgement.
    pub save: Duration,
    /// How long the broker waits for a sign of life from a replica before it tells another one
    /// about the thread.
    pub ack_wait: Duration,
    /// The same for the lease on a thread. NATS counts it in whole seconds.
    pub lease: Duration,
    /// The wait before looking again at a thread that another replica is handling.
    pub busy_delay: Duration,
    /// The wait before trying a message again.
    pub retry_delay: Duration,
    /// The age at which a message gets its last attempt.
    pub last_attempt_age: Duration,
    /// How long running handlers may go on after shutdown was asked for.
    pub shutdown: Duration,
    /// How often to check that the consumer can still deliver.
    pub consumer_check: Duration,
}

const DEFAULT_TIMINGS: InboxTimings = InboxTimings {
    save: Duration::from_millis(2500),
    ack_wait: Duration::from_secs(30),
    lease: Duration::from_secs(30),
    busy_delay: Duration::from_secs(2),
    retry_delay: Duration::from_secs(5),
    last_attempt_age: Duration::from_secs(15 * 60),
    shutdown: Duration::from_secs(15),
    consumer_check: Duration::from_secs(60),
};

impl Default for InboxTimings {
    fn default() -> Self {
        DEFAULT_TIMINGS
    }
}

#[derive(Clone)]
pub struct Inbox {
    js: jetstream::Context,
    replicas: usize,
    timings: InboxTimings,
}

impl Inbox {
    /// Open the stream, creating it with `replicas` copies when it is missing. An existing one
    /// keeps the copies it has.
    pub async fn open(js: &jetstream::Context, replicas: usize) -> Result<Self> {
        let inbox = Self {
            js: js.clone(),
            replicas,
            timings: InboxTimings::default(),
        };
        inbox.ensure_stream().await?;
        Ok(inbox)
    }

    pub fn with_timings(mut self, timings: InboxTimings) -> Self {
        self.timings = timings;
        self
    }

    /// Store a message. Storing one again within 10 minutes does nothing, because Slack can send
    /// an event more than once.
    pub async fn save(&self, event: &DmEvent) -> Result<()> {
        let subject = subject::of(&event.thread)?;
        let message = PublishMessage::build()
            .message_id(&event.event_id)
            .payload(serde_json::to_vec(event)?.into());
        let stored = async { self.js.send_publish(subject, message).await?.await };
        tokio::time::timeout(self.timings.save, stored)
            .await
            .context("NATS didn't confirm in time that the message is stored")??;
        Ok(())
    }

    /// How many messages are stored, also those being handled. This is one request to NATS.
    pub async fn waiting(&self) -> Result<u64> {
        let stream = self.js.get_stream(STREAM).await?;
        Ok(stream.cached_info().state.messages)
    }

    /// The stream, without asking the broker for it.
    async fn stream(&self) -> Result<Stream<()>> {
        Ok(self.js.get_stream_no_info(STREAM).await?)
    }

    /// Creating the stream comes before looking it up, because a cluster can leave a lookup
    /// unanswered while another replica creates the stream.
    async fn ensure_stream(&self) -> Result<()> {
        let wanted = stream_config(self.replicas);
        let found = recovery::read(|| async {
            match self.js.create_stream(wanted.clone()).await {
                Ok(stream) => Ok(stream.cached_info().config.clone()),
                Err(error) if exists_already(&error.kind()) => {
                    let stream = self.js.get_stream(STREAM).await?;
                    Ok(stream.cached_info().config.clone())
                }
                Err(error) => Err(anyhow::Error::from(error)),
            }
        })
        .await
        .with_context(|| format!("create or open the stream {STREAM}"))?;
        check_stream(&found, &wanted)
    }

    /// The consumer all replicas share, created when it is missing. The stream too, because a
    /// cluster can lose both.
    async fn ensure_consumer(&self) -> Result<Consumer<pull::Config>> {
        self.ensure_stream().await?;
        let config = pull::Config {
            durable_name: Some(CONSUMER.into()),
            deliver_policy: DeliverPolicy::All,
            ack_policy: AckPolicy::Explicit,
            ack_wait: self.timings.ack_wait,
            max_deliver: -1,
            // The default limit counts messages that wait for another try, so one full thread
            // could hold up all others.
            max_ack_pending: -1,
            ..Default::default()
        };
        recovery::read(|| self.js.create_consumer_on_stream(config.clone(), STREAM))
            .await
            .with_context(|| format!("create the consumer {CONSUMER} on the stream {STREAM}"))
    }
}

fn stream_config(replicas: usize) -> Config {
    Config {
        name: STREAM.into(),
        subjects: vec![subject::ALL.into()],
        // The consumer's acknowledgements must not remove anything.
        retention: RetentionPolicy::Limits,
        discard: DiscardPolicy::Old,
        max_age: MAX_AGE,
        duplicate_window: DUPLICATE_WINDOW,
        storage: StorageType::File,
        num_replicas: replicas,
        ..Default::default()
    }
}

fn exists_already(error: &CreateStreamErrorKind) -> bool {
    matches!(error, CreateStreamErrorKind::JetStream(error)
        if error.error_code() == ErrorCode::STREAM_NAME_EXIST)
}

/// Refuse a stream that would lose messages or can't let go of them.
fn check_stream(found: &Config, wanted: &Config) -> Result<()> {
    ensure!(
        found.subjects == wanted.subjects
            && found.retention == wanted.retention
            && found.max_messages_per_subject <= 0
            && !found.deny_delete,
        "the stream {STREAM} exists with settings the gateway can't use: \
         subjects {:?}, retention {:?}, max_messages_per_subject {}, deny_delete {}",
        found.subjects,
        found.retention,
        found.max_messages_per_subject,
        found.deny_delete
    );
    Ok(())
}
