// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeping Slack threads in sync with their sessions.
//!
//! Any replica may follow a session for a thread, and any may stop or die at any time. A lease
//! keeps two from doing it at once, and the thread's sync record says where the next one goes on.

mod answer;
mod failures;
mod finished;
mod handoff;
mod notices;
mod session;
mod thread;
mod timings;
mod waits;
mod writer;

pub use notices::run_sync;
pub use timings::{SweepTimings, SyncTimings};

use crate::{
    harnx::Harnx,
    metrics,
    nats::Leases,
    person::People,
    prompt::LISTENER,
    records::{Records, SyncRecord},
    slack::{ts_token, Slack},
};
use anyhow::{Context, Result};
use harnx_core::session_identity::session_key;
use harnx_runtime::{nats_lease::NatsSessionLease, session_notices};
use session::Following;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use waits::{Halt, Waits};

/// How long letting go of a lease may take. It runs out by itself.
const RELEASE_TIME: Duration = Duration::from_secs(3);

pub struct SyncDeps {
    pub harnx: Arc<Harnx>,
    pub records: Records,
    pub people: Arc<People>,
    pub slack: Slack,
    /// The address of the harnx web UI, for links to sessions.
    pub web_url: Option<String>,
    pub timings: SyncTimings,
}

/// How following a session for a thread ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncEnd {
    /// The thread has everything, and no worker runs the session.
    Idle,
    /// There may be more to do, for whoever looks at the session next.
    StoppedEarly,
    /// The session was deleted. The record is gone too.
    SessionGone,
    /// The thread is gone. The record is gone too.
    ThreadGone,
    /// Another replica follows the session for this thread.
    Busy,
}

impl SyncDeps {
    pub(crate) fn leases(&self) -> Leases {
        let harnx = &self.harnx;
        Leases::new(harnx.js.clone(), harnx.replicas, self.timings.lease)
    }

    /// Have some replica look at the session.
    pub(crate) async fn announce(&self, session: &str) -> Result<()> {
        let harnx = &self.harnx;
        session_notices::publish(&harnx.js, harnx.replicas, LISTENER, session).await
    }
}

// qual:allow(iosp) reason: "The stop signal has to be checked right before asking for the lease."
/// Follow a session for one thread until it is idle, unless another replica does.
///
/// An error means that Slack or NATS doesn't do what it should. The thread then has to be tried
/// again. The lease is released in any case. `got_on` is called each time Slack has taken text
/// or rows and the thread's record says so.
pub async fn sync_thread(
    deps: &SyncDeps,
    record: SyncRecord,
    stop: &CancellationToken,
    got_on: &(dyn Fn() + Sync),
) -> Result<SyncEnd> {
    if stop.is_cancelled() {
        return Ok(SyncEnd::StoppedEarly);
    }
    let Some(lease) = lease_on(deps, &record).await? else {
        return Ok(SyncEnd::Busy);
    };
    let _followed = metrics::Followed::begin();
    let name = lease.key().to_owned();
    log::debug!("following {name}");
    let waits = Waits::new(&lease, stop, deps.timings.hand_over);
    let following = Following {
        deps,
        waits: &waits,
        got_on,
    };
    let followed = Box::pin(following.run(&record)).await;
    release(lease).await;
    let end = followed.or_else(|halt| end_after(halt, stop.is_cancelled()));
    log_end(&name, &end);
    end
}

/// The caller logs why it failed.
fn log_end(name: &str, end: &Result<SyncEnd>) {
    match end {
        Ok(end) => log::debug!("no longer following {name}: {end:?}"),
        Err(_) => log::debug!("no longer following {name}: failed"),
    }
}

async fn lease_on(deps: &SyncDeps, record: &SyncRecord) -> Result<Option<NatsSessionLease>> {
    let thread = record.thread.as_ref().context("the record has no thread")?;
    let session = session_key(Some(&record.agent), &record.session_id);
    let scope = format!("slack-{}-{}", thread.channel, ts_token(&thread.ts));
    deps.leases().acquire(&session, &scope).await
}

/// Let go of a lease, so that nobody has to wait until it runs out.
pub(crate) async fn release(lease: NatsSessionLease) {
    let released = tokio::time::timeout(RELEASE_TIME, lease.release()).await;
    if !matches!(released, Ok(Ok(()))) {
        log::warn!("the lease {} has to run out", lease.key());
    }
}

/// How following ended. `stopping` says that another replica can go on at once.
fn end_after(halt: Halt, stopping: bool) -> Result<SyncEnd> {
    match halt {
        Halt::LeaseLost => Ok(SyncEnd::Busy),
        halt if stopping => {
            log::warn!("a session was handed over early: {halt}");
            Ok(SyncEnd::StoppedEarly)
        }
        // As it is, or the log would say everything twice.
        Halt::Failed(error) => Err(error),
        halt => Err(halt.into()),
    }
}
