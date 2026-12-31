// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding out which threads have messages.

use super::{worker::Worker, HandleDm, Inbox, CONSUMER, STREAM};
use crate::nats::is_past_the_end;
use anyhow::Result;
use async_nats::jetstream::consumer::{pull, Consumer};
use futures_util::StreamExt;
use std::{sync::Arc, time::Duration};
use tokio::{task::JoinSet, time::Instant};
use tokio_util::sync::CancellationToken;

/// Most threads one replica handles at a time.
pub const MAX_THREADS_AT_ONCE: usize = 32;

/// How long one request for deliveries stays open. A request is lost when the connection breaks,
/// so this is also how long the replica can then stay without deliveries.
const PULL_TIME: Duration = Duration::from_secs(5);
/// The pause after NATS refused to deliver.
const PULL_RETRY_DELAY: Duration = Duration::from_secs(1);
/// How long handing threads over may take once their handlers were stopped.
const HAND_OVER_TIME: Duration = Duration::from_secs(2);

/// Hand the stored messages to `handler` until `shutdown`, together with every other replica that
/// does the same.
///
/// Each thread's messages are handled one at a time and in the order they were stored. After
/// `shutdown` no message is started, and the running ones have 15 s to finish.
pub async fn run_inbox<H: HandleDm>(
    inbox: Inbox,
    handler: Arc<H>,
    shutdown: CancellationToken,
) -> Result<()> {
    let Some(consumer) = shutdown.run_until_cancelled(inbox.ensure_consumer()).await else {
        return Ok(());
    };
    let give_up = CancellationToken::new();
    let worker = Worker::new(inbox.clone(), handler, shutdown.clone(), give_up.clone());
    let mut intake = Intake {
        inbox,
        consumer: consumer?,
        worker: Arc::new(worker),
        threads: JoinSet::new(),
    };
    shutdown.run_until_cancelled(intake.receive()).await;
    intake.finish(give_up).await;
    Ok(())
}

struct Intake<H> {
    inbox: Inbox,
    consumer: Consumer<pull::Config>,
    worker: Arc<Worker<H>>,
    /// The deliveries being answered.
    threads: JoinSet<()>,
}

impl<H: HandleDm> Intake<H> {
    /// Never ends by itself, whatever happens to the broker.
    async fn receive(&mut self) {
        let mut checked = Instant::now();
        loop {
            let pulled = self.pull().await;
            if pulled.is_ok() && checked.elapsed() < self.inbox.timings.consumer_check {
                continue;
            }
            if let Err(error) = &pulled {
                log::warn!("NATS delivers no Slack messages, trying again: {error:#}");
                tokio::time::sleep(PULL_RETRY_DELAY).await;
            }
            if let Err(error) = self.repair_consumer(pulled.is_err()).await {
                log::warn!("the consumer for Slack messages can't be repaired: {error:#}");
            }
            checked = Instant::now();
        }
    }

    /// Ask for as many deliveries as there are free places, and wait a while for them. A place
    /// that becomes free meanwhile counts from the next request on, which comes no later than the
    /// delivery that takes the last place asked for.
    async fn pull(&mut self) -> Result<()> {
        while self.threads.try_join_next().is_some() {}
        if self.threads.len() >= MAX_THREADS_AT_ONCE {
            self.threads.join_next().await;
        }
        let request = self.consumer.batch();
        let mut deliveries = request
            .max_messages(MAX_THREADS_AT_ONCE - self.threads.len())
            .expires(PULL_TIME)
            .messages()
            .await?;
        while let Some(delivery) = deliveries.next().await {
            let delivery = delivery.map_err(anyhow::Error::from_boxed)?;
            let worker = self.worker.clone();
            self.threads
                .spawn(async move { worker.answer(delivery).await });
        }
        Ok(())
    }

    /// Replace a consumer that delivers nothing any more. `failed` says that a request to it did.
    async fn repair_consumer(&mut self, failed: bool) -> Result<()> {
        let checking = is_past_the_end(&self.inbox.js, &self.consumer, STREAM);
        let past_the_end = checking.await.unwrap_or(false);
        if past_the_end {
            log::warn!("the consumer for Slack messages is past the end of its stream");
            let js = &self.inbox.js;
            js.delete_consumer_from_stream(CONSUMER, STREAM).await?;
        }
        if failed || past_the_end {
            self.consumer = self.inbox.ensure_consumer().await?;
        }
        Ok(())
    }

    async fn finish(mut self, give_up: CancellationToken) {
        let time = self.inbox.timings.shutdown;
        if !self.threads_end_within(time).await {
            log::warn!("Slack messages are still being handled, leaving them to other replicas");
            give_up.cancel();
            self.threads_end_within(HAND_OVER_TIME).await;
        }
        // The answers to NATS are only queued so far, and the process may end now.
        let client = self.inbox.js.client();
        if !matches!(
            tokio::time::timeout(HAND_OVER_TIME, client.flush()).await,
            Ok(Ok(()))
        ) {
            log::warn!("NATS may not know yet which Slack messages were left");
        }
    }

    async fn threads_end_within(&mut self, time: Duration) -> bool {
        let all = async { while self.threads.join_next().await.is_some() {} };
        tokio::time::timeout(time, all).await.is_ok()
    }
}
