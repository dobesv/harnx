// SPDX-License-Identifier: MIT OR Apache-2.0

//! Run the poller on exactly one replica. Every replica competes for one scoped NATS
//! lease; the holder wakes the poller on a fixed interval until it loses the lease or
//! shuts down, and the others retry every few seconds.

use super::Poller;
use harnx_runtime::nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease};
use std::{convert::Infallible, future::Future, sync::Arc, time::Duration};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The lease's session id; it isn't a real session.
pub const LEASE_ID: &str = "github-pr-watch-poller";
/// The lease scope, keeping the key apart from worker execution leases.
pub const LEASE_SCOPE: &str = "poller";
/// How often the leader wakes the poller.
pub const WAKE_INTERVAL: Duration = Duration::from_secs(60);
/// How long a standby replica waits before trying the lease again.
pub const STANDBY_RETRY: Duration = Duration::from_secs(5);

/// How a leadership term ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Term {
    /// Another replica holds the lease.
    Standby,
    /// The lease was lost while leading.
    Lost,
    /// Shutdown was requested; the lease was released.
    Released,
}

/// One replica's side of the election.
#[derive(Clone)]
pub struct Leader {
    pub jetstream: async_nats::jetstream::Context,
    pub poller: Arc<Poller>,
    /// Lease bucket settings; `lease_config` gives the production ones.
    pub lease: NatsLeaseConfig,
    /// How often the leader wakes the poller.
    pub interval: Duration,
    /// How long a standby waits before trying again.
    pub standby_retry: Duration,
}

/// The poller lease's settings: the runtime defaults with the deployment's replicas.
pub fn lease_config(replicas: usize) -> NatsLeaseConfig {
    NatsLeaseConfig {
        replicas,
        ..NatsLeaseConfig::default()
    }
}

/// The longest wait before restarting a leader task that panicked.
pub const MAX_RESTART_DELAY: Duration = Duration::from_secs(300);

/// Run `leader` until `shutdown`, starting it again if it panics: a panic is logged as
/// an error and the replica rejoins the election instead of silently never polling
/// again. Panics in one watch's poll are caught by the poller itself, so this only
/// sees failures of a whole wake; consecutive ones back off from `standby_retry` up to
/// `MAX_RESTART_DELAY`, and a task that ran that long resets the back-off.
pub async fn supervise(leader: Leader, shutdown: CancellationToken) {
    let mut delay = leader.standby_retry;
    loop {
        let started = tokio::time::Instant::now();
        let task = tokio::spawn(run(leader.clone(), shutdown.clone()));
        let Err(error) = task.await else {
            return;
        };
        if started.elapsed() >= MAX_RESTART_DELAY {
            delay = leader.standby_retry;
        }
        log::error!("PR watch poller: leader task failed: {error}; restarting in {delay:?}");
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = shutdown.cancelled() => return,
        }
        delay = delay.saturating_mul(2).min(MAX_RESTART_DELAY);
    }
}

/// Compete for the poller lease until `shutdown`, waking the poller every interval
/// while holding it.
pub async fn run(leader: Leader, shutdown: CancellationToken) {
    let holder = uuid::Uuid::new_v4().to_string();
    log::info!("PR watch poller: competing for the poller lease as {holder}");
    while !shutdown.is_cancelled() {
        match lead_once(&leader, &holder, &shutdown).await {
            Ok(Term::Released) => return,
            Ok(term) => log::debug!("PR watch poller: {term:?}; retrying"),
            Err(error) => log::warn!("PR watch poller: lease error: {error:#}"),
        }
        tokio::select! {
            () = tokio::time::sleep(leader.standby_retry) => {}
            () = shutdown.cancelled() => return,
        }
    }
}

/// Try the lease once; when it is won, lead until it is lost or `shutdown` fires. A
/// wake in progress is dropped at that point, so neither waits for a slow wake. Every
/// step of a wake can be cut off: a batch staged but not committed is delivered again
/// by the next leader under the same admission id, which replays the stored prompt
/// and re-publishes its activation, so a prompt appended just before the cut still
/// wakes its session.
pub async fn lead_once(
    leader: &Leader,
    holder: &str,
    shutdown: &CancellationToken,
) -> anyhow::Result<Term> {
    let params = NatsLeaseAcquireParams {
        jetstream: leader.jetstream.clone(),
        session_id: LEASE_ID,
        worker_id: holder.to_owned(),
        generation: 0,
        config: leader.lease.clone(),
        session_metadata: None,
    };
    let Some(lease) = NatsSessionLease::acquire_scoped(params, LEASE_SCOPE).await? else {
        return Ok(Term::Standby);
    };
    log::info!("PR watch poller: leading as {holder}");
    let term = until_ended(
        lease.lost_watch(),
        shutdown,
        wakes(&leader.poller, leader.interval),
    )
    .await;
    if term == Term::Released {
        if let Err(error) = lease.release().await {
            log::warn!("PR watch poller: releasing the lease: {error:#}");
        }
    } else {
        log::warn!("PR watch poller: lease lost");
    }
    Ok(term)
}

/// Drive `work` until the lease is lost (`Lost`) or `shutdown` fires (`Released`).
async fn until_ended(
    mut held: watch::Receiver<bool>,
    shutdown: &CancellationToken,
    work: impl Future<Output = Infallible>,
) -> Term {
    let lost = async {
        while *held.borrow_and_update() {
            if held.changed().await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        biased;
        () = shutdown.cancelled() => Term::Released,
        () = lost => Term::Lost,
        never = work => match never {},
    }
}

/// Wake `poller` every `interval`, starting now.
async fn wakes(poller: &Poller, interval: Duration) -> Infallible {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(error) = poller.wake().await {
            log::warn!("PR watch poller: wake failed: {error:#}");
        }
    }
}
