//! Keeps a worker's activation pull stream on a consumer that exists and can
//! deliver, for as long as the worker runs.
//!
//! A pull request names its stream and consumer and nothing more, so when an
//! operator or a broker recovery deletes either one, pulling again through the
//! same handle never succeeds. A consumer can also outlive its stream: after a
//! cluster recovery the stream may start over while the consumer keeps its old
//! position, and then the server accepts pulls but delivers nothing.

use super::activation_transport::ensure_activation_consumer;
use super::daemon::WorkerStartup;
use super::daemon_config::WorkerDaemonConfig;
use anyhow::{anyhow, Result};
use async_nats::jetstream::{
    self,
    consumer::{pull, Consumer},
    context::{ConsumerInfoErrorKind, GetStreamErrorKind},
    ErrorCode,
};
use futures_util::{
    stream::{self, BoxStream},
    StreamExt, TryStreamExt,
};
use std::fmt::Display;
use std::time::Duration;

/// How often an open pull stream checks that its consumer can still deliver.
/// The broker reports a deleted consumer itself, unless the worker was
/// disconnected at the time, but never one that sits past the stream's end.
pub(super) const CONSUMER_CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// On a replicated stream the consumer and the stream can be led by different
/// servers, so one reading could catch the stream's a moment behind.
const POSITION_RECHECK_DELAY: Duration = Duration::from_secs(1);
/// The most activations a worker holds before it has admitted them.
const MAX_MESSAGES_PER_PULL: usize = 8;
/// The retry delay doubles up to this multiple of the first one.
const MAX_RETRY_DELAY_FACTOR: u32 = 8;

/// Why a consumer can't deliver the activations its stream holds.
#[derive(Debug)]
pub(super) enum ConsumerFault {
    /// The consumer is gone, or its whole stream is.
    Missing,
    /// The consumer waits for sequences the stream hasn't reached.
    AheadOfStream { delivered: u64, last: u64 },
}

impl Display for ConsumerFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => formatter.write_str("the activation consumer no longer exists"),
            Self::AheadOfStream { delivered, last } => write!(
                formatter,
                "the activation consumer is at sequence {delivered}, past the last sequence {last} of its stream"
            ),
        }
    }
}

/// Ask the broker whether `consumer` can deliver. `None` also covers a broker
/// that didn't answer, because an outage is no reason to replace a consumer.
pub(super) async fn consumer_fault(
    jetstream: &jetstream::Context,
    consumer: &Consumer<pull::Config>,
) -> Option<ConsumerFault> {
    let first = read_consumer_fault(jetstream, consumer).await;
    if !matches!(first, Some(ConsumerFault::AheadOfStream { .. })) {
        return first;
    }
    tokio::time::sleep(POSITION_RECHECK_DELAY).await;
    read_consumer_fault(jetstream, consumer).await
}

async fn read_consumer_fault(
    jetstream: &jetstream::Context,
    consumer: &Consumer<pull::Config>,
) -> Option<ConsumerFault> {
    let info = match consumer.get_info().await {
        Ok(info) => info,
        Err(error) => {
            return matches!(
                error.kind(),
                ConsumerInfoErrorKind::NotFound | ConsumerInfoErrorKind::StreamNotFound
            )
            .then_some(ConsumerFault::Missing)
        }
    };
    // The stream is read second: its last sequence only grows, so activations
    // delivered between the two reads can't make the consumer look ahead.
    match jetstream.get_stream(&info.stream_name).await {
        Ok(stream) => {
            let delivered = info.delivered.stream_sequence;
            let last = stream.cached_info().state.last_sequence;
            (delivered > last).then_some(ConsumerFault::AheadOfStream { delivered, last })
        }
        Err(error) => matches!(
            error.kind(),
            GetStreamErrorKind::JetStream(error) if error.error_code() == ErrorCode::STREAM_NOT_FOUND
        )
        .then_some(ConsumerFault::Missing),
    }
}

/// Resolve once `consumer` can't deliver, with the reason.
async fn watch_consumer(
    jetstream: jetstream::Context,
    consumer: Consumer<pull::Config>,
    check_interval: Duration,
) -> anyhow::Error {
    loop {
        tokio::time::sleep(check_interval).await;
        if let Some(fault) = consumer_fault(&jetstream, &consumer).await {
            return anyhow!("{fault}");
        }
    }
}

pub(super) type ActivationMessages = BoxStream<'static, Result<jetstream::Message>>;

/// Opens the worker's activation pull stream, replacing the consumer first
/// when an earlier stream ended because that consumer can't deliver.
pub(super) struct ActivationReceiver {
    jetstream: jetstream::Context,
    pub(super) daemon: WorkerDaemonConfig,
    pub(super) consumer: Consumer<pull::Config>,
    opened: bool,
}

impl ActivationReceiver {
    /// `daemon` carries the replica count a recreated stream gets.
    pub(super) fn new(startup: &WorkerStartup, daemon: WorkerDaemonConfig) -> Self {
        Self {
            jetstream: startup.jetstream.clone(),
            daemon,
            consumer: startup.consumer.clone(),
            opened: false,
        }
    }

    /// Open a pull stream that never just ends: when the broker closes it or
    /// its consumer stops being able to deliver, the last item is an error.
    pub(super) async fn open(&mut self) -> Result<ActivationMessages> {
        // Startup has just ensured the consumer the first stream uses.
        if self.opened {
            self.replace_faulty_consumer().await?;
        }
        self.opened = true;
        let messages = harnx_metrics::time_nats_operation(
            "consumer_fetch",
            self.consumer
                .stream()
                .max_messages_per_batch(MAX_MESSAGES_PER_PULL)
                .messages(),
        )
        .await?;
        let closed = stream::once(async { Err(anyhow!("the pull stream closed")) });
        let fault = watch_consumer(
            self.jetstream.clone(),
            self.consumer.clone(),
            self.daemon.activation_consumer_check_interval,
        );
        Ok(stream::select(
            messages.map_err(anyhow::Error::from).chain(closed),
            stream::once(async { Err(fault.await) }),
        )
        .boxed())
    }

    async fn replace_faulty_consumer(&mut self) -> Result<()> {
        if let Some(fault) = consumer_fault(&self.jetstream, &self.consumer).await {
            self.consumer = ensure_activation_consumer(&self.jetstream, &self.daemon).await?;
            log::info!("replaced the worker's activation consumer: {fault}");
        }
        Ok(())
    }
}

/// Paces the attempts to reopen a failing activation stream and logs the first
/// failure and the recovery instead of every attempt.
pub(super) struct ReopenPolicy {
    first_delay: Duration,
    failures: u32,
}

impl ReopenPolicy {
    pub(super) fn new(first_delay: Duration) -> Self {
        Self {
            first_delay,
            failures: 0,
        }
    }

    /// Record a failed attempt; returns how long to wait before the next one.
    pub(super) fn failed(&mut self, error: &impl Display) -> Duration {
        let level = if self.failures == 0 {
            log::Level::Warn
        } else {
            log::Level::Debug
        };
        log::log!(
            level,
            "worker activation stream failed; reopening: {error:#}"
        );
        let factor = 2_u32.saturating_pow(self.failures);
        self.failures = self.failures.saturating_add(1);
        self.first_delay * factor.min(MAX_RETRY_DELAY_FACTOR)
    }

    /// Whether the last attempt failed and nothing has shown since that the
    /// stream works again.
    pub(super) fn is_recovering(&self) -> bool {
        self.failures > 0
    }

    /// How long a reopened stream must go without an error to count as
    /// working. A pull the broker can't serve fails well before this.
    pub(super) fn settle_time(&self) -> Duration {
        self.first_delay * MAX_RETRY_DELAY_FACTOR
    }

    /// Record that the stream works. Does nothing unless it was failing.
    pub(super) fn recovered(&mut self) {
        if self.is_recovering() {
            log::info!(
                "worker activation stream recovered after {} failed attempts",
                self.failures
            );
            self.failures = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ReopenPolicy;
    use std::time::Duration;

    #[test]
    fn reopen_delay_grows_to_a_limit_and_starts_over_after_a_recovery() {
        let first = Duration::from_millis(250);
        let mut policy = ReopenPolicy::new(first);
        let delays: Vec<_> = (0..40).map(|_| policy.failed(&"no responders")).collect();
        assert_eq!(delays[0], first);
        assert!(delays.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(delays.last(), Some(&Duration::from_secs(2)));
        assert!(policy.is_recovering());

        policy.recovered();
        assert!(!policy.is_recovering());
        assert_eq!(policy.failed(&"no responders"), first);
    }
}
