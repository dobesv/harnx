//! Remote follow preparation guards and interrupt-poll retry behavior.
use super::*;
use crate::ag_ui_remote_follow::fault_proxy::FaultProxy;
use harnx_runtime::nats_session_log::DurableObserver;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

fn resolve_error(
    result: Result<Option<(OutputStream, SharedLiveStreamGuard)>>,
    what: &str,
) -> String {
    match result {
        Err(error) => format!("{error:#}"),
        Ok(_) => panic!("{what}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_prepare_rejects_subscription_observer_error_before_any_broker_work() {
    let fixture = Fixture::new().await;
    let mut subscription = subscription(&fixture).await;
    subscription.observer_error = Some("observer exploded".into());
    let error = resolve_error(
        resolve(&fixture, &subscription).await,
        "observer_error must fail the attach",
    );
    assert_eq!(error, "observer exploded");
    // The same fixture attaches normally once the subscription is healthy, so
    // the failure above came from the guard and not from broken setup.
    subscription.observer_error = None;
    assert!(resolve(&fixture, &subscription).await.unwrap().is_some());
}

/// The storage key hashes the agent name, and `SessionMetadataStore::get`
/// rejects any record whose name doesn't hash to the key it was read from.
/// Plant agent `other`'s record under the requested session's key and check
/// the attach is refused by that identity check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_prepare_rejects_session_whose_stored_agent_differs_from_the_request() {
    harnx_core::require_nextest();
    // The sandbox must exist first so broker discovery and the test share one state dir.
    let sandbox = TestConfigSandbox::new();
    assert!(
        crate::test_support::ensure_test_nats().await,
        "T5 requires real NATS"
    );
    sandbox.write_agent("plain", "Read history.");
    sandbox.write_agent("other", "Stored agent.");
    let mut config = sandbox.config();
    config.use_agent_by_name("other").unwrap();
    let js = config.nats_jetstream(LOCAL_CLUSTER_KEY).await.unwrap();
    let key = SessionKey::local("plain", "remote-agent-changed");
    let store = SessionMetadataStore::ensure(&js, 1).await.unwrap();
    // Metadata created for agent `other` under a different session id.
    let other = SessionKey::local("other", "remote-agent-changed");
    store
        .create(&SessionMetadata::new(
            other.session(),
            SessionInitializer::from_config(&config).unwrap(),
        ))
        .await
        .unwrap();
    let stored = store.get(&other.storage_key()).await.unwrap().unwrap();
    assert_eq!(
        stored.metadata.base_session().agent_name.as_deref(),
        Some("other")
    );
    // Copy that record to the key the request will read.
    let bucket = js
        .get_key_value(harnx_runtime::nats_session_metadata::SESSION_METADATA_BUCKET)
        .await
        .unwrap();
    bucket
        .put(
            harnx_runtime::nats_session_metadata::metadata_key(&key.storage_key()),
            serde_json::to_vec(&stored.metadata).unwrap().into(),
        )
        .await
        .unwrap();
    let subscription = SubscribeResult {
        observer_error: None,
        snapshot: Default::default(),
        history_warnings: Vec::new(),
        state: crate::session_actor_types::SessionState::Idle,
        events: crate::local_events::LocalEventSender::channel(8).subscribe(),
        observer: None,
        log_entries: None,
        tokens_usage: None,
        session_base: None,
    };
    let error = resolve_error(
        build(EventStreamParams {
            config: &config,
            key: &key,
            run_id: "run",
            thread_id: "thread",
            subscription: &subscription,
            features: SnapshotFeatures::WITH_HISTORY_REASONING,
            eligible: true,
        })
        .await,
        "an agent mismatch must not attach",
    );
    assert!(
        error.contains("session metadata storage identity mismatch"),
        "{error}"
    );
}

const RETRY_INTERVAL: Duration = Duration::from_millis(250);

async fn proxied_reader(fixture: &Fixture, proxy: &FaultProxy) -> DurableObserver {
    let store = SessionMetadataStore::ensure(&fixture.js, 1).await.unwrap();
    let created = store
        .get(&fixture.run.key.storage_key())
        .await
        .unwrap()
        .unwrap()
        .metadata
        .created_at;
    SessionObserver::attach(
        proxy.context.clone(),
        &fixture.run.key.storage_key(),
        store,
        created,
    )
    .await
    .unwrap()
    .cut()
    .durable_observer()
}

/// The request a cut makes to find the log's upper bound: a cohort log's
/// tail read, `last_by_subj` on the session's entries filter in the stream
/// the record names. Entry reads name one entry's subject, so they never match.
struct TailRead {
    api: String,
    filter: String,
}

impl TailRead {
    async fn of(fixture: &Fixture) -> Self {
        let location =
            crate::test_support::recorded_log_location(&fixture.js, &fixture.run.key.storage_key())
                .await
                .unwrap()
                .expect("a new session's log is in a cohort stream");
        Self {
            api: format!("STREAM.MSG.GET.{}", location.stream),
            filter: location.entries_filter(),
        }
    }

    fn matches(&self, suffix: &str, payload: &[u8]) -> bool {
        suffix == self.api
            && serde_json::from_slice::<Value>(payload)
                .ok()
                .is_some_and(|request| request["last_by_subj"] == self.filter.as_str())
    }
}

fn cancel() -> SessionLogEntry {
    SessionLogEntry::Cancel {
        requested_by: Some("manual".into()),
        timestamp: None,
        cancellation_id: None,
        fence_token: 0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_interrupt_gives_up_after_five_consecutive_read_failures() {
    let fixture = Fixture::new().await;
    let armed = Arc::new(AtomicUsize::new(0));
    let failures = Arc::new(AtomicUsize::new(0));
    let (rule_armed, rule_failures) = (armed.clone(), failures.clone());
    let tail_read = TailRead::of(&fixture).await;
    let proxy = FaultProxy::start(fixture.js.client().clone(), move |suffix, payload| {
        let fail = tail_read.matches(suffix, payload) && rule_armed.load(Ordering::SeqCst) == 1;
        if fail {
            rule_failures.fetch_add(1, Ordering::SeqCst);
        }
        fail
    })
    .await;
    let reader = proxied_reader(&fixture, &proxy).await;
    armed.store(1, Ordering::SeqCst);
    let started = Instant::now();
    let error = tokio::time::timeout(Duration::from_secs(30), poll::interrupt(reader, 1))
        .await
        .expect("the poll must give up, not retry forever")
        .expect_err("persistent read failure must surface");
    // INTERRUPT_READ_ATTEMPTS is 5: the fifth consecutive failure is returned,
    // after four sleeps between attempts.
    assert_eq!(failures.load(Ordering::SeqCst), 5);
    assert!(
        started.elapsed() >= RETRY_INTERVAL * 4 - Duration::from_millis(50),
        "failed attempts must be retried, not returned at once: {:?}",
        started.elapsed()
    );
    assert!(
        format!("{error:#}").contains("Failed to read the tail of session log"),
        "{error:#}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_interrupt_retries_transient_read_failures_and_finds_cancel() {
    let fixture = Fixture::new().await;
    let cancelled = fixture.append(cancel()).await;
    let tail_reads = Arc::new(AtomicUsize::new(0));
    let rule_reads = tail_reads.clone();
    let tail_read = TailRead::of(&fixture).await;
    let proxy = FaultProxy::start(fixture.js.client().clone(), move |suffix, payload| {
        // The first request of an attempt fails the whole attempt.
        tail_read.matches(suffix, payload) && rule_reads.load(Ordering::SeqCst) < 4 && {
            rule_reads.fetch_add(1, Ordering::SeqCst);
            true
        }
    })
    .await;
    // Attach reads through the proxy too, so keep it healthy until built.
    let armed_reader = {
        tail_reads.store(4, Ordering::SeqCst);
        let reader = proxied_reader(&fixture, &proxy).await;
        tail_reads.store(0, Ordering::SeqCst);
        reader
    };
    let started = Instant::now();
    let receipt = tokio::time::timeout(Duration::from_secs(30), poll::interrupt(armed_reader, 1))
        .await
        .unwrap()
        .expect("four failures are below the retry limit");
    assert_eq!(receipt, (cancelled, None));
    assert_eq!(
        tail_reads.load(Ordering::SeqCst),
        4,
        "every injected fault was hit"
    );
    assert!(
        started.elapsed() >= RETRY_INTERVAL * 4 - Duration::from_millis(50),
        "each failed attempt waits for the next poll: {:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_nats_interrupt_successful_poll_resets_consecutive_failure_count() {
    let fixture = Fixture::new().await;
    // Measure how many tail reads one healthy attempt makes, so the fault
    // script can fail whole attempts around it.
    let seen = Arc::new(AtomicUsize::new(0));
    let healthy_attempt = Arc::new(AtomicUsize::new(usize::MAX));
    let failures = Arc::new(AtomicUsize::new(0));
    let (rule_seen, rule_healthy, rule_failures) =
        (seen.clone(), healthy_attempt.clone(), failures.clone());
    let tail_read = TailRead::of(&fixture).await;
    let proxy = FaultProxy::start(fixture.js.client().clone(), move |suffix, payload| {
        if !tail_read.matches(suffix, payload) {
            return false;
        }
        let index = rule_seen.fetch_add(1, Ordering::SeqCst);
        let healthy = rule_healthy.load(Ordering::SeqCst);
        // Script after arming: 4 failed attempts, one healthy attempt, 4 more
        // failed attempts, then healthy. Never 5 failures in a row, 8 in total.
        let fail =
            healthy != usize::MAX && (index < 4 || (index >= 4 + healthy && index < 8 + healthy));
        if fail {
            rule_failures.fetch_add(1, Ordering::SeqCst);
        }
        fail
    })
    .await;
    let reader = proxied_reader(&fixture, &proxy).await;
    seen.store(0, Ordering::SeqCst);
    reader.clone().capture_cut().await.unwrap();
    let per_attempt = seen.load(Ordering::SeqCst);
    assert!(per_attempt >= 1);
    seen.store(0, Ordering::SeqCst);
    healthy_attempt.store(per_attempt, Ordering::SeqCst);

    let poll = tokio::spawn(poll::interrupt(reader, 1));
    // Five failures means the second batch has begun, so the healthy attempt
    // that reset the counter is already behind us and saw no Cancel yet.
    wait_for(|| failures.load(Ordering::SeqCst) >= 5).await;
    let cancelled = fixture.append(cancel()).await;
    let receipt = tokio::time::timeout(Duration::from_secs(30), poll)
        .await
        .unwrap()
        .unwrap()
        .expect("a successful poll must reset the consecutive failure count");
    assert_eq!(receipt, (cancelled, None));
    assert_eq!(failures.load(Ordering::SeqCst), 8);
}
