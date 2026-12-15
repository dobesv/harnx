//! End-to-end: a real managing worker starts only the servers its active
//! sessions' agents use, and actually deregisters a server it stops. Built on
//! the pattern in `package_tool_naming_e2e.rs`. See `tool_reconciler.rs` and
//! `tool_reconciler_race.rs` for the fake-launcher unit coverage.

use crate::common;

use futures_util::{StreamExt, TryStreamExt};
use harnx_core::event::{AgentEvent, AgentEventSink};
use harnx_core::middleware::{MiddlewareDefinition, MiddlewareEntry, MiddlewareSourceConfig};
use harnx_runtime::config::ConfigLock;
use harnx_runtime::config::{
    Config, GlobalConfig, ToolServerConfig, HARNX_NATS_TOKEN_ENV, HARNX_NATS_URL_ENV,
    LOCAL_CLUSTER_KEY,
};
use harnx_runtime::nats_session_metadata::{SessionMetadata, SessionMetadataStore};
use harnx_runtime::nats_worker::server_reconciler::{ServerReconciler, SupervisorLauncher};
use harnx_runtime::nats_worker::{
    publish_session_activate, run_worker_daemon, SessionActivate, ToolServerStartConfig,
    WorkerDaemonConfig,
};
use harnx_runtime::{NatsSession, NatsSessionConfig, SessionActivationRoute, SessionInitializer};
use harnx_toolset::Registration;
use harnx_toolset_server::TOOL_REGISTRY_BUCKET;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

const E2E_TOKEN: &str = "tool-reconciler-e2e-token";

struct NoopEventSink;

impl AgentEventSink for NoopEventSink {
    fn emit(&self, _event: AgentEvent) {}
}

struct EnvGuard(Vec<(&'static str, Option<OsString>)>);

impl EnvGuard {
    fn install(values: &[(&'static str, &str)]) -> Self {
        let previous = values
            .iter()
            .map(|(name, _)| (*name, std::env::var_os(name)))
            .collect();
        for (name, value) in values {
            // SAFETY: nextest gives each test its own process, so mutating
            // this process's environment does not race other tests.
            unsafe { std::env::set_var(name, value) };
        }
        Self(previous)
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (name, value) in self.0.drain(..) {
            // SAFETY: see `install`.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }
}

/// Resolve a workspace binary by its crate/binary name (the two always match
/// for the servers this test builds), building it with `cargo build -p <name>`
/// if a package-scoped test run has not produced it yet. Mirrors
/// `fs_server_binary` in `package_tool_naming_e2e.rs`.
fn resolve_binary(name: &str) -> anyhow::Result<PathBuf> {
    let mut path = std::env::current_exe()?;
    path = harnx_core::bin_dir_of_exe(&path);
    path.push(if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    });
    if path.is_file() {
        return Ok(path);
    }

    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| anyhow::anyhow!("resolve workspace root"))?
        .to_path_buf();
    let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["build", "-p", name])
        .current_dir(workspace)
        .status()?;
    anyhow::ensure!(status.success(), "building {name} failed");
    anyhow::ensure!(path.is_file(), "{name} not found at {}", path.display());
    Ok(path)
}

/// A minimal agent fixture: the name `retrieve_agent` loads it by, and the
/// `use_tools` selector that decides which tool server its session gets.
/// Bundling the two avoids threading a `(name, use_tools)` string pair
/// through every helper that needs one or the other.
struct AgentFixture {
    name: &'static str,
    use_tools: &'static str,
}

/// Write a minimal agent file `retrieve_agent` can load by name: no `model:`
/// (so agent resolution needs no configured client), just a `use_tools`
/// selector naming which tool server this agent's session should get.
fn write_agent(agents_dir: &Path, agent: &AgentFixture) -> anyhow::Result<()> {
    std::fs::write(
        agents_dir.join(format!("{}.md", agent.name)),
        format!(
            "---\nuse_tools: {}\n---\nstub agent instructions\n",
            agent.use_tools
        ),
    )?;
    Ok(())
}

/// Config names of every server currently registered, regardless of which
/// worker scope registered them — the test doesn't know (and doesn't need to
/// know) the scope the worker minted for itself.
async fn registered_config_names(client: &async_nats::Client) -> Vec<String> {
    let Ok(store) = async_nats::jetstream::new(client.clone())
        .get_key_value(TOOL_REGISTRY_BUCKET)
        .await
    else {
        // Bucket doesn't exist yet: no server has attempted to register.
        return Vec::new();
    };
    let Ok(keys) = store.keys().await else {
        return Vec::new();
    };
    let Ok(keys) = keys.try_collect::<Vec<_>>().await else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for key in keys {
        if let Ok(Some(entry)) = store.get(&key).await {
            if let Ok(registration) = serde_json::from_slice::<Registration>(&entry) {
                names.push(registration.config);
            }
        }
    }
    names
}

/// Poll the registry with a deadline until `config_name`'s presence matches
/// `want_present`. Server startup/teardown time varies, so this must never
/// be a fixed sleep.
async fn await_registration_state(
    client: &async_nats::Client,
    config_name: &str,
    want_present: bool,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let present = registered_config_names(client)
            .await
            .iter()
            .any(|name| name == config_name);
        if present == want_present {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "'{config_name}' did not reach the expected registration state within the deadline"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Poll the registry with a deadline until `config_name` appears.
async fn await_registered(client: &async_nats::Client, config_name: &str) -> anyhow::Result<()> {
    await_registration_state(client, config_name, true).await
}

async fn activate(
    jetstream: &async_nats::jetstream::Context,
    activation: &SessionActivate,
) -> anyhow::Result<()> {
    publish_session_activate(jetstream, LOCAL_CLUSTER_KEY, activation, 1).await?;
    Ok(())
}

/// Build the worker config for the e2e test with `time` and `plans` servers.
fn e2e_worker_config(time_binary: PathBuf, plans_binary: PathBuf) -> GlobalConfig {
    Arc::new(ConfigLock::new(Config {
        model: harnx_core::model::Model::new("test", "test-model"),
        tool_servers: vec![
            ToolServerConfig {
                name: "time".to_string(),
                command: time_binary.to_string_lossy().into_owned(),
                args: Vec::new(),
                env: Default::default(),
                enabled: true,
                description: None,
                package: None,
                hooks: None,
                linger: None,
                middleware: Default::default(),
            },
            ToolServerConfig {
                name: "plans".to_string(),
                command: plans_binary.to_string_lossy().into_owned(),
                args: Vec::new(),
                env: Default::default(),
                enabled: true,
                description: None,
                package: None,
                hooks: None,
                linger: None,
                middleware: Default::default(),
            },
        ],
        ..Config::default()
    }))
}

/// A trivial stub: ends every turn immediately with no tool calls. What
/// happens after `handle_activation` calls `session_started` (which is
/// everything this test cares about) doesn't depend on it — this exists only
/// so the session's background execution doesn't try to reach a real LLM.
fn stub_call_fn() -> harnx_runtime::agent_loop::AgentCallFn {
    Arc::new(move |_input, _config, _abort| {
        Box::pin(async move {
            Ok((
                "stub reply".to_string(),
                None,
                Vec::new(),
                harnx_runtime::client::CompletionTokenUsage::default(),
            ))
        })
    })
}

/// Capture the tools selected for each outbound model request. The first
/// activation in the cache-race regression deliberately primes discovery
/// before the second activation starts its tool server.
fn capture_selected_tools(
    calls: tokio::sync::mpsc::UnboundedSender<Vec<String>>,
) -> harnx_runtime::agent_loop::AgentCallFn {
    Arc::new(move |_input, config, _abort| {
        let selected = {
            let config = config.read();
            let agent = config.agent.as_ref().expect("active test agent");
            config
                .select_tools(agent)
                .unwrap_or_default()
                .into_iter()
                .map(|tool| tool.name)
                .collect()
        };
        let calls = calls.clone();
        Box::pin(async move {
            calls
                .send(selected)
                .map_err(|_| anyhow::anyhow!("selected-tool receiver closed"))?;
            Ok((
                "stub reply".to_string(),
                None,
                Vec::new(),
                harnx_runtime::client::CompletionTokenUsage::default(),
            ))
        })
    })
}

fn single_time_server_config(time_binary: PathBuf) -> GlobalConfig {
    Arc::new(ConfigLock::new(Config {
        model: harnx_core::model::Model::new("test", "test-model"),
        tool_servers: vec![ToolServerConfig {
            name: "time".to_string(),
            command: time_binary.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: Default::default(),
            enabled: true,
            description: None,
            package: None,
            hooks: None,
            linger: None,
            middleware: Default::default(),
        }],
        ..Config::default()
    }))
}

async fn spawn_capturing_worker(
    config: GlobalConfig,
    nats_url: &str,
) -> anyhow::Result<(
    tokio::task::JoinHandle<anyhow::Result<()>>,
    async_nats::Client,
    tokio::sync::mpsc::UnboundedReceiver<Vec<String>>,
)> {
    let client = async_nats::ConnectOptions::new()
        .token(E2E_TOKEN.to_string())
        .connect(nats_url)
        .await?;
    let mut readiness = client
        .subscribe(harnx_runtime::nats_worker::worker_ready_subject(
            LOCAL_CLUSTER_KEY,
        ))
        .await?;
    client.flush().await?;
    let (selected_tx, selected_rx) = tokio::sync::mpsc::unbounded_channel();
    let daemon = WorkerDaemonConfig::managing(LOCAL_CLUSTER_KEY, "tool-cache-race-e2e");
    let worker = tokio::spawn(async move {
        run_worker_daemon(
            config,
            daemon,
            Some(capture_selected_tools(selected_tx)),
            None,
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(5), readiness.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("worker readiness subscription closed"))?;
    Ok((worker, client, selected_rx))
}

async fn run_agent_turn(
    client: &async_nats::Client,
    session_id: &str,
    agent: &str,
    prompt: &str,
) -> anyhow::Result<()> {
    let session = NatsSession::new(
        NatsSessionConfig {
            cluster: LOCAL_CLUSTER_KEY.to_string(),
            initializer: SessionInitializer::named(agent, Default::default()),
            session_id: Some(session_id.to_string()),
            activation_route: SessionActivationRoute::ClusterShared,
        },
        client.clone(),
        async_nats::jetstream::new(client.clone()),
        harnx_core::abort::create_abort_signal(),
    )
    .await?;
    session
        .clone()
        .with_external_admission()
        .run_turn(prompt, Arc::new(NoopEventSink), None)
        .await?;
    Ok(())
}

async fn next_selected_tools(
    calls: &mut tokio::sync::mpsc::UnboundedReceiver<Vec<String>>,
) -> anyhow::Result<Vec<String>> {
    tokio::time::timeout(Duration::from_secs(20), calls.recv())
        .await?
        .ok_or_else(|| anyhow::anyhow!("selected-tool sender closed"))
}

async fn reserve_named_session(
    store: &SessionMetadataStore,
    session_id: &str,
    agent: &str,
) -> anyhow::Result<()> {
    store
        .create(&SessionMetadata::new(
            session_id,
            SessionInitializer::named(agent, Default::default()),
        ))
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_only_starts_the_servers_its_agent_uses() -> anyhow::Result<()> {
    harnx_core::require_nextest();
    let Some(nats) = common::spawn_nats_server_with_options(common::SpawnNatsServerOptions {
        auth_token: Some(E2E_TOKEN.to_string()),
    })
    .await?
    else {
        eprintln!("skipping: nats-server binary not available");
        return Ok(());
    };

    let time_binary = resolve_binary("harnx-time-tools")?;
    let plans_binary = resolve_binary("harnx-plans-tools")?;

    const AGENT_TIME: AgentFixture = AgentFixture {
        name: "agent-time",
        use_tools: "time_*",
    };
    const AGENT_PLANS: AgentFixture = AgentFixture {
        name: "agent-plans",
        use_tools: "plans_*",
    };

    let config_root = tempfile::tempdir()?;
    let agents_dir = config_root.path().join("agents");
    std::fs::create_dir_all(&agents_dir)?;
    write_agent(&agents_dir, &AGENT_TIME)?;
    write_agent(&agents_dir, &AGENT_PLANS)?;

    // The worker resolves both its main connection and its tool servers'
    // broker from this handoff (`LOCAL_CLUSTER_KEY` always does, regardless
    // of `HARNX_CONFIG_DIR`), and `retrieve_agent` finds the two agent files
    // above under `HARNX_CONFIG_DIR`.
    let _env = EnvGuard::install(&[
        (HARNX_NATS_URL_ENV, nats.url()),
        (HARNX_NATS_TOKEN_ENV, E2E_TOKEN),
        ("HARNX_CONFIG_DIR", &config_root.path().to_string_lossy()),
    ]);

    let config = e2e_worker_config(time_binary, plans_binary);

    let daemon = WorkerDaemonConfig::managing(LOCAL_CLUSTER_KEY, "tool-reconciler-e2e");
    let worker_config = config.clone();
    let _worker = tokio::spawn(async move {
        run_worker_daemon(worker_config, daemon, Some(stub_call_fn()), None).await
    });

    let client = async_nats::ConnectOptions::new()
        .token(E2E_TOKEN.to_string())
        .connect(nats.url())
        .await?;
    let jetstream = async_nats::jetstream::new(client.clone());

    let metadata_store = SessionMetadataStore::ensure(&jetstream, 1).await?;
    reserve_named_session(&metadata_store, "s1", AGENT_TIME.name).await?;
    reserve_named_session(&metadata_store, "s2", AGENT_PLANS.name).await?;

    AGENT_TIME.activate(&jetstream, "s1").await?;
    await_registered(&client, "time").await?;

    assert!(
        !registered_config_names(&client)
            .await
            .iter()
            .any(|name| name == "plans"),
        "no active session uses the plans server, so it must not be running"
    );

    AGENT_PLANS.activate(&jetstream, "s2").await?;
    await_registered(&client, "plans").await?;
    assert!(
        registered_config_names(&client)
            .await
            .iter()
            .any(|name| name == "time"),
        "starting a second session must not disturb the first session's servers"
    );

    Ok(())
}

/// Linger window for the middleware-only-server test: long enough that both
/// servers stay registered across the moment the session's turn completes,
/// short enough that the reservation handler's periodic sweep tears them
/// down well inside the 20s polling deadline. Existing reconciler tests
/// watch teardown at a zero linger; this test needs the linger itself
/// observable, because the session ends as soon as its turn does.
const MIDDLEWARE_ONLY_LINGER: Duration = Duration::from_secs(3);

/// #2796: a server the session's agent never selects must still start when
/// middleware needs one of its tools. Here `plans` is demanded only by a
/// middleware entry declared inside its own server config — the aws-creds
/// shape — with `tools: [plans_list_plans]`, while the agent's
/// `use_tools: time_*` matches the `time` server alone. The turn is driven
/// through the real activation path, so a missing middleware union at
/// selection time leaves `plans` unstarted and the middleware's tool
/// unallowlisted. After the turn ends, the middleware-only server must
/// linger and stop exactly like the agent-selected one.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_starts_servers_that_only_its_middleware_needs() -> anyhow::Result<()> {
    harnx_core::require_nextest();
    let Some(nats) = common::spawn_nats_server_with_options(common::SpawnNatsServerOptions {
        auth_token: Some(E2E_TOKEN.to_string()),
    })
    .await?
    else {
        eprintln!("skipping: nats-server binary not available");
        return Ok(());
    };

    const AGENT_TIME_ONLY: AgentFixture = AgentFixture {
        name: "agent-time-only",
        use_tools: "time_*",
    };

    let config_root = tempfile::tempdir()?;
    let agents_dir = config_root.path().join("agents");
    std::fs::create_dir_all(&agents_dir)?;
    write_agent(&agents_dir, &AGENT_TIME_ONLY)?;
    let _env = EnvGuard::install(&[
        (HARNX_NATS_URL_ENV, nats.url()),
        (HARNX_NATS_TOKEN_ENV, E2E_TOKEN),
        ("HARNX_CONFIG_DIR", &config_root.path().to_string_lossy()),
    ]);

    let config = e2e_worker_config(
        resolve_binary("harnx-time-tools")?,
        resolve_binary("harnx-plans-tools")?,
    );
    {
        let mut config = config.write();
        let plans = config
            .tool_servers
            .iter_mut()
            .find(|server| server.name == "plans")
            .expect("e2e_worker_config includes the plans server");
        plans
            .middleware
            .entries
            .push(MiddlewareEntry::Full(MiddlewareDefinition {
                name: "plans-helper".to_string(),
                // Selection ignores match patterns on purpose — the session
                // may call a matching tool at any time — so `.*` keeps the
                // fixture minimal. The inline `bash: next` script exists
                // only so resolution succeeds; the stub agent never calls
                // a tool, so it never runs.
                matcher: ".*".to_string(),
                source: MiddlewareSourceConfig::Bash {
                    bash: "next".to_string(),
                },
                // A concrete tool name, the way `aws_creds_environment`
                // names a tool of the `aws_creds` server.
                tools: vec!["plans_list_plans".to_string()],
                fetch: Vec::new(),
                timeout: Duration::from_secs(30),
                on_error: Default::default(),
            }));
    }

    let daemon = WorkerDaemonConfig::managing(LOCAL_CLUSTER_KEY, "middleware-reconciler-e2e")
        .with_tool_reservation_timing_for_test(Duration::from_secs(10), MIDDLEWARE_ONLY_LINGER);
    let worker_config = config.clone();
    let worker = tokio::spawn(async move {
        run_worker_daemon(worker_config, daemon, Some(stub_call_fn()), None).await
    });

    let client = async_nats::ConnectOptions::new()
        .token(E2E_TOKEN.to_string())
        .connect(nats.url())
        .await?;
    // Wait for readiness so the activation cannot beat the worker's
    // subscriptions, the same way `spawn_capturing_worker` does.
    let mut readiness = client
        .subscribe(harnx_runtime::nats_worker::worker_ready_subject(
            LOCAL_CLUSTER_KEY,
        ))
        .await?;
    client.flush().await?;
    tokio::time::timeout(Duration::from_secs(5), readiness.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("worker readiness subscription closed"))?;

    // A full turn exercises the real activation path: claim, server start,
    // execution, then session end — which releases both servers' user.
    run_agent_turn(&client, "middleware-only", AGENT_TIME_ONLY.name, "stub").await?;

    await_registered(&client, "time").await?;
    await_registered(&client, "plans").await?;

    // Both servers linger after the session ends — refcounting treats the
    // middleware-only server like the agent-selected one — and the
    // reservation handler's periodic sweep stops them once the linger
    // window passes.
    await_deregistered(&client, "time").await?;
    await_deregistered(&client, "plans").await?;

    worker.abort();
    let _ = worker.await;
    Ok(())
}

/// A completed model request can cache discovery before a later activation
/// starts an on-demand server. The later activation must replace that stale
/// snapshot after registration, or its first request omits the new tools for
/// the full registration refresh interval.
#[tokio::test(flavor = "multi_thread")]
async fn first_request_after_activation_sees_newly_started_server() -> anyhow::Result<()> {
    harnx_core::require_nextest();
    let Some(nats) = common::spawn_nats_server_with_options(common::SpawnNatsServerOptions {
        auth_token: Some(E2E_TOKEN.to_string()),
    })
    .await?
    else {
        eprintln!("skipping: nats-server binary not available");
        return Ok(());
    };

    const AGENT_WITHOUT_SERVER: AgentFixture = AgentFixture {
        name: "agent-without-server",
        use_tools: "missing_*",
    };
    const AGENT_TIME: AgentFixture = AgentFixture {
        name: "agent-time-after-cache",
        use_tools: "time_*",
    };

    let config_root = tempfile::tempdir()?;
    let agents_dir = config_root.path().join("agents");
    std::fs::create_dir_all(&agents_dir)?;
    write_agent(&agents_dir, &AGENT_WITHOUT_SERVER)?;
    write_agent(&agents_dir, &AGENT_TIME)?;
    let _env = EnvGuard::install(&[
        (HARNX_NATS_URL_ENV, nats.url()),
        (HARNX_NATS_TOKEN_ENV, E2E_TOKEN),
        ("HARNX_CONFIG_DIR", &config_root.path().to_string_lossy()),
    ]);

    let config = single_time_server_config(resolve_binary("harnx-time-tools")?);
    let (worker, client, mut selected_rx) = spawn_capturing_worker(config, nats.url()).await?;

    run_agent_turn(
        &client,
        "prime-cache",
        AGENT_WITHOUT_SERVER.name,
        "prime discovery",
    )
    .await?;
    let priming_tools = next_selected_tools(&mut selected_rx).await?;
    assert!(
        priming_tools.iter().all(|name| !name.starts_with("time_")),
        "the priming request must precede time registration: {priming_tools:?}"
    );

    run_agent_turn(
        &client,
        "start-time",
        AGENT_TIME.name,
        "use the time server",
    )
    .await?;
    let first_time_tools = next_selected_tools(&mut selected_rx).await?;
    assert!(
        first_time_tools
            .iter()
            .any(|name| name == "time_get_current_time"),
        "the first request after activation omitted the newly registered time tools: \
         {first_time_tools:?}"
    );

    worker.abort();
    let _ = worker.await;
    Ok(())
}

/// Poll the registry with a deadline until `config_name` no longer appears.
async fn await_deregistered(client: &async_nats::Client, config_name: &str) -> anyhow::Result<()> {
    await_registration_state(client, config_name, false).await
}

/// `SupervisorLauncher::stop` must actually deregister, not just drop the
/// supervisor: `ToolServerSupervisor` relies on its monitor tasks' own exit
/// path for that (see `tool_supervisor.rs`), and `Drop` only aborts those
/// tasks past the point where they'd run it. A bare drop leaves the
/// registration behind until its 90s TTL expires — long after `stop`
/// returned — so a session that starts moments later can be handed a tool
/// backed by an already-dead process.
#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_server_actually_removes_its_registration() -> anyhow::Result<()> {
    harnx_core::require_nextest();
    let Some(nats) = common::spawn_nats_server_with_options(common::SpawnNatsServerOptions {
        auth_token: Some(E2E_TOKEN.to_string()),
    })
    .await?
    else {
        eprintln!("skipping: nats-server binary not available");
        return Ok(());
    };

    let time_binary = resolve_binary("harnx-time-tools")?;
    let client = async_nats::ConnectOptions::new()
        .token(E2E_TOKEN.to_string())
        .connect(nats.url())
        .await?;
    let instance_id = harnx_core::instance::ServerScope::new();
    let start = ToolServerStartConfig::new(client.clone(), instance_id, nats.url(), E2E_TOKEN);
    let launcher = Arc::new(SupervisorLauncher::new(start));
    // Zero linger: `session_ended` stops the server on the same call that
    // drops its last user, so the test doesn't need to wait out a real
    // linger window to exercise `stop`.
    let reconciler = ServerReconciler::new(launcher, Duration::ZERO);

    let time_server = ToolServerConfig {
        middleware: Default::default(),
        name: "time".to_string(),
        command: time_binary.to_string_lossy().into_owned(),
        args: Vec::new(),
        env: Default::default(),
        enabled: true,
        description: None,
        package: None,
        hooks: None,
        linger: None,
    };

    reconciler.session_started("s1", vec![time_server]).await;
    await_registered(&client, "time").await?;

    reconciler.session_ended("s1").await;
    await_deregistered(&client, "time").await
}

impl AgentFixture {
    async fn activate(&self, js: &async_nats::jetstream::Context, id: &str) -> anyhow::Result<()> {
        let key = harnx_core::session_identity::session_key(Some(self.name), id);
        activate(js, &SessionActivate::new(key)).await
    }
}
