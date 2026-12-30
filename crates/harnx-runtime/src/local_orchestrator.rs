//! Frontend-owned local worker subprocess supervision.
//!
//! Frontends share the local NATS broker and durable session state, but each
//! supervisor owns exactly one targeted worker for its process lifetime.

use crate::config::{
    HARNX_NATS_TOKEN_ENV, HARNX_NATS_URL_ENV, HARNX_WORKER_BIN_ENV, LOCAL_CLUSTER_KEY,
};
use crate::nats_local_server::{
    cancel_broker_wait, connect_local_broker, BrokerWatch, LocalBroker, LocalBrokerStatus,
};
use crate::nats_worker::{
    targeted_worker_ready_subject, validate_worker_id, LocalWorkerTarget, SessionActivationRoute,
};
use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use harnx_core::abort::{wait_abort_signal, AbortSignal};
use harnx_core::child_process::ChildProcessManager;
use harnx_core::event::{AgentEvent, NoticeEvent};
use harnx_core::sink::emit_agent_event;
use harnx_nats_common::connect::{
    HARNX_NATS_IGNORE_DISCOVERED_SERVERS_ENV, HARNX_NATS_PASSWORD_ENV, HARNX_NATS_REPLICAS_ENV,
    HARNX_NATS_TLS_CA_ENV, HARNX_NATS_TLS_CERT_ENV, HARNX_NATS_TLS_ENV, HARNX_NATS_TLS_KEY_ENV,
    HARNX_NATS_USER_ENV,
};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use tokio::process::{Child, Command};

const READINESS_POLL_INITIAL: Duration = Duration::from_millis(50);
const READINESS_POLL_MAX: Duration = Duration::from_millis(500);
/// A healthy worker publishes readiness every 250ms. Waiting for four missed
/// markers distinguishes an event-loop stall from ordinary scheduler jitter.
const WORKER_HEALTH_TIMEOUT: Duration = Duration::from_secs(1);
const WORKER_SLOW_NOTICE_AFTER: Duration = Duration::from_secs(5);
const WORKER_SLOW_NOTICE_INTERVAL: Duration = Duration::from_secs(10);
const MAX_WORKER_CRASHES: usize = 3;
/// How long a frontend shutting down waits for its worker to exit after
/// SIGTERM when OTLP export is on. The worker's shutdown path flushes its
/// buffered spans; killing it at once loses every span of a one-shot run.
const TELEMETRY_FLUSH_GRACE: Duration = Duration::from_secs(3);
/// How often a stopping worker is checked for having exited.
const WORKER_EXIT_POLL: Duration = Duration::from_millis(10);
const WORKER_OUTPUT_TAIL_BYTES: u64 = 4096;

const WORKER_BINARY: &str = if cfg!(windows) {
    "harnx-worker.exe"
} else {
    "harnx-worker"
};

/// The stable activation target owned by one frontend supervisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalWorkerRoute {
    session_scope: String,
    worker_id: String,
}

impl LocalWorkerRoute {
    fn new() -> Self {
        Self {
            session_scope: LOCAL_CLUSTER_KEY.to_string(),
            worker_id: format!("local-{}", uuid::Uuid::new_v4()),
        }
    }

    pub fn session_scope(&self) -> &str {
        &self.session_scope
    }

    pub fn worker_id(&self) -> &str {
        &self.worker_id
    }

    pub fn activation_route(&self) -> SessionActivationRoute {
        SessionActivationRoute::WorkerTargeted {
            session_scope: self.session_scope.clone(),
            worker_id: self.worker_id.clone(),
        }
    }
}

/// Locate the `harnx-worker` binary a frontend should spawn.
pub fn resolve_worker_binary() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(HARNX_WORKER_BIN_ENV) {
        let path = PathBuf::from(path);
        if !path.is_file() {
            bail!(
                "{HARNX_WORKER_BIN_ENV} points at {}, which is not a file",
                path.display()
            );
        }
        return Ok(path);
    }

    let current = std::env::current_exe().context("resolve current frontend executable")?;
    let directory = harnx_core::bin_dir_of_exe(&current);
    let sibling = directory.join(WORKER_BINARY);
    if sibling.is_file() {
        return Ok(sibling);
    }

    which::which(WORKER_BINARY).with_context(|| {
        format!(
            "worker binary '{WORKER_BINARY}' not found next to {} or on PATH; \
             install it or set {HARNX_WORKER_BIN_ENV}",
            current.display()
        )
    })
}

/// Keeps the shared broker alive and owns one frontend-affine worker process.
pub struct LocalWorkerSupervisor {
    broker: WorkerBroker,
    worker_binary: PathBuf,
    config_dir: Option<PathBuf>,
    route: LocalWorkerRoute,
    child: Option<Child>,
    processes: ChildProcessManager,
    output: WorkerOutput,
    /// How the workers owned during the current readiness wait ended.
    exits: Vec<ExitStatus>,
}

// Production routes borrow the process-owned broker. An explicitly scoped
// worker (e.g. two test frontends in one process) may elect independently.
struct WorkerBroker {
    watch: BrokerWatch,
    _owner: Option<LocalBroker>,
}

impl WorkerBroker {
    async fn managed(abort: &AbortSignal) -> Result<(Self, async_nats::Client)> {
        let (watch, _, client) = connect_local_broker(Some(abort)).await?;
        Ok((
            Self {
                watch,
                _owner: None,
            },
            client,
        ))
    }

    async fn standalone(abort: &AbortSignal) -> Result<(Self, async_nats::Client)> {
        cancel_broker_wait(Some(abort), async {
            let owner = LocalBroker::start().await?;
            let watch = owner.observer();
            let (_, client) = watch.clone().connect().await?;
            Ok((
                Self {
                    watch,
                    _owner: Some(owner),
                },
                client,
            ))
        })
        .await
    }
}

/// Resolve how a frontend should activate sessions on `cluster`, starting its
/// frontend-owned worker only for the reserved local scope.
pub async fn activation_route_for_cluster(
    cluster: &str,
    supervisor: &tokio::sync::Mutex<Option<LocalWorkerSupervisor>>,
    abort_signal: AbortSignal,
) -> Result<SessionActivationRoute> {
    activation_route_for_cluster_with_config_dir(cluster, supervisor, abort_signal, None).await
}

/// Like `activation_route_for_cluster`, but pass an explicit frontend config
/// directory to its child worker without changing the process environment.
pub async fn activation_route_for_cluster_with_config_dir(
    cluster: &str,
    supervisor: &tokio::sync::Mutex<Option<LocalWorkerSupervisor>>,
    abort_signal: AbortSignal,
    config_dir: Option<&Path>,
) -> Result<SessionActivationRoute> {
    if cluster != LOCAL_CLUSTER_KEY {
        return Ok(SessionActivationRoute::ClusterShared);
    }
    let prepared = WorkerBroker::managed(&abort_signal).await?;
    activate_local_worker(supervisor, abort_signal, config_dir, prepared).await
}

/// Like `activation_route_for_cluster`, but limit the worker operation only.
/// Broker acquisition is patient and cancellable, and passes its authenticated
/// client into the bounded operation rather than connecting again inside it.
pub async fn activation_route_for_cluster_with_timeout(
    cluster: &str,
    supervisor: &tokio::sync::Mutex<Option<LocalWorkerSupervisor>>,
    abort_signal: AbortSignal,
    timeout: Duration,
) -> Result<SessionActivationRoute> {
    if cluster != LOCAL_CLUSTER_KEY {
        return Ok(SessionActivationRoute::ClusterShared);
    }
    let prepared = WorkerBroker::managed(&abort_signal).await?;
    tokio::time::timeout(
        timeout,
        activate_local_worker(supervisor, abort_signal, None, prepared),
    )
    .await
    .context("Tool worker startup timed out")?
}

async fn activate_local_worker(
    supervisor: &tokio::sync::Mutex<Option<LocalWorkerSupervisor>>,
    abort_signal: AbortSignal,
    config_dir: Option<&Path>,
    prepared: (WorkerBroker, async_nats::Client),
) -> Result<SessionActivationRoute> {
    // Inside the activation budget: only the test stall seam runs before the
    // worker startup handoff, so a stalled activation proves the budget
    // enforces after broker readiness.
    crate::utils::test_env_sleep_ms("HARNX_TEST_WORKER_ACTIVATION_STALL_MS").await;
    let mut supervisor =
        cancel_broker_wait(Some(&abort_signal), async { Ok(supervisor.lock().await) }).await?;
    let route = match supervisor.as_mut() {
        Some(worker) => worker.ensure_connected(prepared.1, abort_signal).await?,
        None => {
            let binary = resolve_worker_binary().context("failed to ensure local NATS worker")?;
            let worker = LocalWorkerSupervisor::start_with_options(
                &binary,
                config_dir,
                prepared,
                abort_signal,
            )
            .await
            .context("failed to ensure local NATS worker")?;
            let route = worker.route().clone();
            *supervisor = Some(worker);
            route
        }
    };
    Ok(route.activation_route())
}

impl LocalWorkerSupervisor {
    /// Start an independent worker and broker supervision scope for an
    /// explicitly supplied binary. Normal frontend activation uses its shared
    /// manager instead.
    // qual:test_helper
    pub async fn start_with_worker_binary(
        binary: impl AsRef<Path>,
        abort_signal: AbortSignal,
    ) -> Result<Self> {
        let prepared = WorkerBroker::standalone(&abort_signal).await?;
        Self::start_with_options(binary.as_ref(), None, prepared, abort_signal).await
    }

    async fn start_with_options(
        binary: &Path,
        config_dir: Option<&Path>,
        prepared: (WorkerBroker, async_nats::Client),
        abort_signal: AbortSignal,
    ) -> Result<Self> {
        let (broker, client) = prepared;
        let worker_binary = binary
            .canonicalize()
            .with_context(|| format!("resolve worker binary {}", binary.display()))?;
        let route = LocalWorkerRoute::new();
        validate_worker_id(route.worker_id())?;
        let mut supervisor = Self {
            broker,
            worker_binary,
            config_dir: config_dir.map(Path::to_path_buf),
            route,
            child: None,
            processes: ChildProcessManager::new(),
            output: WorkerOutput::new(),
            exits: Vec::new(),
        };
        supervisor.ensure_connected(client, abort_signal).await?;
        Ok(supervisor)
    }

    /// Check health and respawn this supervisor's worker after a crash or
    /// event-loop stall.
    /// Running workers are never restarted for binary or configuration changes.
    pub async fn ensure(&mut self, abort_signal: AbortSignal) -> Result<LocalWorkerRoute> {
        let (_, client) =
            cancel_broker_wait(Some(&abort_signal), self.broker.watch.clone().connect()).await?;
        self.ensure_connected(client, abort_signal).await
    }

    async fn ensure_connected(
        &mut self,
        client: async_nats::Client,
        abort_signal: AbortSignal,
    ) -> Result<LocalWorkerRoute> {
        // Subscribe before checking or spawning. Core NATS does not replay old
        // readiness markers, so a marker received below proves the existing
        // worker's event loop is currently making progress. The same
        // subscription then admits a replacement without a spawn/subscribe
        // race.
        let mut readiness = self.subscribe_to_readiness(client).await?;
        if self.child_is_running()? {
            let expected_pid = self
                .worker_pid()
                .context("running local worker has no PID")?;
            if self
                .wait_for_health_marker(&mut readiness, expected_pid, abort_signal.clone())
                .await?
            {
                return Ok(self.route.clone());
            }
            log::warn!(
                "local worker {} pid={} stopped reporting readiness; respawning",
                self.route.worker_id(),
                expected_pid,
            );
            self.stop_worker();
        }

        self.exits.clear();
        let expected_pid = self.spawn_worker().await?;
        self.wait_for_readiness(&mut readiness, expected_pid, abort_signal)
            .await
    }

    async fn wait_for_health_marker(
        &mut self,
        readiness: &mut async_nats::Subscriber,
        expected_pid: u32,
        abort_signal: AbortSignal,
    ) -> Result<bool> {
        let deadline = tokio::time::sleep(WORKER_HEALTH_TIMEOUT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = wait_abort_signal(&abort_signal) => {
                    bail!("cancelled while checking the local worker");
                }
                _ = &mut deadline => return Ok(false),
                message = readiness.next() => {
                    let message = message.context("local worker readiness subscription closed")?;
                    if self
                        .accept_readiness(&message.payload, expected_pid)?
                        .is_some()
                    {
                        return self.child_is_running();
                    }
                }
            }
        }
    }

    async fn wait_for_readiness(
        &mut self,
        readiness: &mut async_nats::Subscriber,
        mut expected_pid: u32,
        abort_signal: AbortSignal,
    ) -> Result<LocalWorkerRoute> {
        let started = Instant::now();
        let mut poll = READINESS_POLL_INITIAL;
        let mut next_notice = WORKER_SLOW_NOTICE_AFTER;
        loop {
            if abort_signal.aborted() {
                bail!("cancelled while waiting for the local worker to start");
            }

            if let Some(route) = self
                .poll_readiness(readiness, poll, &mut expected_pid)
                .await?
            {
                return Ok(route);
            }

            let waited = started.elapsed();
            if waited >= next_notice {
                emit_worker_wait_notice(waited, expected_pid);
                next_notice = waited + WORKER_SLOW_NOTICE_INTERVAL;
            }
            poll = (poll * 2).min(READINESS_POLL_MAX);
        }
    }

    async fn poll_readiness(
        &mut self,
        readiness: &mut async_nats::Subscriber,
        poll: Duration,
        expected_pid: &mut u32,
    ) -> Result<Option<LocalWorkerRoute>> {
        match tokio::time::timeout(poll, readiness.next()).await {
            Ok(Some(message)) => self.accept_readiness(&message.payload, *expected_pid),
            Ok(None) => bail!("local worker readiness subscription closed"),
            Err(_) => {
                self.respawn_if_needed(expected_pid).await?;
                Ok(None)
            }
        }
    }

    fn accept_readiness(
        &self,
        payload: &[u8],
        expected_pid: u32,
    ) -> Result<Option<LocalWorkerRoute>> {
        let record = crate::worker_identity::WorkerReadiness::from_payload(payload)
            .and_then(|record| {
                record
                    .validate_route(self.route.session_scope(), self.route.worker_id())
                    .map(|()| record)
            })
            .with_context(|| {
                format!(
                    "reject readiness from local worker {}",
                    self.route.worker_id()
                )
            })?;
        if !record.has_pid(expected_pid) {
            log::debug!(
                "ignoring stale local worker readiness: worker_id={} expected_pid={} marker_pid={}",
                self.route.worker_id(),
                expected_pid,
                record.pid,
            );
            return Ok(None);
        }
        log::info!(
            "local worker ready: session_scope={} worker_id={} pid={} version={}",
            record.session_scope,
            record.worker_id,
            record.pid,
            record.build,
        );
        Ok(Some(self.route.clone()))
    }

    async fn respawn_if_needed(&mut self, expected_pid: &mut u32) -> Result<()> {
        if self.child_is_running()? {
            return Ok(());
        }
        if self.exits.len() >= MAX_WORKER_CRASHES {
            bail!(
                "local worker exited {} times without becoming ready ({}):\n{}",
                self.exits.len(),
                self.exit_summary(),
                self.output.tail()
            );
        }
        *expected_pid = self.spawn_worker().await?;
        Ok(())
    }

    /// How each worker owned during this readiness wait ended, oldest first.
    /// Worth listing rather than counting: a signal followed by a clean
    /// non-zero exit is a different story from the same exit three times.
    fn exit_summary(&self) -> String {
        self.exits
            .iter()
            .map(ExitStatus::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }

    async fn subscribe_to_readiness(
        &self,
        client: async_nats::Client,
    ) -> Result<async_nats::Subscriber> {
        let subject = targeted_worker_ready_subject(LocalWorkerTarget::new(
            self.route.session_scope(),
            self.route.worker_id(),
        )?);
        let readiness = client
            .subscribe(subject)
            .await
            .context("subscribe to targeted local worker readiness")?;
        client
            .flush()
            .await
            .context("flush local worker readiness subscription")?;
        Ok(readiness)
    }

    fn child_is_running(&mut self) -> Result<bool> {
        let Some(child) = self.child.as_mut() else {
            return Ok(false);
        };
        match child.try_wait().context("check local worker status")? {
            None => Ok(true),
            Some(status) => {
                log::warn!(
                    "local worker {} exited with {status}; respawning",
                    self.route.worker_id()
                );
                self.child = None;
                self.exits.push(status);
                Ok(false)
            }
        }
    }

    async fn spawn_worker(&mut self) -> Result<u32> {
        debug_assert!(self.child.is_none());
        let server = self.server();
        let mut command = build_local_worker_command(
            &self.worker_binary,
            self.route.worker_id(),
            &server.url,
            &server.token,
        );
        if let Some(config_dir) = &self.config_dir {
            command
                .env("HARNX_CONFIG_DIR", config_dir)
                .env_remove("HARNX_CONFIG_FILE");
        }
        command
            .stdout(self.output.sink())
            .stderr(self.output.sink());
        let child =
            self.processes.spawn(command).await.with_context(|| {
                format!("spawn local worker from {}", self.worker_binary.display())
            })?;
        let pid = child.id().context("spawned local worker has no PID")?;
        self.child = Some(child);
        Ok(pid)
    }

    pub fn worker_pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    pub fn route(&self) -> &LocalWorkerRoute {
        &self.route
    }

    pub fn server(&self) -> LocalBrokerStatus {
        self.broker.watch.status()
    }

    fn stop_worker(&mut self) {
        self.stop_worker_within(Duration::ZERO);
    }

    /// Stop the worker, letting it exit by itself for up to `grace` first.
    fn stop_worker_within(&mut self, grace: Duration) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        signal_worker_tree(&mut child, grace);
        let _ = std::thread::Builder::new()
            .name("harnx-worker-reaper".to_string())
            .spawn(move || {
                while matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(WORKER_EXIT_POLL);
                }
            });
    }
}

/// Build the frontend-managed local worker subprocess command.
#[doc(hidden)]
pub fn build_local_worker_command(
    worker_binary: &Path,
    worker_id: &str,
    nats_url: &str,
    nats_token: &str,
) -> Command {
    let mut command = Command::new(worker_binary);
    command
        .arg("--session-scope")
        .arg(LOCAL_CLUSTER_KEY)
        .arg("--worker-id")
        .arg(worker_id)
        .arg("--manage-servers")
        .env(HARNX_NATS_URL_ENV, nats_url)
        .env(HARNX_NATS_TOKEN_ENV, nats_token)
        .env_remove(HARNX_NATS_USER_ENV)
        .env_remove(HARNX_NATS_PASSWORD_ENV)
        .env_remove(HARNX_NATS_TLS_ENV)
        .env_remove(HARNX_NATS_TLS_CERT_ENV)
        .env_remove(HARNX_NATS_TLS_KEY_ENV)
        .env_remove(HARNX_NATS_TLS_CA_ENV)
        .env_remove(HARNX_NATS_IGNORE_DISCOVERED_SERVERS_ENV)
        .env_remove(HARNX_NATS_REPLICAS_ENV)
        .stdin(Stdio::null())
        .stdout(harnx_core::logging::child_output_sink())
        .stderr(harnx_core::logging::child_output_sink())
        .kill_on_drop(true);
    command
}

impl Drop for LocalWorkerSupervisor {
    fn drop(&mut self) {
        // The frontend is going away. Only a worker that exports telemetry
        // has anything worth waiting for; everyone else exits at once.
        let grace = if harnx_telemetry::export_configured() {
            TELEMETRY_FLUSH_GRACE
        } else {
            Duration::ZERO
        };
        self.stop_worker_within(grace);
    }
}

/// SIGTERM the worker's process group, wait up to `grace` for the worker to
/// exit, then kill it.
fn signal_worker_tree(child: &mut Child, grace: Duration) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        // SAFETY: kill is async-signal-safe and the PID came from Child.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
        if !grace.is_zero() {
            wait_for_exit(child, grace);
        }
    }
    #[cfg(not(unix))]
    let _ = grace;
    let _ = child.start_kill();
}

/// Poll for the worker's exit for up to `grace`. On a multi-thread Tokio
/// runtime the wait runs under `block_in_place`, so the runtime moves this
/// worker thread's tasks elsewhere instead of stalling them.
#[cfg(unix)]
fn wait_for_exit(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    let mut wait = || {
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            std::thread::sleep(WORKER_EXIT_POLL);
        }
    };
    let multi_thread = tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread);
    if multi_thread {
        tokio::task::block_in_place(wait);
    } else {
        wait();
    }
}

fn emit_worker_wait_notice(waited: Duration, worker_pid: u32) {
    let message = worker_wait_notice(waited, worker_pid);
    emit_agent_event(AgentEvent::Notice(NoticeEvent::Warning(message.clone())));
    log::info!("{message}");
}

fn worker_wait_notice(waited: Duration, worker_pid: u32) -> String {
    format!(
        "Still waiting for local worker pid {worker_pid} to start ({}s). Ctrl-C to cancel; worker output goes to {}.",
        waited.as_secs(),
        harnx_core::logging::child_output_destination(),
    )
}

/// Where this supervisor's worker children send stdout and stderr, and the
/// place a startup failure quotes from.
///
/// A worker writes plenty outside the `log` facade — a panic, a `main`
/// returning `Err`, a tool server's own stderr — and when it dies during
/// startup that output is the only account of why. `harnx_core::logging`
/// routes a child's streams to wherever the parent's own logs go, except for a
/// parent that configured no logging at all, whose children are discarded
/// rather than given an inherited pipe that would outlive them. That leaves
/// every test binary, and any embedder that logs nothing, unable to say more
/// than "it exited". A file of this supervisor's own keeps the account without
/// handing anyone a pipe.
struct WorkerOutput {
    capture: Option<NamedTempFile>,
}

impl WorkerOutput {
    fn new() -> Self {
        let capture = harnx_core::logging::child_output_is_discarded()
            .then(|| {
                tempfile::Builder::new()
                    .prefix("harnx-worker-")
                    .suffix(".log")
                    .tempfile()
                    .inspect_err(|error| log::warn!("worker output not captured: {error}"))
                    .ok()
            })
            .flatten();
        Self { capture }
    }

    /// Stdio for one worker child. Falls back to the shared decision whenever
    /// there is nothing of our own to capture into.
    fn sink(&self) -> Stdio {
        let Some(capture) = self.capture.as_ref() else {
            return harnx_core::logging::child_output_sink();
        };
        match OpenOptions::new().append(true).open(capture.path()) {
            Ok(file) => Stdio::from(file),
            Err(error) => {
                log::warn!(
                    "worker output not captured to {}: {error}",
                    capture.path().display()
                );
                harnx_core::logging::child_output_sink()
            }
        }
    }

    /// Last [`WORKER_OUTPUT_TAIL_BYTES`] of whatever the workers wrote.
    fn tail(&self) -> String {
        if let Some(capture) = self.capture.as_ref() {
            return output_tail(capture.path());
        }
        if let Some(path) = harnx_core::logging::log_file_path() {
            return output_tail(path);
        }
        // Only reachable when capturing failed, since that is the one thing
        // that leaves a discarding process without a file of its own. Say so
        // rather than pointing at a stderr nobody wrote to.
        if harnx_core::logging::child_output_is_discarded() {
            return "(worker output was discarded)".to_string();
        }
        format!(
            "(worker output went to {})",
            harnx_core::logging::child_output_destination()
        )
    }
}

fn output_tail(path: &Path) -> String {
    let render = |body: String| {
        if body.trim().is_empty() {
            format!("(no output in {})", path.display())
        } else {
            format!("--- tail of {} ---\n{}", path.display(), body.trim_end())
        }
    };
    let Ok(mut file) = File::open(path) else {
        return render(String::new());
    };
    let Ok(length) = file.metadata().map(|meta| meta.len()) else {
        return render(String::new());
    };
    let start = length.saturating_sub(WORKER_OUTPUT_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return render(String::new());
    }
    let mut body = Vec::new();
    let _ = file.read_to_end(&mut body);
    render(String::from_utf8_lossy(&body).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_bin_override_wins() {
        harnx_core::require_nextest();
        let file = tempfile::NamedTempFile::new().expect("create fake worker binary");
        unsafe { std::env::set_var(HARNX_WORKER_BIN_ENV, file.path()) };
        assert_eq!(resolve_worker_binary().unwrap(), file.path());
    }

    #[test]
    fn worker_bin_override_rejects_missing_file() {
        harnx_core::require_nextest();
        unsafe { std::env::set_var(HARNX_WORKER_BIN_ENV, "/nonexistent/harnx-worker") };
        let error = resolve_worker_binary().expect_err("missing override must fail");
        assert!(
            error.to_string().contains("/nonexistent/harnx-worker"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn local_routes_are_nats_safe_and_unique() {
        let first = LocalWorkerRoute::new();
        let second = LocalWorkerRoute::new();
        validate_worker_id(first.worker_id()).expect("first worker id");
        validate_worker_id(second.worker_id()).expect("second worker id");
        assert_ne!(first, second);
    }

    #[test]
    fn local_worker_command_injects_plaintext_broker_and_clears_cluster_transport() {
        let command = build_local_worker_command(
            Path::new("harnx-worker"),
            "local-worker",
            "nats://127.0.0.1:4222",
            "local-token",
        );
        let envs = command
            .as_std()
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        let endpoint = (
            envs.get(HARNX_NATS_URL_ENV).cloned(),
            envs.get(HARNX_NATS_TOKEN_ENV).cloned(),
        );
        assert_eq!(
            endpoint,
            (
                Some(Some("nats://127.0.0.1:4222".to_string())),
                Some(Some("local-token".to_string()))
            )
        );
        for name in [
            HARNX_NATS_USER_ENV,
            HARNX_NATS_PASSWORD_ENV,
            HARNX_NATS_TLS_ENV,
            HARNX_NATS_TLS_CERT_ENV,
            HARNX_NATS_TLS_KEY_ENV,
            HARNX_NATS_TLS_CA_ENV,
            HARNX_NATS_IGNORE_DISCOVERED_SERVERS_ENV,
            HARNX_NATS_REPLICAS_ENV,
        ] {
            assert_eq!(envs.get(name), Some(&None), "{name} must be removed");
        }
    }

    /// A worker that exits on SIGTERM within the grace period is left to
    /// finish, which is what lets it flush telemetry; it isn't killed.
    #[cfg(unix)]
    #[tokio::test]
    async fn worker_that_exits_on_sigterm_within_the_grace_is_not_killed() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("trap 'sleep 0.2; exit 7' TERM; while :; do sleep 0.05; done")
            .process_group(0)
            .spawn()
            .expect("spawn sh");
        // Give the shell time to install its trap.
        tokio::time::sleep(Duration::from_millis(300)).await;

        signal_worker_tree(&mut child, Duration::from_secs(5));
        let status = child.wait().await.expect("wait for child");

        assert_eq!(status.signal(), None, "killed instead of exiting: {status}");
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn slow_start_notice_identifies_worker_pid() {
        let notice = worker_wait_notice(Duration::from_secs(15), 42);
        assert!(
            notice.contains("worker pid 42"),
            "unexpected notice: {notice}"
        );
        assert!(notice.contains("(15s)"), "unexpected notice: {notice}");
    }

    #[tokio::test]
    async fn remote_clusters_use_shared_activation_without_starting_a_worker() {
        let supervisor = tokio::sync::Mutex::new(None);
        let route = activation_route_for_cluster(
            "prod",
            &supervisor,
            harnx_core::abort::create_abort_signal(),
        )
        .await
        .expect("resolve remote activation route");

        assert_eq!(route, SessionActivationRoute::ClusterShared);
        assert!(supervisor.lock().await.is_none());
    }
}
