// SPDX-License-Identifier: MIT OR Apache-2.0

//! Running the gateway's parts together, and stopping them in order.

use crate::{
    cli::Settings,
    harnx::Harnx,
    inbox::{run_inbox, Inbox},
    metrics,
    person::People,
    prompt::DmHandler,
    records::Records,
    slack::{socket::Socket, Slack},
    sweep::run_sweep,
    sync::{run_sync, SyncDeps, SyncTimings},
};
use anyhow::{anyhow, Result};
use async_nats::connection::State;
use harnx_healthz::Readiness;
use std::{collections::HashMap, convert::Infallible, future::Future, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    task::{Id, JoinError, JoinSet},
};
use tokio_util::sync::CancellationToken;

/// How long the connections to Slack may take to end. Storing and acknowledging a message that
/// just came takes most of it. Slack sends one again that isn't acknowledged.
const SOCKETS_TIME: Duration = Duration::from_secs(4);
/// How long the other parts may take after that. Each limits itself, to 19 s at most, but a step
/// without a limit of its own must not hold up the process until it is killed.
const PARTS_TIME: Duration = Duration::from_secs(20);
/// How often to look whether NATS is connected. This asks nobody.
const NATS_CHECK: Duration = Duration::from_secs(1);
/// How often to ask NATS how many messages wait.
const WAITING_CHECK: Duration = Duration::from_secs(30);

// qual:allow(srp, god_struct) reason: "open fills it and run takes it apart, so they share no field."
/// The gateway with everything it needs opened.
pub struct Service {
    pub harnx: Arc<Harnx>,
    inbox: Inbox,
    socket: Socket,
    handler: DmHandler,
    deps: Arc<SyncDeps>,
    max_threads: usize,
}

impl Service {
    pub async fn open(
        settings: Settings,
        slack: Slack,
        harnx: Harnx,
        people: People,
    ) -> Result<Self> {
        let (harnx, people) = (Arc::new(harnx), Arc::new(people));
        let inbox = Inbox::open(&harnx.js, harnx.replicas).await?;
        let records = Records::open(&harnx.js, harnx.replicas).await?;
        let handler = DmHandler::new(
            harnx.clone(),
            slack.clone(),
            records.clone(),
            people.clone(),
            settings.default_agent.clone(),
        );
        let deps = SyncDeps {
            harnx: harnx.clone(),
            records,
            people,
            slack,
            web_url: settings.web_url.clone(),
            timings: SyncTimings::default(),
        };
        Ok(Self {
            socket: Socket::new(&settings, inbox.clone())?,
            harnx,
            inbox,
            handler,
            deps: Arc::new(deps),
            max_threads: settings.max_threads,
        })
    }

    /// Run until `shutdown`, or until a part ends by itself, which is an error.
    pub async fn run(self, readiness: &Readiness, shutdown: &CancellationToken) -> Result<()> {
        let Self {
            harnx,
            inbox,
            socket,
            handler,
            deps,
            max_threads,
        } = self;
        let connections = socket.open_connections();
        let mut sockets = Parts::default();
        let stop = sockets.stop.clone();
        sockets.add("the connections to Slack", async {
            socket.run(stop).await;
            Ok(())
        });
        let mut others = Parts::default();
        let stop = others.stop.clone();
        others.add(
            "handling Slack messages",
            run_inbox(inbox.clone(), Arc::new(handler), stop.clone()),
        );
        others.add(
            "keeping threads in sync",
            run_sync(deps.clone(), max_threads, stop.clone()),
        );
        others.add("the sweep", run_sweep(deps, stop));

        let ended = tokio::select! {
            () = shutdown.cancelled() => Ok(()),
            error = sockets.failure() => Err(error),
            error = others.failure() => Err(error),
            never = show_readiness(readiness, connections, &harnx) => match never {},
            never = count_waiting(&inbox) => match never {},
        };
        readiness.not_ready();
        // First, so that no message comes in that nobody here handles any more.
        sockets.stop(SOCKETS_TIME).await;
        others.stop(PARTS_TIME).await;
        ended
    }
}

/// Ready means that a message a person sends now gets into the stream.
async fn show_readiness(
    readiness: &Readiness,
    mut connections: watch::Receiver<usize>,
    harnx: &Harnx,
) -> Infallible {
    let nats = harnx.js.client();
    loop {
        let connected = nats.connection_state() == State::Connected;
        if connected && *connections.borrow_and_update() > 0 {
            readiness.ready();
        } else {
            readiness.not_ready();
        }
        tokio::select! {
            Ok(()) = connections.changed() => {}
            () = tokio::time::sleep(NATS_CHECK) => {}
        }
    }
}

async fn count_waiting(inbox: &Inbox) -> Infallible {
    loop {
        match inbox.waiting().await {
            Ok(count) => metrics::events_waiting(count),
            Err(error) => log::debug!("can't count the waiting Slack messages: {error:#}"),
        }
        tokio::time::sleep(WAITING_CHECK).await;
    }
}

/// Parts of the gateway that stop together.
#[derive(Default)]
struct Parts {
    tasks: JoinSet<Result<()>>,
    names: HashMap<Id, &'static str>,
    stop: CancellationToken,
}

impl Parts {
    /// `part` has to run until [`Self::stop`] is cancelled.
    fn add(&mut self, name: &'static str, part: impl Future<Output = Result<()>> + Send + 'static) {
        let task = self.tasks.spawn(part);
        self.names.insert(task.id(), name);
    }

    /// Wait for a part to end, and say why it did.
    async fn failure(&mut self) -> anyhow::Error {
        let Some(ended) = self.tasks.join_next_with_id().await else {
            return std::future::pending().await;
        };
        match self.outcome(ended) {
            (name, Ok(())) => anyhow!("{name}: ended without a reason"),
            (name, Err(error)) => error.context(name),
        }
    }

    /// Stop all parts, and drop those that aren't done after `time`.
    ///
    /// A part that fails meanwhile is only logged. So a stop that somebody asked for ends with
    /// exit code 0, although work is left: other replicas do it, or this one after its next
    /// start. An error would only look like a crash.
    async fn stop(mut self, time: Duration) {
        self.stop.cancel();
        let all = async {
            while let Some(ended) = self.tasks.join_next_with_id().await {
                if let (name, Err(error)) = self.outcome(ended) {
                    log::error!("{name}: failed while the gateway stops: {error:#}");
                }
            }
        };
        if tokio::time::timeout(time, all).await.is_err() {
            log::warn!("some work is not finished in time, leaving it to other replicas");
            self.tasks.shutdown().await;
        }
    }

    /// The name of a part that ended, and how it did.
    fn outcome(&self, ended: Result<(Id, Result<()>), JoinError>) -> (&'static str, Result<()>) {
        let (id, result) = match ended {
            Ok((id, result)) => (id, result),
            // The panic itself is in the log already.
            Err(error) => (error.id(), Err(anyhow!("panicked"))),
        };
        (self.names[&id], result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::time::Instant;

    async fn failure_of(part: impl Future<Output = Result<()>> + Send + 'static) -> String {
        let mut parts = Parts::default();
        parts.add("another part", std::future::pending());
        parts.add("the part", part);
        format!("{:#}", parts.failure().await)
    }

    #[tokio::test]
    async fn a_part_that_ends_is_an_error() {
        let failed = failure_of(async { Err(anyhow!("no luck")) }).await;
        assert_eq!(failed, "the part: no luck");
        let ended = failure_of(async { Ok(()) }).await;
        assert_eq!(ended, "the part: ended without a reason");
        let panicked = failure_of(async { panic!("a bug") }).await;
        assert_eq!(panicked, "the part: panicked");
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_waits_for_parts_but_not_for_ever() {
        let limit = Duration::from_secs(20);
        for (needs, takes) in [(3, 3), (1_000, 20)] {
            let finished = Arc::new(AtomicBool::new(false));
            let mut parts = Parts::default();
            let (stop, done) = (parts.stop.clone(), finished.clone());
            parts.add("the part", async move {
                stop.cancelled().await;
                tokio::time::sleep(Duration::from_secs(needs)).await;
                done.store(true, Ordering::SeqCst);
                Ok(())
            });
            let begun = Instant::now();
            parts.stop(limit).await;
            assert_eq!(begun.elapsed().as_secs(), takes);
            assert_eq!(finished.load(Ordering::SeqCst), needs == takes);
        }
    }
}
