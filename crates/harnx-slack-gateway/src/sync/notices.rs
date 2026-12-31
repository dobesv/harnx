// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding out which sessions have something new.

use super::{answer::Answerer, SyncDeps};
use crate::{nats::is_past_the_end, prompt::LISTENER};
use anyhow::Result;
use async_nats::jetstream::consumer::{pull, Consumer};
use futures_util::{future::join_all, StreamExt};
use harnx_runtime::session_notices::{self, storage_key_of, STREAM};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::{Id, JoinError, JoinSet},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

/// The most notices to ask for at once.
const BATCH: usize = 32;
/// How long one request for notices stays open. A request is lost when the connection breaks, so
/// this is also how long the replica can then stay without notices. The places it holds are not
/// free for a session's other threads meanwhile.
const PULL_TIME: Duration = Duration::from_secs(5);
/// The pause after NATS refused to deliver.
const PULL_RETRY_DELAY: Duration = Duration::from_secs(1);
/// How long telling NATS about unfinished sessions may take in the end.
const LAST_WORDS: Duration = Duration::from_secs(3);

/// Follow the sessions that NATS tells about, for each of their threads, until `shutdown`. Other
/// replicas do the same. No more than `max_threads` threads are followed at a time.
///
/// After `shutdown` the threads are handed over to other replicas.
pub async fn run_sync(
    deps: Arc<SyncDeps>,
    max_threads: usize,
    shutdown: CancellationToken,
) -> Result<()> {
    let opening = open_consumer(&deps);
    let Some(consumer) = shutdown.run_until_cancelled(opening).await else {
        return Ok(());
    };
    let places = Arc::new(Semaphore::new(max_threads));
    let answerer = Answerer::new(deps.clone(), places.clone(), shutdown.clone());
    let mut notices = Notices {
        deps,
        consumer: consumer?,
        places,
        answerer: Arc::new(answerer),
        tasks: JoinSet::new(),
        sessions: HashMap::new(),
    };
    shutdown.run_until_cancelled(notices.receive()).await;
    notices.finish().await;
    Ok(())
}

async fn open_consumer(deps: &SyncDeps) -> Result<Consumer<pull::Config>> {
    let harnx = &deps.harnx;
    session_notices::consumer(&harnx.js, harnx.replicas, LISTENER).await
}

struct Notices {
    deps: Arc<SyncDeps>,
    consumer: Consumer<pull::Config>,
    /// One for each thread that can still be followed.
    places: Arc<Semaphore>,
    answerer: Arc<Answerer>,
    /// The notices being answered.
    tasks: JoinSet<()>,
    /// The storage key of the session that each task is about.
    sessions: HashMap<Id, String>,
}

impl Notices {
    /// Never ends by itself, whatever happens to the broker.
    async fn receive(&mut self) {
        let mut checked = Instant::now();
        loop {
            let pulled = self.pull().await;
            if pulled.is_ok() && checked.elapsed() < self.deps.timings.consumer_check {
                continue;
            }
            if let Err(error) = &pulled {
                log::warn!("NATS delivers no session notices, trying again: {error:#}");
                tokio::time::sleep(PULL_RETRY_DELAY).await;
            }
            if let Err(error) = self.repair_consumer(pulled.is_err()).await {
                log::warn!("the consumer for session notices can't be repaired: {error:#}");
            }
            checked = Instant::now();
        }
    }

    /// Ask for as many notices as there are free places, and wait a while for them.
    async fn pull(&mut self) -> Result<()> {
        while let Some(ended) = self.tasks.try_join_next_with_id() {
            self.remove(ended);
        }
        let mut places = self.free_places().await?;
        let request = self.consumer.batch();
        let mut deliveries = request
            .max_messages(places.num_permits())
            .expires(PULL_TIME)
            .messages()
            .await?;
        while let Some(delivery) = deliveries.next().await {
            let delivery = delivery.map_err(anyhow::Error::from_boxed)?;
            let key = storage_key_of(&delivery.subject).map(str::to_owned);
            let place = places.split(1);
            let answerer = self.answerer.clone();
            let task = async move { answerer.answer(delivery, place).await };
            let task = self.tasks.spawn(task);
            self.sessions.extend(key.map(|key| (task.id(), key)));
        }
        Ok(())
    }

    /// At least one place. Whoever waited longer gets one first.
    async fn free_places(&self) -> Result<OwnedSemaphorePermit> {
        let mut places = self.places.clone().acquire_owned().await?;
        while places.num_permits() < BATCH {
            let Ok(another) = self.places.clone().try_acquire_owned() else {
                break;
            };
            places.merge(another);
        }
        Ok(places)
    }

    fn remove(&mut self, ended: Result<(Id, ()), JoinError>) {
        let id = match ended {
            Ok((id, ())) => id,
            Err(error) => {
                log::error!("following a session panicked, NATS will bring it up again");
                error.id()
            }
        };
        self.sessions.remove(&id);
    }

    /// Replace a consumer that delivers nothing any more. `failed` says that a request to it did.
    async fn repair_consumer(&mut self, failed: bool) -> Result<()> {
        let js = &self.deps.harnx.js;
        let checking = is_past_the_end(js, &self.consumer, STREAM);
        let past_the_end = checking.await.unwrap_or(false);
        if past_the_end {
            log::warn!("the consumer for session notices is past the end of its stream");
            js.delete_consumer_from_stream(LISTENER, STREAM).await?;
        }
        if failed || past_the_end {
            self.consumer = open_consumer(&self.deps).await?;
        }
        Ok(())
    }

    async fn finish(mut self) {
        let time = self.deps.timings.shutdown;
        let all = async {
            while let Some(ended) = self.tasks.join_next_with_id().await {
                self.remove(ended);
            }
        };
        if tokio::time::timeout(time, all).await.is_err() {
            log::warn!("some sessions are still being handed over, leaving them as they are");
            // This lets go of their leases too.
            self.tasks.shutdown().await;
        }
        // The answers to NATS are only queued so far, and the process may end now.
        let client = self.deps.harnx.js.client();
        let last_words = async {
            let left = self.sessions.values();
            let told = left.map(|session| self.deps.announce(session));
            let told = join_all(told).await.into_iter().all(|told| told.is_ok());
            client.flush().await.is_ok() && told
        };
        if tokio::time::timeout(LAST_WORDS, last_words).await != Ok(true) {
            log::warn!("NATS may not know yet which sessions were left");
        }
    }
}
