// SPDX-License-Identifier: MIT OR Apache-2.0

//! The poller election: `leader::run` and `lead_once` against a real lease bucket.

use super::Env;
use crate::{
    fetch::world_with,
    mock::{stalled, Pr},
};
use harnx_github_pr_tools::poller::leader::{self, lead_once, Leader, Term, LEASE_ID, LEASE_SCOPE};
use harnx_github_pr_tools::watch::{Clock, ManualClock};
use harnx_runtime::nats_lease::{ensure_lease_bucket, NatsLeaseConfig};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const LONG: Duration = Duration::from_secs(3600);
/// Broker tests can run many times slower on a contended runner
/// (docs/development/testing.md), so waits for progress are generous; nextest's
/// slow-timeout is what catches a real hang.
const DEADLINE: Duration = Duration::from_secs(120);

/// A lease that renews often, so a taken lease shows up quickly. Loss here is always
/// another writer replacing the record, never expiry, so the TTL stays at the default
/// and a starved runner can't lose the lease by missing renewals.
fn quick_lease() -> NatsLeaseConfig {
    NatsLeaseConfig {
        bucket: "ghpr_poller_leader_test".into(),
        renew_interval: Duration::from_millis(200),
        ..NatsLeaseConfig::default()
    }
}

fn quick(env: &Env) -> Leader {
    Leader {
        lease: quick_lease(),
        ..env.leader(LONG)
    }
}

/// The poller lease record's `(worker_id, raw record)`, if anyone holds it.
async fn holder(env: &Env) -> Option<(String, serde_json::Value)> {
    let config = quick_lease();
    let bucket = ensure_lease_bucket(&env.js, &config).await.unwrap();
    let key = config.key_for_scope(LEASE_ID, LEASE_SCOPE).unwrap();
    let raw = bucket.get(&key).await.unwrap()?;
    let record: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    Some((record["worker_id"].as_str().unwrap().to_owned(), record))
}

/// Polls `holder` until `check` accepts it.
async fn holder_until(
    env: &Env,
    what: &str,
    check: impl Fn(Option<&str>) -> bool,
) -> Option<(String, serde_json::Value)> {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let current = holder(env).await;
        if check(current.as_ref().map(|(worker, _)| worker.as_str())) {
            return current;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn overwrite_holder(env: &Env, mut record: serde_json::Value, worker: &str) {
    let config = quick_lease();
    let bucket = ensure_lease_bucket(&env.js, &config).await.unwrap();
    let key = config.key_for_scope(LEASE_ID, LEASE_SCOPE).unwrap();
    record["worker_id"] = worker.into();
    bucket
        .put(key, serde_json::to_vec(&record).unwrap().into())
        .await
        .unwrap();
}

async fn clear_holder(env: &Env) {
    let config = quick_lease();
    let bucket = ensure_lease_bucket(&env.js, &config).await.unwrap();
    let key = config.key_for_scope(LEASE_ID, LEASE_SCOPE).unwrap();
    bucket.delete(key).await.unwrap();
}

#[tokio::test]
async fn a_leader_whose_lease_is_taken_reports_the_loss() {
    let env = Env::start().await;
    let leader = quick(&env);
    let shutdown = CancellationToken::new();
    let term = tokio::spawn(async move { lead_once(&leader, "replica-a", &shutdown).await });
    let (_, record) = holder_until(&env, "replica-a to lead", |w| w == Some("replica-a"))
        .await
        .unwrap();

    overwrite_holder(&env, record, "intruder").await;

    let term = tokio::time::timeout(DEADLINE, term).await.unwrap().unwrap();
    assert_eq!(term.unwrap(), Term::Lost);
    assert_eq!(
        holder(&env).await.unwrap().0,
        "intruder",
        "the loser left the key alone"
    );
}

#[tokio::test]
async fn run_rejoins_the_election_after_losing_the_lease_and_releases_it_on_shutdown() {
    let env = Env::start().await;
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(leader::run(quick(&env), shutdown.clone()));
    let (me, record) = holder_until(&env, "the replica to lead", |w| w.is_some())
        .await
        .unwrap();

    overwrite_holder(&env, record, "intruder").await;
    // Wait past a renewal so the replica has seen the loss, then free the key.
    tokio::time::sleep(quick_lease().renew_interval * 3).await;
    assert_eq!(holder(&env).await.unwrap().0, "intruder");
    clear_holder(&env).await;

    holder_until(&env, "the replica to lead again", |w| {
        w == Some(me.as_str())
    })
    .await;
    shutdown.cancel();
    tokio::time::timeout(DEADLINE, running)
        .await
        .unwrap()
        .unwrap();
    assert!(holder(&env).await.is_none(), "shutdown releases the lease");
}

#[tokio::test]
async fn a_standby_takes_over_when_the_leader_shuts_down() {
    let env = Env::start().await;
    let (stop_a, stop_b) = (CancellationToken::new(), CancellationToken::new());
    let a = tokio::spawn(leader::run(quick(&env), stop_a.clone()));
    let (first, _) = holder_until(&env, "replica A to lead", |w| w.is_some())
        .await
        .unwrap();
    let b = tokio::spawn(leader::run(quick(&env), stop_b.clone()));
    // B stays a standby while A holds the lease.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(holder(&env).await.unwrap().0, first);

    stop_a.cancel();
    tokio::time::timeout(DEADLINE, a).await.unwrap().unwrap();
    holder_until(&env, "replica B to take over", |w| {
        w.is_some_and(|worker| worker != first)
    })
    .await;

    stop_b.cancel();
    tokio::time::timeout(DEADLINE, b).await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_does_not_wait_for_a_stalled_wake() {
    let stall = Arc::new(AtomicBool::new(false));
    let armed = stall.clone();
    let env = Env::with_hook(world_with(Pr::open("o", "r")), move |hit| {
        (armed.load(Ordering::SeqCst) && hit.route().ends_with("/reviews")).then(stalled)
    })
    .await;
    let session = env.session().await;
    env.watch(&session).await;
    stall.store(true, Ordering::SeqCst);
    env.advance(chrono::Duration::hours(1));
    env.mock.clear();

    let leader = quick(&env);
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let term = tokio::spawn(async move { lead_once(&leader, "replica-a", &stop).await });
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while !env
        .mock
        .hits()
        .iter()
        .any(|hit| hit.route().ends_with("/reviews"))
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the wake never reached /reviews"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    shutdown.cancel();
    let term = tokio::time::timeout(DEADLINE, term).await;
    assert_eq!(
        term.expect("lead_once returned").unwrap().unwrap(),
        Term::Released
    );
    assert!(holder(&env).await.is_none());
}

/// A clock whose first reading panics, failing the whole first wake.
struct FailsOnce {
    readings: AtomicUsize,
    inner: Arc<ManualClock>,
}

impl Clock for FailsOnce {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        if self.readings.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("the first reading fails");
        }
        self.inner.now()
    }
}

#[tokio::test]
async fn supervise_restarts_a_leader_task_that_panicked() {
    let env = Env::start().await;
    let clock = Arc::new(FailsOnce {
        readings: AtomicUsize::new(0),
        inner: env.clock.clone(),
    });
    let leader = Leader {
        lease: quick_lease(),
        ..env.leader_with_clock(clock.clone(), LONG)
    };
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(leader::supervise(leader, shutdown.clone()));

    // The first wake panics inside `run`; only a restarted task reads the clock again.
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while clock.readings.load(Ordering::SeqCst) < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the leader was never restarted after its panic"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    holder_until(&env, "the restarted task to lead", |w| w.is_some()).await;

    shutdown.cancel();
    tokio::time::timeout(DEADLINE, running)
        .await
        .expect("supervise returns on shutdown")
        .unwrap();
    assert!(holder(&env).await.is_none(), "shutdown releases the lease");
}
