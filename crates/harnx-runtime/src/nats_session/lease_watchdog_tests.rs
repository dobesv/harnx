//! Which writes to a lease key count as a worker having held the lease.
use super::*;
use crate::nats_lease::{
    ensure_lease_bucket, LeaseBaseline, NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease,
};
use crate::nats_test_common::{spawn_nats_server, NatsServerHandle};
use futures_util::StreamExt;
use std::time::Duration;

const SESSION: &str = "watched";

struct Fixture {
    _server: NatsServerHandle,
    js: jetstream::Context,
}

impl Fixture {
    async fn new() -> Self {
        let server = spawn_nats_server()
            .await
            .unwrap()
            .expect("real NATS required");
        let js = jetstream::new(async_nats::connect(server.url()).await.unwrap());
        Self {
            _server: server,
            js,
        }
    }

    async fn claim(&self, config: NatsLeaseConfig) -> NatsSessionLease {
        NatsSessionLease::acquire(NatsLeaseAcquireParams {
            jetstream: self.js.clone(),
            session_id: SESSION,
            worker_id: "worker".into(),
            generation: 1,
            config,
            session_metadata: None,
        })
        .await
        .unwrap()
        .expect("the lease must be free")
    }

    async fn claim_and_release(&self) {
        let lease = self.claim(NatsLeaseConfig::default()).await;
        lease.release().await.unwrap();
    }

    /// A watchdog for a turn activated now. Neither timeout leaves any slack,
    /// so one check tells which of them the evidence selects.
    async fn activate(&self) -> SessionLeaseWatchdog {
        let mut watchdog =
            SessionLeaseWatchdog::with_timeouts(Some(Duration::from_millis(1)), Duration::ZERO);
        watchdog
            .start_from(LeaseBaseline::read(&self.js, &NatsLeaseConfig::default(), SESSION).await);
        watchdog
    }

    async fn check(&self, watchdog: &mut SessionLeaseWatchdog) -> Option<String> {
        watchdog.next_check = tokio::time::Instant::now();
        watchdog.check(&self.js, SESSION).await
    }

    async fn assert_lost(&self, watchdog: &mut SessionLeaseWatchdog) {
        let reason = self.check(watchdog).await.expect("the turn must end");
        assert!(reason.contains("stopped without answering"), "{reason}");
    }

    async fn assert_unclaimed(&self, watchdog: &mut SessionLeaseWatchdog) {
        let reason = self.check(watchdog).await.expect("the turn must end");
        assert!(reason.contains("No worker claimed"), "{reason}");
    }
}

/// The first lease ever taken on a cluster also creates the bucket.
#[tokio::test]
async fn a_first_ever_lease_lost_unseen_counts() {
    let fixture = Fixture::new().await;
    let mut watchdog = fixture.activate().await;
    fixture.claim_and_release().await;
    fixture.assert_lost(&mut watchdog).await;
}

#[tokio::test]
async fn an_earlier_turns_released_lease_does_not_count() {
    let fixture = Fixture::new().await;
    fixture.claim_and_release().await;
    let mut watchdog = fixture.activate().await;
    fixture.assert_unclaimed(&mut watchdog).await;
}

/// The previous turn's worker can still be letting go of its lease when the
/// next turn is activated. That isn't a claim, but a later one is.
#[tokio::test]
async fn only_a_claim_after_an_earlier_turns_lease_ends_counts() {
    let fixture = Fixture::new().await;
    let earlier = fixture.claim(NatsLeaseConfig::default()).await;
    let mut watchdog = fixture.activate().await;
    earlier.release().await.unwrap();
    fixture.assert_unclaimed(&mut watchdog).await;

    fixture.claim_and_release().await;
    fixture.assert_lost(&mut watchdog).await;
}

/// A follower that joins a turn already under way takes the holder it finds
/// for that turn's worker.
#[tokio::test]
async fn a_lease_held_when_a_follower_joins_counts() {
    let fixture = Fixture::new().await;
    let holder = fixture.claim(NatsLeaseConfig::default()).await;
    let mut watchdog =
        SessionLeaseWatchdog::with_timeouts(Some(Duration::from_millis(1)), Duration::ZERO)
            .join_turn(&fixture.js, SESSION)
            .await;
    holder.release().await.unwrap();
    fixture.assert_lost(&mut watchdog).await;
}

/// The marker a release leaves expires too, and must not leave another.
#[tokio::test]
async fn an_earlier_turns_marker_expiring_does_not_count() {
    let fixture = Fixture::new().await;
    let config = NatsLeaseConfig {
        tombstone_ttl: Duration::from_secs(1),
        ..Default::default()
    };
    let bucket = ensure_lease_bucket(&fixture.js, &config).await.unwrap();
    let earlier = fixture.claim(config.clone()).await;
    earlier.release().await.unwrap();
    let marker = bucket.entry(earlier.key()).await.unwrap().unwrap().revision;
    let mut watchdog = fixture.activate().await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while bucket
            .entry(earlier.key())
            .await
            .unwrap()
            .is_some_and(|entry| entry.revision == marker)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the marker must expire");
    fixture.assert_unclaimed(&mut watchdog).await;
}

/// A worker that takes over from one lost unseen restarts the grace period.
#[tokio::test]
async fn a_takeover_restarts_the_grace_period() {
    let fixture = Fixture::new().await;
    let mut watchdog = fixture.activate().await;
    watchdog.missing_checks_limit = 2;
    fixture.claim_and_release().await;
    assert_eq!(fixture.check(&mut watchdog).await, None);

    let successor = fixture.claim(NatsLeaseConfig::default()).await;
    assert_eq!(fixture.check(&mut watchdog).await, None);
    successor.release().await.unwrap();
    assert_eq!(fixture.check(&mut watchdog).await, None);
    fixture.assert_lost(&mut watchdog).await;
}

#[tokio::test]
async fn each_check_makes_one_broker_request() {
    let fixture = Fixture::new().await;
    fixture.claim_and_release().await;
    let mut watchdog = fixture.activate().await;
    let client = fixture.js.client();
    let mut requests = client.subscribe("$JS.API.>").await.unwrap();
    client.flush().await.unwrap();

    for _ in 0..3 {
        fixture.check(&mut watchdog).await;
    }

    client.publish("$JS.API.END", "".into()).await.unwrap();
    let mut seen = Vec::new();
    while let Some(request) = requests.next().await {
        if request.subject.as_str() == "$JS.API.END" {
            break;
        }
        seen.push(request.subject.to_string());
    }
    assert_eq!(seen.len(), 3, "{seen:?}");
}
