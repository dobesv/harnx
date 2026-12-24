//! What a client reports when a worker took its turn's lease and lost it
//! before the client first looked for a holder.
use crate::worker::{local_nats_runtime_config, require_nats_server};
use anyhow::{Context, Result};
use async_nats::jetstream;
use futures_util::{FutureExt, StreamExt};
use harnx_core::{
    abort::create_abort_signal,
    event::{AgentEvent, AgentEventSink, NullSink},
    message::{MessageContent, MessageRole},
    session::SessionLogEntry,
};
use harnx_runtime::{
    nats_event_sink::{AdvisoryEnvelope, LiveEventState},
    nats_lease::{NatsLeaseAcquireParams, NatsLeaseConfig, NatsSessionLease},
    nats_session::ObservedEventSink,
    nats_session_log::NatsSessionLog,
    NatsSession, NatsSessionConfig, NatsTurnResult, RunTurnOptions,
};
use std::{
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

/// The default budget for a worker to claim a turn. A client that knows a
/// worker had the turn and lost it must not wait this long.
const CLAIM_BUDGET: Duration = Duration::from_secs(60);
const STEP_TIMEOUT: Duration = Duration::from_secs(30);

/// Declare a worker lost at the first check, so only the evidence decides.
fn no_grace() -> RunTurnOptions {
    RunTurnOptions {
        orphan_timeout: Some(Duration::from_millis(1)),
        ..Default::default()
    }
}

async fn open_session(url: &str, session_id: &str) -> Result<NatsSession> {
    let client = async_nats::connect(url).await?;
    let session = NatsSession::new(
        NatsSessionConfig {
            cluster: "local".to_string(),
            initializer: harnx_runtime::SessionInitializer::named("agent", Default::default()),
            session_id: Some(session_id.to_string()),
            activation_route: harnx_runtime::SessionActivationRoute::ClusterShared,
        },
        client.clone(),
        jetstream::new(client),
        create_abort_signal(),
    )
    .await?;
    Ok(session.with_external_admission())
}

/// Stands in for the worker that takes a session's lease.
struct Worker {
    js: jetstream::Context,
    session_key: String,
}

impl Worker {
    async fn new(url: &str, session_id: &str) -> Result<Self> {
        Ok(Self {
            js: jetstream::new(async_nats::connect(url).await?),
            session_key: harnx_core::session_identity::session_key(Some("agent"), session_id),
        })
    }

    async fn claim(&self, config: NatsLeaseConfig) -> Result<NatsSessionLease> {
        NatsSessionLease::acquire(NatsLeaseAcquireParams {
            jetstream: self.js.clone(),
            session_id: &self.session_key,
            worker_id: "worker-that-vanishes".to_string(),
            generation: 1,
            config,
            session_metadata: None,
        })
        .await?
        .context("the session lease must be free")
    }

    async fn claim_and_release(&self) -> Result<()> {
        self.claim(NatsLeaseConfig::default())
            .await?
            .release()
            .await
    }

    /// Claim the session, then stop renewing as a crashed worker does, and
    /// wait until the broker has expired the lease.
    async fn claim_and_crash(&self) -> Result<()> {
        let config = NatsLeaseConfig {
            ttl: Duration::from_secs(1),
            renew_interval: Duration::from_millis(500),
            ..Default::default()
        };
        let lease = self.claim(config).await?;
        lease.stop_renewal_for_test().await;
        // Dropping a lease that is still held would release it.
        lease.mark_lost_for_test();
        // Not a KV read, which `watch_lease_checks` would take for the client's.
        let leases = self.js.get_stream("KV_harnx_leases").await?;
        let subject = format!("$KV.harnx_leases.{}", lease.key());
        tokio::time::timeout(STEP_TIMEOUT, async {
            while !leases
                .get_last_raw_message_by_subject(&subject)
                .await?
                .payload
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            anyhow::Ok(())
        })
        .await
        .context("the abandoned lease never expired")?
    }

    async fn answer(&self) -> Result<()> {
        let log = NatsSessionLog::new(self.js.clone(), &self.session_key);
        let entries = log.load_events_latest_async().await?;
        let through_seq = harnx_core::session_reconstruct::latest_prompt_seq(&entries)
            .context("the prompt is in the log")?;
        log.append_event_async(&SessionLogEntry::Message {
            id: Some("reply".into()),
            role: MessageRole::Assistant,
            content: MessageContent::Text("quick reply".into()),
            timestamp: None,
            fence_token: Some(1),
        })
        .await?;
        log.append_event_async(&SessionLogEntry::TurnEnd {
            context_tokens: None,
            through_seq,
            fence_token: 1,
            timestamp: None,
            usage: None,
        })
        .await?;
        Ok(())
    }

    /// The client's checks for a lease holder, as the broker sees them.
    async fn watch_lease_checks(&self) -> Result<async_nats::Subscriber> {
        let config = NatsLeaseConfig::default();
        let client = self.js.client();
        let checks = client
            .subscribe(format!(
                "$JS.API.DIRECT.GET.KV_{bucket}.$KV.{bucket}.{key}",
                bucket = config.bucket,
                key = config.key_for_session(&self.session_key),
            ))
            .await?;
        client.flush().await?;
        Ok(checks)
    }
}

/// A client following its own turn on one thread, which a test can stop to
/// keep the client from making its first lease check.
struct Client {
    runtime: tokio::runtime::Handle,
    turn: tokio::sync::oneshot::Receiver<Result<NatsTurnResult>>,
}

impl Client {
    fn start(url: &str, session_id: &str) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let handle = runtime.handle().clone();
        let (done, turn) = tokio::sync::oneshot::channel();
        let (url, session_id) = (url.to_string(), session_id.to_string());
        std::thread::spawn(move || {
            let result = runtime.block_on(async {
                let session = open_session(&url, &session_id).await?;
                session.run_turn("hello", Arc::new(NullSink), None).await
            });
            let _ = done.send(result);
        });
        Ok(Self {
            runtime: handle,
            turn,
        })
    }

    /// Stop the client's only thread until the returned sender is dropped.
    async fn hold(&self) -> Result<mpsc::Sender<()>> {
        let (resume, resumed) = mpsc::channel::<()>();
        let (stopped, stop) = tokio::sync::oneshot::channel();
        self.runtime.spawn(async move {
            let _ = stopped.send(());
            let _ = resumed.recv();
        });
        stop.await.context("the client ended before its turn did")?;
        Ok(resume)
    }

    async fn result(self) -> Result<NatsTurnResult> {
        tokio::time::timeout(CLAIM_BUDGET * 2, self.turn)
            .await
            .context("the turn never ended")??
    }
}

fn assert_reports_lost_worker(result: &NatsTurnResult, waited: Duration) {
    let error = result.error.as_deref().unwrap_or_default();
    assert!(
        error.contains("stopped without answering"),
        "after {waited:?}: {error:?}"
    );
    assert!(waited < CLAIM_BUDGET, "reported only after {waited:?}");
}

/// Run a turn whose worker does `work` between the client's activation and
/// its first lease check.
async fn turn_with_unseen_worker<F>(
    session_id: &str,
    work: impl FnOnce(Arc<Worker>) -> F,
) -> Result<Option<(NatsTurnResult, Duration)>>
where
    F: std::future::Future<Output = Result<()>>,
{
    let Some(server) = require_nats_server().await? else {
        return Ok(None);
    };
    let worker = Arc::new(Worker::new(server.url(), session_id).await?);
    let mut checks = worker.watch_lease_checks().await?;
    let mut activations = worker
        .js
        .client()
        .subscribe(harnx_runtime::nats_worker::notify_subject("local"))
        .await?;
    worker.js.client().flush().await?;

    let client = Client::start(server.url(), session_id)?;
    tokio::time::timeout(STEP_TIMEOUT, activations.next())
        .await
        .context("the client never activated its turn")?;
    let started = Instant::now();
    let held = client.hold().await?;
    work(worker.clone()).await?;
    // Requests reach this connection in the order the broker handled them.
    worker.js.client().flush().await?;
    assert!(
        checks.next().now_or_never().is_none(),
        "the client looked for a holder before the lease was gone"
    );
    drop(held);

    let result = client.result().await?;
    Ok(Some((result, started.elapsed())))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_released_before_the_first_check_reports_a_lost_worker() -> Result<()> {
    let turn = turn_with_unseen_worker("released-unseen", |worker| async move {
        worker.claim_and_release().await
    });
    if let Some((result, waited)) = turn.await? {
        assert_reports_lost_worker(&result, waited);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_expired_before_the_first_check_reports_a_lost_worker() -> Result<()> {
    let turn = turn_with_unseen_worker("expired-unseen", |worker| async move {
        worker.claim_and_crash().await
    });
    if let Some((result, waited)) = turn.await? {
        assert_reports_lost_worker(&result, waited);
    }
    Ok(())
}

/// A worker that answers and releases before the first check did its job.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_answered_before_the_first_check_is_not_a_lost_worker() -> Result<()> {
    let turn = turn_with_unseen_worker("answered-unseen", |worker| async move {
        let lease = worker.claim(NatsLeaseConfig::default()).await?;
        worker.answer().await?;
        lease.release().await
    });
    if let Some((result, _)) = turn.await? {
        assert_eq!(result.error, None);
        assert_eq!(result.response.as_deref(), Some("quick reply"));
    }
    Ok(())
}

/// A session whose key still carries an earlier turn's marker, and an input
/// for its next turn.
struct Admission {
    _server: crate::common::NatsServerHandle,
    session: NatsSession,
    worker: Worker,
    input: harnx_runtime::config::Input,
}

impl Admission {
    async fn new(session_id: &str) -> Result<Option<Self>> {
        let Some(server) = require_nats_server().await? else {
            return Ok(None);
        };
        let session = open_session(server.url(), session_id).await?;
        let worker = Worker::new(server.url(), session_id).await?;
        worker.claim_and_release().await?;
        let config = local_nats_runtime_config(server.url());
        let input = harnx_runtime::config::input::from_str(&config, "hello", None);
        Ok(Some(Self {
            _server: server,
            session,
            worker,
            input,
        }))
    }
}

/// Admission publishes the activation too, so a worker can be done with the
/// lease before anyone follows the prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lease_lost_between_admission_and_follow_reports_a_lost_worker() -> Result<()> {
    let Some(turn) = Admission::new("admitted-unseen").await? else {
        return Ok(());
    };
    let started = Instant::now();
    let prompt = turn.session.admit_input(&turn.input, None).await?;
    turn.worker.claim_and_release().await?;
    let result = turn
        .session
        .follow_admitted_prompt(prompt, Arc::new(NullSink), None, None, no_grace())
        .await?;
    assert_reports_lost_worker(&result, started.elapsed());
    Ok(())
}

struct NullObservedSink;

impl AgentEventSink for NullObservedSink {
    fn emit(&self, _: AgentEvent) {}
}

impl ObservedEventSink for NullObservedSink {
    fn emit_observed(&self, _: AdvisoryEnvelope, _: LiveEventState) {}
}

/// As above, through the follower the HTTP server runs its turns with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observed_lease_lost_before_follow_reports_a_lost_worker() -> Result<()> {
    let Some(turn) = Admission::new("observed-unseen").await? else {
        return Ok(());
    };
    let started = Instant::now();
    let prompt = turn.session.admit_observed_input(&turn.input, None).await?;
    turn.worker.claim_and_release().await?;
    let sink = Arc::new(NullObservedSink);
    let result = turn
        .session
        .follow_observed_prompt(prompt, sink, None, no_grace())
        .await?;
    assert_reports_lost_worker(&result, started.elapsed());
    Ok(())
}
