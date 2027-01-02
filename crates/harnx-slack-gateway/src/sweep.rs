// SPDX-License-Identifier: MIT OR Apache-2.0

//! Looking at sessions again whose notice may have been lost.

use crate::{
    causes::causes,
    nats::lost,
    prompt::LISTENER,
    records::SyncRecord,
    sync::{release, SyncDeps},
};
use anyhow::Result;
use chrono::{DateTime, Utc};
use harnx_runtime::{
    nats_lease::NatsSessionLease,
    nats_session_metadata::session_listeners,
    session_follower::{last_entry, FollowedLog, LogEndedError},
};
use std::{convert::Infallible, sync::Arc};
use tokio_util::sync::CancellationToken;

/// What the lease of the replica that sweeps is on.
const LEASE_NAME: &str = "slack";
const LEASE_SCOPE: &str = "slack-sweep";

/// Sweep now and then until `shutdown`, unless another replica does.
pub async fn run_sweep(deps: Arc<SyncDeps>, shutdown: CancellationToken) -> Result<()> {
    let interval = deps.timings.sweep.interval;
    loop {
        match deps.leases().acquire(LEASE_NAME, LEASE_SCOPE).await {
            Ok(Some(lease)) => hold(&deps, lease, &shutdown).await,
            Ok(None) => {}
            Err(error) => log::warn!("no lease for the sweep: {error:#}"),
        }
        let pause = tokio::time::sleep(interval);
        if shutdown.run_until_cancelled(pause).await.is_none() {
            return Ok(());
        }
    }
}

/// Sweep for as long as the lease is held.
async fn hold(deps: &SyncDeps, lease: NatsSessionLease, shutdown: &CancellationToken) {
    tokio::select! {
        biased;
        () = shutdown.cancelled() => {}
        () = lost(&lease) => {}
        never = sweep_again_and_again(deps) => match never {},
    }
    release(lease).await;
}

async fn sweep_again_and_again(deps: &SyncDeps) -> Infallible {
    loop {
        match sweep(deps).await {
            Ok(count) => log::debug!("the sweep has {count} sessions looked at again"),
            Err(error) => log::warn!("the sweep has to wait: {}", causes(&error)),
        }
        tokio::time::sleep(deps.timings.sweep.interval).await;
    }
}

/// Send a notice for each session that changed lately and whose threads may lack something. Returns
/// how many.
pub async fn sweep(deps: &SyncDeps) -> Result<usize> {
    let timings = &deps.timings.sweep;
    let sessions = deps.records.recent_storage_keys(timings.window).await?;
    let mut announced = 0;
    for session in &sessions {
        match check(deps, session).await {
            Ok(true) => {
                announced += 1;
                tokio::time::sleep(timings.pause).await;
            }
            Ok(false) => {}
            Err(error) => log::warn!(
                "the sweep can't check session {session}: {}",
                causes(&error)
            ),
        }
    }
    Ok(announced)
}

/// Returns whether the session needed a notice.
async fn check(deps: &SyncDeps, session: &str) -> Result<bool> {
    let is_due = is_due(deps, session).await?;
    if is_due {
        deps.announce(session).await?;
    }
    Ok(is_due)
}

/// Whether following the session would change anything. Following costs a lease and a consumer for
/// each thread, and calls to Slack, so this asks only for a few small records.
async fn is_due(deps: &SyncDeps, session: &str) -> Result<bool> {
    let threads = deps.records.sync_threads(session).await?;
    let Some(record) = deps.harnx.metadata.get(session).await? else {
        return Ok(true);
    };
    let metadata = record.metadata;
    let listens = session_listeners(&metadata)?.contains(LISTENER);
    if threads.has_unreadable || !listens {
        return Ok(true);
    }
    for thread in &threads.records {
        let Some(log) = finished_log(thread, metadata.created_at) else {
            return Ok(true);
        };
        match last_entry(&deps.harnx.js, session, log).await {
            Ok(last) if last <= thread.position.entry => {}
            Ok(_) => return Ok(true),
            Err(error) if error.is::<LogEndedError>() => return Ok(true),
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// The log that the thread shows up to its position, if it has nothing unfinished and the session
/// is still the one it followed.
fn finished_log(thread: &SyncRecord, created_at: DateTime<Utc>) -> Option<&FollowedLog> {
    let is_finished = thread.message.is_none()
        && thread.passage.is_empty()
        && thread.rows.all().is_empty()
        && thread.session_created_at == Some(created_at);
    thread.position.log.as_ref().filter(|_| is_finished)
}
