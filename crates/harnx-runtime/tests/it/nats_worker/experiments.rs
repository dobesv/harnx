//! Broker-backed T2 worker activation tests for named A/B experiments:
//! post-control metadata/store failure cleanup, durable baseline/setup errors,
//! and single-preparation consistency across tool demand and execution.

use super::*;
use anyhow::Context;
use harnx_core::agent_config::ExperimentTelemetry;
use harnx_runtime::config::ToolServerConfig;
use harnx_runtime::nats_session_metadata::{
    experiment_state, metadata_key, ExperimentArm, ExperimentState,
};
use harnx_runtime::nats_worker::{
    request_control_command, server_reconciler::ServerLauncher, worker_ready_subject,
    ActivationPause, ControlCommand, ControlListenerDropGate,
};
use std::sync::Mutex;
use tokio_util::task::AbortOnDropHandle;

const PRE_TURN_FAILURE_BUDGET: u64 = 10;

#[derive(Clone, Debug)]
struct RecordedModelView {
    model: String,
    use_tools: Option<Vec<String>>,
    instructions: String,
    telemetry: Option<ExperimentTelemetry>,
}

#[derive(Default)]
struct RecordingLauncher {
    started: Mutex<Vec<String>>,
}

impl RecordingLauncher {
    fn started(&self) -> Vec<String> {
        self.started.lock().expect("started lock").clone()
    }
}

#[async_trait::async_trait]
impl ServerLauncher for RecordingLauncher {
    async fn start(&self, server: &ToolServerConfig) -> Result<()> {
        self.started
            .lock()
            .expect("started lock")
            .push(server.name.clone());
        Ok(())
    }

    async fn stop(&self, _config_name: &str) {}
}

fn test_tool_server(name: &str) -> ToolServerConfig {
    ToolServerConfig {
        name: name.to_string(),
        command: format!("harnx-{name}-server"),
        args: Vec::new(),
        env: Default::default(),
        enabled: true,
        description: None,
        package: None,
        hooks: None,
        linger: None,
        middleware: Default::default(),
    }
}

fn recording_call_fn(
    views: Arc<Mutex<Vec<RecordedModelView>>>,
) -> harnx_runtime::agent_loop::AgentCallFn {
    Arc::new(move |_input, config, _abort| {
        let cfg = config.read();
        let agent = cfg.extract_agent();
        views.lock().expect("views lock").push(RecordedModelView {
            model: agent.model().id(),
            use_tools: agent.use_tools(),
            instructions: agent.instructions_template().to_owned(),
            telemetry: agent.experiment_telemetry().cloned(),
        });
        Box::pin(async move {
            Ok((
                "ok".to_string(),
                None,
                Vec::new(),
                CompletionTokenUsage::default(),
            ))
        })
    })
}

struct ExperimentWorkerFixture {
    daemon: AbortOnDropHandle<Result<()>>,
    root: tempfile::TempDir,
    _env: Vec<EnvGuard>,
    client: async_nats::Client,
    js: async_nats::jetstream::Context,
    store: SessionMetadataStore,
    views: Arc<Mutex<Vec<RecordedModelView>>>,
    launcher: Arc<RecordingLauncher>,
    _server: common::NatsServerHandle,
}

impl ExperimentWorkerFixture {
    /// `Ok(None)` when `nats-server` is unavailable, so callers skip. Startup
    /// errors with the binary present still propagate.
    async fn start(worker_id: &str, faults: Arc<ActivationFaults>) -> Result<Option<Self>> {
        Self::launch(worker_id, faults, None).await
    }

    /// Like [`Self::start`], with an activation ack wait longer than any
    /// pause. Fault tests that hold a delivery across a pause use it so
    /// JetStream cannot redeliver before the test resumes.
    async fn start_pause_safe(
        worker_id: &str,
        faults: Arc<ActivationFaults>,
    ) -> Result<Option<Self>> {
        Self::launch(worker_id, faults, Some(PAUSE_SAFE_ACK_WAIT)).await
    }

    async fn launch(
        worker_id: &str,
        faults: Arc<ActivationFaults>,
        ack_wait: Option<Duration>,
    ) -> Result<Option<Self>> {
        let Some(server) = worker::require_nats_server().await? else {
            return Ok(None);
        };
        let root = tempfile::tempdir()?;
        let config_dir = root.path().join("config");
        std::fs::create_dir_all(config_dir.join("clients"))?;
        std::fs::create_dir_all(config_dir.join("nats_servers"))?;
        std::fs::create_dir_all(config_dir.join("agents"))?;
        std::fs::create_dir_all(root.path().join("data"))?;
        std::fs::create_dir_all(root.path().join("state"))?;
        std::fs::write(config_dir.join("config.yaml"), "model: openai:test-model\n")?;
        std::fs::write(
            config_dir.join("nats_servers").join("local.yaml"),
            format!("url: {}\n", server.url()),
        )?;
        std::fs::write(
            config_dir.join("clients").join("openai.yaml"),
            "type: openai\napi_key: sk-test\nmodels:\n  - name: test-model\n    type: chat\n    max_input_tokens: 4096\n  - name: test-model-mini\n    type: chat\n    max_input_tokens: 4096\n",
        )?;
        let env = vec![
            EnvGuard::set("HARNX_CONFIG_DIR", config_dir.to_str().unwrap()),
            EnvGuard::set("HARNX_DATA_DIR", root.path().join("data").to_str().unwrap()),
            EnvGuard::set(
                "HARNX_STATE_DIR",
                root.path().join("state").to_str().unwrap(),
            ),
            EnvGuard::set("HARNX_NATS_URL", server.url()),
            EnvGuard::set("HARNX_NATS_TOKEN", "test-token"),
            EnvGuard::set(
                harnx_core::instance::HARNX_SERVER_SCOPE,
                harnx_core::instance::ServerScope::new().as_str(),
            ),
        ];
        let mut cfg = Config::load_from_file(&config_dir.join("config.yaml"))?;
        cfg.tool_servers = vec![test_tool_server("alpha"), test_tool_server("beta")];
        let client = cfg.nats_client("local").await?;
        let js = cfg.nats_jetstream("local").await?;
        let store = SessionMetadataStore::ensure(&js, 1).await?;
        let config = Arc::new(ConfigLock::new(cfg));

        let views = Arc::new(Mutex::new(Vec::new()));
        let launcher = Arc::new(RecordingLauncher::default());
        let mut ready = client.subscribe(worker_ready_subject("local")).await?;
        client.flush().await?;
        let mut daemon_config = WorkerDaemonConfig::managing("local", worker_id)
            .with_activation_faults_for_test(faults)
            .with_server_launcher_for_test(launcher.clone());
        if let Some(ack_wait) = ack_wait {
            daemon_config = daemon_config.with_activation_ack_wait_for_test(ack_wait);
        }
        let call_fn = recording_call_fn(Arc::clone(&views));
        let mut daemon = AbortOnDropHandle::new(tokio::spawn(async move {
            run_worker_daemon(config, daemon_config, Some(call_fn), None).await
        }));
        worker::await_worker_ready(&mut daemon, &mut ready).await?;

        Ok(Some(Self {
            _server: server,
            root,
            _env: env,
            client,
            js,
            store,
            views,
            launcher,
            daemon,
        }))
    }

    fn write_agent(&self, name: &str, body: &str) -> Result<()> {
        std::fs::write(
            self.root
                .path()
                .join("config")
                .join("agents")
                .join(format!("{name}.md")),
            body,
        )?;
        Ok(())
    }

    async fn open_session(&self, agent: &str, session_id: &str) -> Result<NatsSession> {
        NatsSession::new(
            NatsSessionConfig {
                cluster: "local".to_string(),
                initializer: SessionInitializer::named(agent, Default::default()),
                session_id: Some(session_id.to_string()),
                activation_route: harnx_runtime::SessionActivationRoute::ClusterShared,
            },
            self.client.clone(),
            self.js.clone(),
            create_abort_signal(),
        )
        .await
    }

    /// Write [`TRIAL_AGENT`] as `exp-agent`, open `session_id` on it and
    /// start a turn there, then wait until the activation holds at
    /// `after_control` with its control listener answering. Returns the
    /// running turn and the storage key.
    async fn spawn_trial_turn_to_control(
        &self,
        session_id: &str,
        after_control: &ActivationPause,
    ) -> Result<(SpawnedTurn, String)> {
        self.write_agent("exp-agent", TRIAL_AGENT)?;
        let session = self.open_session("exp-agent", session_id).await?;
        let key = harnx_core::session_identity::session_key(Some("exp-agent"), session_id);
        let turn = spawn_turn(&session, "hello");
        tokio::time::timeout(CI_SAFE_TIMEOUT, after_control.reached.notified()).await?;
        assert_control_live(&self.client, &key).await?;
        Ok((turn, key))
    }

    /// Stop the worker, then remove its config and state directories, which
    /// it reads until it exits.
    async fn finish(self) {
        self.daemon.abort();
        let _ = self.daemon.await;
        self.root.close().expect("remove fixture directory");
    }
}

type SpawnedTurn = AbortOnDropHandle<Result<harnx_runtime::nats_session::NatsTurnResult>>;

fn spawn_turn(session: &NatsSession, prompt: &'static str) -> SpawnedTurn {
    let session = session.clone();
    AbortOnDropHandle::new(tokio::spawn(async move {
        session
            .with_external_admission()
            .run_turn(prompt, Arc::new(NullSink), None)
            .await
    }))
}

async fn run_turn(
    session: &NatsSession,
    prompt: &str,
) -> Result<harnx_runtime::nats_session::NatsTurnResult> {
    tokio::time::timeout(
        CI_SAFE_TIMEOUT,
        session
            .clone()
            .with_external_admission()
            .run_turn(prompt, Arc::new(NullSink), None),
    )
    .await?
}

async fn assert_control_live(client: &async_nats::Client, key: &str) -> Result<()> {
    // Worker and probe use different connections. Flushing the worker's SUB
    // writes it to the socket but doesn't wait for broker processing.
    let command = ControlCommand::Compact {
        compaction_id: "live-check".into(),
    };
    poll_until(async || {
        Ok(
            request_control_command(client, key, &command, Duration::from_secs(5))
                .await
                .is_ok(),
        )
    })
    .await
    .context("control listener must be live at after_control pause")
}

fn control_listener_absent(reply: Result<()>) -> Result<bool> {
    match reply {
        Ok(()) => Ok(false), // An ACK still proves a live listener; keep polling.
        // The broker may not have processed the listener's unsubscribe yet, so
        // a silent request is not yet proof of absence. The caller's overall
        // deadline bounds the polling. `request_control_command` wraps the
        // request in `tokio::time::timeout`, whose `Elapsed` usually fires
        // before async-nats' own (longer) request timeout.
        Err(error)
            if error.chain().any(|cause| {
                cause.is::<tokio::time::error::Elapsed>()
                    || cause
                        .downcast_ref::<async_nats::RequestError>()
                        .is_some_and(|request| {
                            request.kind() == async_nats::RequestErrorKind::TimedOut
                        })
            }) =>
        {
            Ok(false)
        }
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<async_nats::RequestError>()
                    .is_some_and(|request| {
                        request.kind() == async_nats::RequestErrorKind::NoResponders
                    })
            }) =>
        {
            Ok(true)
        }
        Err(error) => Err(error.context("control absence probe failed without NoResponders")),
    }
}

#[test]
fn experiment_control_absence_requires_typed_no_responders() {
    assert!(!control_listener_absent(Ok(())).unwrap());
    let no_responders = async_nats::RequestError::from(async_nats::RequestErrorKind::NoResponders);
    assert!(
        control_listener_absent(Err(anyhow::Error::new(no_responders).context("RPC context")))
            .unwrap()
    );
    let timeout = async_nats::RequestError::from(async_nats::RequestErrorKind::TimedOut);
    assert!(!control_listener_absent(Err(timeout.into())).unwrap());
    let elapsed = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(Duration::ZERO, std::future::pending::<()>()).await
        })
        .unwrap_err();
    assert!(
        !control_listener_absent(Err(anyhow::Error::new(elapsed)
            .context("timed out waiting for session control acknowledgement")))
        .unwrap(),
        "the outer tokio timeout must keep polling, not abort"
    );
    assert!(
        control_listener_absent(Err(anyhow::anyhow!("transport failure: NoResponders"))).is_err()
    );
}

async fn assert_no_control_listener(client: &async_nats::Client, session_key: &str) -> Result<()> {
    let hint = ControlCommand::Compact {
        compaction_id: "experiment-listener-probe".into(),
    };
    poll_until(async || {
        control_listener_absent(
            request_control_command(client, session_key, &hint, Duration::from_secs(5)).await,
        )
    })
    .await
    .context("control listener from failed activation still answers")
}

/// Longer than every pause window in the fault tests (each wait is bounded by
/// `CI_SAFE_TIMEOUT`), so JetStream cannot redeliver a held activation.
const PAUSE_SAFE_ACK_WAIT: Duration = Duration::from_secs(300);

/// The held activation was delivered exactly once so far. Redelivery during a
/// pause would rerun the failing preparation before the test restores state.
async fn assert_single_delivery(js: &async_nats::jetstream::Context) -> Result<()> {
    let stream = js.get_stream("WORK_NOTIFY_local").await?;
    let mut consumer: async_nats::jetstream::consumer::PullConsumer = stream
        .get_consumer("workers")
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let info = consumer.info().await?;
    anyhow::ensure!(
        info.delivered.consumer_sequence == 1,
        "activation redelivered during pause: consumer sequence {}",
        info.delivered.consumer_sequence
    );
    Ok(())
}

async fn assert_lease_released(
    js: &async_nats::jetstream::Context,
    session_key: &str,
) -> Result<()> {
    let lease_cfg = NatsLeaseConfig::default();
    let bucket = open_lease_bucket(js, &lease_cfg)
        .await
        .context("lease bucket")?;
    poll_until(async || {
        Ok(lease_holder_in(&bucket, &lease_cfg, session_key)
            .await?
            .is_none())
    })
    .await
    .context("lease must be released")
}

async fn wait_for_terminal_activation(
    js: &async_nats::jetstream::Context,
    minimum_consumer_sequence: u64,
) -> Result<u64> {
    let stream = js.get_stream("WORK_NOTIFY_local").await?;
    let consumer: async_nats::jetstream::consumer::PullConsumer = stream
        .get_consumer("workers")
        .await
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    tokio::time::timeout(CI_SAFE_TIMEOUT, async {
        loop {
            let info = consumer.get_info().await?;
            if info.delivered.consumer_sequence >= minimum_consumer_sequence
                && info.num_ack_pending == 0
                && stream.get_info().await?.state.messages == 0
            {
                return Ok::<_, anyhow::Error>(info.delivered.consumer_sequence);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

fn session_log(js: &async_nats::jetstream::Context, storage_key: &str) -> NatsSessionLog {
    NatsSessionLog::new_with_replicas(js.clone(), storage_key, 1)
}

const TRIAL_AGENT: &str = "---\nmodel: openai:test-model\nuse_tools: [alpha_*]\nexperiment:\n  label: prompt-v2\n  patches: '.instructions = \"variant instructions\"'\n---\nbaseline instructions\n";

/// Real post-control metadata store absence (after preflight already passed)
/// must stop and await the control listener, release the lease, start no
/// tool servers, and allow clean enrollment once metadata is restored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_post_control_metadata_read_failure_stops_listener_releases_lease_and_recovers(
) -> Result<()> {
    let after_control = ActivationPause::armed();
    let after_cleanup = ActivationPause::armed();
    let (listener_drop, allow_destruction) = ControlListenerDropGate::armed();
    let faults = Arc::new(ActivationFaults {
        after_control: Some(Arc::clone(&after_control)),
        control_listener_drop: Some(Arc::clone(&listener_drop)),
        after_preparation_cleanup: Some(Arc::clone(&after_cleanup)),
        ..Default::default()
    });
    let Some(fixture) =
        ExperimentWorkerFixture::start_pause_safe("worker-exp-meta-read", faults).await?
    else {
        return Ok(());
    };
    let (turn, storage_key) = fixture
        .spawn_trial_turn_to_control("meta-read-fail", &after_control)
        .await?;

    // Kept to put back later: a record built afresh would name a new log for
    // a cohort session, and the prompt is in the one this record names.
    let original = fixture
        .store
        .kv_store()
        .get(metadata_key(&storage_key))
        .await?
        .context("the session has a record before the purge")?;
    assert_eq!(
        experiment_state(&serde_json::from_slice(&original)?)?,
        Some(ExperimentState::Pending),
        "the record put back is still pending enrollment"
    );
    fixture
        .store
        .kv_store()
        .purge(&metadata_key(&storage_key))
        .await?;
    after_control.resume.notify_one();

    tokio::time::timeout(CI_SAFE_TIMEOUT, listener_drop.reached.notified()).await?;
    let lease_cfg = NatsLeaseConfig::default();
    let bucket = open_lease_bucket(&fixture.js, &lease_cfg)
        .await
        .context("lease bucket must exist while destruction is blocked")?;
    let holder = lease_holder_in(&bucket, &lease_cfg, &storage_key)
        .await?
        .expect("lease must remain held while listener destruction is blocked");
    assert_eq!(holder.worker_id, "worker-exp-meta-read");
    assert!(fixture.launcher.started().is_empty());
    assert!(fixture.views.lock().expect("views lock").is_empty());
    allow_destruction
        .send(())
        .expect("allow listener destruction");

    tokio::time::timeout(CI_SAFE_TIMEOUT, after_cleanup.reached.notified()).await?;
    assert_no_control_listener(&fixture.client, &storage_key).await?;
    assert_lease_released(&fixture.js, &storage_key).await?;
    assert_single_delivery(&fixture.js).await?;
    assert!(fixture.launcher.started().is_empty());
    assert!(fixture.views.lock().expect("views lock").is_empty());

    // Restore the record as it was before NAK redelivers.
    fixture
        .store
        .kv_store()
        .create(metadata_key(&storage_key), original)
        .await?;
    after_cleanup.resume.notify_one();

    let outcome = tokio::time::timeout(CI_SAFE_TIMEOUT, turn).await???;
    assert!(outcome.error.is_none(), "recovery turn failed: {outcome:?}");
    assert_eq!(fixture.launcher.started(), vec!["alpha".to_string()]);
    let views = fixture.views.lock().expect("views lock").clone();
    assert_eq!(views.len(), 1);
    assert!(matches!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(ExperimentState::Assigned { ref label, .. }) if label == "prompt-v2"
    ));

    fixture.finish().await;
    Ok(())
}

/// Real post-control enrollment store failure (`worker_fence_token` advanced
/// past the lease fence in KV) stops and awaits the control listener,
/// releases the lease, preserves `Pending`, and exhausts retries durably.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_post_control_enrollment_write_failure_stops_listener_releases_lease_and_preserves_pending(
) -> Result<()> {
    let after_control = ActivationPause::armed();
    let after_cleanup = ActivationPause::armed();
    let faults = Arc::new(ActivationFaults {
        after_control: Some(Arc::clone(&after_control)),
        after_preparation_cleanup: Some(Arc::clone(&after_cleanup)),
        ..Default::default()
    });
    let Some(fixture) =
        ExperimentWorkerFixture::start_pause_safe("worker-exp-store-write", faults).await?
    else {
        return Ok(());
    };
    let (turn, storage_key) = fixture
        .spawn_trial_turn_to_control("enroll-write-fail", &after_control)
        .await?;

    // Advance committed fence above any worker lease revision so CAS enrollment fails in KV.
    fixture
        .store
        .patch_with_fence(&storage_key, 100_000, |_| Ok(()))
        .await?;
    after_control.resume.notify_one();

    tokio::time::timeout(CI_SAFE_TIMEOUT, after_cleanup.reached.notified()).await?;
    assert_no_control_listener(&fixture.client, &storage_key).await?;
    assert_lease_released(&fixture.js, &storage_key).await?;
    assert!(fixture.launcher.started().is_empty());
    assert_eq!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(ExperimentState::Pending)
    );
    after_cleanup.resume.notify_one();

    let outcome = tokio::time::timeout(CI_SAFE_TIMEOUT, turn).await???;
    let error = outcome.error.expect("fence failure must terminate durably");
    assert!(error.contains("fence"), "unexpected error: {error}");
    let delivered = wait_for_terminal_activation(&fixture.js, PRE_TURN_FAILURE_BUDGET).await?;
    assert_eq!(delivered, PRE_TURN_FAILURE_BUDGET);
    assert_no_control_listener(&fixture.client, &storage_key).await?;
    assert!(fixture.views.lock().expect("views lock").is_empty());
    assert_eq!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(ExperimentState::Pending)
    );

    fixture.finish().await;
    Ok(())
}

/// Baseline load failure leaves `Pending` untouched (never terminal `None`),
/// fails durably on the first delivery with zero servers/model calls, and
/// enrolls on a later activation once the agent definition is valid.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_baseline_load_failure_leaves_pending_and_fails_durably() -> Result<()> {
    let Some(fixture) =
        ExperimentWorkerFixture::start("worker-exp-baseline-err", Arc::default()).await?
    else {
        return Ok(());
    };
    let session = fixture
        .open_session("missing-agent", "baseline-err")
        .await?;
    let storage_key =
        harnx_core::session_identity::session_key(Some("missing-agent"), "baseline-err");

    let first = run_turn(&session, "first").await?;
    assert!(first.error.is_some());
    assert_eq!(wait_for_terminal_activation(&fixture.js, 1).await?, 1);
    assert!(fixture.views.lock().expect("views lock").is_empty());
    assert!(fixture.launcher.started().is_empty());
    assert_eq!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(ExperimentState::Pending)
    );

    fixture.write_agent("missing-agent", TRIAL_AGENT)?;
    let second = run_turn(&session, "second").await?;
    assert!(second.error.is_none(), "recovery failed: {second:?}");
    assert_eq!(fixture.views.lock().expect("views lock").len(), 1);
    assert!(matches!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(ExperimentState::Assigned { ref label, .. }) if label == "prompt-v2"
    ));

    fixture.finish().await;
    Ok(())
}

/// Post-enrollment setup failure (caller `patches` setting an invalid model so
/// both arms fail after enrollment) retains the committed assignment, records a
/// durable `SessionTurn` error on the first delivery without starting servers,
/// and succeeds under that same pinned assignment once the definition is fixed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_post_enrollment_setup_failure_retains_assigned_starts_no_servers_and_recovers(
) -> Result<()> {
    let Some(fixture) =
        ExperimentWorkerFixture::start("worker-exp-setup-err", Arc::default()).await?
    else {
        return Ok(());
    };
    fixture.write_agent(
        "broken-setup",
        "---\nmodel: openai:test-model\nuse_tools: [alpha_*]\nexperiment:\n  label: prompt-v2\n  patches: '.instructions = \"variant instructions\"'\npatches:\n  - '.model = \"missing-client:missing-model\"'\n---\nbaseline instructions\n",
    )?;
    let session = fixture.open_session("broken-setup", "setup-err").await?;
    let storage_key = harnx_core::session_identity::session_key(Some("broken-setup"), "setup-err");

    let first = run_turn(&session, "first").await?;
    let error = first.error.expect("invalid final model must fail durably");
    assert!(error.contains("missing-client:missing-model"), "{error}");
    assert_eq!(wait_for_terminal_activation(&fixture.js, 1).await?, 1);
    assert!(fixture.views.lock().expect("views lock").is_empty());
    assert!(
        fixture.launcher.started().is_empty(),
        "setup failure must start no experiment servers"
    );
    let assigned = experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?
        .expect("committed assignment retained");
    assert!(matches!(
        &assigned,
        ExperimentState::Assigned { label, .. } if label == "prompt-v2"
    ));
    let log = session_log(&fixture.js, &storage_key);
    assert!(log
        .load_events_async()
        .await?
        .iter()
        .any(|(_, entry)| matches!(entry, SessionLogEntry::Error { .. })));

    fixture.write_agent("broken-setup", TRIAL_AGENT)?;
    let second = run_turn(&session, "second").await?;
    assert!(second.error.is_none(), "fixed config failed: {second:?}");
    assert_eq!(fixture.launcher.started(), vec!["alpha".to_string()]);
    assert_eq!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(assigned.clone())
    );
    let views = fixture.views.lock().expect("views lock").clone();
    assert_eq!(views.len(), 1);
    let telemetry = views[0].telemetry.as_ref().expect("assigned telemetry");
    let ExperimentState::Assigned { label, arm } = assigned else {
        unreachable!();
    };
    assert_eq!(telemetry.label, label);
    assert_eq!(telemetry.arm, arm);
    assert_eq!(telemetry.applied, arm == ExperimentArm::Variant);

    fixture.finish().await;
    Ok(())
}

/// Editing the agent definition on disk after `prepare_activation_agent` but
/// before `prepare_session_services` must not split tool demand from execution:
/// activation #1 uses v1 for both, and activation #2 reloads v2 while keeping
/// the pinned cohort.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_definition_edit_after_prepare_uses_one_config_then_reloads() -> Result<()> {
    let after_prepare = ActivationPause::armed();
    let faults = Arc::new(ActivationFaults {
        after_agent_prepare: Some(Arc::clone(&after_prepare)),
        ..Default::default()
    });
    let Some(fixture) = ExperimentWorkerFixture::start("worker-exp-split", faults).await? else {
        return Ok(());
    };
    fixture.write_agent(
        "split-agent",
        "---\nmodel: openai:test-model\nuse_tools: [alpha_*]\nexperiment:\n  label: prompt-v2\n  patches: '.instructions = (.instructions // .prompt) + \" variant\"'\n---\nv1 baseline\n",
    )?;
    let session = fixture.open_session("split-agent", "split-edit").await?;
    let storage_key = harnx_core::session_identity::session_key(Some("split-agent"), "split-edit");

    let first_turn = spawn_turn(&session, "turn one");
    tokio::time::timeout(CI_SAFE_TIMEOUT, after_prepare.reached.notified()).await?;
    assert!(fixture.launcher.started().is_empty());

    // Overwrite definition before `prepare_session_services` runs.
    fixture.write_agent(
        "split-agent",
        "---\nmodel: openai:test-model-mini\nuse_tools: [beta_*]\nexperiment:\n  label: prompt-v2\n  patches: '.instructions = (.instructions // .prompt) + \" variant\"'\n---\nv2 baseline\n",
    )?;
    after_prepare.resume.notify_one();

    let first = tokio::time::timeout(CI_SAFE_TIMEOUT, first_turn).await???;
    assert!(first.error.is_none(), "turn one failed: {first:?}");
    assert_eq!(fixture.launcher.started(), vec!["alpha".to_string()]);
    let committed = experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?
        .expect("committed assignment");
    let expected_v1_prompt = match &committed {
        ExperimentState::Assigned {
            arm: ExperimentArm::Variant,
            ..
        } => "v1 baseline variant",
        ExperimentState::Assigned {
            arm: ExperimentArm::Baseline,
            ..
        } => "v1 baseline",
        other => panic!("unexpected state: {other:?}"),
    };
    let view1 = fixture.views.lock().expect("views lock")[0].clone();
    assert_eq!(view1.model, "openai:test-model");
    assert_eq!(view1.use_tools, Some(vec!["alpha_*".to_string()]));
    assert_eq!(
        view1
            .instructions
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        expected_v1_prompt
    );

    let second = run_turn(&session, "turn two").await?;
    assert!(second.error.is_none(), "turn two failed: {second:?}");
    assert_eq!(
        fixture.launcher.started(),
        vec!["alpha".to_string(), "beta".to_string()]
    );
    assert_eq!(
        experiment_state(&fixture.store.get(&storage_key).await?.unwrap().metadata)?,
        Some(committed.clone())
    );
    let expected_v2_prompt = match &committed {
        ExperimentState::Assigned {
            arm: ExperimentArm::Variant,
            ..
        } => "v2 baseline variant",
        ExperimentState::Assigned {
            arm: ExperimentArm::Baseline,
            ..
        } => "v2 baseline",
        other => panic!("unexpected state: {other:?}"),
    };
    let view2 = fixture.views.lock().expect("views lock")[1].clone();
    assert_eq!(view2.model, "openai:test-model-mini");
    assert_eq!(view2.use_tools, Some(vec!["beta_*".to_string()]));
    assert_eq!(
        view2
            .instructions
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        expected_v2_prompt
    );

    fixture.finish().await;
    Ok(())
}

/// A broker write rejection after control startup must never run an uncommitted arm.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn experiment_post_control_enrollment_kv_rejection_never_executes_uncommitted_arm(
) -> Result<()> {
    let after_control = ActivationPause::armed();
    let after_cleanup = ActivationPause::armed();
    let faults = Arc::new(ActivationFaults {
        after_control: Some(after_control.clone()),
        after_preparation_cleanup: Some(after_cleanup.clone()),
        ..Default::default()
    });
    let Some(fixture) =
        ExperimentWorkerFixture::start_pause_safe("worker-exp-kv-reject", faults).await?
    else {
        return Ok(());
    };
    let (turn, key) = fixture
        .spawn_trial_turn_to_control("kv-reject", &after_control)
        .await?;
    let pending = fixture.store.get(&key).await?.unwrap();
    let mut metadata_stream = fixture.js.get_stream("KV_harnx_sessions").await?;
    let mut config = metadata_stream.info().await?.config.clone();
    // Pending bytes fit, but the assigned label and arm cannot fit this cap.
    let original_config = config.clone();
    config.max_message_size = serde_json::to_vec(&pending.metadata)?.len() as i32;
    fixture.js.update_stream(config).await?;
    after_control.resume.notify_one();
    tokio::time::timeout(CI_SAFE_TIMEOUT, after_cleanup.reached.notified()).await?;
    assert_no_control_listener(&fixture.client, &key).await?;
    assert_lease_released(&fixture.js, &key).await?;
    assert_single_delivery(&fixture.js).await?;
    assert!(fixture.launcher.started().is_empty());
    assert!(fixture.views.lock().expect("views lock").is_empty());
    let retained = fixture.store.get(&key).await?.unwrap();
    assert_eq!(retained.revision, pending.revision);
    assert_eq!(
        experiment_state(&retained.metadata)?,
        Some(ExperimentState::Pending)
    );
    // Restore writes before redelivery; only a subsequently committed arm may run.
    fixture.js.update_stream(original_config).await?;
    after_cleanup.resume.notify_one();
    let outcome = tokio::time::timeout(CI_SAFE_TIMEOUT, turn).await???;
    assert!(outcome.error.is_none(), "recovery failed: {outcome:?}");
    let committed = experiment_state(&fixture.store.get(&key).await?.unwrap().metadata)?;
    assert!(matches!(committed, Some(ExperimentState::Assigned { .. })));
    assert_eq!(fixture.views.lock().expect("views lock").len(), 1);
    wait_for_terminal_activation(&fixture.js, 2).await?;
    fixture.finish().await;
    Ok(())
}
